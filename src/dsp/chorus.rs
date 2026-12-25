//! Lush stereo analog BBD chorus for glassy 7-string cleans & leads.
//!
//! Inspired by classic Roland JC-120 / Boss CE-1 / Dimension-style studio chorus:
//! - High-passed wet path (120 Hz) keeps low-B/low-E fundamentals tight and centered
//! - Analog BBD 7.5 kHz wet low-pass gives velvety shimmer without digital zip
//! - Dual-voice quadrature-modulated L/R delay lines with 4-point Hermite
//!   interpolation for wide, mono-compatible stereo depth
//! - Click-free bypass crossfade (~15 ms) and zero real-time allocations

use crate::dsp::svf::{OnePoleHp, OnePoleLp};
use std::f32::consts::TAU;

/// Maximum modulation buffer size (enough for up to ~60 ms at 192 kHz).
const MAX_BUF_LEN: usize = 16_384; // power of two for fast bitmasking
const BUF_MASK: usize = MAX_BUF_LEN - 1;

#[derive(Debug, Clone)]
pub struct StereoChorus {
    sr: f32,
    buf_l: Vec<f32>,
    buf_r: Vec<f32>,
    write_idx: usize,
    lfo_phase: f32,
    bypass_mix: f32,
    wet_hp_l: OnePoleHp,
    wet_hp_r: OnePoleHp,
    wet_lp_l: OnePoleLp,
    wet_lp_r: OnePoleLp,
}

impl StereoChorus {
    pub fn new(sample_rate: f32) -> Self {
        let sr = sample_rate.max(8000.0);
        let mut s = Self {
            sr,
            buf_l: vec![0.0; MAX_BUF_LEN],
            buf_r: vec![0.0; MAX_BUF_LEN],
            write_idx: 0,
            lfo_phase: 0.0,
            bypass_mix: 0.0,
            wet_hp_l: OnePoleHp::new(sr as f64, 120.0),
            wet_hp_r: OnePoleHp::new(sr as f64, 120.0),
            wet_lp_l: OnePoleLp::new(sr as f64, 7500.0),
            wet_lp_r: OnePoleLp::new(sr as f64, 7500.0),
        };
        s.reset();
        s
    }

    pub fn set_sample_rate(&mut self, sample_rate: f32) {
        self.sr = sample_rate.max(8000.0);
        self.wet_hp_l.set_cutoff(self.sr as f64, 120.0);
        self.wet_hp_r.set_cutoff(self.sr as f64, 120.0);
        self.wet_lp_l.set_cutoff(self.sr as f64, 7500.0);
        self.wet_lp_r.set_cutoff(self.sr as f64, 7500.0);
        self.reset();
    }

    pub fn reset(&mut self) {
        self.buf_l.fill(0.0);
        self.buf_r.fill(0.0);
        self.write_idx = 0;
        self.lfo_phase = 0.0;
        self.bypass_mix = 0.0;
        self.wet_hp_l.reset();
        self.wet_hp_r.reset();
        self.wet_lp_l.reset();
        self.wet_lp_r.reset();
    }

    /// 4-point Hermite cubic interpolation for smooth, artifact-free pitch sweep.
    #[inline(always)]
    fn read_hermite(buf: &[f32], write_idx: usize, delay_samples: f32) -> f32 {
        let d = delay_samples.clamp(2.0, (MAX_BUF_LEN - 4) as f32);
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

    /// Process a stereo sample pair through the analog BBD stereo chorus.
    ///
    /// - `rate_hz`: LFO speed in Hz (`0.15..4.0`)
    /// - `depth`: modulation excursion (`0.0..1.0`)
    /// - `mix`: wet blend (`0.0..1.0`)
    #[inline(always)]
    pub fn process(
        &mut self,
        in_l: f32,
        in_r: f32,
        enabled: bool,
        rate_hz: f32,
        depth: f32,
        mix: f32,
    ) -> (f32, f32) {
        // Click-free ~15 ms bypass ramp
        let target = if enabled { 1.0 } else { 0.0 };
        let ramp = 1.0 / (0.015 * self.sr);
        if self.bypass_mix < target {
            self.bypass_mix = (self.bypass_mix + ramp).min(target);
        } else if self.bypass_mix > target {
            self.bypass_mix = (self.bypass_mix - ramp).max(target);
        }

        // Keep wet-filtered delay lines continuously warm so toggling ON never glitches
        let pre_l = self.wet_hp_l.process(in_l);
        let pre_r = self.wet_hp_r.process(in_r);

        self.write_idx = (self.write_idx + 1) & BUF_MASK;
        self.buf_l[self.write_idx] = pre_l;
        self.buf_r[self.write_idx] = pre_r;

        // Advance master LFO phase
        let rate = rate_hz.clamp(0.10, 5.0);
        self.lfo_phase += rate / self.sr;
        if self.lfo_phase >= 1.0 {
            self.lfo_phase -= 1.0;
        }

        if self.bypass_mix <= 1e-5 {
            return (in_l, in_r);
        }

        let phase = self.lfo_phase * TAU;
        // Quadrature / anti-phase 4-voice modulation (Dimension + CE-1 lush stereo spread)
        let lfo_l1 = phase.sin();
        let lfo_l2 = (phase + 2.094_395_1).sin(); // +120 deg
        let lfo_r1 = (phase + std::f32::consts::PI).sin(); // +180 deg (anti-phase to L1)
        let lfo_r2 = (phase + 5.235_987_7).sin(); // +300 deg (anti-phase to L2)

        let ms_to_samp = self.sr * 0.001;
        let mod_depth_ms = 0.35 + depth.clamp(0.0, 1.0) * 3.15;

        // Dual staggered taps per side (primary voice + slightly longer dimension voice)
        let d_l1 = (7.4 + lfo_l1 * mod_depth_ms) * ms_to_samp;
        let d_l2 = (11.8 + lfo_l2 * (mod_depth_ms * 0.65)) * ms_to_samp;
        let d_r1 = (8.1 + lfo_r1 * mod_depth_ms) * ms_to_samp;
        let d_r2 = (12.6 + lfo_r2 * (mod_depth_ms * 0.65)) * ms_to_samp;

        let tap_l = 0.68 * Self::read_hermite(&self.buf_l, self.write_idx, d_l1)
            + 0.38 * Self::read_hermite(&self.buf_r, self.write_idx, d_l2);
        let tap_r = 0.68 * Self::read_hermite(&self.buf_r, self.write_idx, d_r1)
            + 0.38 * Self::read_hermite(&self.buf_l, self.write_idx, d_r2);

        // Warm analog BBD low-pass on the modulated voices
        let wet_l = self.wet_lp_l.process(tap_l);
        let wet_r = self.wet_lp_r.process(tap_r);

        // Constant-power-ish musical blend that keeps dry attack crisp and upfront
        let m = mix.clamp(0.0, 1.0) * self.bypass_mix;
        let dry_gain = 1.0 - 0.32 * m;
        let wet_gain = 0.88 * m;

        (
            in_l * dry_gain + wet_l * wet_gain,
            in_r * dry_gain + wet_r * wet_gain,
        )
    }
}
