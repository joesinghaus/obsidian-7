//! Lush Dattorro Figure-8 Stereo Studio Reverb (Plate / Dark Hall) & Authentic
//! Fender Twin / 6G15 Spring Tank with Trails Spillover.
//!
//! - **Hall Mode:** Voiced specifically for 7-string metal cleans & singing leads:
//!   - 220 Hz wet high-pass keeps low-B palm mutes and bass notes crystal clear
//!   - Tunable damping low-pass (`1.5 kHz` dark hall .. `8.0 kHz` shimmering plate)
//!   - Subtle tank modulation for silky, metallic-free stereo tails
//!   - Studio-Grade Dual Stereo +1 Octave Shimmer (0% CPU when `shimmer == 0.0`)
//! - **Spring Mode:** Modeled on classic Fender 6G15 / Twin Reverb Accutronics tank:
//!   - Warm coil bandpass (`180 Hz` HPF + `4.4 kHz` LPF) + soft-clipping driver saturation
//!   - 12-stage dispersive Schroeder all-pass chirp network (`0.61..1.37 ms`) for
//!     unmistakable surf/Twin "boing / drip" transient dispersion
//!   - Asymmetric coupled dual-spring tank (`31.3 ms` & `42.7 ms`) with slow mechanical
//!     tension wobble, tone-controlled damping, and mono-compatible stereo tap spread
//! - **True Trails Spillover & Live Mode Crossfade**: turning reverb OFF fades the
//!   *input send* to zero while existing reflections decay naturally; switching live
//!   between `Hall` and `Spring` crossfades click-free over ~18 ms with 0% CPU for
//!   the inactive tank once settled.

use crate::dsp::flush_denormal_f32;
use crate::dsp::svf::{OnePoleHp, OnePoleLp, SvfMode, TptSvf};
use std::f32::consts::TAU;
use std::f64::consts::FRAC_1_SQRT_2;

const SHIM_BUF_LEN: usize = 16_384;
const SHIM_BUF_MASK: usize = SHIM_BUF_LEN - 1;

/// 12-stage dispersive Schroeder all-pass chirp delays (seconds) and coefficients
/// spanning `~0.60–1.34 ms` (`g = 0.64–0.70`) to recreate helical spring group-delay
/// dispersion (lows arrive early, mid/highs drag behind into classic surf "drip").
const SPRING_CHIRP_SPEC: [(f32, f32); 12] = [
    (0.000_60, 0.69),
    (0.000_63, 0.67),
    (0.000_67, 0.70),
    (0.000_71, 0.65),
    (0.000_76, 0.68),
    (0.000_81, 0.64),
    (0.000_87, 0.69),
    (0.000_94, 0.66),
    (0.001_02, 0.67),
    (0.001_11, 0.65),
    (0.001_22, 0.68),
    (0.001_34, 0.64),
];

/// Orthogonal rotation matrix coefficients (`theta ≈ 25.2°`) for energy-preserving
/// mechanical coupling between the two asymmetric springs (`c^2 + s^2 == 1.0`).
const SPRING_COUPLE_C: f32 = 0.904_751_6;
const SPRING_COUPLE_S: f32 = 0.425_939_4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReverbMode {
    #[default]
    Hall,
    Spring,
}

#[derive(Debug, Clone)]
struct Allpass {
    buf: Vec<f32>,
    idx: usize,
    gain: f32,
}

impl Allpass {
    fn new(len: usize, gain: f32) -> Self {
        Self {
            buf: vec![0.0; len.max(1)],
            idx: 0,
            gain,
        }
    }

    fn reset(&mut self) {
        self.buf.fill(0.0);
        self.idx = 0;
    }

    #[inline(always)]
    fn process(&mut self, x: f32) -> f32 {
        let delayed = self.buf[self.idx];
        let v = flush_denormal_f32(x - delayed * self.gain);
        self.buf[self.idx] = v;
        self.idx += 1;
        if self.idx >= self.buf.len() {
            self.idx = 0;
        }
        flush_denormal_f32(delayed + v * self.gain)
    }
}

#[derive(Debug, Clone)]
struct DelayLine {
    buf: Vec<f32>,
    idx: usize,
}

impl DelayLine {
    fn new(len: usize) -> Self {
        Self {
            buf: vec![0.0; len.max(4)],
            idx: 0,
        }
    }

    fn reset(&mut self) {
        self.buf.fill(0.0);
        self.idx = 0;
    }

    #[inline(always)]
    fn push(&mut self, x: f32) {
        self.buf[self.idx] = x;
        self.idx += 1;
        if self.idx >= self.buf.len() {
            self.idx = 0;
        }
    }

    #[inline(always)]
    fn read_back(&self, offset: usize) -> f32 {
        let len = self.buf.len();
        let o = offset.min(len - 1);
        let pos = (self.idx + len - o) % len;
        self.buf[pos]
    }

    #[inline(always)]
    fn read_frac(&self, delay: f32) -> f32 {
        let len = self.buf.len();
        let d = delay.clamp(1.0, (len - 2) as f32);
        let i0 = d.floor() as usize;
        let frac = d - i0 as f32;
        let a = self.read_back(i0);
        let b = self.read_back(i0 + 1);
        a + (b - a) * frac
    }
}

#[derive(Debug, Clone)]
pub struct StudioReverb {
    sr: f32,
    // Input conditioning (220 Hz HPF + pre-delay)
    in_hp: OnePoleHp,
    in_lp: OnePoleLp,
    predelay: DelayLine,

    // 4-stage Dattorro input diffuser
    ap_in: [Allpass; 4],

    // Figure-8 cross-coupled stereo tank (left & right halves)
    ap_l1: Allpass,
    d_l1: DelayLine,
    damp_l: OnePoleLp,
    ap_l2: Allpass,
    d_l2: DelayLine,

    ap_r1: Allpass,
    d_r1: DelayLine,
    damp_r: OnePoleLp,
    ap_r2: Allpass,
    d_r2: DelayLine,

    tank_l: f32,
    tank_r: f32,
    lfo_phase: f32,
    send_mix: f32,
    active_samples: u32,
    last_tone_hz: f32,
    scale: f32,
    tank_dirty: bool,

    // +1 Octave Dual Stereo Feedback Shimmer Engine (0% CPU when shimmer == 0.0)
    shim_buf_l: Vec<f32>,
    shim_buf_r: Vec<f32>,
    shim_write: usize,
    shim_phase_l: f32,
    shim_phase_r: f32,
    shim_win_l: f32,
    shim_win_r: f32,
    shim_inc_l: f32,
    shim_inc_r: f32,
    shim_aa_l: TptSvf,
    shim_aa_r: TptSvf,
    shim_hp_l: OnePoleHp,
    shim_hp_r: OnePoleHp,
    shim_lp_l: OnePoleLp,
    shim_lp_r: OnePoleLp,
    shim_dirty: bool,

    // Authentic Fender 6G15 / Twin Reverb Spring Tank Engine (0% CPU when settled in Hall)
    spring_in_hp: OnePoleHp,
    spring_in_lp: OnePoleLp,
    spring_chirp: [Allpass; 12],
    spring_ap_a: Allpass,
    spring_ap_b: Allpass,
    spring_d_a: DelayLine,
    spring_d_b: DelayLine,
    spring_damp_a: OnePoleLp,
    spring_damp_b: OnePoleLp,
    spring_dc_a: OnePoleHp,
    spring_dc_b: OnePoleHp,
    spring_tank_a: f32,
    spring_tank_b: f32,
    spring_lfo_phase: f32,
    spring_last_tone_hz: f32,
    spring_dirty: bool,

    // Smooth ~18 ms live crossfade state (`0.0` = Hall, `1.0` = Spring)
    mode_blend: f32,
}

impl StudioReverb {
    pub fn new(sample_rate: f32) -> Self {
        let sr = sample_rate.max(8000.0);
        let scale = sr / 29_761.0; // Dattorro's original reference sample rate
        let sc = |n: usize| ((n as f32 * scale).round() as usize).max(4);
        let mod_margin = (12.0 * scale).ceil() as usize;

        // Dual incommensurate window lengths (~57 ms L, ~73 ms R) scaled cleanly with SR
        // and bounded inside SHIM_BUF_LEN (16_384) across 44.1..192 kHz.
        let max_win = (SHIM_BUF_LEN - 16) as f32;
        let shim_win_l = (0.057 * sr).clamp(512.0, max_win);
        let shim_win_r = (0.073 * sr).clamp(640.0, max_win);
        // Pre-shift 2-pole Butterworth anti-aliasing LPF: ~0.28 * sr capped at 6.5 kHz
        // eliminates >12 kHz Nyquist foldback when reading at 2x speed.
        let shim_aa_fc = (0.28 * sr as f64).min(6500.0);

        Self {
            sr,
            in_hp: OnePoleHp::new(sr as f64, 220.0),
            in_lp: OnePoleLp::new(sr as f64, 6500.0),
            predelay: DelayLine::new((0.024 * sr) as usize),

            ap_in: [
                Allpass::new(sc(142), 0.75),
                Allpass::new(sc(107), 0.75),
                Allpass::new(sc(379), 0.625),
                Allpass::new(sc(277), 0.625),
            ],

            ap_l1: Allpass::new(sc(672), 0.70),
            d_l1: DelayLine::new(sc(4453) + mod_margin),
            damp_l: OnePoleLp::new(sr as f64, 4200.0),
            ap_l2: Allpass::new(sc(1800), 0.50),
            d_l2: DelayLine::new(sc(3720) + 16),

            ap_r1: Allpass::new(sc(908), 0.70),
            d_r1: DelayLine::new(sc(4217) + mod_margin),
            damp_r: OnePoleLp::new(sr as f64, 4200.0),
            ap_r2: Allpass::new(sc(2656), 0.50),
            d_r2: DelayLine::new(sc(3163) + 16),

            tank_l: 0.0,
            tank_r: 0.0,
            lfo_phase: 0.0,
            send_mix: 0.0,
            active_samples: 0,
            last_tone_hz: 4200.0,
            scale,
            tank_dirty: false,

            shim_buf_l: vec![0.0; SHIM_BUF_LEN],
            shim_buf_r: vec![0.0; SHIM_BUF_LEN],
            shim_write: 0,
            shim_phase_l: 0.0,
            shim_phase_r: 0.25, // Quadrature stagger vs L voice
            shim_win_l,
            shim_win_r,
            shim_inc_l: 1.0 / shim_win_l,
            shim_inc_r: 1.0 / shim_win_r,
            shim_aa_l: TptSvf::new(sr as f64, SvfMode::LowPass, shim_aa_fc, FRAC_1_SQRT_2, 0.0),
            shim_aa_r: TptSvf::new(sr as f64, SvfMode::LowPass, shim_aa_fc, FRAC_1_SQRT_2, 0.0),
            shim_hp_l: OnePoleHp::new(sr as f64, 420.0),
            shim_hp_r: OnePoleHp::new(sr as f64, 420.0),
            shim_lp_l: OnePoleLp::new(sr as f64, 5000.0),
            shim_lp_r: OnePoleLp::new(sr as f64, 5000.0),
            shim_dirty: false,

            spring_in_hp: OnePoleHp::new(sr as f64, 180.0),
            spring_in_lp: OnePoleLp::new(sr as f64, 4400.0),
            spring_chirp: std::array::from_fn(|i| {
                let (sec, g) = SPRING_CHIRP_SPEC[i];
                Allpass::new((sec * sr).round().max(2.0) as usize, g)
            }),
            spring_ap_a: Allpass::new((0.001_13 * sr).round().max(2.0) as usize, 0.54),
            spring_ap_b: Allpass::new((0.001_47 * sr).round().max(2.0) as usize, 0.56),
            spring_d_a: DelayLine::new(((0.0330 * sr).ceil() as usize).max(16) + 16),
            spring_d_b: DelayLine::new(((0.0445 * sr).ceil() as usize).max(16) + 16),
            spring_damp_a: OnePoleLp::new(sr as f64, 4200.0),
            spring_damp_b: OnePoleLp::new(sr as f64, 4200.0 * 0.92),
            spring_dc_a: OnePoleHp::new(sr as f64, 130.0),
            spring_dc_b: OnePoleHp::new(sr as f64, 130.0),
            spring_tank_a: 0.0,
            spring_tank_b: 0.0,
            spring_lfo_phase: 0.0,
            spring_last_tone_hz: 4200.0,
            spring_dirty: false,
            mode_blend: 0.0,
        }
    }

    pub fn set_sample_rate(&mut self, sample_rate: f32) {
        *self = Self::new(sample_rate);
    }

    fn reset_shimmer(&mut self) {
        self.shim_buf_l.fill(0.0);
        self.shim_buf_r.fill(0.0);
        self.shim_write = 0;
        self.shim_phase_l = 0.0;
        self.shim_phase_r = 0.25;
        self.shim_aa_l.reset();
        self.shim_aa_r.reset();
        self.shim_hp_l.reset();
        self.shim_hp_r.reset();
        self.shim_lp_l.reset();
        self.shim_lp_r.reset();
        self.shim_dirty = false;
    }

    fn clear_tank_and_shimmer(&mut self) {
        self.in_hp.reset();
        self.in_lp.reset();
        self.predelay.reset();
        for a in &mut self.ap_in {
            a.reset();
        }
        self.ap_l1.reset();
        self.d_l1.reset();
        self.damp_l.reset();
        self.ap_l2.reset();
        self.d_l2.reset();
        self.ap_r1.reset();
        self.d_r1.reset();
        self.damp_r.reset();
        self.ap_r2.reset();
        self.d_r2.reset();
        self.tank_l = 0.0;
        self.tank_r = 0.0;
        self.lfo_phase = 0.0;
        self.tank_dirty = false;
        if self.shim_dirty {
            self.reset_shimmer();
        }
    }

    fn clear_spring(&mut self) {
        self.spring_in_hp.reset();
        self.spring_in_lp.reset();
        for ap in &mut self.spring_chirp {
            ap.reset();
        }
        self.spring_ap_a.reset();
        self.spring_ap_b.reset();
        self.spring_d_a.reset();
        self.spring_d_b.reset();
        self.spring_damp_a.reset();
        self.spring_damp_b.reset();
        self.spring_dc_a.reset();
        self.spring_dc_b.reset();
        self.spring_tank_a = 0.0;
        self.spring_tank_b = 0.0;
        self.spring_lfo_phase = 0.0;
        self.spring_dirty = false;
    }

    pub fn reset(&mut self) {
        self.clear_tank_and_shimmer();
        self.reset_shimmer();
        self.clear_spring();
        self.send_mix = 0.0;
        self.active_samples = 0;
        self.mode_blend = 0.0;
    }

    /// 4-point Catmull-Rom / Hermite cubic interpolation for artifact-free 2x-speed readout.
    ///
    /// `write_idx` points to the most recently written sample (delay = 0);
    /// `delay_samples` is the fractional delay behind `write_idx`.
    #[inline(always)]
    fn read_hermite(buf: &[f32], write_idx: usize, delay_samples: f32) -> f32 {
        let d = delay_samples.clamp(2.0, (SHIM_BUF_LEN - 4) as f32);
        let int_d = d as usize;
        let frac = d - int_d as f32;

        let i0 = write_idx.wrapping_sub(int_d) & SHIM_BUF_MASK;
        let im1 = (i0 + 1) & SHIM_BUF_MASK;
        let i1 = i0.wrapping_sub(1) & SHIM_BUF_MASK;
        let i2 = i0.wrapping_sub(2) & SHIM_BUF_MASK;

        let ym1 = buf[im1];
        let y0 = buf[i0];
        let y1 = buf[i1];
        let y2 = buf[i2];

        let c0 = y0;
        let c1 = 0.5 * (y1 - ym1);
        let c2 = ym1 - 2.5 * y0 + 2.0 * y1 - 0.5 * y2;
        let c3 = 0.5 * (y2 - ym1) + 1.5 * (y0 - y1);

        ((c3 * frac + c2) * frac + c1) * frac + c0
    }

    #[inline(always)]
    fn process_hall_tank(
        &mut self,
        mono_in: f32,
        decay: f32,
        tone_hz: f32,
        shimmer: f32,
    ) -> (f32, f32) {
        self.tank_dirty = true;

        let tone = tone_hz.clamp(1200.0, 9000.0);
        if (tone - self.last_tone_hz).abs() > 25.0 {
            self.damp_l.set_cutoff(self.sr as f64, tone as f64);
            self.damp_r.set_cutoff(self.sr as f64, tone as f64);
            self.last_tone_hz = tone;
        }

        let pre = self.in_lp.process(self.in_hp.process(mono_in));
        self.predelay.push(pre);
        let mut diff = self.predelay.read_back((0.018 * self.sr) as usize);
        for a in &mut self.ap_in {
            diff = a.process(diff);
        }

        // Gentle 0.55 Hz tank modulation keeps tails organic & chime-free
        self.lfo_phase += 0.55 / self.sr;
        if self.lfo_phase >= 1.0 {
            self.lfo_phase -= 1.0;
        }
        let mod_l = (self.lfo_phase * TAU).sin() * 8.0 * self.scale;
        let mod_r = (self.lfo_phase * TAU).cos() * 8.0 * self.scale;

        let dec = decay.clamp(0.15, 0.90);
        let shim_amt = shimmer.clamp(0.0, 1.0);

        // Optional +1 octave dual stereo shimmer feedback engine (0% CPU when shimmer == 0)
        let (shim_l, shim_r) = if shim_amt > 0.001 {
            self.shim_dirty = true;

            // Independent stereo feeds from both tank branches with gentle cross-diffusion
            let feed_l = diff * 0.55 + (0.75 * self.tank_l + 0.25 * self.tank_r) * dec;
            let feed_r = diff * 0.55 + (0.75 * self.tank_r + 0.25 * self.tank_l) * dec;

            // Pre-shift 2-pole Butterworth anti-aliasing LPF eliminates 2x Nyquist foldback
            let aa_l = flush_denormal_f32(self.shim_aa_l.process(feed_l));
            let aa_r = flush_denormal_f32(self.shim_aa_r.process(feed_r));
            let wp = self.shim_write;
            self.shim_buf_l[wp] = aa_l;
            self.shim_buf_r[wp] = aa_r;

            // +12 semitones (ratio = 2.0): phasor_inc = (1 - 2) / win = -1 / win
            self.shim_phase_l -= self.shim_inc_l;
            if self.shim_phase_l < 0.0 {
                self.shim_phase_l += 1.0;
            }
            let p1_l = self.shim_phase_l;
            let p2_l = if p1_l >= 0.5 { p1_l - 0.5 } else { p1_l + 0.5 };
            let w1_l = 0.5 - 0.5 * (TAU * p1_l).cos();
            let w2_l = 1.0 - w1_l;
            let raw_l = Self::read_hermite(&self.shim_buf_l, wp, p1_l * self.shim_win_l + 4.0) * w1_l
                + Self::read_hermite(&self.shim_buf_l, wp, p2_l * self.shim_win_l + 4.0) * w2_l;

            self.shim_phase_r -= self.shim_inc_r;
            if self.shim_phase_r < 0.0 {
                self.shim_phase_r += 1.0;
            }
            let p1_r = self.shim_phase_r;
            let p2_r = if p1_r >= 0.5 { p1_r - 0.5 } else { p1_r + 0.5 };
            let w1_r = 0.5 - 0.5 * (TAU * p1_r).cos();
            let w2_r = 1.0 - w1_r;
            let raw_r = Self::read_hermite(&self.shim_buf_r, wp, p1_r * self.shim_win_r + 4.0) * w1_r
                + Self::read_hermite(&self.shim_buf_r, wp, p2_r * self.shim_win_r + 4.0) * w2_r;

            self.shim_write = (wp + 1) & SHIM_BUF_MASK;

            // Silky bandwidth shaping + soft saturation prevents runaway high-decay buildup
            let shaped_l = self.shim_lp_l.process(self.shim_hp_l.process(raw_l));
            let shaped_r = self.shim_lp_r.process(self.shim_hp_r.process(raw_r));
            let safe_l = flush_denormal_f32(shaped_l / (1.0 + 0.65 * shaped_l * shaped_l).sqrt());
            let safe_r = flush_denormal_f32(shaped_r / (1.0 + 0.65 * shaped_r * shaped_r).sqrt());

            // In-phase decorrelated stereo injection with subtle cross-diffusion (strong mono sum!)
            let g = shim_amt * 0.52;
            (
                (0.88 * safe_l + 0.12 * safe_r) * g,
                (0.88 * safe_r + 0.12 * safe_l) * g,
            )
        } else {
            if self.shim_dirty {
                self.reset_shimmer();
            }
            (0.0, 0.0)
        };

        // Left tank branch
        let mut xl = diff + self.tank_r * dec + shim_l;
        xl = self.ap_l1.process(xl);
        self.d_l1.push(xl);
        xl = self.d_l1.read_frac(4453.0 * self.scale + mod_l);
        xl = self.damp_l.process(xl) * dec;
        xl = self.ap_l2.process(xl);
        self.d_l2.push(xl);
        self.tank_l = flush_denormal_f32(self.d_l2.read_back((3720.0 * self.scale) as usize));

        // Right tank branch
        let mut xr = diff + self.tank_l * dec + shim_r;
        xr = self.ap_r1.process(xr);
        self.d_r1.push(xr);
        xr = self.d_r1.read_frac(4217.0 * self.scale + mod_r);
        xr = self.damp_r.process(xr) * dec;
        xr = self.ap_r2.process(xr);
        self.d_r2.push(xr);
        self.tank_r = flush_denormal_f32(self.d_r2.read_back((3163.0 * self.scale) as usize));

        // Classic decorrelated Dattorro multi-tap stereo output
        let s = self.scale;
        let out_l = 0.6 * self.d_r1.read_back((266.0 * s) as usize)
            + 0.6 * self.d_r1.read_back((2974.0 * s) as usize)
            - 0.6 * self.d_r2.read_back((1996.0 * s) as usize)
            - 0.6 * self.d_l1.read_back((1990.0 * s) as usize)
            + 0.6 * self.d_l2.read_back((187.0 * s) as usize);

        let out_r = 0.6 * self.d_l1.read_back((353.0 * s) as usize)
            + 0.6 * self.d_l1.read_back((3627.0 * s) as usize)
            - 0.6 * self.d_l2.read_back((2668.0 * s) as usize)
            - 0.6 * self.d_r1.read_back((2111.0 * s) as usize)
            + 0.6 * self.d_r2.read_back((335.0 * s) as usize);

        (out_l, out_r)
    }

    /// Authentic Fender 6G15 / Twin Reverb 3-spring Accutronics tank model.
    #[inline(always)]
    fn process_spring_tank(&mut self, mono_in: f32, decay: f32, tone_hz: f32) -> (f32, f32) {
        self.spring_dirty = true;

        let tone = tone_hz.clamp(1200.0, 9000.0);
        if (tone - self.spring_last_tone_hz).abs() > 25.0 {
            self.spring_damp_a.set_cutoff(self.sr as f64, tone as f64);
            self.spring_damp_b
                .set_cutoff(self.sr as f64, (tone * 0.92) as f64);
            self.spring_last_tone_hz = tone;
        }

        // 1. Driver coil conditioning (180 Hz HPF + 4.4 kHz LPF) + algebraic tanh-like
        //    driver saturation for authentic mechanical "splash/drip" on hot plucks.
        let bp = self.spring_in_lp.process(self.spring_in_hp.process(mono_in));
        let driven = bp * 1.45;
        let mut chirped =
            flush_denormal_f32((driven / (1.0 + driven * driven).sqrt()) * 0.72);

        // 2. 12-stage dispersive Schroeder all-pass chirp cascade (~0.61..1.37 ms).
        for ap in &mut self.spring_chirp {
            chirped = ap.process(chirped);
        }

        // 3. Subtle slow mechanical tension wobble LFO (~0.38 Hz) prevents metallic periodicity.
        self.spring_lfo_phase += 0.38 / self.sr;
        if self.spring_lfo_phase >= 1.0 {
            self.spring_lfo_phase -= 1.0;
        }
        let lfo_angle = self.spring_lfo_phase * TAU;
        let mod_a = lfo_angle.sin() * (0.000_30 * self.sr);
        let mod_b = lfo_angle.cos() * (0.000_36 * self.sr);

        // Strictly bounded feedback (< 0.90) across decay 0.10..0.95 prevents oscillation/runaway.
        let d_norm = (decay.clamp(0.10, 0.95) - 0.10) / 0.85;
        let fb = 0.38 + 0.515 * d_norm.powf(0.65);

        // 4. Asymmetric coupled dual-spring tank (~31.3 ms & ~42.7 ms) via orthogonal yoke coupling.
        let fb_a = (SPRING_COUPLE_C * self.spring_tank_a - SPRING_COUPLE_S * self.spring_tank_b)
            * fb;
        let fb_b = (SPRING_COUPLE_S * self.spring_tank_a + SPRING_COUPLE_C * self.spring_tank_b)
            * fb;

        let sa = self.spring_ap_a.process(chirped * 0.72 + fb_a);
        self.spring_d_a.push(sa);
        let tap_a_end = self.spring_d_a.read_frac(0.031_3 * self.sr + mod_a);
        let filt_a = self.spring_damp_a.process(self.spring_dc_a.process(tap_a_end));
        self.spring_tank_a =
            flush_denormal_f32(filt_a / (1.0 + 0.04 * filt_a * filt_a).sqrt());

        let sb = self.spring_ap_b.process(chirped * 0.68 + fb_b);
        self.spring_d_b.push(sb);
        let tap_b_end = self.spring_d_b.read_frac(0.042_7 * self.sr + mod_b);
        let filt_b = self.spring_damp_b.process(self.spring_dc_b.process(tap_b_end));
        self.spring_tank_b =
            flush_denormal_f32(filt_b / (1.0 + 0.04 * filt_b * filt_b).sqrt());

        // 5. Lush in-phase stereo tap spread across both springs (clean mono collapse!).
        let a_mid1 = self.spring_d_a.read_back((0.011_7 * self.sr) as usize);
        let a_mid2 = self.spring_d_a.read_back((0.022_9 * self.sr) as usize);
        let b_mid1 = self.spring_d_b.read_back((0.016_3 * self.sr) as usize);
        let b_mid2 = self.spring_d_b.read_back((0.029_1 * self.sr) as usize);

        let out_l = flush_denormal_f32(
            0.52 * tap_a_end + 0.34 * tap_b_end + 0.24 * a_mid1 + 0.18 * b_mid2,
        );
        let out_r = flush_denormal_f32(
            0.34 * tap_a_end + 0.52 * tap_b_end + 0.24 * b_mid1 + 0.18 * a_mid2,
        );

        (out_l, out_r)
    }

    /// Process a stereo pair with true Trails Spillover and selectable [`ReverbMode`]
    /// (`Hall` Dattorro + Shimmer, or `Spring` Fender 6G15 / Twin Reverb tank).
    ///
    /// - `mode`: [`ReverbMode::Hall`] or [`ReverbMode::Spring`] (click-free ~18 ms live crossfade)
    /// - `decay`: `0.10..=0.95`
    /// - `tone_hz`: `1500.0..=8000.0` (high-frequency damping)
    /// - `mix`: `0.0..=1.0` (`Hall` clamps internally to `0.75` for exact compatibility)
    /// - `shimmer`: `0.0..=1.0` (`Hall` octave halo; unused in `Spring` mode)
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub fn process_with_mode(
        &mut self,
        in_l: f32,
        in_r: f32,
        enabled: bool,
        mode: ReverbMode,
        decay: f32,
        tone_hz: f32,
        mix: f32,
        shimmer: f32,
    ) -> (f32, f32) {
        // Click-free ~18 ms mode crossfade (snaps immediately when completely idle/silent)
        let target_mode = match mode {
            ReverbMode::Hall => 0.0_f32,
            ReverbMode::Spring => 1.0_f32,
        };
        if self.send_mix <= 1e-5 && self.active_samples == 0 {
            self.mode_blend = target_mode;
        } else if self.mode_blend != target_mode {
            let mode_ramp = 1.0 / (0.018 * self.sr);
            if self.mode_blend < target_mode {
                self.mode_blend = (self.mode_blend + mode_ramp).min(target_mode);
            } else {
                self.mode_blend = (self.mode_blend - mode_ramp).max(target_mode);
            }
        }

        // Click-free 15 ms input send gate -> Trails Spillover!
        let target_send = if enabled { 1.0 } else { 0.0 };
        let ramp = 1.0 / (0.015 * self.sr);
        if self.send_mix < target_send {
            self.send_mix = (self.send_mix + ramp).min(target_send);
        } else if self.send_mix > target_send {
            self.send_mix = (self.send_mix - ramp).max(target_send);
        }

        if self.send_mix > 1e-5 {
            self.active_samples = (3.0 * self.sr) as u32;
        } else if self.active_samples == 0 {
            if self.tank_dirty || self.shim_dirty {
                self.clear_tank_and_shimmer();
            }
            if self.spring_dirty {
                self.clear_spring();
            }
            return (in_l, in_r);
        } else {
            self.active_samples -= 1;
        }

        let mono_in = 0.5 * (in_l + in_r) * self.send_mix;

        // Fast path 1: Settled in Hall mode (100% bit-exact with legacy `process`, 0% Spring CPU)
        if self.mode_blend <= 0.0 {
            if self.spring_dirty {
                self.clear_spring();
            }
            let (out_l, out_r) = self.process_hall_tank(mono_in, decay, tone_hz, shimmer);
            if out_l.abs().max(out_r.abs()) > 1e-4 {
                self.active_samples = self.active_samples.max((1.5 * self.sr) as u32);
            }
            let wet_gain = mix.clamp(0.0, 0.75) * 0.72;
            return (in_l + out_l * wet_gain, in_r + out_r * wet_gain);
        }

        // Fast path 2: Settled in Spring mode (0% Hall/Shimmer CPU)
        if self.mode_blend >= 1.0 {
            if self.tank_dirty || self.shim_dirty {
                self.clear_tank_and_shimmer();
            }
            let (sp_l, sp_r) = self.process_spring_tank(mono_in, decay, tone_hz);
            if sp_l.abs().max(sp_r.abs()) > 1e-4 {
                self.active_samples = self.active_samples.max((1.5 * self.sr) as u32);
            }
            let wet_gain = mix.clamp(0.0, 1.0) * 0.80;
            return (in_l + sp_l * wet_gain, in_r + sp_r * wet_gain);
        }

        // Smooth C1 crossfade between Hall and Spring during live mode switch (~18 ms)
        let (hall_l, hall_r) = self.process_hall_tank(mono_in, decay, tone_hz, shimmer);
        let (sp_l, sp_r) = self.process_spring_tank(mono_in, decay, tone_hz);
        if hall_l
            .abs()
            .max(hall_r.abs())
            .max(sp_l.abs())
            .max(sp_r.abs())
            > 1e-4
        {
            self.active_samples = self.active_samples.max((1.5 * self.sr) as u32);
        }

        let hall_wet_gain = mix.clamp(0.0, 0.75) * 0.72;
        let spring_wet_gain = mix.clamp(0.0, 1.0) * 0.80;
        let t = self.mode_blend;
        let spring_w = t * t * (3.0 - 2.0 * t);
        let hall_w = 1.0 - spring_w;

        let wet_l = hall_l * hall_wet_gain * hall_w + sp_l * spring_wet_gain * spring_w;
        let wet_r = hall_r * hall_wet_gain * hall_w + sp_r * spring_wet_gain * spring_w;
        (in_l + wet_l, in_r + wet_r)
    }

    /// Process a stereo pair with true Trails Spillover and optional `+1 octave` Shimmer halo.
    ///
    /// Delegates to [`StudioReverb::process_with_mode`] in [`ReverbMode::Hall`] (100% bit-exact).
    ///
    /// - `decay`: `0.20..=0.92`
    /// - `tone_hz`: `1500.0..=8000.0` (high-frequency damping)
    /// - `mix`: `0.0..=0.65`
    /// - `shimmer`: `0.0..=1.0` (`0.0` = classic Dattorro hall/plate; `0.4..0.8` = angelic octave halo)
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub fn process(
        &mut self,
        in_l: f32,
        in_r: f32,
        enabled: bool,
        decay: f32,
        tone_hz: f32,
        mix: f32,
        shimmer: f32,
    ) -> (f32, f32) {
        self.process_with_mode(
            in_l,
            in_r,
            enabled,
            ReverbMode::Hall,
            decay,
            tone_hz,
            mix,
            shimmer,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Compute normalized Goertzel magnitude at `freq_hz` over `samples` (with Hann window).
    fn goertzel_mag(samples: &[f32], sr: f32, freq_hz: f32) -> f64 {
        let n = samples.len();
        let k = freq_hz as f64 / sr as f64;
        let omega = 2.0 * std::f64::consts::PI * k;
        let coeff = 2.0 * omega.cos();
        let mut s0;
        let mut s1 = 0.0_f64;
        let mut s2 = 0.0_f64;
        let mut win_sum = 0.0_f64;
        for (i, &x) in samples.iter().enumerate() {
            let w = 0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / n as f64).cos();
            win_sum += w;
            s0 = (x as f64) * w + coeff * s1 - s2;
            s2 = s1;
            s1 = s0;
        }
        let re = s1 - s2 * omega.cos();
        let im = s2 * omega.sin();
        2.0 * (re * re + im * im).sqrt() / win_sum.max(1.0)
    }

    #[test]
    fn reverb_modulation_headroom_and_stability_at_96k_and_192k() {
        for &sr in &[96_000.0_f32, 192_000.0] {
            let mut rev = StudioReverb::new(sr);
            let max_lfo = 8.0 * rev.scale;
            let req_l1 = (4453.0 * rev.scale + max_lfo).ceil() as usize;
            let req_r1 = (4217.0 * rev.scale + max_lfo).ceil() as usize;
            assert!(
                rev.d_l1.buf.len() > req_l1 + 1,
                "sr={sr}: d_l1 headroom too small ({} <= {req_l1})",
                rev.d_l1.buf.len()
            );
            assert!(
                rev.d_r1.buf.len() > req_r1 + 1,
                "sr={sr}: d_r1 headroom too small ({} <= {req_r1})",
                rev.d_r1.buf.len()
            );

            let burst = (0.04 * sr) as usize;
            let total = (0.45 * sr) as usize;
            let tail_start = (0.12 * sr) as usize;
            let mut energy = 0.0_f64;
            for n in 0..total {
                let x = if n < burst {
                    0.3 * (TAU * 440.0 * n as f32 / sr).sin()
                } else {
                    0.0
                };
                let (yl, yr) = rev.process(x, x, true, 0.75, 4500.0, 0.40, 0.50);
                assert!(yl.is_finite() && yr.is_finite());
                if n >= tail_start {
                    energy += (yl as f64) * (yl as f64) + (yr as f64) * (yr as f64);
                }
            }
            assert!(energy > 0.01, "sr={sr}: reverb produced silent tail");
        }
    }

    #[test]
    fn shimmer_preserves_strong_mono_sum() {
        let sr = 48_000.0_f32;
        let mut rev_shim = StudioReverb::new(sr);
        let mut rev_plain = StudioReverb::new(sr);

        let warmup = (0.35 * sr) as usize;
        let measure = (0.75 * sr) as usize;
        let total = warmup + measure;

        let mut mono_sq = 0.0_f64;
        let mut side_sq = 0.0_f64;
        let mut stereo_sq = 0.0_f64;

        for n in 0..total {
            let t = n as f32 / sr;
            // Rich musical chord-like excitation (A3 + E4 + A4)
            let x = if n < (0.65 * sr) as usize {
                0.18 * (TAU * 220.0 * t).sin()
                    + 0.14 * (TAU * 330.0 * t).sin()
                    + 0.12 * (TAU * 440.0 * t).sin()
            } else {
                0.0
            };

            let (sl, sr_out) = rev_shim.process(x, x, true, 0.80, 6000.0, 0.55, 0.85);
            let (pl, pr_out) = rev_plain.process(x, x, true, 0.80, 6000.0, 0.55, 0.0);

            if n >= warmup {
                // Isolated shimmer contribution (with dry + plain tank removed)
                let dl = (sl - pl) as f64;
                let dr = (sr_out - pr_out) as f64;
                let m = 0.5 * (dl + dr);
                let s = 0.5 * (dl - dr);
                mono_sq += m * m;
                side_sq += s * s;
                stereo_sq += 0.5 * (dl * dl + dr * dr);
            }
        }

        let mono_rms = (mono_sq / measure as f64).sqrt();
        let side_rms = (side_sq / measure as f64).sqrt();
        let stereo_rms = (stereo_sq / measure as f64).sqrt();

        assert!(
            stereo_rms > 0.01,
            "isolated shimmer RMS too weak: {stereo_rms:.6}"
        );
        assert!(
            mono_rms > 0.50 * stereo_rms,
            "shimmer mono sum collapsed (L/-R cancellation?): mono_rms={mono_rms:.5}, stereo_rms={stereo_rms:.5}, ratio={:.3}",
            mono_rms / stereo_rms
        );
        assert!(
            side_rms > 0.15 * stereo_rms,
            "shimmer stereo image too narrow: side_rms={side_rms:.5}, stereo_rms={stereo_rms:.5}"
        );
    }

    #[test]
    fn shimmer_suppresses_16khz_aliasing_and_is_stable_across_sample_rates() {
        // 1. Verify 16 kHz 2x-speed aliasing foldback is heavily suppressed vs musical 440 Hz
        for &sr in &[44_100.0_f32, 48_000.0] {
            let measure_shimmer_delta = |freq_hz: f32| -> (f64, Vec<f32>) {
                let mut rev_s = StudioReverb::new(sr);
                let mut rev_0 = StudioReverb::new(sr);
                let warmup = (0.30 * sr) as usize;
                let measure = (0.40 * sr) as usize;
                let mut delta = Vec::with_capacity(measure);
                let mut sq = 0.0_f64;
                for n in 0..(warmup + measure) {
                    let x = 0.45 * (TAU * freq_hz * n as f32 / sr).sin();
                    let (sl, sr_o) = rev_s.process(x, x, true, 0.80, 8000.0, 0.60, 1.0);
                    let (pl, pr_o) = rev_0.process(x, x, true, 0.80, 8000.0, 0.60, 0.0);
                    if n >= warmup {
                        let dl = sl - pl;
                        let dr = sr_o - pr_o;
                        let m = 0.5 * (dl + dr);
                        delta.push(m);
                        sq += 0.5 * ((dl as f64) * (dl as f64) + (dr as f64) * (dr as f64));
                    }
                }
                ((sq / measure as f64).sqrt(), delta)
            };

            let (rms_440, _) = measure_shimmer_delta(440.0);
            let (rms_16k, delta_16k) = measure_shimmer_delta(16_000.0);

            assert!(rms_440 > 0.015, "sr={sr}: 440 Hz shimmer too weak ({rms_440})");
            let suppression_db = 20.0 * (rms_16k.max(1e-12) / rms_440).log10();
            assert!(
                suppression_db < -28.0,
                "sr={sr}: 16 kHz shimmer aliasing insufficiently suppressed ({suppression_db:.1} dB, rms_16k={rms_16k:.6}, rms_440={rms_440:.6})"
            );

            // At 44.1 kHz, 2 * 16 kHz = 32 kHz folds to 44.1 - 32 = 12.1 kHz
            if (sr - 44_100.0).abs() < 1.0 {
                let foldback_12k1 = goertzel_mag(&delta_16k, sr, 12_100.0);
                assert!(
                    foldback_12k1 < 0.002,
                    "44.1 kHz: 12.1 kHz aliased foldback too high ({foldback_12k1:.6})"
                );
            }
        }

        // 2. Verify finite, non-runaway stability at max decay=0.90, shimmer=1.0 across 44.1..192 kHz
        for &sr in &[44_100.0_f32, 48_000.0, 96_000.0, 192_000.0] {
            let mut rev = StudioReverb::new(sr);
            assert!(
                (rev.shim_win_l as usize) + 8 < SHIM_BUF_LEN
                    && (rev.shim_win_r as usize) + 8 < SHIM_BUF_LEN,
                "sr={sr}: shimmer windows exceed ring buffer headroom"
            );
            assert!(
                rev.shim_win_r > rev.shim_win_l * 1.2,
                "sr={sr}: shimmer windows should be incommensurate (L={}, R={})",
                rev.shim_win_l,
                rev.shim_win_r
            );

            let drive_len = (0.80 * sr) as usize;
            let tail_len = (1.60 * sr) as usize;
            let mut max_abs = 0.0_f32;
            let mut early_tail_sq = 0.0_f64;
            let mut late_tail_sq = 0.0_f64;
            let tail_win = (0.20 * sr) as usize;

            for n in 0..(drive_len + tail_len) {
                let t = n as f32 / sr;
                let x = if n < drive_len {
                    0.50 * (TAU * 330.0 * t).sin() + 0.35 * (TAU * 660.0 * t).sin()
                } else {
                    0.0
                };
                let (yl, yr) = rev.process(x, x, true, 0.90, 8000.0, 0.65, 1.0);
                assert!(
                    yl.is_finite() && yr.is_finite(),
                    "sr={sr}: non-finite output at sample {n}"
                );
                assert!(
                    !yl.is_subnormal() && !yr.is_subnormal(),
                    "sr={sr}: subnormal output at sample {n}"
                );
                max_abs = max_abs.max(yl.abs()).max(yr.abs());

                if n >= drive_len && n < drive_len + tail_win {
                    early_tail_sq += (yl as f64) * (yl as f64) + (yr as f64) * (yr as f64);
                } else if n >= drive_len + tail_len - tail_win {
                    late_tail_sq += (yl as f64) * (yl as f64) + (yr as f64) * (yr as f64);
                }
            }
            assert!(
                max_abs < 2.5,
                "sr={sr}: shimmer runaway peak detected (max_abs={max_abs:.3})"
            );
            assert!(
                late_tail_sq < early_tail_sq * 0.75,
                "sr={sr}: shimmer tail failed to decay (early={early_tail_sq:.3}, late={late_tail_sq:.3})"
            );
        }
    }

    #[test]
    fn shimmer_produces_clear_octave_energy_without_splice_spikes() {
        let sr = 48_000.0_f32;
        let mut rev_s = StudioReverb::new(sr);
        let mut rev_0 = StudioReverb::new(sr);

        let warmup = (0.35 * sr) as usize;
        let measure = (0.60 * sr) as usize;
        let mut delta_l = Vec::with_capacity(measure);
        let mut delta_r = Vec::with_capacity(measure);

        for n in 0..(warmup + measure) {
            let x = 0.35 * (TAU * 440.0 * n as f32 / sr).sin();
            let (sl, sr_o) = rev_s.process(x, x, true, 0.78, 6500.0, 0.55, 0.85);
            let (pl, pr_o) = rev_0.process(x, x, true, 0.78, 6500.0, 0.55, 0.0);
            if n >= warmup {
                delta_l.push(sl - pl);
                delta_r.push(sr_o - pr_o);
            }
        }

        let mag_440_l = goertzel_mag(&delta_l, sr, 440.0);
        let mag_880_l = goertzel_mag(&delta_l, sr, 880.0);
        let mag_440_r = goertzel_mag(&delta_r, sr, 440.0);
        let mag_880_r = goertzel_mag(&delta_r, sr, 880.0);

        assert!(
            mag_880_l > 0.008 && mag_880_r > 0.008,
            "expected strong +1 octave (880 Hz) shimmer energy: L={mag_880_l:.5}, R={mag_880_r:.5}"
        );
        assert!(
            mag_880_l > 3.0 * mag_440_l && mag_880_r > 3.0 * mag_440_r,
            "+1 octave should dominate fundamental in shimmer delta: L(880={mag_880_l:.5}, 440={mag_440_l:.5}), R(880={mag_880_r:.5}, 440={mag_440_r:.5})"
        );

        // Verify smooth envelope without harsh grain-splice spikes (bounded crest factor & slew)
        for (ch, buf) in [("L", &delta_l), ("R", &delta_r)] {
            let rms = (buf.iter().map(|&v| (v as f64) * (v as f64)).sum::<f64>()
                / buf.len() as f64)
                .sqrt();
            let peak = buf.iter().fold(0.0_f64, |acc, &v| acc.max((v as f64).abs()));
            let max_step = buf
                .windows(2)
                .fold(0.0_f64, |acc, w| acc.max(((w[1] - w[0]) as f64).abs()));
            let crest = peak / rms.max(1e-9);
            assert!(
                crest < 5.0,
                "ch {ch}: harsh grain-splice crest factor detected ({crest:.2}, peak={peak:.4}, rms={rms:.4})"
            );
            assert!(
                max_step < peak * 0.65,
                "ch {ch}: click/discontinuity detected (max_step={max_step:.4}, peak={peak:.4})"
            );
        }
    }

    #[test]
    fn shimmer_clears_stale_state_on_zero_and_idle_preserving_trails() {
        let sr = 48_000.0_f32;
        let mut rev = StudioReverb::new(sr);

        // 1. Excite with shimmer active, then drop shimmer to 0.0 -> zero stale shimmer buffer leak
        for n in 0..(0.25 * sr) as usize {
            let x = 0.35 * (TAU * 440.0 * n as f32 / sr).sin();
            let _ = rev.process(x, x, true, 0.75, 5000.0, 0.50, 0.90);
        }
        assert!(rev.shim_dirty);
        let _ = rev.process(0.0, 0.0, true, 0.75, 5000.0, 0.50, 0.0);
        assert!(!rev.shim_dirty, "shimmer should reset when shimmer == 0.0");
        assert!(
            rev.shim_buf_l.iter().all(|&v| v == 0.0) && rev.shim_buf_r.iter().all(|&v| v == 0.0),
            "stale samples leaked in shimmer buffers after shimmer dropped to 0.0"
        );

        // 2. Re-excite with shimmer, then disable reverb -> Trails Spillover must ring out, then idle-reset cleanly
        for n in 0..(0.25 * sr) as usize {
            let x = 0.35 * (TAU * 440.0 * n as f32 / sr).sin();
            let _ = rev.process(x, x, true, 0.72, 5000.0, 0.50, 0.80);
        }
        let mut trail_energy = 0.0_f64;
        for _ in 0..(0.40 * sr) as usize {
            let (yl, yr) = rev.process(0.0, 0.0, false, 0.72, 5000.0, 0.50, 0.80);
            trail_energy += (yl as f64) * (yl as f64) + (yr as f64) * (yr as f64);
        }
        assert!(
            trail_energy > 0.05,
            "Trails Spillover failed when reverb disabled (trail_energy={trail_energy:.6})"
        );

        // Drain until idle bypass triggers
        for _ in 0..(12.0 * sr) as usize {
            let _ = rev.process(0.0, 0.0, false, 0.72, 5000.0, 0.50, 0.80);
            if !rev.tank_dirty && !rev.shim_dirty && rev.active_samples == 0 {
                break;
            }
        }
        assert_eq!(rev.active_samples, 0, "reverb did not reach idle state");
        assert!(
            !rev.tank_dirty && !rev.shim_dirty,
            "tank/shimmer state was not cleared upon idle"
        );
        assert!(
            rev.shim_buf_l.iter().all(|&v| v == 0.0) && rev.shim_buf_r.iter().all(|&v| v == 0.0),
            "shimmer buffers not zeroed on idle"
        );
        let (dry_l, dry_r) = rev.process(0.123, -0.456, false, 0.72, 5000.0, 0.50, 0.80);
        assert_eq!((dry_l, dry_r), (0.123, -0.456));

        // 3. Denormal safety with shimmer enabled
        rev.reset();
        let _ = rev.process(1e-18, 1e-18, true, 0.80, 5000.0, 0.50, 0.90);
        for _ in 0..24_000 {
            let (yl, yr) = rev.process(0.0, 0.0, true, 0.80, 5000.0, 0.50, 0.90);
            assert!(!yl.is_subnormal() && !yr.is_subnormal());
            assert!(yl.is_finite() && yr.is_finite());
        }
    }

    #[test]
    fn hall_mode_process_and_process_with_mode_are_bit_exact_and_skip_spring() {
        let sr = 48_000.0_f32;
        let mut rev_legacy = StudioReverb::new(sr);
        let mut rev_mode = StudioReverb::new(sr);

        for n in 0..(0.40 * sr) as usize {
            let t = n as f32 / sr;
            let x = if n < (0.15 * sr) as usize {
                0.30 * (TAU * 330.0 * t).sin() + 0.20 * (TAU * 660.0 * t).sin()
            } else {
                0.0
            };
            let (ll, lr) = rev_legacy.process(x, x, true, 0.78, 4800.0, 0.45, 0.35);
            let (ml, mr) =
                rev_mode.process_with_mode(x, x, true, ReverbMode::Hall, 0.78, 4800.0, 0.45, 0.35);
            assert_eq!(ll.to_bits(), ml.to_bits(), "Hall L mismatch at sample {n}");
            assert_eq!(lr.to_bits(), mr.to_bits(), "Hall R mismatch at sample {n}");
        }
        assert!(
            !rev_mode.spring_dirty,
            "Spring tank should remain completely untouched (0% CPU) in Hall mode"
        );
    }

    #[test]
    fn spring_mode_tail_stereo_mono_and_dispersive_chirp() {
        let sr = 48_000.0_f32;
        let mut rev = StudioReverb::new(sr);

        // 1. Verify the 12-stage dispersive chirp cascade spreads a unit impulse in time
        //    with mid/high frequencies delayed relative to low frequencies.
        let ir_len = (0.080 * sr) as usize;
        let mut chirp_ir = Vec::with_capacity(ir_len);
        for n in 0..ir_len {
            let mut y = if n == 0 { 1.0_f32 } else { 0.0_f32 };
            for ap in &mut rev.spring_chirp {
                y = ap.process(y);
            }
            chirp_ir.push(y);
        }
        // Check lossless energy conservation & temporal spread across > 10 ms
        let total_e: f64 = chirp_ir.iter().map(|&v| (v as f64) * (v as f64)).sum();
        let late_e: f64 = chirp_ir[(0.010 * sr) as usize..]
            .iter()
            .map(|&v| (v as f64) * (v as f64))
            .sum();
        assert!(
            total_e > 0.90 && late_e > 0.25 * total_e,
            "12-stage chirp cascade failed to disperse impulse energy past 10 ms (total={total_e:.4}, late={late_e:.4})"
        );

        // Measure true group delay of narrowband tone bursts (low 180 Hz vs chirp bands 750 Hz & 2200 Hz)
        // through the 12-stage chirp cascade: high/mid-high frequencies must experience significantly
        // greater group delay than low frequencies (classic helical spring dispersion).
        let burst_delay_ms = |freq_hz: f32| -> f64 {
            let mut stages = StudioReverb::new(sr).spring_chirp;
            let burst_len = (0.014 * sr) as usize;
            let total_len = (0.080 * sr) as usize;
            let mut in_num = 0.0_f64;
            let mut in_den = 0.0_f64;
            let mut out_num = 0.0_f64;
            let mut out_den = 0.0_f64;
            for n in 0..total_len {
                let x = if n < burst_len {
                    let w = 0.5 - 0.5 * (TAU * n as f32 / burst_len as f32).cos();
                    w * (TAU * freq_hz * n as f32 / sr).sin()
                } else {
                    0.0
                };
                let mut y = x;
                for ap in &mut stages {
                    y = ap.process(y);
                }
                let t_ms = 1000.0 * n as f64 / sr as f64;
                let x2 = (x as f64) * (x as f64);
                let y2 = (y as f64) * (y as f64);
                in_num += t_ms * x2;
                in_den += x2;
                out_num += t_ms * y2;
                out_den += y2;
            }
            (out_num / out_den.max(1e-12)) - (in_num / in_den.max(1e-12))
        };
        let gd_low_ms = burst_delay_ms(180.0);
        let gd_mid_ms = burst_delay_ms(750.0);
        let gd_high_ms = burst_delay_ms(2200.0);
        assert!(
            gd_mid_ms > gd_low_ms + 4.0 && gd_high_ms > gd_low_ms + 4.0,
            "expected dispersive chirp group-delay spread: low(180 Hz)={gd_low_ms:.2} ms, mid(750 Hz)={gd_mid_ms:.2} ms, high(2200 Hz)={gd_high_ms:.2} ms"
        );

        // 2. End-to-end Spring reverb on a crisp staccato guitar pluck:
        //    non-silent stereo tail, dimensional stereo width, clean mono collapse, 0% Hall CPU.
        rev.reset();
        // Warm up send gate silently so pluck hits at full send_mix = 1.0
        for _ in 0..(0.025 * sr) as usize {
            let _ = rev.process_with_mode(0.0, 0.0, true, ReverbMode::Spring, 0.78, 4500.0, 0.50, 0.0);
        }
        let pluck_len = (0.015 * sr) as usize;
        let total = (0.80 * sr) as usize;
        let tail_start = (0.035 * sr) as usize;
        let mut l_sq = 0.0_f64;
        let mut r_sq = 0.0_f64;
        let mut mono_sq = 0.0_f64;
        let mut side_sq = 0.0_f64;
        for n in 0..total {
            let t = n as f32 / sr;
            let x = if n < pluck_len {
                let env = 1.0 - n as f32 / pluck_len as f32;
                env * (0.40 * (TAU * 330.0 * t).sin()
                    + 0.25 * (TAU * 660.0 * t).sin()
                    + 0.20 * (TAU * 1320.0 * t).sin())
            } else {
                0.0
            };
            let (yl, yr) =
                rev.process_with_mode(x, x, true, ReverbMode::Spring, 0.78, 4500.0, 0.50, 0.75);
            assert!(yl.is_finite() && yr.is_finite());
            if n >= tail_start {
                let l = yl as f64;
                let r = yr as f64;
                let m = 0.5 * (l + r);
                let s = 0.5 * (l - r);
                l_sq += l * l;
                r_sq += r * r;
                mono_sq += m * m;
                side_sq += s * s;
            }
        }
        let stereo_sq = 0.5 * (l_sq + r_sq);
        assert!(
            l_sq > 0.05 && r_sq > 0.05,
            "Spring tail too weak: l_sq={l_sq:.5}, r_sq={r_sq:.5}"
        );
        assert!(
            mono_sq > 0.55 * stereo_sq,
            "Spring stereo taps collapsed in mono (mono_sq={mono_sq:.5}, stereo_sq={stereo_sq:.5})"
        );
        assert!(
            side_sq > 0.03 * stereo_sq,
            "Spring stereo spread too narrow (side_sq={side_sq:.5}, stereo_sq={stereo_sq:.5})"
        );
        assert!(
            !rev.tank_dirty && !rev.shim_dirty,
            "Hall/Shimmer should stay untouched (0% CPU) when running settled in Spring mode"
        );

        // 3. Verify `decay` and `tone_hz` controls visibly shape Spring tail length & brightness
        let measure_tail = |decay: f32, tone_hz: f32, freq_hz: f32| -> f64 {
            let mut r = StudioReverb::new(sr);
            for _ in 0..(0.025 * sr) as usize {
                let _ = r.process_with_mode(0.0, 0.0, true, ReverbMode::Spring, decay, tone_hz, 0.55, 0.0);
            }
            let burst = (0.04 * sr) as usize;
            let total_s = (0.70 * sr) as usize;
            let start = (0.20 * sr) as usize;
            let mut e = 0.0_f64;
            for n in 0..total_s {
                let x = if n < burst {
                    0.35 * (TAU * freq_hz * n as f32 / sr).sin()
                } else {
                    0.0
                };
                let (yl, yr) =
                    r.process_with_mode(x, x, true, ReverbMode::Spring, decay, tone_hz, 0.55, 0.0);
                if n >= start {
                    e += (yl as f64) * (yl as f64) + (yr as f64) * (yr as f64);
                }
            }
            e
        };
        let short_tail = measure_tail(0.25, 4500.0, 500.0);
        let long_tail = measure_tail(0.85, 4500.0, 500.0);
        assert!(
            long_tail > short_tail * 5.0,
            "Spring decay parameter should scale tail length (short={short_tail:.5}, long={long_tail:.5})"
        );
        let dark_hi = measure_tail(0.80, 1500.0, 2800.0);
        let bright_hi = measure_tail(0.80, 7500.0, 2800.0);
        assert!(
            bright_hi > dark_hi * 2.0,
            "Spring tone_hz parameter should control high-frequency damping (dark={dark_hi:.5}, bright={bright_hi:.5})"
        );
    }

    #[test]
    fn spring_mode_strictly_bounded_at_max_decay_across_sample_rates() {
        for &sr in &[44_100.0_f32, 48_000.0, 96_000.0, 192_000.0] {
            let mut rev = StudioReverb::new(sr);
            // Verify spring delay buffer headroom at high sample rates
            let req_a = ((0.031_3 + 0.000_30) * sr).ceil() as usize;
            let req_b = ((0.042_7 + 0.000_36) * sr).ceil() as usize;
            assert!(
                rev.spring_d_a.buf.len() > req_a + 1,
                "sr={sr}: spring_d_a headroom too small"
            );
            assert!(
                rev.spring_d_b.buf.len() > req_b + 1,
                "sr={sr}: spring_d_b headroom too small"
            );

            let drive_len = (0.60 * sr) as usize;
            let tail_len = (1.60 * sr) as usize;
            let win = (0.20 * sr) as usize;
            let mut max_abs = 0.0_f32;
            let mut early_sq = 0.0_f64;
            let mut late_sq = 0.0_f64;

            for n in 0..(drive_len + tail_len) {
                let t = n as f32 / sr;
                let x = if n < drive_len {
                    0.75 * (TAU * 293.66 * t).sin() + 0.45 * (TAU * 880.0 * t).sin()
                } else {
                    0.0
                };
                let (yl, yr) =
                    rev.process_with_mode(x, x, true, ReverbMode::Spring, 0.95, 8000.0, 0.85, 0.0);
                assert!(
                    yl.is_finite() && yr.is_finite(),
                    "sr={sr}: non-finite Spring output at sample {n}"
                );
                assert!(
                    !yl.is_subnormal() && !yr.is_subnormal(),
                    "sr={sr}: subnormal Spring output at sample {n}"
                );
                max_abs = max_abs.max(yl.abs()).max(yr.abs());
                if n >= drive_len && n < drive_len + win {
                    early_sq += (yl as f64) * (yl as f64) + (yr as f64) * (yr as f64);
                } else if n >= drive_len + tail_len - win {
                    late_sq += (yl as f64) * (yl as f64) + (yr as f64) * (yr as f64);
                }
            }
            assert!(
                max_abs < 3.5,
                "sr={sr}: Spring runaway peak at max decay=0.95 (max_abs={max_abs:.3})"
            );
            assert!(
                early_sq > 0.05 && late_sq < early_sq * 0.45,
                "sr={sr}: Spring tail failed to decay properly (early={early_sq:.4}, late={late_sq:.4})"
            );
        }
    }

    #[test]
    fn spring_mode_preserves_trails_and_switches_cleanly_with_hall() {
        let sr = 48_000.0_f32;
        let mut rev = StudioReverb::new(sr);

        // 1. Trails Spillover in Spring mode
        for n in 0..(0.25 * sr) as usize {
            let x = 0.40 * (TAU * 440.0 * n as f32 / sr).sin();
            let _ = rev.process_with_mode(x, x, true, ReverbMode::Spring, 0.80, 4500.0, 0.55, 0.0);
        }
        assert!(rev.spring_dirty);
        let mut trail_energy = 0.0_f64;
        for _ in 0..(0.40 * sr) as usize {
            let (yl, yr) =
                rev.process_with_mode(0.0, 0.0, false, ReverbMode::Spring, 0.80, 4500.0, 0.55, 0.0);
            assert!(yl.is_finite() && yr.is_finite());
            trail_energy += (yl as f64) * (yl as f64) + (yr as f64) * (yr as f64);
        }
        assert!(
            trail_energy > 0.05,
            "Spring Trails Spillover failed on bypass (trail_energy={trail_energy:.6})"
        );
        // Drain to idle and verify spring state clears completely to exact dry bypass
        for _ in 0..(10.0 * sr) as usize {
            let _ =
                rev.process_with_mode(0.0, 0.0, false, ReverbMode::Spring, 0.80, 4500.0, 0.55, 0.0);
            if !rev.spring_dirty && rev.active_samples == 0 {
                break;
            }
        }
        assert_eq!(rev.active_samples, 0);
        assert!(!rev.spring_dirty, "Spring state did not clear on idle");
        assert_eq!(
            rev.process_with_mode(0.25, -0.35, false, ReverbMode::Spring, 0.80, 4500.0, 0.55, 0.0),
            (0.25, -0.35)
        );

        // 2. Click-free live switching Hall -> Spring -> Hall while audio is playing
        rev.reset();
        let mut prev_l = 0.0_f32;
        let mut prev_r = 0.0_f32;
        let mut max_step_during_switch = 0.0_f32;
        let total = (0.45 * sr) as usize;
        let sw1 = (0.15 * sr) as usize;
        let sw2 = (0.30 * sr) as usize;
        let sw_win = (0.025 * sr) as usize;

        for n in 0..total {
            let t = n as f32 / sr;
            let x = 0.25 * (TAU * 330.0 * t).sin();
            let mode = if n < sw1 || n >= sw2 {
                ReverbMode::Hall
            } else {
                ReverbMode::Spring
            };
            let (yl, yr) = rev.process_with_mode(x, x, true, mode, 0.78, 4500.0, 0.45, 0.0);
            assert!(yl.is_finite() && yr.is_finite());
            assert!(!yl.is_subnormal() && !yr.is_subnormal());

            if (n >= sw1 && n < sw1 + sw_win) || (n >= sw2 && n < sw2 + sw_win) {
                let step = (yl - prev_l).abs().max((yr - prev_r).abs());
                max_step_during_switch = max_step_during_switch.max(step);
            }
            prev_l = yl;
            prev_r = yr;

            // After settling in Spring, Hall must have cleared cleanly
            if n == sw2 - 1 {
                assert!(
                    !rev.tank_dirty && !rev.shim_dirty,
                    "Hall tank not cleared after settling in Spring mode"
                );
            }
        }
        assert!(
            !rev.spring_dirty,
            "Spring tank not cleared after settling back in Hall mode"
        );
        assert!(
            max_step_during_switch < 0.06,
            "Click detected during live Hall <-> Spring switch (max_step={max_step_during_switch:.4})"
        );
    }
}
