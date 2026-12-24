//! Lush Dattorro Figure-8 Stereo Studio Reverb (Plate / Dark Hall) with Trails Spillover.
//!
//! Voiced specifically for 7-string metal cleans & Jeff Loomis singing leads:
//! - 220 Hz wet high-pass keeps low-B palm mutes and bass notes crystal clear
//! - Tunable damping low-pass (`1.5 kHz` dark hall .. `8.0 kHz` shimmering plate)
//! - Subtle tank modulation for silky, metallic-free stereo tails
//! - **True Trails Spillover**: turning reverb OFF fades the *input send* to zero
//!   while existing reflections decay naturally over the next channel!

use crate::dsp::svf::{OnePoleHp, OnePoleLp};
use std::f32::consts::TAU;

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
        let v = x - delayed * self.gain;
        self.buf[self.idx] = v;
        self.idx += 1;
        if self.idx >= self.buf.len() {
            self.idx = 0;
        }
        delayed + v * self.gain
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
}

impl StudioReverb {
    pub fn new(sample_rate: f32) -> Self {
        let sr = sample_rate.max(8000.0);
        let scale = sr / 29_761.0; // Dattorro's original reference sample rate
        let sc = |n: usize| ((n as f32 * scale).round() as usize).max(4);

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
            d_l1: DelayLine::new(sc(4453) + 32),
            damp_l: OnePoleLp::new(sr as f64, 4200.0),
            ap_l2: Allpass::new(sc(1800), 0.50),
            d_l2: DelayLine::new(sc(3720) + 16),

            ap_r1: Allpass::new(sc(908), 0.70),
            d_r1: DelayLine::new(sc(4217) + 32),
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
        }
    }

    pub fn set_sample_rate(&mut self, sample_rate: f32) {
        *self = Self::new(sample_rate);
    }

    pub fn reset(&mut self) {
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
        self.send_mix = 0.0;
        self.active_samples = 0;
    }

    /// Process a stereo pair with true Trails Spillover.
    ///
    /// - `decay`: `0.20..=0.92`
    /// - `tone_hz`: `1500.0..=8000.0` (high-frequency damping)
    /// - `mix`: `0.0..=0.65`
    #[inline(always)]
    pub fn process(
        &mut self,
        in_l: f32,
        in_r: f32,
        enabled: bool,
        decay: f32,
        tone_hz: f32,
        mix: f32,
    ) -> (f32, f32) {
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
            return (in_l, in_r);
        } else {
            self.active_samples -= 1;
        }

        let tone = tone_hz.clamp(1200.0, 9000.0);
        if (tone - self.last_tone_hz).abs() > 25.0 {
            self.damp_l.set_cutoff(self.sr as f64, tone as f64);
            self.damp_r.set_cutoff(self.sr as f64, tone as f64);
            self.last_tone_hz = tone;
        }

        let mono_in = 0.5 * (in_l + in_r) * self.send_mix;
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

        // Left tank branch
        let mut xl = diff + self.tank_r * dec;
        xl = self.ap_l1.process(xl);
        self.d_l1.push(xl);
        xl = self.d_l1.read_frac(4453.0 * self.scale + mod_l);
        xl = self.damp_l.process(xl) * dec;
        xl = self.ap_l2.process(xl);
        self.d_l2.push(xl);
        self.tank_l = self.d_l2.read_back((3720.0 * self.scale) as usize);

        // Right tank branch
        let mut xr = diff + self.tank_l * dec;
        xr = self.ap_r1.process(xr);
        self.d_r1.push(xr);
        xr = self.d_r1.read_frac(4217.0 * self.scale + mod_r);
        xr = self.damp_r.process(xr) * dec;
        xr = self.ap_r2.process(xr);
        self.d_r2.push(xr);
        self.tank_r = self.d_r2.read_back((3163.0 * self.scale) as usize);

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

        if out_l.abs().max(out_r.abs()) > 1e-4 {
            self.active_samples = self.active_samples.max((1.5 * self.sr) as u32);
        }

        let wet_gain = mix.clamp(0.0, 0.75) * 0.72;
        (in_l + out_l * wet_gain, in_r + out_r * wet_gain)
    }
}
