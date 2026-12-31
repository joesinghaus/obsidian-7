//! Lush stereo analog BBD chorus & Roland JC-120 split-speaker stereo chorus
//! for glassy 7-string cleans & leads.
//!
//! - **Stereo Mode:** Classic Boss CE-1 / Dimension-style 4-voice quadrature analog BBD
//!   chorus (120 Hz HPF + 7.5 kHz BBD LPF + 4-point Hermite interpolation).
//! - **JC-120 Mode:** Authentic Roland JC-120 Jazz Chorus split-speaker physics:
//!   - Speaker 1 (Left): 100% pure crisp DRY signal (rock-solid pitch center)
//!   - Speaker 2 (Right): blends dry with warm analog MN3007 BBD pitch-modulated vibrato
//!     (`120 Hz` HPF + `5.6 kHz` BBD LPF, musical triangle-sine sweep centered around
//!     `~8.2 ms ± (0.85 + 4.85 * depth) ms`) so the two speakers mix acoustically in the air
//!     and collapse cleanly to classic warm BBD chorus in mono (`0.5 * (L + R)`).
//! - Click-free bypass and mode crossfade (~15 ms), zero real-time allocations.

use crate::dsp::flush_denormal_f32;
use crate::dsp::svf::{OnePoleHp, OnePoleLp};
use std::f32::consts::TAU;

/// Maximum modulation buffer size (enough for up to ~60 ms at 192 kHz).
const MAX_BUF_LEN: usize = 16_384; // power of two for fast bitmasking
const BUF_MASK: usize = MAX_BUF_LEN - 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ChorusMode {
    #[default]
    Stereo,
    Jc120,
}

#[derive(Debug, Clone)]
pub struct StereoChorus {
    sr: f32,
    buf_l: Vec<f32>,
    buf_r: Vec<f32>,
    write_idx: usize,
    lfo_phase: f32,
    bypass_mix: f32,
    mode_blend: f32,
    wet_hp_l: OnePoleHp,
    wet_hp_r: OnePoleHp,
    wet_lp_l: OnePoleLp,
    wet_lp_r: OnePoleLp,
    jc_lp_r: OnePoleLp,
    stereo_lp_dirty: bool,
    jc_lp_dirty: bool,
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
            mode_blend: 0.0,
            wet_hp_l: OnePoleHp::new(sr as f64, 120.0),
            wet_hp_r: OnePoleHp::new(sr as f64, 120.0),
            wet_lp_l: OnePoleLp::new(sr as f64, 7500.0),
            wet_lp_r: OnePoleLp::new(sr as f64, 7500.0),
            jc_lp_r: OnePoleLp::new(sr as f64, 5600.0),
            stereo_lp_dirty: false,
            jc_lp_dirty: false,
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
        self.jc_lp_r.set_cutoff(self.sr as f64, 5600.0);
        self.reset();
    }

    pub fn reset(&mut self) {
        self.buf_l.fill(0.0);
        self.buf_r.fill(0.0);
        self.write_idx = 0;
        self.lfo_phase = 0.0;
        self.bypass_mix = 0.0;
        self.mode_blend = 0.0;
        self.wet_hp_l.reset();
        self.wet_hp_r.reset();
        self.wet_lp_l.reset();
        self.wet_lp_r.reset();
        self.jc_lp_r.reset();
        self.stereo_lp_dirty = false;
        self.jc_lp_dirty = false;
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

    #[inline(always)]
    fn process_stereo_voices(
        &mut self,
        in_l: f32,
        in_r: f32,
        depth: f32,
        mix: f32,
    ) -> (f32, f32) {
        self.stereo_lp_dirty = true;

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

    /// Authentic Roland JC-120 split-speaker output:
    /// - Left (Speaker 1): 100% untouched dry signal
    /// - Right (Speaker 2): dry blended into bold warm analog MN3007 BBD vibrato
    ///   (`8.2 ms ± (0.85 + 4.85 * depth) ms`) so the stationary dry speaker and deep
    ///   vibrato speaker create unmistakable 3D Roland Jazz Chorus width in stereo and
    ///   lush analog chorus in mono (`0.5 * (L + R)`).
    #[inline(always)]
    fn process_jc120_voice(
        &mut self,
        in_l: f32,
        in_r: f32,
        depth: f32,
        mix: f32,
    ) -> (f32, f32) {
        self.jc_lp_dirty = true;

        // Musical triangle-sine hybrid sweep (in-phase with sin, rounded JC-120 VCO corners)
        let p = self.lfo_phase;
        let tri = if p < 0.25 {
            4.0 * p
        } else if p < 0.75 {
            2.0 - 4.0 * p
        } else {
            4.0 * p - 4.0
        };
        let jc_lfo = 0.60 * tri + 0.40 * (p * TAU).sin();

        // Because Left is stationary dry (zero counter-phase motion), Right needs authentic
        // full-swing MN3007 BBD excursion (~±4 ms at mid depth, up to ±5.7 ms at max) to
        // deliver the unmistakable liquid Roland JC-120 stereo chorus wash.
        let ms_to_samp = self.sr * 0.001;
        let mod_ms = 0.85 + 4.85 * depth.clamp(0.0, 1.0);
        let d_jc = (8.2 + jc_lfo * mod_ms) * ms_to_samp;
        let tap_r = Self::read_hermite(&self.buf_r, self.write_idx, d_jc);
        let wet_r = flush_denormal_f32(self.jc_lp_r.process(tap_r)) * 1.12;

        // Cubic curve brings Speaker 2 rapidly to authentic full-vibrato JC-120 character
        // across normal mix settings (0.35 -> 0.73, 0.50 -> 0.88, 0.70 -> 0.97, 1.0 -> 1.0)
        // while keeping 0.0..0.35 smooth for subtle stereo shimmer.
        let m_clamped = mix.clamp(0.0, 1.0);
        let inv = 1.0 - m_clamped;
        let jc_m = (1.0 - inv * inv * inv) * self.bypass_mix;

        (in_l, in_r * (1.0 - jc_m) + wet_r * jc_m)
    }

    /// Process a stereo sample pair through the analog BBD chorus with selectable [`ChorusMode`]
    /// (`Stereo` 4-voice quadrature chorus or `Jc120` split-speaker dry/vibrato chorus).
    ///
    /// - `mode`: [`ChorusMode::Stereo`] or [`ChorusMode::Jc120`] (click-free ~15 ms crossfade)
    /// - `rate_hz`: LFO speed in Hz (`0.15..4.0`)
    /// - `depth`: modulation excursion (`0.0..1.0`)
    /// - `mix`: wet blend (`0.0..1.0`)
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub fn process_with_mode(
        &mut self,
        in_l: f32,
        in_r: f32,
        enabled: bool,
        mode: ChorusMode,
        rate_hz: f32,
        depth: f32,
        mix: f32,
    ) -> (f32, f32) {
        // Click-free ~15 ms mode crossfade (snaps immediately when bypassed)
        let target_mode = match mode {
            ChorusMode::Stereo => 0.0_f32,
            ChorusMode::Jc120 => 1.0_f32,
        };
        let ramp = 1.0 / (0.015 * self.sr);
        if self.bypass_mix <= 1e-5 {
            self.mode_blend = target_mode;
        } else if self.mode_blend != target_mode {
            if self.mode_blend < target_mode {
                self.mode_blend = (self.mode_blend + ramp).min(target_mode);
            } else {
                self.mode_blend = (self.mode_blend - ramp).max(target_mode);
            }
        }

        // Click-free ~15 ms bypass ramp
        let target = if enabled { 1.0 } else { 0.0 };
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

        // Fast path 1: Settled in Stereo mode (100% bit-exact with legacy `process`)
        if self.mode_blend <= 0.0 {
            if self.jc_lp_dirty {
                self.jc_lp_r.reset();
                self.jc_lp_dirty = false;
            }
            return self.process_stereo_voices(in_l, in_r, depth, mix);
        }

        // Fast path 2: Settled in JC-120 split-speaker mode
        if self.mode_blend >= 1.0 {
            if self.stereo_lp_dirty {
                self.wet_lp_l.reset();
                self.wet_lp_r.reset();
                self.stereo_lp_dirty = false;
            }
            return self.process_jc120_voice(in_l, in_r, depth, mix);
        }

        // Smooth C1 crossfade between Stereo and JC-120 during live mode switch (~15 ms)
        let (st_l, st_r) = self.process_stereo_voices(in_l, in_r, depth, mix);
        let (jc_l, jc_r) = self.process_jc120_voice(in_l, in_r, depth, mix);
        let t = self.mode_blend;
        let jc_w = t * t * (3.0 - 2.0 * t);
        let st_w = 1.0 - jc_w;

        (st_l * st_w + jc_l * jc_w, st_r * st_w + jc_r * jc_w)
    }

    /// Process a stereo sample pair through the analog BBD stereo chorus.
    ///
    /// Delegates to [`StereoChorus::process_with_mode`] in [`ChorusMode::Stereo`]
    /// (100% bit-exact).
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
        self.process_with_mode(
            in_l,
            in_r,
            enabled,
            ChorusMode::Stereo,
            rate_hz,
            depth,
            mix,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stereo_mode_process_and_process_with_mode_are_bit_exact() {
        let sr = 48_000.0_f32;
        let mut ch_legacy = StereoChorus::new(sr);
        let mut ch_mode = StereoChorus::new(sr);

        let mut side_sq = 0.0_f64;
        let n_total = (0.50 * sr) as usize;
        for n in 0..n_total {
            let t = n as f32 / sr;
            let x = 0.30 * (TAU * 330.0 * t).sin() + 0.18 * (TAU * 660.0 * t).sin();
            let (ll, lr) = ch_legacy.process(x, x, true, 0.85, 0.65, 0.55);
            let (ml, mr) =
                ch_mode.process_with_mode(x, x, true, ChorusMode::Stereo, 0.85, 0.65, 0.55);
            assert_eq!(ll.to_bits(), ml.to_bits(), "Stereo L mismatch at sample {n}");
            assert_eq!(lr.to_bits(), mr.to_bits(), "Stereo R mismatch at sample {n}");
            let s = 0.5 * (ml - mr) as f64;
            side_sq += s * s;
        }
        assert!(side_sq > 0.1, "Stereo mode should produce stereo spread");
        assert!(
            !ch_mode.jc_lp_dirty,
            "JC-120 BBD filter should remain idle in Stereo mode"
        );
    }

    #[test]
    fn jc120_keeps_left_dry_modulates_right_and_collapses_cleanly_in_mono() {
        let sr = 48_000.0_f32;
        let mut ch = StereoChorus::new(sr);

        let warmup = (0.04 * sr) as usize;
        let measure = (1.50 * sr) as usize; // > 1 full LFO cycle at 0.8 Hz
        let mut max_l_err = 0.0_f32;
        let mut r_diff_sq = 0.0_f64;
        let mut r_out_sq = 0.0_f64;
        let mut dry_sq = 0.0_f64;
        let mut mono_sq = 0.0_f64;
        let mut early_corr = 0.0_f64;
        let mut late_corr = 0.0_f64;
        let quarter = measure / 4;

        for n in 0..(warmup + measure) {
            let t = n as f32 / sr;
            // Rich clean chord (A3 + E4 + A4 + C#5)
            let x = 0.22 * (TAU * 220.0 * t).sin()
                + 0.18 * (TAU * 330.0 * t).sin()
                + 0.15 * (TAU * 440.0 * t).sin()
                + 0.12 * (TAU * 554.37 * t).sin();
            let (yl, yr) = ch.process_with_mode(x, x, true, ChorusMode::Jc120, 0.8, 0.80, 0.85);
            assert!(yl.is_finite() && yr.is_finite());
            assert!(!yl.is_subnormal() && !yr.is_subnormal());

            // Speaker 1 (Left) must be pure untouched dry signal
            max_l_err = max_l_err.max((yl - x).abs());

            if n >= warmup {
                let idx = n - warmup;
                let d = (yr - x) as f64;
                r_diff_sq += d * d;
                r_out_sq += (yr as f64) * (yr as f64);
                dry_sq += (x as f64) * (x as f64);
                let mono = 0.5 * (yl + yr) as f64;
                mono_sq += mono * mono;
                if idx < quarter {
                    early_corr += (x as f64) * (yr as f64);
                } else if idx >= quarter && idx < 2 * quarter {
                    late_corr += (x as f64) * (yr as f64);
                }
            }
        }

        assert!(
            max_l_err == 0.0,
            "JC-120 Left channel must stay exact dry (max_l_err={max_l_err:e})"
        );
        let dry_rms = (dry_sq / measure as f64).sqrt();
        let r_rms = (r_out_sq / measure as f64).sqrt();
        let r_diff_rms = (r_diff_sq / measure as f64).sqrt();
        let mono_rms = (mono_sq / measure as f64).sqrt();

        assert!(
            r_rms > 0.70 * dry_rms && r_rms < 1.20 * dry_rms,
            "JC-120 Right speaker level should match dry speaker (r_rms={r_rms:.4}, dry_rms={dry_rms:.4})"
        );
        assert!(
            r_diff_rms > 0.45 * dry_rms,
            "JC-120 Right speaker should carry strong modulated vibrato (r_diff_rms={r_diff_rms:.4}, dry_rms={dry_rms:.4})"
        );
        assert!(
            mono_rms > 0.62 * dry_rms,
            "JC-120 mono collapse suffered phase cancellation (mono_rms={mono_rms:.4}, dry_rms={dry_rms:.4})"
        );
        assert!(
            (early_corr - late_corr).abs() > 1e-2,
            "JC-120 Right channel modulation should vary phase over LFO sweep"
        );

        // Verify analog BBD bandwidth shaping on Right wet voice (120 Hz HPF + 7.2 kHz LPF)
        let measure_jc_r_rms = |freq_hz: f32| -> f64 {
            let mut c = StereoChorus::new(sr);
            let w = (0.04 * sr) as usize;
            let m = (0.20 * sr) as usize;
            let mut sq = 0.0_f64;
            for n in 0..(w + m) {
                let x = 0.40 * (TAU * freq_hz * n as f32 / sr).sin();
                let (_, yr) = c.process_with_mode(x, x, true, ChorusMode::Jc120, 0.6, 0.5, 1.0);
                if n >= w {
                    sq += (yr as f64) * (yr as f64);
                }
            }
            (sq / m as f64).sqrt()
        };
        let rms_sub = measure_jc_r_rms(50.0);
        let rms_mid = measure_jc_r_rms(800.0);
        let rms_hi = measure_jc_r_rms(16_000.0);
        assert!(
            rms_sub < rms_mid * 0.65 && rms_hi < rms_mid * 0.65,
            "JC-120 BBD filters should shape sub-bass & highs (50Hz={rms_sub:.4}, 800Hz={rms_mid:.4}, 16kHz={rms_hi:.4})"
        );
    }

    #[test]
    fn jc120_stable_across_sample_rates_and_switches_cleanly_with_stereo() {
        for &sr in &[44_100.0_f32, 48_000.0, 96_000.0, 192_000.0] {
            let mut ch = StereoChorus::new(sr);
            let total = (0.35 * sr) as usize;
            let mut max_abs = 0.0_f32;
            for n in 0..total {
                let t = n as f32 / sr;
                let x = 0.50 * (TAU * 440.0 * t).sin();
                let (yl, yr) =
                    ch.process_with_mode(x, x, true, ChorusMode::Jc120, 1.2, 1.0, 1.0);
                assert!(
                    yl.is_finite() && yr.is_finite(),
                    "sr={sr}: non-finite JC-120 output at sample {n}"
                );
                assert!(
                    !yl.is_subnormal() && !yr.is_subnormal(),
                    "sr={sr}: subnormal JC-120 output at sample {n}"
                );
                assert_eq!(yl, x, "sr={sr}: JC-120 Left not exact dry");
                max_abs = max_abs.max(yl.abs()).max(yr.abs());
            }
            assert!(
                max_abs < 1.5,
                "sr={sr}: JC-120 peak amplitude unexpected ({max_abs:.3})"
            );
        }

        // Click-free live crossfade Stereo -> JC-120 -> Stereo
        let sr = 48_000.0_f32;
        let mut ch = StereoChorus::new(sr);
        let sw1 = (0.10 * sr) as usize;
        let sw2 = (0.20 * sr) as usize;
        let total = (0.30 * sr) as usize;
        let sw_win = (0.020 * sr) as usize;
        let mut prev_l = 0.0_f32;
        let mut prev_r = 0.0_f32;
        let mut max_step = 0.0_f32;

        for n in 0..total {
            let t = n as f32 / sr;
            let x = 0.30 * (TAU * 330.0 * t).sin();
            let mode = if n < sw1 || n >= sw2 {
                ChorusMode::Stereo
            } else {
                ChorusMode::Jc120
            };
            let (yl, yr) = ch.process_with_mode(x, x, true, mode, 0.75, 0.70, 0.70);
            assert!(yl.is_finite() && yr.is_finite());
            if (n >= sw1 && n < sw1 + sw_win) || (n >= sw2 && n < sw2 + sw_win) {
                max_step = max_step.max((yl - prev_l).abs()).max((yr - prev_r).abs());
            }
            // Once settled in JC-120, Left must return to exact dry
            if n == sw2 - 1 {
                assert_eq!(yl, x, "Left should settle back to exact dry in JC-120");
            }
            prev_l = yl;
            prev_r = yr;
        }
        assert!(
            max_step < 0.05,
            "Click detected during live Stereo <-> JC-120 switch (max_step={max_step:.4})"
        );
    }
}
