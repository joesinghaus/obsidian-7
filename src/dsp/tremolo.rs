//! 3-Mode Vintage Optical, Harmonic & Hard-Chop Stereo Tremolo
//! (Fender Blackface / '61 Brownface Vibroverb / Prog-Metal Killswitch lineage).
//!
//! - **`Optical`:** Authentic incandescent bulb + CdS photocell LDR envelope with
//!   asymmetric ~3.5 ms brighten / ~9.5 ms decay lag and continuous `0°..180°` stereo auto-pan.
//! - **`Harmonic`:** Phase-coherent 2nd-order Linkwitz-Riley (LR2) crossover at `520 Hz`
//!   (`low - high` sums to an exact unity-magnitude 1st-order allpass everywhere), modulating
//!   bass and treble 180° out of phase with stereo phase offset for hypnotic Vibroverb swirl.
//! - **`Chop`:** Crisp square-wave djent/prog stutter with ~1.8 ms click-free slew-limited edges,
//!   deep killswitch cut at high depth, and `0°..180°` left-right ping-pong chop.
//!
//! Zero allocations, ~0.06–0.15% of 1 Raspberry Pi 5 core.

use crate::dsp::flush_denormal_f32;
use crate::dsp::svf::{SvfMode, TptSvf};
use std::f32::consts::{PI, TAU};

const HARMONIC_XOVER_HZ: f64 = 520.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TremMode {
    /// Classic Fender Blackface / Vibrolux CdS photocell optical tremolo.
    #[default]
    Optical,
    /// '61 Brownface Vibroverb / Strymon Flint phase-coherent harmonic tremolo.
    Harmonic,
    /// Crisp modern prog/djent square-wave stutter & stereo ping-pong chop.
    Chop,
}

#[derive(Debug, Clone)]
pub struct StereoTremolo {
    sr: f32,
    phase: f32,
    gain_l_smooth: f32,
    gain_r_smooth: f32,
    harm_lo_l_smooth: f32,
    harm_hi_l_smooth: f32,
    harm_lo_r_smooth: f32,
    harm_hi_r_smooth: f32,
    harm_mode_mix: f32,
    bypass_smooth: f32,
    bypass_alpha: f32,
    mode_alpha: f32,
    opt_rise_coeff: f32,
    opt_fall_coeff: f32,
    chop_coeff: f32,
    // Phase-coherent LR2 (Q = 0.5) crossover pair per channel for Harmonic mode:
    // `lp(x) - hp(x)` has exact 1.000 flat magnitude across the entire spectrum.
    lp_l: TptSvf,
    hp_l: TptSvf,
    lp_r: TptSvf,
    hp_r: TptSvf,
    was_active: bool,
    harm_was_active: bool,
}

impl StereoTremolo {
    pub fn new(sample_rate: f32) -> Self {
        let sr = sample_rate.max(8000.0);
        let sr64 = sr as f64;
        let mut t = Self {
            sr,
            phase: 0.0,
            gain_l_smooth: 1.0,
            gain_r_smooth: 1.0,
            harm_lo_l_smooth: 1.0,
            harm_hi_l_smooth: 1.0,
            harm_lo_r_smooth: 1.0,
            harm_hi_r_smooth: 1.0,
            harm_mode_mix: 0.0,
            bypass_smooth: 0.0,
            bypass_alpha: 0.002,
            mode_alpha: 0.002,
            opt_rise_coeff: 0.95,
            opt_fall_coeff: 0.98,
            chop_coeff: 0.90,
            lp_l: TptSvf::new(sr64, SvfMode::LowPass, HARMONIC_XOVER_HZ, 0.5, 0.0),
            hp_l: TptSvf::new(sr64, SvfMode::HighPass, HARMONIC_XOVER_HZ, 0.5, 0.0),
            lp_r: TptSvf::new(sr64, SvfMode::LowPass, HARMONIC_XOVER_HZ, 0.5, 0.0),
            hp_r: TptSvf::new(sr64, SvfMode::HighPass, HARMONIC_XOVER_HZ, 0.5, 0.0),
            was_active: false,
            harm_was_active: false,
        };
        t.set_sample_rate(sr);
        t
    }

    pub fn set_sample_rate(&mut self, sample_rate: f32) {
        self.sr = sample_rate.max(8000.0);
        let sr64 = self.sr as f64;
        // Sample-rate invariant smoothing constants
        self.bypass_alpha = 1.0 - (-1.0 / (0.012 * self.sr)).exp();
        self.mode_alpha = 1.0 - (-1.0 / (0.010 * self.sr)).exp();
        // CdS photocell asymmetric lag: ~3.5 ms brighten (rise), ~9.5 ms decay (fall)
        self.opt_rise_coeff = (-1.0 / (0.0035 * self.sr)).exp();
        self.opt_fall_coeff = (-1.0 / (0.0095 * self.sr)).exp();
        // Crisp ~1.8 ms click-free square-wave edge slew for Chop mode
        self.chop_coeff = (-1.0 / (0.0018 * self.sr)).exp();
        self.lp_l.set_sample_rate(sr64);
        self.hp_l.set_sample_rate(sr64);
        self.lp_r.set_sample_rate(sr64);
        self.hp_r.set_sample_rate(sr64);
    }

    fn reset_crossover(&mut self) {
        self.lp_l.reset();
        self.hp_l.reset();
        self.lp_r.reset();
        self.hp_r.reset();
    }

    pub fn reset(&mut self) {
        self.phase = 0.0;
        self.gain_l_smooth = 1.0;
        self.gain_r_smooth = 1.0;
        self.harm_lo_l_smooth = 1.0;
        self.harm_hi_l_smooth = 1.0;
        self.harm_lo_r_smooth = 1.0;
        self.harm_hi_r_smooth = 1.0;
        self.harm_mode_mix = 0.0;
        self.bypass_smooth = 0.0;
        self.reset_crossover();
        self.was_active = false;
        self.harm_was_active = false;
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub fn process(
        &mut self,
        in_l: f32,
        in_r: f32,
        enabled: bool,
        mode: TremMode,
        rate_hz: f32,
        depth: f32,
        stereo: f32,
    ) -> (f32, f32) {
        let target_on = if enabled { 1.0 } else { 0.0 };
        self.bypass_smooth = flush_denormal_f32(
            self.bypass_smooth + (target_on - self.bypass_smooth) * self.bypass_alpha,
        );
        if self.bypass_smooth < 1e-4 && !enabled {
            if self.was_active {
                self.gain_l_smooth = 1.0;
                self.gain_r_smooth = 1.0;
                self.harm_lo_l_smooth = 1.0;
                self.harm_hi_l_smooth = 1.0;
                self.harm_lo_r_smooth = 1.0;
                self.harm_hi_r_smooth = 1.0;
                self.harm_mode_mix = 0.0;
                self.bypass_smooth = 0.0;
                self.reset_crossover();
                self.was_active = false;
                self.harm_was_active = false;
            }
            return (in_l, in_r);
        }
        self.was_active = true;

        let rate = rate_hz.clamp(0.4, 12.0);
        self.phase += rate / self.sr;
        if self.phase >= 1.0 {
            self.phase -= 1.0;
        }

        let spread_rad = stereo.clamp(0.0, 1.0) * PI; // 0° mono -> 180° full L/R spread
        let theta = TAU * self.phase;
        let sin_l = theta.sin();
        let sin_r = (theta + spread_rad).sin();
        let d_raw = depth.clamp(0.0, 1.0);
        let b = self.bypass_smooth;

        // Smooth crossfade between full-band (Optical/Chop) and split-band (Harmonic)
        // so live mode switches never click and Optical/Chop pay zero SVF overhead.
        let target_harm = if mode == TremMode::Harmonic { 1.0 } else { 0.0 };
        self.harm_mode_mix = flush_denormal_f32(
            self.harm_mode_mix + (target_harm - self.harm_mode_mix) * self.mode_alpha,
        );

        // Full-band path (Optical or Chop)
        let (fb_l, fb_r) = if self.harm_mode_mix < 1.0 - 1e-4 {
            let d = d_raw * b;
            match mode {
                TremMode::Chop => {
                    let sq_l = if sin_l >= 0.0 { 1.0 } else { 0.0 };
                    let sq_r = if sin_r >= 0.0 { 1.0 } else { 0.0 };
                    let makeup = 1.0 + d * 0.12;
                    let tgt_l = (1.0 - d + d * sq_l) * makeup;
                    let tgt_r = (1.0 - d + d * sq_r) * makeup;
                    self.gain_l_smooth = flush_denormal_f32(
                        self.chop_coeff * self.gain_l_smooth + (1.0 - self.chop_coeff) * tgt_l,
                    );
                    self.gain_r_smooth = flush_denormal_f32(
                        self.chop_coeff * self.gain_r_smooth + (1.0 - self.chop_coeff) * tgt_r,
                    );
                }
                TremMode::Optical | TremMode::Harmonic => {
                    // Warm incandescent bulb dwell curve + asymmetric CdS photocell lag
                    let lfo_l = 0.5 + 0.5 * sin_l;
                    let lfo_r = 0.5 + 0.5 * sin_r;
                    let opt_l = lfo_l.sqrt().min(1.0) * 0.38 + lfo_l * 0.62;
                    let opt_r = lfo_r.sqrt().min(1.0) * 0.38 + lfo_r * 0.62;
                    let makeup = 1.0 + d * 0.16;
                    let tgt_l = (1.0 - d + d * opt_l) * makeup;
                    let tgt_r = (1.0 - d + d * opt_r) * makeup;

                    let c_l = if tgt_l > self.gain_l_smooth {
                        self.opt_rise_coeff
                    } else {
                        self.opt_fall_coeff
                    };
                    let c_r = if tgt_r > self.gain_r_smooth {
                        self.opt_rise_coeff
                    } else {
                        self.opt_fall_coeff
                    };
                    self.gain_l_smooth =
                        flush_denormal_f32(c_l * self.gain_l_smooth + (1.0 - c_l) * tgt_l);
                    self.gain_r_smooth =
                        flush_denormal_f32(c_r * self.gain_r_smooth + (1.0 - c_r) * tgt_r);
                }
            }
            (in_l * self.gain_l_smooth, in_r * self.gain_r_smooth)
        } else {
            (in_l, in_r)
        };

        // Split-band Harmonic Tremolo path (only runs when Harmonic is active or fading out)
        if self.harm_mode_mix > 1e-4 {
            self.harm_was_active = true;
            let lfo_lo_l = 0.5 + 0.5 * sin_l;
            let lfo_hi_l = 1.0 - lfo_lo_l;
            let lfo_lo_r = 0.5 + 0.5 * sin_r;
            let lfo_hi_r = 1.0 - lfo_lo_r;

            let makeup = 1.0 + d_raw * 0.18;
            let tgt_lo_l = (1.0 - d_raw + d_raw * lfo_lo_l) * makeup;
            let tgt_hi_l = (1.0 - d_raw + d_raw * lfo_hi_l) * makeup;
            let tgt_lo_r = (1.0 - d_raw + d_raw * lfo_lo_r) * makeup;
            let tgt_hi_r = (1.0 - d_raw + d_raw * lfo_hi_r) * makeup;

            let c = self.opt_rise_coeff;
            self.harm_lo_l_smooth =
                flush_denormal_f32(c * self.harm_lo_l_smooth + (1.0 - c) * tgt_lo_l);
            self.harm_hi_l_smooth =
                flush_denormal_f32(c * self.harm_hi_l_smooth + (1.0 - c) * tgt_hi_l);
            self.harm_lo_r_smooth =
                flush_denormal_f32(c * self.harm_lo_r_smooth + (1.0 - c) * tgt_lo_r);
            self.harm_hi_r_smooth =
                flush_denormal_f32(c * self.harm_hi_r_smooth + (1.0 - c) * tgt_hi_r);

            // LR2 (Q=0.5) crossover: `low - high` sums to exact unity allpass at all frequencies
            let low_l = self.lp_l.process(in_l);
            let high_l = self.hp_l.process(in_l);
            let low_r = self.lp_r.process(in_r);
            let high_r = self.hp_r.process(in_r);

            let h_wet_l = low_l * self.harm_lo_l_smooth - high_l * self.harm_hi_l_smooth;
            let h_wet_r = low_r * self.harm_lo_r_smooth - high_r * self.harm_hi_r_smooth;

            // Smooth bypass fade-in/out for Harmonic mode
            let harm_l = in_l + (h_wet_l - in_l) * b;
            let harm_r = in_r + (h_wet_r - in_r) * b;

            let hm = self.harm_mode_mix;
            (fb_l + (harm_l - fb_l) * hm, fb_r + (harm_r - fb_r) * hm)
        } else {
            if self.harm_was_active {
                self.reset_crossover();
                self.harm_lo_l_smooth = 1.0;
                self.harm_hi_l_smooth = 1.0;
                self.harm_lo_r_smooth = 1.0;
                self.harm_hi_r_smooth = 1.0;
                self.harm_mode_mix = 0.0;
                self.harm_was_active = false;
            }
            (fb_l, fb_r)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn harmonic_lr2_crossover_is_flat_unity_when_depth_is_zero() {
        let sr = 48_000.0_f32;
        for &freq in &[65.0_f32, 220.0, 520.0, 1400.0, 4800.0] {
            let mut trem = StereoTremolo::new(sr);
            let mut in_sq = 0.0_f64;
            let mut out_sq = 0.0_f64;
            for n in 0..24_000 {
                let x = 0.4 * (TAU * freq * n as f32 / sr).sin();
                let (yl, yr) = trem.process(x, x, true, TremMode::Harmonic, 4.0, 0.0, 0.5);
                assert!(yl.is_finite() && yr.is_finite());
                if n >= 8_000 {
                    in_sq += (x as f64) * (x as f64);
                    out_sq += (yl as f64) * (yl as f64);
                }
            }
            let gain_db = 10.0 * (out_sq / in_sq).log10();
            assert!(
                gain_db.abs() < 0.15,
                "LR2 crossover must be flat unity at {freq} Hz, got {gain_db:.3} dB"
            );
        }
    }

    #[test]
    fn harmonic_mode_modulates_low_and_high_bands_out_of_phase() {
        let sr = 48_000.0_f32;
        let mut t_lo = StereoTremolo::new(sr);
        let mut t_hi = StereoTremolo::new(sr);
        // Track RMS envelopes of a 120 Hz tone (low band) vs 2400 Hz tone (high band)
        let mut env_lo = Vec::new();
        let mut env_hi = Vec::new();
        let win = 480; // 10 ms windows
        let mut acc_lo = 0.0_f64;
        let mut acc_hi = 0.0_f64;
        for n in 0..24_000 {
            let x_lo = 0.5 * (TAU * 120.0 * n as f32 / sr).sin();
            let x_hi = 0.5 * (TAU * 2400.0 * n as f32 / sr).sin();
            let (yl, _) = t_lo.process(x_lo, x_lo, true, TremMode::Harmonic, 3.0, 0.90, 0.0);
            let (yh, _) = t_hi.process(x_hi, x_hi, true, TremMode::Harmonic, 3.0, 0.90, 0.0);
            if n >= 4_800 {
                acc_lo += (yl as f64) * (yl as f64);
                acc_hi += (yh as f64) * (yh as f64);
                if (n - 4_800 + 1) % win == 0 {
                    env_lo.push((acc_lo / win as f64).sqrt());
                    env_hi.push((acc_hi / win as f64).sqrt());
                    acc_lo = 0.0;
                    acc_hi = 0.0;
                }
            }
        }
        let mean_lo = env_lo.iter().sum::<f64>() / env_lo.len() as f64;
        let mean_hi = env_hi.iter().sum::<f64>() / env_hi.len() as f64;
        let mut num = 0.0;
        let mut d_lo = 0.0;
        let mut d_hi = 0.0;
        for (a, b) in env_lo.iter().zip(&env_hi) {
            let da = a - mean_lo;
            let db = b - mean_hi;
            num += da * db;
            d_lo += da * da;
            d_hi += db * db;
        }
        let corr = num / (d_lo.sqrt() * d_hi.sqrt()).max(1e-12);
        assert!(
            corr < -0.75,
            "Harmonic low/high band envelopes should be strongly anti-correlated, got corr={corr:.3}"
        );
    }

    #[test]
    fn optical_photocell_has_slower_decay_than_rise_and_stereo_pan() {
        let sr = 48_000.0_f32;
        let mut t = StereoTremolo::new(sr);
        assert!(t.opt_fall_coeff > t.opt_rise_coeff);
        // Mono (stereo=0.0): L and R identical
        let mut mono_diff = 0.0_f32;
        for _ in 0..8_000 {
            let (yl, yr) = t.process(0.5, 0.5, true, TremMode::Optical, 4.0, 0.80, 0.0);
            mono_diff = mono_diff.max((yl - yr).abs());
        }
        assert!(mono_diff < 1e-6, "Mono optical should keep L==R, diff={mono_diff}");

        // Full auto-pan (stereo=1.0): strong L/R separation
        t.reset();
        let mut pan_diff = 0.0_f32;
        for n in 0..16_000 {
            let (yl, yr) = t.process(0.5, 0.5, true, TremMode::Optical, 4.0, 0.85, 1.0);
            if n > 2000 {
                pan_diff += (yl - yr).abs();
            }
        }
        assert!(pan_diff > 500.0, "Auto-pan separation too weak: {pan_diff}");
    }

    #[test]
    fn chop_mode_reaches_deep_killswitch_cut_with_click_free_edges() {
        for &sr in &[44_100.0_f32, 48_000.0, 96_000.0, 192_000.0] {
            let mut t = StereoTremolo::new(sr);
            let mut min_g = 10.0_f32;
            let mut max_g = 0.0_f32;
            let mut max_step = 0.0_f32;
            let mut prev = 0.5_f32;
            let total = (0.60 * sr) as usize;
            let settle = (0.12 * sr) as usize;
            for n in 0..total {
                let (yl, yr) = t.process(0.5, 0.5, true, TremMode::Chop, 6.0, 1.0, 1.0);
                assert!(yl.is_finite() && yr.is_finite());
                if n > settle {
                    min_g = min_g.min(yl.abs());
                    max_g = max_g.max(yl.abs());
                    max_step = max_step.max((yl - prev).abs());
                }
                prev = yl;
            }
            assert!(
                min_g < 0.01 && max_g > 0.50,
                "Chop should achieve deep killswitch cut (sr={sr}): min={min_g} max={max_g}"
            );
            // Smooth 1.8 ms edge slew keeps single-sample step tiny (zero clicks)
            let max_allowed_step = 0.5 / (0.001 * sr);
            assert!(
                max_step < max_allowed_step,
                "Chop edge too abrupt (sr={sr}): max_step={max_step} > {max_allowed_step}"
            );
        }
    }

    #[test]
    fn idle_bypass_returns_bit_exact_signal_and_resets_state() {
        let sr = 48_000.0_f32;
        let mut t = StereoTremolo::new(sr);
        for _ in 0..4_000 {
            let _ = t.process(0.4, -0.3, true, TremMode::Harmonic, 5.0, 0.8, 0.7);
        }
        assert!(t.was_active && t.harm_was_active);
        for _ in 0..10_000 {
            let _ = t.process(0.0, 0.0, false, TremMode::Harmonic, 5.0, 0.8, 0.7);
        }
        let (bl, br) = t.process(0.37, -0.21, false, TremMode::Harmonic, 5.0, 0.8, 0.7);
        assert_eq!(bl, 0.37);
        assert_eq!(br, -0.21);
        assert!(!t.was_active && !t.harm_was_active);
    }
}
