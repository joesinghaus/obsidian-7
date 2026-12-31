//! Zero-Delay Feedback (Cytomic / TPT) State Variable Filter and 1-pole filters.
//!
//! Uses `f64` internal state for high numerical precision at low guitar
//! frequencies (down to 55 Hz 7-string Bb/B fundamentals) and complete
//! stability during fast parameter modulation.

use crate::dsp::flush_denormal_f64;
use std::f64::consts::PI;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SvfMode {
    LowPass,
    HighPass,
    BandPass,
    Notch,
    Bell,
    LowShelf,
    HighShelf,
}

#[derive(Debug, Clone)]
pub struct TptSvf {
    sample_rate: f64,
    mode: SvfMode,
    freq: f64,
    q: f64,
    gain_db: f64,

    // Cytomic SVF coefficients
    a1: f64,
    a2: f64,
    a3: f64,
    m0: f64,
    m1: f64,
    m2: f64,

    // Integrator states
    ic1eq: f64,
    ic2eq: f64,
}

impl TptSvf {
    pub fn new(sample_rate: f64, mode: SvfMode, freq: f64, q: f64, gain_db: f64) -> Self {
        let mut f = Self {
            sample_rate: sample_rate.max(8000.0),
            mode,
            freq,
            q,
            gain_db,
            a1: 0.0,
            a2: 0.0,
            a3: 0.0,
            m0: 1.0,
            m1: 0.0,
            m2: 0.0,
            ic1eq: 0.0,
            ic2eq: 0.0,
        };
        f.update_coeffs();
        f
    }

    pub fn set_sample_rate(&mut self, sample_rate: f64) {
        self.sample_rate = sample_rate.max(8000.0);
        self.update_coeffs();
    }

    pub fn set_params(&mut self, mode: SvfMode, freq: f64, q: f64, gain_db: f64) {
        let freq_clamped = freq.clamp(10.0, self.sample_rate * 0.45);
        let q_clamped = q.clamp(0.1, 20.0);
        if self.mode == mode
            && (self.freq - freq_clamped).abs() < 1e-4
            && (self.q - q_clamped).abs() < 1e-4
            && (self.gain_db - gain_db).abs() < 1e-4
        {
            return;
        }
        self.mode = mode;
        self.freq = freq_clamped;
        self.q = q_clamped;
        self.gain_db = gain_db;
        self.update_coeffs();
    }

    pub fn reset(&mut self) {
        self.ic1eq = 0.0;
        self.ic2eq = 0.0;
    }

    fn update_coeffs(&mut self) {
        let freq = self.freq.clamp(10.0, self.sample_rate * 0.45);
        let q = self.q.clamp(0.1, 20.0);

        match self.mode {
            SvfMode::LowPass => {
                let g = (PI * freq / self.sample_rate).tan();
                let k = 1.0 / q;
                self.a1 = 1.0 / (1.0 + g * (g + k));
                self.a2 = g * self.a1;
                self.a3 = g * self.a2;
                self.m0 = 0.0;
                self.m1 = 0.0;
                self.m2 = 1.0;
            }
            SvfMode::HighPass => {
                let g = (PI * freq / self.sample_rate).tan();
                let k = 1.0 / q;
                self.a1 = 1.0 / (1.0 + g * (g + k));
                self.a2 = g * self.a1;
                self.a3 = g * self.a2;
                self.m0 = 1.0;
                self.m1 = -k;
                self.m2 = -1.0;
            }
            SvfMode::BandPass => {
                let g = (PI * freq / self.sample_rate).tan();
                let k = 1.0 / q;
                self.a1 = 1.0 / (1.0 + g * (g + k));
                self.a2 = g * self.a1;
                self.a3 = g * self.a2;
                self.m0 = 0.0;
                self.m1 = 1.0;
                self.m2 = 0.0;
            }
            SvfMode::Notch => {
                let g = (PI * freq / self.sample_rate).tan();
                let k = 1.0 / q;
                self.a1 = 1.0 / (1.0 + g * (g + k));
                self.a2 = g * self.a1;
                self.a3 = g * self.a2;
                self.m0 = 1.0;
                self.m1 = -k;
                self.m2 = 0.0;
            }
            SvfMode::Bell => {
                let a = 10.0_f64.powf(self.gain_db / 40.0);
                let g = (PI * freq / self.sample_rate).tan();
                let k = 1.0 / (q * a);
                self.a1 = 1.0 / (1.0 + g * (g + k));
                self.a2 = g * self.a1;
                self.a3 = g * self.a2;
                self.m0 = 1.0;
                self.m1 = k * (a * a - 1.0);
                self.m2 = 0.0;
            }
            SvfMode::LowShelf => {
                let a = 10.0_f64.powf(self.gain_db / 40.0);
                let g = (PI * freq / self.sample_rate).tan() / a.sqrt();
                let k = 1.0 / q;
                self.a1 = 1.0 / (1.0 + g * (g + k));
                self.a2 = g * self.a1;
                self.a3 = g * self.a2;
                self.m0 = 1.0;
                self.m1 = k * (a - 1.0);
                self.m2 = a * a - 1.0;
            }
            SvfMode::HighShelf => {
                let a = 10.0_f64.powf(self.gain_db / 40.0);
                let g = (PI * freq / self.sample_rate).tan() * a.sqrt();
                let k = 1.0 / q;
                self.a1 = 1.0 / (1.0 + g * (g + k));
                self.a2 = g * self.a1;
                self.a3 = g * self.a2;
                self.m0 = a * a;
                self.m1 = k * (1.0 - a) * a;
                self.m2 = 1.0 - a * a;
            }
        }
    }

    #[inline(always)]
    pub fn process(&mut self, input: f32) -> f32 {
        let v0 = input as f64;
        let v3 = v0 - self.ic2eq;
        let v1 = self.a1 * self.ic1eq + self.a2 * v3;
        let v2 = self.ic2eq + self.a2 * self.ic1eq + self.a3 * v3;
        self.ic1eq = flush_denormal_f64(2.0 * v1 - self.ic1eq);
        self.ic2eq = flush_denormal_f64(2.0 * v2 - self.ic2eq);
        (self.m0 * v0 + self.m1 * v1 + self.m2 * v2) as f32
    }
}

/// Simple 1-pole high-pass filter (ideal for DC blocking and tube coupling caps).
#[derive(Debug, Clone)]
pub struct OnePoleHp {
    coeff: f64,
    prev_in: f64,
    prev_out: f64,
}

impl OnePoleHp {
    pub fn new(sample_rate: f64, cutoff_hz: f64) -> Self {
        let mut s = Self {
            coeff: 0.995,
            prev_in: 0.0,
            prev_out: 0.0,
        };
        s.set_cutoff(sample_rate, cutoff_hz);
        s
    }

    pub fn set_cutoff(&mut self, sample_rate: f64, cutoff_hz: f64) {
        let sr = sample_rate.max(8000.0);
        let fc = cutoff_hz.clamp(2.0, sr * 0.45);
        self.coeff = (-2.0 * PI * fc / sr).exp();
    }

    pub fn reset(&mut self) {
        self.prev_in = 0.0;
        self.prev_out = 0.0;
    }

    #[inline(always)]
    pub fn process(&mut self, x: f32) -> f32 {
        let x = x as f64;
        let y = flush_denormal_f64(
            0.5 * (1.0 + self.coeff) * (x - self.prev_in) + self.coeff * self.prev_out,
        );
        self.prev_in = flush_denormal_f64(x);
        self.prev_out = y;
        y as f32
    }
}

/// Simple 1-pole low-pass filter (ideal for Miller capacitance roll-off between tube stages).
#[derive(Debug, Clone)]
pub struct OnePoleLp {
    alpha: f64,
    state: f64,
}

impl OnePoleLp {
    pub fn new(sample_rate: f64, cutoff_hz: f64) -> Self {
        let mut s = Self {
            alpha: 0.5,
            state: 0.0,
        };
        s.set_cutoff(sample_rate, cutoff_hz);
        s
    }

    pub fn set_cutoff(&mut self, sample_rate: f64, cutoff_hz: f64) {
        let sr = sample_rate.max(8000.0);
        let fc = cutoff_hz.clamp(20.0, sr * 0.45);
        let rc = 1.0 / (2.0 * PI * fc);
        let dt = 1.0 / sr;
        self.alpha = dt / (rc + dt);
    }

    pub fn reset(&mut self) {
        self.state = 0.0;
    }

    #[inline(always)]
    pub fn process(&mut self, x: f32) -> f32 {
        self.state = flush_denormal_f64(self.state + self.alpha * (x as f64 - self.state));
        self.state as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::amp::{AmpControl, MetalAmp};
    use crate::dsp::compressor::PreAmpCompressor;
    use crate::dsp::gate::NoiseGate;
    use crate::dsp::oversampler::Oversampler4x;
    use crate::dsp::phaser::StereoPhaser;
    use crate::dsp::reverb::StudioReverb;
    use crate::dsp::tremolo::{StereoTremolo, TremMode};

    #[test]
    fn recursive_filters_and_dsp_stages_flush_to_zero_without_subnormals() {
        let sr = 48_000.0;
        let mut svf = TptSvf::new(sr, SvfMode::Bell, 720.0, 1.0, 6.0);
        let mut hp = OnePoleHp::new(sr, 80.0);
        let mut lp = OnePoleLp::new(sr, 3500.0);
        let mut os = Oversampler4x::new();
        let mut rev = StudioReverb::new(sr as f32);
        let mut ph = StereoPhaser::new(sr as f32);
        let mut trem = StereoTremolo::new(sr as f32);
        let mut gate = NoiseGate::new(sr as f32);
        let mut comp = PreAmpCompressor::new(sr as f32);
        let mut amp = MetalAmp::new(sr);
        let ctrl = AmpControl::default();

        // Excite with a tiny impulse that would otherwise decay into subnormals
        let _ = svf.process(1e-18);
        let _ = hp.process(1e-18);
        let _ = lp.process(1e-18);
        let _ = os.process_sample(1e-18, |s| s);
        let _ = rev.process(1e-18, 1e-18, true, 0.75, 4200.0, 0.4, 0.0);
        let _ = ph.process(1e-18, 1e-18, true, 0.5, 0.7, 0.5, 0.5);
        let _ = trem.process(1e-18, 1e-18, true, TremMode::Harmonic, 4.0, 0.8, 0.5);
        let _ = gate.process(1e-18, -56.0, 50.0);
        let _ = comp.process(1e-18, true, 0.5, 0.7);
        let _ = amp.process(1e-18, &ctrl);

        // Run silence and assert zero subnormal outputs remain
        for _ in 0..20_000 {
            let y1 = svf.process(0.0);
            let y2 = hp.process(0.0);
            let y3 = lp.process(0.0);
            let y4 = os.process_sample(0.0, |s| s);
            let (rl, rr) = rev.process(0.0, 0.0, true, 0.75, 4200.0, 0.4, 0.0);
            let (pl, pr) = ph.process(0.0, 0.0, true, 0.5, 0.7, 0.5, 0.5);
            let (tl, tr) = trem.process(0.0, 0.0, true, TremMode::Harmonic, 4.0, 0.8, 0.5);
            let (gy, _) = gate.process(0.0, -56.0, 50.0);
            let (cy, _) = comp.process(0.0, true, 0.5, 0.7);
            let ay = amp.process(0.0, &ctrl);
            for y in [y1, y2, y3, y4, rl, rr, pl, pr, tl, tr, gy, cy, ay] {
                assert!(!y.is_subnormal(), "subnormal float emitted: {y:e}");
                assert!(y.is_finite());
            }
        }
        assert_eq!(svf.ic1eq, 0.0);
        assert_eq!(svf.ic2eq, 0.0);
        assert_eq!(hp.prev_out, 0.0);
        assert_eq!(lp.state, 0.0);
    }
}
