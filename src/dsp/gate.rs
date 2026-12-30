//! Fast DI-sidechained noise gate tuned for tight 7-string palm mutes.
//!
//! Uses a band-limited detector (ignoring sub-50 Hz rumble and >4 kHz hiss)
//! with hysteresis, ultra-fast attack (0.5 ms), hold time, and smooth exponential
//! release so staccato chugs lock down silently without chattering on sustain.

use crate::dsp::flush_denormal_f32;
use crate::dsp::svf::{SvfMode, TptSvf};

#[derive(Debug, Clone)]
pub struct NoiseGate {
    sample_rate: f32,
    detector_hp: TptSvf,
    detector_lp: TptSvf,
    env: f32,
    gain: f32,
    is_open: bool,
    hold_samples_left: u32,
}

impl NoiseGate {
    pub fn new(sample_rate: f32) -> Self {
        Self {
            sample_rate: sample_rate.max(8000.0),
            detector_hp: TptSvf::new(sample_rate as f64, SvfMode::HighPass, 80.0, 0.707, 0.0),
            detector_lp: TptSvf::new(sample_rate as f64, SvfMode::LowPass, 3500.0, 0.707, 0.0),
            env: 0.0,
            gain: 0.0,
            is_open: false,
            hold_samples_left: 0,
        }
    }

    pub fn set_sample_rate(&mut self, sample_rate: f32) {
        self.sample_rate = sample_rate.max(8000.0);
        self.detector_hp.set_sample_rate(self.sample_rate as f64);
        self.detector_lp.set_sample_rate(self.sample_rate as f64);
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
    /// - `threshold_db`: Threshold in dBFS (below -79 dB bypasses gate cleanly).
    /// - `release_ms`: Release time in milliseconds (15..300 ms).
    ///
    /// Returns `(gated_sample, current_gain_linear)`.
    #[inline(always)]
    pub fn process(&mut self, input: f32, threshold_db: f32, release_ms: f32) -> (f32, f32) {
        // Bypass smoothly when knob is all the way down
        if threshold_db <= -79.5 {
            self.gain += (1.0 - self.gain) * 0.01;
            return (input * self.gain, self.gain);
        }

        // Band-limited sidechain detection on clean DI signal
        let det = self.detector_lp.process(self.detector_hp.process(input)).abs();

        // Fast peak-follower envelope (0.3 ms attack, 25 ms detector decay)
        let det_attack = (-1.0 / (0.0003 * self.sample_rate)).exp();
        let det_release = (-1.0 / (0.025 * self.sample_rate)).exp();
        if det > self.env {
            self.env = det_attack * self.env + (1.0 - det_attack) * det;
        } else {
            self.env = flush_denormal_f32(det_release * self.env + (1.0 - det_release) * det);
        }

        let open_thresh = 10.0_f32.powf(threshold_db / 20.0);
        // 4 dB hysteresis prevents chatter on decaying sustained chords
        let close_thresh = open_thresh * 0.631;
        let hold_samples = (0.014 * self.sample_rate) as u32;

        if self.env >= open_thresh {
            self.is_open = true;
            self.hold_samples_left = hold_samples;
        } else if self.is_open && self.env < close_thresh {
            if self.hold_samples_left > 0 {
                self.hold_samples_left -= 1;
            } else {
                self.is_open = false;
            }
        }

        let target_gain = if self.is_open { 1.0 } else { 0.0 };
        let coeff = if target_gain > self.gain {
            // Ultra-fast 0.5 ms attack preserves crisp pick transients
            (-1.0 / (0.0005 * self.sample_rate)).exp()
        } else {
            let rel_sec = (release_ms.clamp(10.0, 350.0)) * 0.001;
            (-1.0 / (rel_sec * self.sample_rate)).exp()
        };

        self.gain = flush_denormal_f32(coeff * self.gain + (1.0 - coeff) * target_gain);
        (input * self.gain, self.gain)
    }
}
