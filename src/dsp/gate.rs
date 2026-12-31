//! Fast DI-sidechained noise gate tuned for both tight 7-string palm mutes and
//! transparent clean/acoustic ringing decays.
//!
//! Uses a band-limited detector (80–3500 Hz, ignoring sub-50 Hz rumble and
//! above-4 kHz hiss) with 4 dB hysteresis, ultra-fast 0.5 ms pick-attack opening,
//! 14 ms hold time, and a 2-zone downward-expander + hard-clamp release curve
//! (smooth quadratic expansion from `close_thresh` down to `-12 dB` below
//! `close_thresh`, clamping to exact `0.0` silence below the floor).
//!
//! All per-sample transcendental math (`exp` / `powf`) is eliminated by
//! precomputing sample-rate coefficients and caching threshold/release updates.

use crate::dsp::flush_denormal_f32;
use crate::dsp::svf::{SvfMode, TptSvf};

const DET_ATTACK_SEC: f32 = 0.0003;
const DET_RELEASE_SEC: f32 = 0.025;
const GATE_ATTACK_SEC: f32 = 0.0005;
const HOLD_SEC: f32 = 0.014;
const BYPASS_TAU_SEC: f32 = 0.002;
const HYSTERESIS_RATIO: f32 = 0.631; // -4 dB
const FLOOR_RATIO: f32 = 0.25; // -12 dB below close_thresh
const THRESH_CACHE_EPS_DB: f32 = 0.01;
const RELEASE_CACHE_EPS_MS: f32 = 0.05;

#[derive(Debug, Clone)]
pub struct NoiseGate {
    sample_rate: f32,
    detector_hp: TptSvf,
    detector_lp: TptSvf,
    env: f32,
    gain: f32,
    is_open: bool,
    hold_samples_left: u32,
    // Precomputed sample-rate-dependent coefficients
    det_attack: f32,
    det_release: f32,
    gate_attack: f32,
    hold_samples: u32,
    bypass_alpha: f32,
    // Cached parameter-dependent thresholds & release coefficient
    cached_thresh_db: f32,
    open_thresh: f32,
    close_thresh: f32,
    floor_thresh: f32,
    inv_expander_span: f32,
    cached_release_ms: f32,
    gate_release: f32,
}

impl NoiseGate {
    pub fn new(sample_rate: f32) -> Self {
        let sr = sample_rate.max(8000.0);
        let default_open = 1e-3_f32;
        let default_close = default_open * HYSTERESIS_RATIO;
        let default_floor = default_close * FLOOR_RATIO;
        let mut gate = Self {
            sample_rate: sr,
            detector_hp: TptSvf::new(sr as f64, SvfMode::HighPass, 80.0, 0.707, 0.0),
            detector_lp: TptSvf::new(sr as f64, SvfMode::LowPass, 3500.0, 0.707, 0.0),
            env: 0.0,
            gain: 0.0,
            is_open: false,
            hold_samples_left: 0,
            det_attack: 0.0,
            det_release: 0.0,
            gate_attack: 0.0,
            hold_samples: 0,
            bypass_alpha: 0.0,
            cached_thresh_db: f32::NEG_INFINITY,
            open_thresh: default_open,
            close_thresh: default_close,
            floor_thresh: default_floor,
            inv_expander_span: 1.0 / (default_close - default_floor),
            cached_release_ms: f32::NEG_INFINITY,
            gate_release: (-1.0 / (0.050 * sr)).exp(),
        };
        gate.recompute_sr_coeffs();
        gate
    }

    #[inline]
    fn recompute_sr_coeffs(&mut self) {
        let sr = self.sample_rate;
        self.det_attack = (-1.0 / (DET_ATTACK_SEC * sr)).exp();
        self.det_release = (-1.0 / (DET_RELEASE_SEC * sr)).exp();
        self.gate_attack = (-1.0 / (GATE_ATTACK_SEC * sr)).exp();
        self.hold_samples = (HOLD_SEC * sr) as u32;
        self.bypass_alpha = 1.0 - (-1.0 / (BYPASS_TAU_SEC * sr)).exp();
    }

    pub fn set_sample_rate(&mut self, sample_rate: f32) {
        self.sample_rate = sample_rate.max(8000.0);
        self.detector_hp.set_sample_rate(self.sample_rate as f64);
        self.detector_lp.set_sample_rate(self.sample_rate as f64);
        self.recompute_sr_coeffs();
        self.hold_samples_left = self.hold_samples_left.min(self.hold_samples);
        if self.cached_release_ms.is_finite() {
            let rel_sec = self.cached_release_ms * 0.001;
            self.gate_release = (-1.0 / (rel_sec * self.sample_rate)).exp();
        } else {
            self.gate_release = (-1.0 / (0.050 * self.sample_rate)).exp();
        }
    }

    pub fn reset(&mut self) {
        self.detector_hp.reset();
        self.detector_lp.reset();
        self.env = 0.0;
        self.gain = 0.0;
        self.is_open = false;
        self.hold_samples_left = 0;
    }

    /// Process a single sample.
    ///
    /// - `threshold_db`: Threshold in dBFS (below -79.5 dB bypasses gate cleanly).
    /// - `release_ms`: Release time in milliseconds (15..300 ms, clamped to 10..350 ms).
    ///
    /// Returns `(gated_sample, current_gain_linear)`.
    #[inline(always)]
    pub fn process(&mut self, input: f32, threshold_db: f32, release_ms: f32) -> (f32, f32) {
        // Bypass smoothly with SR-scaled ramp when knob is all the way down
        if threshold_db <= -79.5 {
            self.gain = flush_denormal_f32(self.gain + (1.0 - self.gain) * self.bypass_alpha);
            return (input * self.gain, self.gain);
        }

        // Refresh cached threshold coefficients only when threshold_db moves > 0.01 dB
        if threshold_db.is_finite() && (threshold_db - self.cached_thresh_db).abs() > THRESH_CACHE_EPS_DB {
            self.cached_thresh_db = threshold_db;
            self.open_thresh = 10.0_f32.powf(threshold_db / 20.0);
            self.close_thresh = self.open_thresh * HYSTERESIS_RATIO;
            self.floor_thresh = self.close_thresh * FLOOR_RATIO;
            let span = self.close_thresh - self.floor_thresh;
            self.inv_expander_span = if span > 1e-12 { 1.0 / span } else { 0.0 };
        }

        // Refresh cached release coefficient only when release_ms moves > 0.05 ms
        if release_ms.is_finite() {
            let clamped_rel_ms = release_ms.clamp(10.0, 350.0);
            if (clamped_rel_ms - self.cached_release_ms).abs() > RELEASE_CACHE_EPS_MS {
                self.cached_release_ms = clamped_rel_ms;
                let rel_sec = clamped_rel_ms * 0.001;
                self.gate_release = (-1.0 / (rel_sec * self.sample_rate)).exp();
            }
        }

        // Band-limited sidechain detection on clean DI signal
        let det = self.detector_lp.process(self.detector_hp.process(input)).abs();

        // Fast peak-follower envelope (0.3 ms attack, 25 ms detector decay)
        if det > self.env {
            self.env = flush_denormal_f32(self.det_attack * self.env + (1.0 - self.det_attack) * det);
        } else {
            self.env = flush_denormal_f32(self.det_release * self.env + (1.0 - self.det_release) * det);
        }

        if self.env >= self.open_thresh {
            self.is_open = true;
            self.hold_samples_left = self.hold_samples;
        } else if self.is_open && self.env < self.close_thresh {
            if self.hold_samples_left > 0 {
                self.hold_samples_left -= 1;
            } else {
                self.is_open = false;
            }
        }

        // 2-zone soft downward expander + hard silent clamp:
        // - Open / hold: unity gain (1.0)
        // - Closing in gentle decay zone (floor_thresh .. close_thresh): smooth
        //   quadratic downward-expander curve clamped at current gain so closed
        //   sub-threshold hum never leaks and decaying chords never chatter back up
        // - Below floor_thresh (-12 dB below close_thresh): exact 0.0 hard clamp
        let target_gain = if self.is_open {
            1.0
        } else if self.env <= self.floor_thresh {
            0.0
        } else {
            let norm = ((self.env - self.floor_thresh) * self.inv_expander_span).clamp(0.0, 1.0);
            (norm * norm).min(self.gain)
        };

        let coeff = if target_gain > self.gain {
            // Ultra-fast 0.5 ms attack preserves crisp pick transients
            self.gate_attack
        } else {
            self.gate_release
        };

        self.gain = flush_denormal_f32(coeff * self.gain + (1.0 - coeff) * target_gain);
        (input * self.gain, self.gain)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::PI;

    #[test]
    fn fast_pick_attack_opens_under_1_5_ms() {
        for sr in [44_100.0_f32, 48_000.0, 96_000.0, 192_000.0] {
            let mut gate = NoiseGate::new(sr);
            let max_samples = (0.0015 * sr).ceil() as usize;
            let mut opened_at = None;

            for n in 0..max_samples {
                let t = n as f32 / sr;
                let pick = 0.35 * (2.0 * PI * 440.0 * t).sin();
                let (_, g) = gate.process(pick, -50.0, 45.0);
                if g >= 0.9 && opened_at.is_none() {
                    opened_at = Some(n);
                }
            }

            let open_sample = opened_at
                .unwrap_or_else(|| panic!("Gate failed to reach 0.9 gain within 1.5 ms @ {sr} Hz"));
            let open_ms = open_sample as f32 * 1000.0 / sr;
            assert!(
                open_ms < 1.5,
                "Gate opened too slowly @ {sr} Hz: {open_ms:.3} ms"
            );
        }
    }

    #[test]
    fn palm_mute_clamps_below_minus_60_db_and_flushes_denormals() {
        let sr = 48_000.0_f32;
        let mut gate = NoiseGate::new(sr);

        // Strong Drop-A palm-muted hit (80 ms) to open the gate fully
        for n in 0..(0.08 * sr) as usize {
            let t = n as f32 / sr;
            let chug = 0.35
                * (0.55 * (2.0 * PI * 55.0 * t).sin()
                    + 0.35 * (2.0 * PI * 110.0 * t).sin()
                    + 0.25 * (2.0 * PI * 165.0 * t).sin());
            let _ = gate.process(chug, -48.0, 25.0);
        }
        assert!(gate.gain > 0.95, "Gate should be wide open during chug hit");

        // Abrupt palm mute into low-level 60 Hz pickup hum (-72 dBFS)
        let mut settled_gain = 1.0_f32;
        for n in 0..(0.35 * sr) as usize {
            let t = n as f32 / sr;
            let hum = 0.00025 * (2.0 * PI * 60.0 * t).sin();
            let (_, g) = gate.process(hum, -48.0, 25.0);
            settled_gain = g;
        }
        assert!(
            settled_gain < 1e-3,
            "Palm mute failed to clamp < -60 dB: gain = {settled_gain:e}"
        );

        // Pure silence after tiny excitation flushes all states to exact 0.0 with no subnormals
        gate.reset();
        let _ = gate.process(1e-18, -56.0, 40.0);
        for _ in 0..25_000 {
            let (y, g) = gate.process(0.0, -56.0, 40.0);
            assert!(!y.is_subnormal() && y.is_finite());
            assert!(!g.is_subnormal() && g.is_finite());
        }
        assert_eq!(gate.env, 0.0, "Envelope state did not flush to exact 0.0");
        assert_eq!(gate.gain, 0.0, "Gain state did not flush to exact 0.0");
    }

    #[test]
    fn smooth_monotonic_expander_fade_on_gentle_decay_without_cliff() {
        let sr = 48_000.0_f32;
        let mut gate = NoiseGate::new(sr);
        let thresh_db = -40.0_f32;
        // Fast release (20 ms) makes any hard binary cliff immediately obvious
        let release_ms = 20.0_f32;

        // Establish open state with a clean sustained note (100 ms)
        for n in 0..(0.10 * sr) as usize {
            let t = n as f32 / sr;
            let x = 0.15 * (2.0 * PI * 440.0 * t).sin();
            let _ = gate.process(x, thresh_db, release_ms);
        }
        assert!(gate.is_open && gate.gain > 0.99);

        // Gently decaying clean note (-12 dB/s) across open -> close -> floor -> silence
        let total = (3.5 * sr) as usize;
        let mut closing_gains = Vec::new();
        let mut in_closing = false;
        let mut mid_expander_gain = None;

        for n in 0..total {
            let t = n as f32 / sr;
            let amp = 0.15 * 10.0_f32.powf((-12.0 * t) / 20.0);
            let x = amp * (2.0 * PI * 440.0 * t).sin();
            let (_, g) = gate.process(x, thresh_db, release_ms);

            if !gate.is_open {
                in_closing = true;
            }
            if in_closing {
                closing_gains.push(g);
                // Capture gain midway through the 12 dB expander zone (~0.6 * close_thresh)
                if mid_expander_gain.is_none()
                    && gate.env <= gate.close_thresh * 0.65
                    && gate.env >= gate.close_thresh * 0.55
                {
                    mid_expander_gain = Some(g);
                }
            }
        }

        assert!(
            closing_gains.len() > 20_000,
            "Expected closing trajectory to be captured"
        );

        // Monotonically non-increasing and smooth (no cliff step) throughout the fade
        let mut max_step = 0.0_f32;
        for w in closing_gains.windows(2) {
            assert!(
                w[1] <= w[0] + 1e-6,
                "Closing expander gain chattered upward: {} -> {}",
                w[0],
                w[1]
            );
            max_step = max_step.max((w[0] - w[1]).abs());
        }
        assert!(
            max_step < 0.002,
            "Abrupt cliff jump detected during gentle decay: max Δgain = {max_step:.6}"
        );

        // Midway through expander zone, gain should be smoothly intermediate (not slammed to 0)
        let mid_g = mid_expander_gain.expect("Envelope never passed mid-expander zone");
        assert!(
            mid_g > 0.10 && mid_g < 0.85,
            "Mid-expander gain should be smoothly intermediate, got {mid_g:.4}"
        );

        // After falling well below floor_thresh, gate clamps tightly below -60 dB
        let final_g = *closing_gains.last().unwrap();
        assert!(
            final_g < 1e-3,
            "Expander tail failed to reach deep silent clamp: final gain = {final_g:e}"
        );
    }

    #[test]
    fn closed_gate_preserves_hysteresis_and_rejects_sub_threshold_hum() {
        let sr = 48_000.0_f32;
        let mut gate = NoiseGate::new(sr);
        let thresh_db = -40.0_f32; // open = 0.01, close = 0.00631, floor = 0.0015775

        // Steady signal at -42 dBFS (amplitude ~0.0079): above close_thresh & floor_thresh,
        // but below open_thresh -> a closed gate must stay strictly closed!
        for n in 0..(0.25 * sr) as usize {
            let t = n as f32 / sr;
            let hum = 0.0075 * (2.0 * PI * 440.0 * t).sin();
            let (y, g) = gate.process(hum, thresh_db, 40.0);
            assert_eq!(g, 0.0, "Closed gate leaked sub-threshold signal at sample {n}");
            assert_eq!(y, 0.0);
        }
    }

    #[test]
    fn cached_threshold_and_release_track_changes_across_sample_rates() {
        let rates = [44_100.0_f32, 48_000.0, 96_000.0, 192_000.0];
        let mut gate = NoiseGate::new(rates[0]);

        for &sr in &rates {
            gate.set_sample_rate(sr);
            gate.reset();

            // First call populates caches for (-52.0 dB, 80.0 ms)
            let _ = gate.process(0.0, -52.0, 80.0);
            let exp_open = 10.0_f32.powf(-52.0 / 20.0);
            let exp_rel = (-1.0 / (0.080 * sr)).exp();
            assert!((gate.open_thresh - exp_open).abs() < 1e-7);
            assert!((gate.close_thresh - exp_open * HYSTERESIS_RATIO).abs() < 1e-7);
            assert!((gate.floor_thresh - exp_open * HYSTERESIS_RATIO * FLOOR_RATIO).abs() < 1e-7);
            assert!((gate.gate_release - exp_rel).abs() < 1e-7);

            // Sub-epsilon jitter (<= 0.01 dB, <= 0.05 ms) should hit cache without recomputing
            let prev_open = gate.open_thresh;
            let prev_rel = gate.gate_release;
            let _ = gate.process(0.0, -52.005, 80.02);
            assert_eq!(gate.open_thresh, prev_open);
            assert_eq!(gate.gate_release, prev_rel);

            // Meaningful parameter move (> 0.01 dB, > 0.05 ms) updates caches accurately
            let _ = gate.process(0.0, -36.0, 120.0);
            let exp_open2 = 10.0_f32.powf(-36.0 / 20.0);
            let exp_rel2 = (-1.0 / (0.120 * sr)).exp();
            assert!((gate.open_thresh - exp_open2).abs() < 1e-6);
            assert!((gate.gate_release - exp_rel2).abs() < 1e-7);

            // Verify sample-rate-invariant release timing empirically:
            // force open state, zero env, and let release run for exactly 120 ms (1 tau -> 1/e)
            gate.reset();
            gate.gain = 1.0;
            gate.is_open = false;
            gate.env = 0.0;
            let tau_samples = (0.120 * sr).round() as usize;
            let mut g_at_tau = 1.0_f32;
            for _ in 0..tau_samples {
                let (_, g) = gate.process(0.0, -36.0, 120.0);
                g_at_tau = g;
            }
            let expected_inv_e = (-1.0_f32).exp();
            assert!(
                (g_at_tau - expected_inv_e).abs() < 0.01,
                "Release timing drifted @ {sr} Hz: got {g_at_tau:.4}, expected ~{expected_inv_e:.4}"
            );
        }

        // Verify set_sample_rate refreshes gate_release immediately for an already-cached release_ms
        gate.set_sample_rate(48_000.0);
        let _ = gate.process(0.0, -50.0, 60.0);
        gate.set_sample_rate(192_000.0);
        let exp_rel_192 = (-1.0_f32 / (0.060 * 192_000.0)).exp();
        assert!(
            (gate.gate_release - exp_rel_192).abs() < 1e-7,
            "set_sample_rate did not refresh cached gate_release"
        );
    }

    #[test]
    fn bypass_at_or_below_minus_79_5_db_is_smooth_and_sr_scaled() {
        for sr in [44_100.0_f32, 48_000.0, 96_000.0, 192_000.0] {
            for thresh_db in [-79.5_f32, -80.0] {
                let mut gate = NoiseGate::new(sr);
                let mut prev_g = 0.0_f32;
                let mut max_step = 0.0_f32;
                let tau_samples = (BYPASS_TAU_SEC * sr).round() as usize;
                let total_samples = (0.015 * sr).round() as usize;
                let mut g_at_tau = 0.0_f32;

                for n in 1..=total_samples {
                    let (y, g) = gate.process(0.5, thresh_db, 50.0);
                    assert!(
                        g >= prev_g,
                        "Bypass gain decreased @ {sr} Hz ({thresh_db} dB): {prev_g} -> {g}"
                    );
                    assert!((y - 0.5 * g).abs() < 1e-6);
                    max_step = max_step.max(g - prev_g);
                    prev_g = g;
                    if n == tau_samples {
                        g_at_tau = g;
                    }
                }

                // At t = 1 tau (2 ms), 1 - e^-1 ≈ 0.632 regardless of sample rate
                let expected_tau = 1.0 - (-1.0_f32).exp();
                assert!(
                    (g_at_tau - expected_tau).abs() < 0.03,
                    "Bypass ramp not SR-scaled @ {sr} Hz ({thresh_db} dB): g(2ms) = {g_at_tau:.4}, expected ~{expected_tau:.4}"
                );
                assert!(
                    prev_g > 0.999,
                    "Bypass failed to settle near 1.0 within 15 ms @ {sr} Hz: {prev_g}"
                );
                assert!(
                    max_step <= gate.bypass_alpha + 1e-6,
                    "Bypass step exceeded smooth alpha @ {sr} Hz: {max_step}"
                );
            }
        }
    }
}
