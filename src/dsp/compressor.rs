//! Studio parallel FET/optical pre-amp guitar compressor (Cali76 / Dyna Comp inspired).
//!
//! Placed post-Gate / post-Wah and pre-Boost / pre-Amp so it lifts quiet high-string sustain
//! and tapped/arpeggiated dynamics without ever pumping up pickup noise when muted.
//!
//! Key 7-string design details:
//! - **90 Hz sidechain HPF** prevents Low-B / Drop-A fundamentals from ducking high strings.
//! - **6 dB soft-knee gain computer** with `8 ms` attack (preserves pick snap) and `110 ms`
//!   musical release.
//! - **Parallel dry/wet blend (`mix`)** keeps natural pick transients intact while adding sustain.
//! - **Click-free 5 ms enable/bypass ramp** and zero-allocation real-time operation (`0%` extra
//!   CPU when bypassed and settled).

use crate::dsp::flush_denormal_f32;
use std::f32::consts::PI;

pub struct PreAmpCompressor {
    sr: f32,
    // 90 Hz 1-pole sidechain HPF state
    sc_hpf_alpha: f32,
    sc_prev_in: f32,
    sc_prev_out: f32,
    // Envelope follower state (linear amplitude)
    env: f32,
    att_coeff: f32,
    rel_coeff: f32,
    // Click-free enable/bypass ramp
    enable_smooth: f32,
    enable_alpha: f32,
}

impl PreAmpCompressor {
    pub fn new(sample_rate: f32) -> Self {
        let mut c = Self {
            sr: sample_rate.max(8000.0),
            sc_hpf_alpha: 0.99,
            sc_prev_in: 0.0,
            sc_prev_out: 0.0,
            env: 0.0,
            att_coeff: 0.99,
            rel_coeff: 0.999,
            enable_smooth: 0.0,
            enable_alpha: 0.004,
        };
        c.recompute_coeffs();
        c
    }

    pub fn set_sample_rate(&mut self, sample_rate: f32) {
        self.sr = sample_rate.max(8000.0);
        self.recompute_coeffs();
    }

    pub fn reset(&mut self) {
        self.sc_prev_in = 0.0;
        self.sc_prev_out = 0.0;
        self.env = 0.0;
    }

    fn recompute_coeffs(&mut self) {
        let sr = self.sr;
        // 90 Hz 1-pole sidechain high-pass: R*C = 1 / (2*pi*90)
        let rc = 1.0 / (2.0 * PI * 90.0);
        let dt = 1.0 / sr;
        self.sc_hpf_alpha = rc / (rc + dt);
        // 8 ms attack lets initial pick transient snap through; 110 ms smooth musical release
        self.att_coeff = (-1.0 / (0.008 * sr)).exp();
        self.rel_coeff = (-1.0 / (0.110 * sr)).exp();
        // 5 ms smooth enable/bypass transition
        self.enable_alpha = 1.0 / (0.005 * sr).max(1.0);
    }

    /// Process one mono DI sample.
    ///
    /// - `enabled`: bypass toggle (0% extra CPU once settled at 0.0)
    /// - `amount`: `0.0..=1.0` compression/sustain intensity
    /// - `mix`: `0.0..=1.0` parallel dry/wet blend
    ///
    /// Returns `(output_sample, gain_reduction_db_positive)`.
    #[inline]
    pub fn process(&mut self, input: f32, enabled: bool, amount: f32, mix: f32) -> (f32, f32) {
        let target = if enabled { 1.0 } else { 0.0 };
        if !enabled && self.enable_smooth < 1e-5 {
            self.enable_smooth = 0.0;
            self.env = flush_denormal_f32(self.env * self.rel_coeff);
            return (input, 0.0);
        }
        self.enable_smooth = flush_denormal_f32(
            self.enable_smooth + (target - self.enable_smooth) * self.enable_alpha,
        );

        // 1. 90 Hz sidechain HPF so 7-string low-B fundamentals don't over-duck high strings
        let sc = flush_denormal_f32(self.sc_hpf_alpha * (self.sc_prev_out + input - self.sc_prev_in));
        self.sc_prev_in = flush_denormal_f32(input);
        self.sc_prev_out = sc;

        // 2. Smooth peak/RMS hybrid envelope follower
        let det = sc.abs();
        let coeff = if det > self.env {
            self.att_coeff
        } else {
            self.rel_coeff
        };
        self.env = flush_denormal_f32(coeff * self.env + (1.0 - coeff) * det);

        // 3. Soft-knee gain computer in dB
        let amt = amount.clamp(0.0, 1.0);
        // Threshold sweeps -12 dBFS (subtle) down to -36 dBFS (heavy sustain)
        let thresh_db = -12.0 - amt * 24.0;
        // Ratio sweeps 2.5:1 up to 8.0:1
        let ratio = 2.5 + amt * 5.5;
        let inv_slope = 1.0 - 1.0 / ratio;
        let knee_db = 6.0_f32;
        let half_knee = 0.5 * knee_db;

        let env_db = 20.0 * self.env.max(1e-5).log10();
        let over_db = env_db - thresh_db;
        let gr_db = if over_db <= -half_knee {
            0.0
        } else if over_db >= half_knee {
            over_db * inv_slope
        } else {
            let x = over_db + half_knee;
            (x * x) / (2.0 * knee_db) * inv_slope
        };

        // 4. Auto loudness-matched makeup gain:
        //    calibrated around a -18 dBFS nominal DI level so engaging COMP stays level-matched
        //    on chords while lifting quiet -30 dBFS high-string sustain smoothly.
        let nominal_over = (-18.0 - thresh_db).max(0.0);
        let makeup_db = (nominal_over * inv_slope * 0.85 + amt * 3.5).min(16.0);
        let gain_lin = 10.0_f32.powf((makeup_db - gr_db) / 20.0);
        let wet = input * gain_lin;

        // 5. Parallel dry/wet blend + click-free bypass crossfade
        let m = mix.clamp(0.0, 1.0) * self.enable_smooth;
        let out = input * (1.0 - m) + wet * m;
        (out, gr_db * self.enable_smooth)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rms(xs: &[f32]) -> f32 {
        let s: f64 = xs.iter().map(|&x| (x as f64) * (x as f64)).sum();
        (s / xs.len().max(1) as f64).sqrt() as f32
    }

    #[test]
    fn bypass_is_bit_exact_and_zero_gr() {
        let mut comp = PreAmpCompressor::new(48_000.0);
        for i in 0..512 {
            let x = 0.3 * (2.0 * PI * 330.0 * i as f32 / 48_000.0).sin();
            let (y, gr) = comp.process(x, false, 0.7, 0.8);
            assert_eq!(y, x);
            assert_eq!(gr, 0.0);
        }
    }

    #[test]
    fn lifts_quiet_high_string_sustain_and_compresses_dynamic_range() {
        let sr = 48_000.0_f32;
        let mut comp = PreAmpCompressor::new(sr);

        // Quiet -30 dBFS high-E note (329.63 Hz)
        let quiet_amp = 10.0_f32.powf(-30.0 / 20.0);
        let mut quiet_out = Vec::new();
        for i in 0..12_000 {
            let x = quiet_amp * (2.0 * PI * 329.63 * i as f32 / sr).sin();
            let (y, _) = comp.process(x, true, 0.65, 1.0);
            if i >= 4000 {
                quiet_out.push(y);
            }
        }

        // Loud -6 dBFS chord note (329.63 Hz)
        comp.reset();
        let loud_amp = 10.0_f32.powf(-6.0 / 20.0);
        let mut loud_out = Vec::new();
        let mut max_gr = 0.0_f32;
        for i in 0..12_000 {
            let x = loud_amp * (2.0 * PI * 329.63 * i as f32 / sr).sin();
            let (y, gr) = comp.process(x, true, 0.65, 1.0);
            max_gr = max_gr.max(gr);
            if i >= 4000 {
                loud_out.push(y);
            }
        }

        let in_ratio_db = 24.0_f32; // -6 minus -30
        let out_ratio_db = 20.0 * (rms(&loud_out) / rms(&quiet_out)).log10();
        let quiet_boost_db = 20.0 * (rms(&quiet_out) / (quiet_amp * std::f32::consts::FRAC_1_SQRT_2)).log10();

        assert!(
            quiet_boost_db > 5.0,
            "expected >5 dB lift on -30 dBFS high-string sustain, got {quiet_boost_db:.2} dB"
        );
        assert!(
            out_ratio_db < in_ratio_db - 8.0,
            "expected >=8 dB dynamic range compression, got {out_ratio_db:.2} dB vs {in_ratio_db:.1} dB"
        );
        assert!(max_gr > 8.0, "expected >8 dB GR on -6 dBFS signal, got {max_gr:.2} dB");
    }

    #[test]
    fn sidechain_hpf_reduces_low_b_pumping_compared_to_mid_notes() {
        let sr = 48_000.0_f32;
        let run_gr = |freq: f32| -> f32 {
            let mut c = PreAmpCompressor::new(sr);
            let mut last_gr = 0.0;
            for i in 0..12_000 {
                let x = 0.35 * (2.0 * PI * freq * i as f32 / sr).sin();
                let (_, gr) = c.process(x, true, 0.6, 1.0);
                last_gr = gr;
            }
            last_gr
        };
        let gr_low_b = run_gr(61.74);
        let gr_high_e = run_gr(329.63);
        assert!(
            gr_low_b < gr_high_e - 1.5,
            "90 Hz sidechain HPF should trigger less GR on 61.7 Hz Low B ({gr_low_b:.2} dB) than 330 Hz ({gr_high_e:.2} dB)"
        );
    }
}
