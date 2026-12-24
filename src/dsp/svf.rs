//! Zero-Delay Feedback (Cytomic / TPT) State Variable Filter and 1-pole filters.
//!
//! Uses `f64` internal state for high numerical precision at low guitar
//! frequencies (down to 55 Hz 7-string Bb/B fundamentals) and complete
//! stability during fast parameter modulation.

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
        self.ic1eq = 2.0 * v1 - self.ic1eq;
        self.ic2eq = 2.0 * v2 - self.ic2eq;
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
        let fc = cutoff_hz.clamp(2.0, sample_rate * 0.45);
        self.coeff = (-2.0 * PI * fc / sample_rate.max(8000.0)).exp();
    }

    pub fn reset(&mut self) {
        self.prev_in = 0.0;
        self.prev_out = 0.0;
    }

    #[inline(always)]
    pub fn process(&mut self, x: f32) -> f32 {
        let x = x as f64;
        let y = 0.5 * (1.0 + self.coeff) * (x - self.prev_in) + self.coeff * self.prev_out;
        self.prev_in = x;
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
        let fc = cutoff_hz.clamp(20.0, sample_rate * 0.45);
        let rc = 1.0 / (2.0 * PI * fc);
        let dt = 1.0 / sample_rate.max(8000.0);
        self.alpha = dt / (rc + dt);
    }

    pub fn reset(&mut self) {
        self.state = 0.0;
    }

    #[inline(always)]
    pub fn process(&mut self, x: f32) -> f32 {
        self.state += self.alpha * (x as f64 - self.state);
        self.state as f32
    }
}
