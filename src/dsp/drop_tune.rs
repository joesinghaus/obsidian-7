//! Polyphonic Drop-Tune / Pitch Shifter pedal (pre-amp DI stage).
//!
//! Lets you drop your 7-string from B Standard to A# (-1), A (-2), G# (-3),
//! Drop F# (-5), or full Sub-Octave (-12) — or Octave Up (+12) — without
//! re-tuning!
//!
//! - Exact **0.0 ms latency bypass** when `semitones == 0`
//! - Dual-grain Hann-windowed fractional delay pitch shifter with 4-point
//!   Hermite interpolation and gentle anti-alias HF polish
//! - Blendable `mix` (`100%` = pure Drop-Tune; `< 100%` = octave/5th harmonizer)
//! - Zero real-time heap allocations

use crate::dsp::svf::OnePoleLp;
use std::f32::consts::PI;

const BUF_LEN: usize = 8192; // power of two (~170 ms @ 48 kHz)
const BUF_MASK: usize = BUF_LEN - 1;

#[derive(Debug, Clone)]
pub struct DropTuner {
    sr: f32,
    buf: Vec<f32>,
    write_idx: usize,
    phase: f32,
    aa_lp: OnePoleLp,
    smooth_ratio: f32,
    bypass_mix: f32,
}

impl DropTuner {
    pub fn new(sample_rate: f32) -> Self {
        let sr = sample_rate.max(8000.0);
        Self {
            sr,
            buf: vec![0.0; BUF_LEN],
            write_idx: 0,
            phase: 0.0,
            aa_lp: OnePoleLp::new(sr as f64, 9000.0),
            smooth_ratio: 1.0,
            bypass_mix: 0.0,
        }
    }

    pub fn set_sample_rate(&mut self, sample_rate: f32) {
        self.sr = sample_rate.max(8000.0);
        self.aa_lp.set_cutoff(self.sr as f64, 9000.0);
        self.reset();
    }

    pub fn reset(&mut self) {
        self.buf.fill(0.0);
        self.write_idx = 0;
        self.phase = 0.0;
        self.aa_lp.reset();
        self.smooth_ratio = 1.0;
        self.bypass_mix = 0.0;
    }

    #[inline(always)]
    fn read_hermite(buf: &[f32], write_idx: usize, delay_samples: f32) -> f32 {
        let d = delay_samples.clamp(2.0, (BUF_LEN - 4) as f32);
        let int_d = d.floor() as usize;
        let frac = d - int_d as f32;

        let idx0 = write_idx.wrapping_sub(int_d) & BUF_MASK;
        let idx_m1 = (idx0 + 1) & BUF_MASK;
        let idx1 = idx0.wrapping_sub(1) & BUF_MASK;
        let idx2 = idx0.wrapping_sub(2) & BUF_MASK;

        let ym1 = buf[idx_m1];
        let y0 = buf[idx0];
        let y1 = buf[idx1];
        let y2 = buf[idx2];

        let c0 = y0;
        let c1 = 0.5 * (y1 - ym1);
        let c2 = ym1 - 2.5 * y0 + 2.0 * y1 - 0.5 * y2;
        let c3 = 0.5 * (y2 - ym1) + 1.5 * (y0 - y1);

        ((c3 * frac + c2) * frac + c1) * frac + c0
    }

    /// Process one mono DI sample.
    ///
    /// - `semitones`: `-12..=12` (`0` = exact zero-latency bypass)
    /// - `mix`: `0.0..=1.0` (`1.0` = pure drop-tune; `0.3..0.6` = octave/interval blend)
    #[inline(always)]
    pub fn process(&mut self, input: f32, semitones: i32, mix: f32) -> f32 {
        self.write_idx = (self.write_idx + 1) & BUF_MASK;
        self.buf[self.write_idx] = input;

        let active = semitones != 0;
        let target_bypass = if active { 1.0 } else { 0.0 };
        let ramp = 1.0 / (0.012 * self.sr);
        if self.bypass_mix < target_bypass {
            self.bypass_mix = (self.bypass_mix + ramp).min(target_bypass);
        } else if self.bypass_mix > target_bypass {
            self.bypass_mix = (self.bypass_mix - ramp).max(target_bypass);
        }

        if self.bypass_mix <= 1e-5 {
            self.smooth_ratio = 1.0;
            return input;
        }

        let target_ratio = 2.0_f32.powf(semitones.clamp(-12, 12) as f32 / 12.0);
        self.smooth_ratio += (target_ratio - self.smooth_ratio) * 0.004;

        // 30 ms grain window: low latency (~15 ms avg) while tracking down to 55 Hz low-A cleanly
        let window_samples = (0.030 * self.sr).clamp(256.0, 3200.0);

        // Advance grain phasor at rate `(1 - ratio) / window_samples`
        let step = (1.0 - self.smooth_ratio) / window_samples;
        self.phase += step;
        if self.phase >= 1.0 {
            self.phase -= 1.0;
        } else if self.phase < 0.0 {
            self.phase += 1.0;
        }

        let p1 = self.phase;
        let p2 = (self.phase + 0.5).fract();

        // Hann window weights sum identically to 1.0 (`sin^2(pi*p) + cos^2(pi*p) == 1`)
        let w1 = (PI * p1).sin();
        let w1 = w1 * w1;
        let w2 = 1.0 - w1;

        let d1 = 4.0 + p1 * window_samples;
        let d2 = 4.0 + p2 * window_samples;

        let s1 = Self::read_hermite(&self.buf, self.write_idx, d1);
        let s2 = Self::read_hermite(&self.buf, self.write_idx, d2);

        let pitched = self.aa_lp.process(s1 * w1 + s2 * w2);
        let wet_amt = mix.clamp(0.0, 1.0) * self.bypass_mix;

        input * (1.0 - wet_amt) + pitched * wet_amt
    }
}
