//! Pre-amp CryBaby GCB95 / Fasel-Inductor / Morley Bad Horsie Wah with Auto-Engage.
//!
//! Runs directly before the compressor, OD boost, and preamp so its asymmetric
//! resonant vocal peak drives tube saturation into expressive, chewy lead sweeps.
//!
//! DSP architecture:
//! - **Asymmetric vocal RLC transfer shape**: a zero-delay-feedback (TPT) resonant
//!   2nd-order High-Pass followed by a tracking TPT 1-pole Low-Pass models the real
//!   CryBaby GCB95 / Vox V847 topology — rolling off sub-peak bass steeply
//!   (`~12 dB/oct`, keeping 7-string lows tight without flat full-range dry mud)
//!   while letting upper harmonics breathe naturally above the peak (`~6 dB/oct`).
//! - **CryBaby vocal Q bloom**: resonance peaks naturally in the expressive vocal
//!   midrange (`~650–1400 Hz`, mid-pedal sweep) and softens gently at extreme heel
//!   (warm, woody) and extreme toe (biting, never ice-picky).
//! - **Fasel inductor + Q1 transistor warmth**: subtle asymmetric C2-smooth
//!   saturation yields musical 2nd-harmonic chewiness when pushed by hot 7-string
//!   humbuckers, followed by an `18 Hz` DC-blocking HPF so zero DC reaches the amp.
//! - **Auto-Engage (Morley Bad Horsie feel)**: rocking `pedal_pos > 4%` engages
//!   cleanly over `15 ms`; resting at heel-down (`< 3%`) for `220 ms` auto-bypasses
//!   with zero clicks (no toe switch needed).

use crate::dsp::svf::{OnePoleHp, SvfMode, TptSvf};
use crate::dsp::{flush_denormal_f32, flush_denormal_f64};
use std::f64::consts::PI;

const HEEL_HZ: f32 = 365.0;
const TOE_HZ: f32 = 2200.0;
const DC_BLOCK_HZ: f64 = 18.0;

/// Zero-delay feedback (TPT / bilinear) 1-pole low-pass filter in `f64`.
///
/// Pre-warped via `tan(pi * fc / sr)` so the `-3 dB` cutoff is exact across
/// `44.1 / 48 / 96 / 192 kHz` and stays completely click-free under rapid sweeps.
#[derive(Debug, Clone)]
struct TptOnePoleLp {
    sr: f64,
    g_coeff: f64,
    state: f64,
}

impl TptOnePoleLp {
    fn new(sample_rate: f64, cutoff_hz: f64) -> Self {
        let mut lp = Self {
            sr: sample_rate.max(8000.0),
            g_coeff: 0.5,
            state: 0.0,
        };
        lp.set_cutoff(cutoff_hz);
        lp
    }

    fn set_sample_rate(&mut self, sample_rate: f64, cutoff_hz: f64) {
        self.sr = sample_rate.max(8000.0);
        self.set_cutoff(cutoff_hz);
    }

    #[inline(always)]
    fn set_cutoff(&mut self, cutoff_hz: f64) {
        let fc = cutoff_hz.clamp(20.0, self.sr * 0.45);
        let g = (PI * fc / self.sr).tan();
        self.g_coeff = g / (1.0 + g);
    }

    fn reset(&mut self) {
        self.state = 0.0;
    }

    #[inline(always)]
    fn process(&mut self, input: f32) -> f32 {
        let x = input as f64;
        let v = (x - self.state) * self.g_coeff;
        let y = v + self.state;
        self.state = flush_denormal_f64(y + v);
        y as f32
    }
}

/// Subtle asymmetric Fasel-inductor + Q1 transistor saturator.
///
/// Unity small-signal gain at `x = 0` (`f(0) = 0`, `f'(0) = 1`), C2-continuous
/// everywhere, with gentle 2nd-harmonic warmth when driven by hot 7-string pickups.
#[inline(always)]
fn fasel_saturate(x: f32) -> f32 {
    const DRIVE: f32 = 0.55;
    const BIAS: f32 = 0.18;
    const KP: f32 = 1.25;
    const KN: f32 = 0.85;

    #[inline(always)]
    fn shape(v: f32) -> f32 {
        let k = if v >= 0.0 { KP } else { KN };
        v / (1.0 + k * v * v).sqrt()
    }

    // Precomputed constants for BIAS = 0.18, KP = 1.25:
    // y0 = BIAS / sqrt(1 + KP * BIAS^2)
    // inv_norm = 1 / (DRIVE * (1 + KP * BIAS^2)^(-1.5))
    let base = 1.0 + KP * BIAS * BIAS;
    let base_sqrt = base.sqrt();
    let y0 = BIAS / base_sqrt;
    let inv_norm = (base * base_sqrt) / DRIVE;

    let v = x * DRIVE + BIAS;
    (shape(v) - y0) * inv_norm
}

#[derive(Debug, Clone)]
pub struct InductorWah {
    sr: f32,
    res_hp: TptSvf,
    air_lp: TptOnePoleLp,
    dc_block: OnePoleHp,
    pos_alpha: f32,
    bypass_ramp: f32,
    release_samples: u32,
    smooth_pos: f32,
    bypass_mix: f32,
    auto_active: bool,
    was_active: bool,
    heel_timer_samples: u32,
    last_freq: f32,
    last_q: f32,
}

impl InductorWah {
    pub fn new(sample_rate: f32) -> Self {
        let sr = sample_rate.max(8000.0);
        let mut wah = Self {
            sr,
            res_hp: TptSvf::new(sr as f64, SvfMode::HighPass, 896.0, 4.3, 0.0),
            air_lp: TptOnePoleLp::new(sr as f64, 1763.0),
            dc_block: OnePoleHp::new(sr as f64, DC_BLOCK_HZ),
            pos_alpha: 0.0,
            bypass_ramp: 0.0,
            release_samples: 0,
            smooth_pos: 0.0,
            bypass_mix: 0.0,
            auto_active: false,
            was_active: false,
            heel_timer_samples: 0,
            last_freq: -1.0,
            last_q: -1.0,
        };
        wah.recompute_sr_coeffs();
        wah
    }

    pub fn set_sample_rate(&mut self, sample_rate: f32) {
        self.sr = sample_rate.max(8000.0);
        self.res_hp.set_sample_rate(self.sr as f64);
        self.air_lp.set_sample_rate(self.sr as f64, 1763.0);
        self.dc_block.set_cutoff(self.sr as f64, DC_BLOCK_HZ);
        self.recompute_sr_coeffs();
        self.last_freq = -1.0;
        self.last_q = -1.0;
    }

    pub fn reset(&mut self) {
        self.res_hp.reset();
        self.air_lp.reset();
        self.dc_block.reset();
        self.smooth_pos = 0.0;
        self.bypass_mix = 0.0;
        self.auto_active = false;
        self.was_active = false;
        self.heel_timer_samples = 0;
        self.last_freq = -1.0;
        self.last_q = -1.0;
    }

    fn recompute_sr_coeffs(&mut self) {
        // SR-invariant 7 ms pedal smoother eliminates zipper steps on 7-bit MIDI CC sweeps
        // across 44.1 / 48 / 96 / 192 kHz.
        self.pos_alpha = 1.0 - (-1.0 / (0.007 * self.sr)).exp();
        // Click-free 15 ms engage/bypass crossfade ramp.
        self.bypass_ramp = 1.0 / (0.015 * self.sr).max(1.0);
        // Morley Bad Horsie 220 ms heel-down auto-bypass delay.
        self.release_samples = (0.220 * self.sr).round().max(1.0) as u32;
    }

    /// Map smoothed pedal position (`0..=1`) and resonance (`0..=1`) to `(freq_hz, q)`.
    #[inline(always)]
    fn compute_freq_q(smooth_pos: f32, resonance: f32) -> (f32, f32) {
        // Authentic exponential CryBaby pot taper: 365 Hz (heel) -> 896 Hz (mid) -> 2200 Hz (toe)
        let freq = HEEL_HZ * (TOE_HZ / HEEL_HZ).powf(smooth_pos);

        // CryBaby vocal Q bloom: peaks in the expressive vocal midrange (~650–1400 Hz)
        // and softens gently at extreme heel (warm, not muddy) and extreme toe (biting, not harsh).
        let q_base = 2.4 + resonance * 3.8;
        let mid_dist = (smooth_pos - 0.50) * (1.0 / 0.36);
        let vocal_bloom = (-0.5 * mid_dist * mid_dist).exp();
        let toe_tame = 1.0 - 0.08 * smooth_pos;
        let q_contour = (0.76 + 0.38 * vocal_bloom) * toe_tame;
        let q = (q_base * q_contour).clamp(1.8, 7.5);
        (freq, q)
    }

    /// Process one pre-amp sample.
    ///
    /// - `enabled`: manual engage switch (great for cocked-wah rhythm/lead tones)
    /// - `auto_engage`: when true, rocking `pedal_pos > 0.04` automatically engages wah
    ///   and returning `< 0.03` for 220 ms auto-bypasses it
    /// - `pedal_pos`: `0.0` (heel) .. `1.0` (toe)
    /// - `resonance`: `0.0..=1.0` (maps to musical inductor Q `2.4..6.2` with vocal bloom)
    #[inline(always)]
    pub fn process(
        &mut self,
        input: f32,
        enabled: bool,
        auto_engage: bool,
        pedal_pos: f32,
        resonance: f32,
    ) -> (f32, bool) {
        let pos = if pedal_pos.is_finite() {
            pedal_pos.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let res = if resonance.is_finite() {
            resonance.clamp(0.0, 1.0)
        } else {
            0.5
        };

        // Auto-engage state machine (Morley Bad Horsie feel)
        if auto_engage {
            if pos > 0.04 {
                self.auto_active = true;
                self.heel_timer_samples = 0;
            } else if pos < 0.03 && self.auto_active {
                self.heel_timer_samples = self.heel_timer_samples.saturating_add(1);
                if self.heel_timer_samples >= self.release_samples {
                    self.auto_active = false;
                    self.heel_timer_samples = 0;
                }
            }
        } else {
            self.auto_active = false;
            self.heel_timer_samples = 0;
        }

        let active = enabled || self.auto_active;
        let target = if active { 1.0 } else { 0.0 };
        if self.bypass_mix < target {
            self.bypass_mix = flush_denormal_f32((self.bypass_mix + self.bypass_ramp).min(target));
        } else if self.bypass_mix > target {
            self.bypass_mix = flush_denormal_f32((self.bypass_mix - self.bypass_ramp).max(target));
        }

        // SR-invariant 7 ms pedal smoother prevents zipper stepping on fast MIDI CC sweeps
        self.smooth_pos =
            flush_denormal_f32(self.smooth_pos + (pos - self.smooth_pos) * self.pos_alpha);

        if !active && self.bypass_mix <= 1e-5 {
            self.bypass_mix = 0.0;
            if self.was_active {
                self.res_hp.reset();
                self.air_lp.reset();
                self.dc_block.reset();
                self.was_active = false;
            }
            return (input, false);
        }
        self.was_active = true;

        let (freq, q) = Self::compute_freq_q(self.smooth_pos, res);

        // Update filter coefficients smoothly every sample while moving; skip trig when stationary.
        if (freq - self.last_freq).abs() > 0.05 || (q - self.last_q).abs() > 0.002 {
            self.res_hp
                .set_params(SvfMode::HighPass, freq as f64, q as f64, 0.0);
            // Tracking upper-harmonic roll-off (~6 dB/oct above peak) lets pick attack and
            // vocal harmonics breathe while keeping heel warm and toe free of fizzy harshness.
            let air_cutoff = (1.8 * freq as f64 + 150.0).min(self.sr as f64 * 0.42);
            self.air_lp.set_cutoff(air_cutoff);
            self.last_freq = freq;
            self.last_q = q;
        }

        // 1. Asymmetric resonant RLC core (~12 dB/oct steep low-cut below peak)
        let res_out = self.res_hp.process(input);

        // 2. Musical lead level staging: keeps broadband energy around unity with a vocal
        //    +7..+11 dB resonant push into the OD/preamp without clipping out on high Q.
        let level_comp = 0.68 * (4.2 / q).powf(0.35);
        let driven = res_out * level_comp;

        // 3. Subtle asymmetric Fasel-inductor + Q1 transistor saturation (2nd-harmonic chew)
        let ind = fasel_saturate(driven);

        // 4. Tracking upper-harmonic smoothing + 18 Hz DC blocker (zero DC offset into amp)
        let air = self.air_lp.process(ind);
        let wet = self.dc_block.process(air);

        let out = input * (1.0 - self.bypass_mix) + wet * self.bypass_mix;
        (out, active)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::PI as PI_F32;

    fn measure_gain_db(
        sr: f32,
        pedal_pos: f32,
        resonance: f32,
        test_hz: f32,
        amp: f32,
    ) -> f32 {
        let mut wah = InductorWah::new(sr);
        let settle = (0.12 * sr) as usize;
        let window = (0.08 * sr) as usize;
        let mut sq = 0.0_f64;

        for n in 0..(settle + window) {
            let x = amp * (2.0 * PI_F32 * test_hz * n as f32 / sr).sin();
            let (y, act) = wah.process(x, true, false, pedal_pos, resonance);
            assert!(act);
            assert!(y.is_finite());
            if n >= settle {
                sq += (y as f64) * (y as f64);
            }
        }
        let rms_out = (sq / window as f64).sqrt();
        let rms_in = (amp as f64) / std::f64::consts::SQRT_2;
        (20.0 * (rms_out / rms_in.max(1e-12)).log10()) as f32
    }

    fn find_peak_hz(sr: f32, pedal_pos: f32, resonance: f32, f_min: f32, f_max: f32) -> f32 {
        let steps = 48;
        let ratio = f_max / f_min;
        let mut best_hz = f_min;
        let mut best_db = f32::NEG_INFINITY;
        for i in 0..=steps {
            let frac = i as f32 / steps as f32;
            let hz = f_min * ratio.powf(frac);
            let db = measure_gain_db(sr, pedal_pos, resonance, hz, 0.02);
            if db > best_db {
                best_db = db;
                best_hz = hz;
            }
        }
        best_hz
    }

    #[test]
    fn asymmetric_vocal_slope_is_steeper_below_peak_than_above() {
        let sr = 48_000.0;
        let res = 0.55;

        for &(pos, expected_peak_approx) in &[(0.0, 365.0_f32), (0.5, 896.0), (1.0, 2200.0)] {
            let peak_db = measure_gain_db(sr, pos, res, expected_peak_approx, 0.02);
            let below_1oct_db = measure_gain_db(sr, pos, res, expected_peak_approx * 0.5, 0.02);
            let below_2oct_db = measure_gain_db(sr, pos, res, expected_peak_approx * 0.25, 0.02);
            let above_1oct_db = measure_gain_db(sr, pos, res, expected_peak_approx * 2.0, 0.02);
            let above_2oct_db = measure_gain_db(sr, pos, res, expected_peak_approx * 4.0, 0.02);

            let atten_below_1oct = peak_db - below_1oct_db;
            let atten_above_1oct = peak_db - above_1oct_db;
            let atten_below_2oct = peak_db - below_2oct_db;
            let atten_above_2oct = peak_db - above_2oct_db;

            // Real CryBaby: significantly steeper roll-off below the resonant peak than above it
            assert!(
                atten_below_1oct > atten_above_1oct + 6.0,
                "pos={pos}: expected steeper bass cut than treble cut at +/-1 oct \
                 (below=-{atten_below_1oct:.1} dB, above=-{atten_above_1oct:.1} dB)"
            );
            assert!(
                atten_below_2oct > atten_above_2oct + 12.0,
                "pos={pos}: expected steeper bass cut at +/-2 oct \
                 (below=-{atten_below_2oct:.1} dB, above=-{atten_above_2oct:.1} dB)"
            );

            // Below peak: ~12 dB/oct rolloff from -1 oct to -2 oct (no flat full-range dry bleed!)
            let low_slope_db_per_oct = below_1oct_db - below_2oct_db;
            assert!(
                low_slope_db_per_oct > 11.0,
                "pos={pos}: low-side slope too shallow ({low_slope_db_per_oct:.1} dB/oct)"
            );

            // Musical lead peak boost (+5..+12 dB) without blowing out amp headroom
            assert!(
                (5.0..=12.5).contains(&peak_db),
                "pos={pos}: unexpected peak boost {peak_db:.1} dB"
            );
        }
    }

    #[test]
    fn vocal_q_bloom_peaks_in_midrange_and_softens_at_heel_and_toe() {
        let (f_heel, q_heel) = InductorWah::compute_freq_q(0.0, 0.5);
        let (f_mid, q_mid) = InductorWah::compute_freq_q(0.5, 0.5);
        let (f_toe, q_toe) = InductorWah::compute_freq_q(1.0, 0.5);

        assert!((340.0..=420.0).contains(&f_heel), "heel freq={f_heel}");
        assert!((850.0..=1100.0).contains(&f_mid), "mid freq={f_mid}");
        assert!((2000.0..=2300.0).contains(&f_toe), "toe freq={f_toe}");

        assert!(
            q_mid > q_heel * 1.15 && q_mid > q_toe * 1.20,
            "expected mid vocal Q bloom: heel={q_heel:.2}, mid={q_mid:.2}, toe={q_toe:.2}"
        );
    }

    #[test]
    fn resonant_sweep_and_midi_cc_sweeps_are_clean_across_sample_rates() {
        for &sr in &[44_100.0_f32, 48_000.0, 96_000.0, 192_000.0] {
            // Verify measured resonant peak frequencies at heel -> mid -> toe
            let pk_heel = find_peak_hz(sr, 0.0, 0.55, 240.0, 560.0);
            let pk_mid = find_peak_hz(sr, 0.5, 0.55, 620.0, 1350.0);
            let pk_toe = find_peak_hz(sr, 1.0, 0.55, 1500.0, 2900.0);

            assert!(
                (340.0..=420.0).contains(&pk_heel),
                "sr={sr}: heel peak {pk_heel:.1} Hz out of 340..420 Hz"
            );
            assert!(
                (850.0..=1100.0).contains(&pk_mid),
                "sr={sr}: mid peak {pk_mid:.1} Hz out of 850..1100 Hz"
            );
            assert!(
                (2000.0..=2300.0).contains(&pk_toe),
                "sr={sr}: toe peak {pk_toe:.1} Hz out of 2000..2300 Hz"
            );

            // Fast 7-bit FCB1010 MIDI CC sweep (0 -> 127 -> 0) over 0.35 s: zero NaNs or clicks
            let mut wah = InductorWah::new(sr);
            let total = (0.35 * sr) as usize;
            let mut prev_y = 0.0_f32;
            let mut max_step = 0.0_f32;

            for n in 0..total {
                let frac = n as f32 / total as f32;
                let tri = if frac < 0.5 {
                    frac * 2.0
                } else {
                    (1.0 - frac) * 2.0
                };
                // Quantize to 7-bit MIDI CC steps (0..=127)
                let cc_pos = (tri * 127.0).round() / 127.0;
                // Guitar-like multi-harmonic test tone
                let t = n as f32 / sr;
                let x = 0.22 * (2.0 * PI_F32 * 220.0 * t).sin()
                    + 0.14 * (2.0 * PI_F32 * 660.0 * t).sin()
                    + 0.10 * (2.0 * PI_F32 * 1320.0 * t).sin();
                let (y, _) = wah.process(x, false, true, cc_pos, 0.6);
                assert!(y.is_finite(), "sr={sr}: non-finite output at sample {n}");
                assert!(!y.is_subnormal(), "sr={sr}: subnormal output at sample {n}");
                if n > 0 {
                    max_step = max_step.max((y - prev_y).abs());
                }
                prev_y = y;
            }
            // No click spikes during rapid 7-bit MIDI CC sweeps
            let step_limit = 0.35 * (48_000.0 / sr).clamp(0.25, 1.25);
            assert!(
                max_step < step_limit,
                "sr={sr}: zipper/click spike detected (max_step={max_step:.4}, limit={step_limit:.4})"
            );
        }
    }

    #[test]
    fn fasel_saturation_adds_even_harmonics_with_zero_dc_offset() {
        let sr = 48_000.0_f32;
        let mut wah = InductorWah::new(sr);
        // 900 Hz over 4800 samples = exact 90 cycles (zero DFT / mean spectral leakage)
        let f0 = 900.0_f32;
        let settle = (0.30 * sr) as usize;
        let window = 4800_usize;

        let mut dc_sum = 0.0_f64;
        let mut h1_re = 0.0_f64;
        let mut h1_im = 0.0_f64;
        let mut h2_re = 0.0_f64;
        let mut h2_im = 0.0_f64;

        for n in 0..(settle + window) {
            let phase = 2.0 * std::f64::consts::PI * (f0 as f64) * (n as f64) / (sr as f64);
            // Hot 7-string humbucker amplitude driving the inductor core
            let x = 0.55 * (phase.sin() as f32);
            let (y, _) = wah.process(x, true, false, 0.5, 0.65);
            assert!(y.is_finite());
            if n >= settle {
                let yd = y as f64;
                dc_sum += yd;
                h1_re += yd * phase.cos();
                h1_im += yd * phase.sin();
                h2_re += yd * (2.0 * phase).cos();
                h2_im += yd * (2.0 * phase).sin();
            }
        }

        let dc_offset = (dc_sum / window as f64).abs();
        let h1_mag = (h1_re * h1_re + h1_im * h1_im).sqrt();
        let h2_mag = (h2_re * h2_re + h2_im * h2_im).sqrt();
        let h2_ratio_db = 20.0 * (h2_mag / h1_mag.max(1e-12)).log10();

        assert!(
            dc_offset < 1e-4,
            "DC blocker failed to eliminate asymmetric DC offset: {dc_offset:.6}"
        );
        assert!(
            h2_ratio_db > -40.0 && h2_ratio_db < -12.0,
            "expected subtle musical 2nd-harmonic Fasel warmth (-40..-12 dBc), got {h2_ratio_db:.1} dBc"
        );
    }

    #[test]
    fn auto_engage_activates_above_4_percent_and_bypasses_after_220ms_heel_down() {
        for &sr in &[44_100.0_f32, 48_000.0, 96_000.0, 192_000.0] {
            let mut wah = InductorWah::new(sr);

            // At heel (<= 4%), stays bypassed with exact dry passthrough
            for _ in 0..256 {
                let (y, act) = wah.process(0.37, false, true, 0.035, 0.5);
                assert!(!act, "sr={sr}: should not engage in deadband <= 4%");
                assert!((y - 0.37).abs() < 1e-6);
            }

            // Rocking > 4% engages immediately and ramps wet mix in over 15 ms
            let (_, act0) = wah.process(0.25, false, true, 0.05, 0.5);
            assert!(act0, "sr={sr}: failed to auto-engage above 4%");

            let engage_samples = (0.020 * sr) as usize;
            for n in 0..engage_samples {
                let x = 0.25 * (2.0 * PI_F32 * 900.0 * n as f32 / sr).sin();
                let (y, act) = wah.process(x, false, true, 0.5, 0.5);
                assert!(act);
                assert!(y.is_finite());
            }
            assert!(
                (wah.bypass_mix - 1.0).abs() < 1e-5,
                "sr={sr}: bypass_mix did not reach 1.0 after 20 ms ({})",
                wah.bypass_mix
            );

            // Returning to heel (< 3%) holds active through 200 ms, then auto-bypasses at 220 ms
            let hold_samples = (0.200 * sr) as usize;
            for _ in 0..hold_samples {
                let (_, act) = wah.process(0.1, false, true, 0.02, 0.5);
                assert!(act, "sr={sr}: auto-bypassed too early (< 200 ms)");
            }

            let extra_samples = (0.025 * sr) as usize;
            let mut disengaged = false;
            for _ in 0..extra_samples {
                let (_, act) = wah.process(0.1, false, true, 0.02, 0.5);
                if !act {
                    disengaged = true;
                    break;
                }
            }
            assert!(disengaged, "sr={sr}: failed to auto-bypass after 220 ms");

            // After the 15 ms fade-out, output returns cleanly to exact dry passthrough
            let fade_samples = (0.020 * sr) as usize;
            for _ in 0..fade_samples {
                let _ = wah.process(0.0, false, true, 0.0, 0.5);
            }
            let (y_dry, act_dry) = wah.process(0.42, false, true, 0.0, 0.5);
            assert!(!act_dry);
            assert!(
                (y_dry - 0.42).abs() < 1e-6,
                "sr={sr}: bypass dry passthrough mismatch ({y_dry})"
            );
        }
    }

    #[test]
    fn denormals_flush_cleanly_to_zero() {
        let sr = 48_000.0;
        let mut wah = InductorWah::new(sr);
        let _ = wah.process(1e-18, true, false, 0.5, 0.6);

        for _ in 0..20_000 {
            let (y, _) = wah.process(0.0, true, false, 0.0, 0.6);
            assert!(y.is_finite());
            assert!(!y.is_subnormal(), "subnormal output emitted: {y:e}");
        }
        assert_eq!(wah.smooth_pos, 0.0);
        assert_eq!(wah.air_lp.state, 0.0);
    }
}
