//! Vintage Optical & Stereo Auto-Pan Tremolo (Fender / Rhodes lineage).
//!
//! Smooth photocell-style sine LFO with continuous `stereo` phase spread:
//! - `stereo = 0.0`: Classic Fender optical amp tremolo (L and R pulse together in phase)
//! - `stereo = 0.5`: Wide 90° quadrature atmospheric shimmer swell
//! - `stereo = 1.0`: Lush 180° floating left-to-right stereo auto-pan
//!
//! Zero allocations, ~0.05% of 1 Raspberry Pi 5 core.

use std::f32::consts::{PI, TAU};

#[derive(Debug, Clone)]
pub struct StereoTremolo {
    sr: f32,
    phase: f32,
    gain_l_smooth: f32,
    gain_r_smooth: f32,
    bypass_smooth: f32,
    opt_coeff: f32,
}

impl StereoTremolo {
    pub fn new(sample_rate: f32) -> Self {
        let mut t = Self {
            sr: sample_rate.max(8000.0),
            phase: 0.0,
            gain_l_smooth: 1.0,
            gain_r_smooth: 1.0,
            bypass_smooth: 0.0,
            opt_coeff: 0.95,
        };
        t.set_sample_rate(sample_rate);
        t
    }

    pub fn set_sample_rate(&mut self, sample_rate: f32) {
        self.sr = sample_rate.max(8000.0);
        // Gentle ~4 ms optical photocell lag for warm, musical swells
        self.opt_coeff = (-1.0 / (0.004 * self.sr)).exp();
    }

    pub fn reset(&mut self) {
        self.phase = 0.0;
        self.gain_l_smooth = 1.0;
        self.gain_r_smooth = 1.0;
        self.bypass_smooth = 0.0;
    }

    #[inline(always)]
    pub fn process(
        &mut self,
        in_l: f32,
        in_r: f32,
        enabled: bool,
        rate_hz: f32,
        depth: f32,
        stereo: f32,
    ) -> (f32, f32) {
        let target_on = if enabled { 1.0 } else { 0.0 };
        self.bypass_smooth += (target_on - self.bypass_smooth) * 0.003;
        if self.bypass_smooth < 1e-4 && !enabled {
            return (in_l, in_r);
        }

        let rate = rate_hz.clamp(0.4, 12.0);
        self.phase += rate / self.sr;
        if self.phase >= 1.0 {
            self.phase -= 1.0;
        }

        let spread_rad = stereo.clamp(0.0, 1.0) * PI; // 0° (mono optical) -> 180° (full L/R auto-pan)
        let theta = TAU * self.phase;
        // Soft optical photocell curve (slightly warmer dwell near peak like a vintage bulb/LDR)
        let lfo_l = 0.5 + 0.5 * theta.sin();
        let lfo_r = 0.5 + 0.5 * (theta + spread_rad).sin();
        let opt_l = lfo_l.sqrt().min(1.0) * 0.35 + lfo_l * 0.65;
        let opt_r = lfo_r.sqrt().min(1.0) * 0.35 + lfo_r * 0.65;

        let d = depth.clamp(0.0, 1.0) * self.bypass_smooth;
        let makeup = 1.0 + d * 0.14;
        let tgt_l = (1.0 - d + d * opt_l) * makeup;
        let tgt_r = (1.0 - d + d * opt_r) * makeup;

        self.gain_l_smooth = self.opt_coeff * self.gain_l_smooth + (1.0 - self.opt_coeff) * tgt_l;
        self.gain_r_smooth = self.opt_coeff * self.gain_r_smooth + (1.0 - self.opt_coeff) * tgt_r;

        (in_l * self.gain_l_smooth, in_r * self.gain_r_smooth)
    }
}
