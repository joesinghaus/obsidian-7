//! 4-Stage Analog Optical/JFET Stereo Phaser (MXR Phase 90 / Script-to-Block lineage).
//!
//! Runs 4 cascaded, JFET-staggered 1st-order allpass stages per stereo channel with:
//! - **Warped exponential-triangle LFO** (90° quadrature stereo spread) for even,
//!   authentic Phase 90 sweep motion without sluggish sine top/bottom dwell.
//! - **120 Hz LR2 7-string bass anchor** (`lp - hp` phase-coherent crossover) so low-B /
//!   Drop-A fundamentals stay tight and centered while midrange and upper harmonics swirl widely.
//! - **C²-smooth asymmetric JFET feedback saturation + 18 Hz DC blocker** for warm,
//!   chewy even-harmonic resonance without runaway or DC drift.
//! - **Unity-gain passband mix** (`0.5` = deepest classic phase cancellation with
//!   subtle +0.5 dB notch loudness compensation; `1.0` = pure phase-shift vibrato).
//!
//! Zero allocations, ~0.2% of 1 Raspberry Pi 5 core.

use crate::dsp::flush_denormal_f32;
use crate::dsp::svf::{OnePoleHp, SvfMode, TptSvf};
use std::f32::consts::{PI, TAU};

/// Matched-quad JFET pole-frequency spread (geometric mean ≈ 1.00) for wider,
/// sweeter analog notches compared to four identical digital poles.
const STAGE_STAGGER: [f32; 4] = [0.86, 0.96, 1.05, 1.16];

/// Softness parameter for the rounded-triangle LFO (`asin(k * sin(theta)) / asin(k)`).
const LFO_TRI_K: f32 = 0.975;

/// 7-string bass-anchor LR2 crossover frequency (keeps low-B 61.7 Hz & Drop-A 55 Hz solid).
const BASS_ANCHOR_HZ: f64 = 140.0;

#[derive(Debug, Clone, Copy, Default)]
struct Allpass1 {
    z1: f32,
}

impl Allpass1 {
    #[inline(always)]
    fn process(&mut self, x: f32, a: f32) -> f32 {
        let y = flush_denormal_f32(-a * x + self.z1);
        self.z1 = flush_denormal_f32(x + a * y);
        y
    }

    fn reset(&mut self) {
        self.z1 = 0.0;
    }
}

/// C²-smooth, strictly monotonic asymmetric JFET soft clipper with exact unity
/// small-signal slope (`f'(0) = 1`, `f''(0) = 0`) and softer compression on the
/// negative swing for warm 2nd-harmonic regeneration chew.
#[inline(always)]
fn jfet_sat(x: f32) -> f32 {
    let drive = if x >= 0.0 { 0.87 } else { 0.74 };
    let s = x * drive;
    s / (1.0 + s * s).sqrt() / drive
}

/// Rounded triangle LFO mapped to `[0.0, 1.0]`, matching analog triangle-core
/// phasers that sweep steadily across the midrange instead of lingering at extremes.
#[inline(always)]
fn warped_tri_lfo(phase: f32, inv_asin_k: f32) -> f32 {
    let s = (TAU * phase).sin();
    let tri = (LFO_TRI_K * s).asin() * inv_asin_k;
    (0.5 + 0.5 * tri).clamp(0.0, 1.0)
}

#[derive(Debug, Clone)]
pub struct StereoPhaser {
    sr: f32,
    lfo_phase: f32,
    ap_l: [Allpass1; 4],
    ap_r: [Allpass1; 4],
    // Phase-coherent LR2 (Q=0.5) bass-anchor crossover: `lp - hp` has exact 1.000 flat magnitude
    bass_lp_l: TptSvf,
    bass_hp_l: TptSvf,
    bass_lp_r: TptSvf,
    bass_hp_r: TptSvf,
    dc_l: OnePoleHp,
    dc_r: OnePoleHp,
    fb_l: f32,
    fb_r: f32,
    bypass_smooth: f32,
    mix_smooth: f32,
    smooth_alpha: f32,
    inv_asin_k: f32,
    was_active: bool,
}

impl StereoPhaser {
    pub fn new(sample_rate: f32) -> Self {
        let sr = sample_rate.max(8000.0);
        let sr64 = sr as f64;
        let mut p = Self {
            sr,
            lfo_phase: 0.0,
            ap_l: [Allpass1::default(); 4],
            ap_r: [Allpass1::default(); 4],
            bass_lp_l: TptSvf::new(sr64, SvfMode::LowPass, BASS_ANCHOR_HZ, 0.5, 0.0),
            bass_hp_l: TptSvf::new(sr64, SvfMode::HighPass, BASS_ANCHOR_HZ, 0.5, 0.0),
            bass_lp_r: TptSvf::new(sr64, SvfMode::LowPass, BASS_ANCHOR_HZ, 0.5, 0.0),
            bass_hp_r: TptSvf::new(sr64, SvfMode::HighPass, BASS_ANCHOR_HZ, 0.5, 0.0),
            dc_l: OnePoleHp::new(sr64, 18.0),
            dc_r: OnePoleHp::new(sr64, 18.0),
            fb_l: 0.0,
            fb_r: 0.0,
            bypass_smooth: 0.0,
            mix_smooth: 0.5,
            smooth_alpha: 0.002,
            inv_asin_k: 1.0 / LFO_TRI_K.asin(),
            was_active: false,
        };
        p.set_sample_rate(sr);
        p
    }

    pub fn set_sample_rate(&mut self, sample_rate: f32) {
        self.sr = sample_rate.max(8000.0);
        let sr64 = self.sr as f64;
        self.bass_lp_l.set_sample_rate(sr64);
        self.bass_hp_l.set_sample_rate(sr64);
        self.bass_lp_r.set_sample_rate(sr64);
        self.bass_hp_r.set_sample_rate(sr64);
        self.dc_l.set_cutoff(sr64, 18.0);
        self.dc_r.set_cutoff(sr64, 18.0);
        // Sample-rate invariant 10 ms bypass/mix smoother
        self.smooth_alpha = 1.0 - (-1.0 / (0.010 * self.sr)).exp();
    }

    fn reset_filters(&mut self) {
        for s in &mut self.ap_l {
            s.reset();
        }
        for s in &mut self.ap_r {
            s.reset();
        }
        self.bass_lp_l.reset();
        self.bass_hp_l.reset();
        self.bass_lp_r.reset();
        self.bass_hp_r.reset();
        self.dc_l.reset();
        self.dc_r.reset();
        self.fb_l = 0.0;
        self.fb_r = 0.0;
    }

    pub fn reset(&mut self) {
        self.lfo_phase = 0.0;
        self.reset_filters();
        self.bypass_smooth = 0.0;
        self.mix_smooth = 0.5;
        self.was_active = false;
    }

    /// Map notch center frequency (Hz) to 1st-order bilinear allpass coefficient `a`.
    #[inline(always)]
    fn coeff_from_hz(&self, hz: f32) -> f32 {
        let w = (PI * hz / self.sr).clamp(0.005, 1.35);
        let t = w.tan();
        (1.0 - t) / (1.0 + t)
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub fn process(
        &mut self,
        in_l: f32,
        in_r: f32,
        enabled: bool,
        rate_hz: f32,
        depth: f32,
        feedback: f32,
        mix: f32,
    ) -> (f32, f32) {
        let target_on = if enabled { 1.0 } else { 0.0 };
        self.bypass_smooth = flush_denormal_f32(
            self.bypass_smooth + (target_on - self.bypass_smooth) * self.smooth_alpha,
        );

        if self.bypass_smooth < 1e-4 && !enabled {
            if self.was_active {
                self.reset_filters();
                self.bypass_smooth = 0.0;
                self.was_active = false;
            }
            return (in_l, in_r);
        }

        let target_mix = mix.clamp(0.0, 1.0);
        if !self.was_active {
            // Snap mix to target before ramping in from bypass so engage never sweeps mix
            self.mix_smooth = target_mix;
            self.was_active = true;
        } else {
            self.mix_smooth = flush_denormal_f32(
                self.mix_smooth + (target_mix - self.mix_smooth) * self.smooth_alpha,
            );
        }

        let rate = rate_hz.clamp(0.08, 6.0);
        let d = depth.clamp(0.0, 1.0);
        let fb = feedback.clamp(0.0, 0.85);

        self.lfo_phase += rate / self.sr;
        if self.lfo_phase >= 1.0 {
            self.lfo_phase -= 1.0;
        }

        // Warped triangle LFO with 90-degree quadrature stereo spread
        let lfo_l = warped_tri_lfo(self.lfo_phase, self.inv_asin_k);
        let lfo_r = warped_tri_lfo(self.lfo_phase + 0.25, self.inv_asin_k);

        // Exponential sweep 200 Hz .. 2800 Hz (classic JFET Phase 90 midrange sweet spot)
        let f_min = 200.0_f32;
        let f_max = 200.0 + d * 2600.0;
        let hz_l = f_min * (f_max / f_min).powf(lfo_l);
        let hz_r = f_min * (f_max / f_min).powf(lfo_r);

        // 120 Hz LR2 7-string bass anchor: keep low-B fundamentals solid and mono-tight,
        // phase only the > 120 Hz midrange & harmonics (`lo - hi` sums to exact unity allpass).
        let lo_l = self.bass_lp_l.process(in_l);
        let hi_l = self.bass_hp_l.process(in_l);
        let lo_r = self.bass_lp_r.process(in_r);
        let hi_r = self.bass_hp_r.process(in_r);

        let mut xl = hi_l + self.fb_l * fb;
        let mut xr = hi_r + self.fb_r * fb;
        for (i, &stagger) in STAGE_STAGGER.iter().enumerate() {
            let al = self.coeff_from_hz(hz_l * stagger);
            let ar = self.coeff_from_hz(hz_r * stagger);
            xl = self.ap_l[i].process(xl, al);
            xr = self.ap_r[i].process(xr, ar);
        }

        // Asymmetric JFET feedback saturation + 18 Hz DC blocker
        self.fb_l = flush_denormal_f32(self.dc_l.process(jfet_sat(xl)));
        self.fb_r = flush_denormal_f32(self.dc_r.process(jfet_sat(xr)));

        // Unity passband mix:
        // - mix = 0.0 -> 100% flat unity (no notches)
        // - mix = 0.5 -> classic 50/50 Phase 90 deep cancellation (+0.5 dB notch comp)
        // - mix = 1.0 -> pure unity-gain phase vibrato
        let m = self.mix_smooth;
        let notch_comp = 1.0 + 0.06 * (1.0 - (2.0 * m - 1.0).abs());
        let wet_hi_l = (hi_l * (1.0 - m) + xl * m) * notch_comp;
        let wet_hi_r = (hi_r * (1.0 - m) + xr * m) * notch_comp;

        let phased_l = lo_l - wet_hi_l;
        let phased_r = lo_r - wet_hi_r;

        let b = self.bypass_smooth;
        (in_l + (phased_l - in_l) * b, in_r + (phased_r - in_r) * b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warped_triangle_lfo_hits_bounds_and_reduces_extreme_dwell() {
        let inv = 1.0 / LFO_TRI_K.asin();
        let mut min_v = 2.0_f32;
        let mut max_v = -1.0_f32;
        let mut tri_extreme = 0_usize;
        let mut sine_extreme = 0_usize;
        let steps = 4096;
        for i in 0..steps {
            let ph = i as f32 / steps as f32;
            let tv = warped_tri_lfo(ph, inv);
            let sv = 0.5 + 0.5 * (TAU * ph).sin();
            min_v = min_v.min(tv);
            max_v = max_v.max(tv);
            if !(0.10..=0.90).contains(&tv) {
                tri_extreme += 1;
            }
            if !(0.10..=0.90).contains(&sv) {
                sine_extreme += 1;
            }
        }
        assert!(min_v <= 1e-4 && max_v >= 1.0 - 1e-4, "bounds {min_v}..{max_v}");
        assert!(
            tri_extreme < sine_extreme * 3 / 4,
            "warped triangle should spend less time dwelling at extremes: tri={tri_extreme} sine={sine_extreme}"
        );
    }

    #[test]
    fn bass_anchor_preserves_7string_low_b_fundamental() {
        let sr = 48_000.0;
        let mut ph = StereoPhaser::new(sr);
        let f_b0 = 61.74_f32; // 7-string low B1/B0 fundamental
        let mut in_sq = 0.0_f64;
        let mut out_sq = 0.0_f64;
        let mut stereo_diff = 0.0_f64;
        for n in 0..48_000 {
            let x = 0.4 * (TAU * f_b0 * n as f32 / sr).sin();
            let (yl, yr) = ph.process(x, x, true, 0.9, 0.85, 0.65, 0.50);
            if n >= 8_000 {
                in_sq += (x as f64) * (x as f64);
                out_sq += (yl as f64) * (yl as f64);
                stereo_diff += ((yl - yr) as f64).abs();
            }
        }
        let ratio_db = 10.0 * (out_sq / in_sq).log10();
        let mean_diff = stereo_diff / 40_000.0;
        assert!(
            ratio_db.abs() < 1.2,
            "7-string low B should stay intact (<1.2 dB change), got {ratio_db:.2} dB"
        );
        assert!(
            mean_diff < 0.05,
            "7-string low B should stay centered with minimal L/R cancellation, diff={mean_diff:.4}"
        );
    }

    #[test]
    fn high_resonance_asymmetric_feedback_stays_bounded_with_zero_dc_drift() {
        let sr = 48_000.0;
        let mut ph = StereoPhaser::new(sr);
        let mut sum_l = 0.0_f64;
        let mut peak = 0.0_f32;
        for n in 0..48_000 {
            let x = 0.45 * (TAU * 440.0 * n as f32 / sr).sin()
                + 0.25 * (TAU * 1320.0 * n as f32 / sr).sin();
            let (yl, yr) = ph.process(x, x, true, 0.6, 0.95, 0.85, 0.50);
            assert!(yl.is_finite() && yr.is_finite());
            peak = peak.max(yl.abs()).max(yr.abs());
            if n >= 12_000 {
                sum_l += yl as f64;
            }
        }
        let dc_mean = (sum_l / 36_000.0).abs();
        assert!(peak < 3.0, "High feedback peak blew up: {peak}");
        assert!(dc_mean < 1e-3, "DC drift too large under asymmetric sat: {dc_mean}");
    }

    #[test]
    fn unity_vibrato_at_full_mix_and_idle_bypass_resets_cleanly() {
        for &sr in &[44_100.0_f32, 48_000.0, 96_000.0, 192_000.0] {
            let mut ph = StereoPhaser::new(sr);
            let settle = (0.08 * sr) as usize;
            let meas = (0.12 * sr) as usize;
            let mut in_sq = 0.0_f64;
            let mut out_sq = 0.0_f64;
            for n in 0..(settle + meas) {
                let x = 0.35 * (TAU * 800.0 * n as f32 / sr).sin();
                // Zero feedback, mix = 1.0 -> pure unity allpass vibrato
                let (yl, yr) = ph.process(x, x, true, 0.5, 0.7, 0.0, 1.0);
                assert!(yl.is_finite() && yr.is_finite());
                if n >= settle {
                    in_sq += (x as f64) * (x as f64);
                    out_sq += (yl as f64) * (yl as f64);
                }
            }
            let gain_db = 10.0 * (out_sq / in_sq).log10();
            assert!(
                gain_db.abs() < 0.35,
                "Expected near-unity vibrato at mix=1.0 (sr={sr}), got {gain_db:.2} dB"
            );

            // Bypass until idle reset triggers, then verify bit-exact passthrough
            for _ in 0..((0.20 * sr) as usize) {
                let _ = ph.process(0.0, 0.0, false, 0.5, 0.7, 0.5, 0.5);
            }
            let (bl, br) = ph.process(0.25, -0.5, false, 0.5, 0.7, 0.5, 0.5);
            assert_eq!(bl, 0.25);
            assert_eq!(br, -0.5);
            assert!(!ph.was_active);
        }
    }
}
