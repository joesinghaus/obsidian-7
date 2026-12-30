//! Lush Dattorro Figure-8 Stereo Studio Reverb (Plate / Dark Hall) with Trails Spillover.
//!
//! Voiced specifically for 7-string metal cleans & Jeff Loomis singing leads:
//! - 220 Hz wet high-pass keeps low-B palm mutes and bass notes crystal clear
//! - Tunable damping low-pass (`1.5 kHz` dark hall .. `8.0 kHz` shimmering plate)
//! - Subtle tank modulation for silky, metallic-free stereo tails
//! - **True Trails Spillover**: turning reverb OFF fades the *input send* to zero
//!   while existing reflections decay naturally over the next channel!

use crate::dsp::flush_denormal_f32;
use crate::dsp::svf::{OnePoleHp, OnePoleLp};
use std::f32::consts::{PI, TAU};

const SHIM_BUF_LEN: usize = 4096;
const SHIM_BUF_MASK: usize = SHIM_BUF_LEN - 1;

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

    // +1 Octave Feedback Shimmer Engine (0% CPU when shimmer == 0.0)
    shim_buf: Vec<f32>,
    shim_write: usize,
    shim_phase: f32,
    shim_win: f32,
    shim_hp: OnePoleHp,
    shim_lp: OnePoleLp,
}

impl StudioReverb {
    pub fn new(sample_rate: f32) -> Self {
        let sr = sample_rate.max(8000.0);
        let scale = sr / 29_761.0; // Dattorro's original reference sample rate
        let sc = |n: usize| ((n as f32 * scale).round() as usize).max(4);
        let mod_margin = (12.0 * scale).ceil() as usize;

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
            shim_buf: vec![0.0; SHIM_BUF_LEN],
            shim_write: 0,
            shim_phase: 0.0,
            shim_win: (0.052 * sr).clamp(512.0, 3200.0),
            shim_hp: OnePoleHp::new(sr as f64, 420.0),
            shim_lp: OnePoleLp::new(sr as f64, 4800.0),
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
        self.shim_buf.fill(0.0);
        self.shim_write = 0;
        self.shim_phase = 0.0;
        self.shim_hp.reset();
        self.shim_lp.reset();
    }

    #[inline(always)]
    fn read_shim(buf: &[f32], pos: f32) -> f32 {
        let mut p = pos;
        while p < 0.0 {
            p += SHIM_BUF_LEN as f32;
        }
        let i0 = (p as usize) & SHIM_BUF_MASK;
        let i1 = (i0 + 1) & SHIM_BUF_MASK;
        let frac = p - p.floor();
        buf[i0] + (buf[i1] - buf[i0]) * frac
    }

    /// Process a stereo pair with true Trails Spillover and optional `+1 octave` Shimmer halo.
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
        let shim_amt = shimmer.clamp(0.0, 1.0);

        // Optional +1 octave silky shimmer feedback loop (zero CPU when shimmer == 0)
        let (shim_l, shim_r) = if shim_amt > 0.001 {
            let feed = diff * 0.55 + 0.5 * (self.tank_l + self.tank_r) * dec;
            self.shim_buf[self.shim_write] = feed;

            // +12 semitones (ratio = 2.0): phasor_inc = (1 - 2) / win = -1 / win
            self.shim_phase = (self.shim_phase - 1.0 / self.shim_win).rem_euclid(1.0);
            let p1 = self.shim_phase;
            let p2 = (p1 + 0.5).rem_euclid(1.0);
            let w1 = 0.5 - 0.5 * (2.0 * PI * p1).cos();
            let w2 = 0.5 - 0.5 * (2.0 * PI * p2).cos();
            let wp = self.shim_write as f32;
            let raw_oct = Self::read_shim(&self.shim_buf, wp - (p1 * self.shim_win + 4.0)) * w1
                + Self::read_shim(&self.shim_buf, wp - (p2 * self.shim_win + 4.0)) * w2;
            self.shim_write = (self.shim_write + 1) & SHIM_BUF_MASK;

            // Silky bandwidth shaping + soft saturation prevents runaway high-decay buildup
            let shaped = self.shim_lp.process(self.shim_hp.process(raw_oct));
            let safe = shaped / (1.0 + 0.65 * shaped * shaped).sqrt();
            let g = shim_amt * 0.48;
            (safe * g, -safe * g * 0.95)
        } else {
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

        if out_l.abs().max(out_r.abs()) > 1e-4 {
            self.active_samples = self.active_samples.max((1.5 * self.sr) as u32);
        }

        let wet_gain = mix.clamp(0.0, 0.75) * 0.72;
        (in_l + out_l * wet_gain, in_r + out_r * wet_gain)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
