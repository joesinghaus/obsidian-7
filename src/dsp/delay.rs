//! Ducking Stereo Ping-Pong Tape Delay with True Trails Spillover.
//!
//! - Input envelope ducking automatically tucks delay repeats down while you pick
//!   fast legato/sweeps and blooms the stereo tails the moment you hold a note.
//! - Dark tape feedback filtering (220 Hz HPF + 3.0 kHz LPF) keeps low-B mud and
//!   pick fizz out of the repeats.
//! - **True Trails Spillover**: disabling Delay fades the *input send* to zero
//!   while existing stereo echoes ring out cleanly over your next channel!
//! - Precomputed envelope coefficients (zero `exp()` inside the sample loop).

use crate::dsp::svf::{OnePoleHp, OnePoleLp};

/// Tempo-synced delay subdivision modes (works with DAW transport BPM or live Song/Tap Tempo).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DelaySubdivision {
    Free,
    Quarter,
    DottedEighth,
    Eighth,
    QuarterTriplet,
}

impl DelaySubdivision {
    pub fn from_str_id(s: &str) -> Self {
        match s {
            "1/4" | "quarter" => Self::Quarter,
            "1/8d" | "dotted_eighth" => Self::DottedEighth,
            "1/8" | "eighth" => Self::Eighth,
            "1/4t" | "quarter_triplet" => Self::QuarterTriplet,
            _ => Self::Free,
        }
    }

    pub fn as_str_id(self) -> &'static str {
        match self {
            Self::Free => "free",
            Self::Quarter => "1/4",
            Self::DottedEighth => "1/8d",
            Self::Eighth => "1/8",
            Self::QuarterTriplet => "1/4t",
        }
    }

    /// Compute the effective delay time in milliseconds for the given BPM.
    #[inline]
    pub fn delay_ms(self, bpm: f32, free_ms: f32) -> f32 {
        let b = bpm.clamp(40.0, 260.0);
        let beat_ms = 60_000.0 / b;
        let ms = match self {
            Self::Free => free_ms,
            Self::Quarter => beat_ms,
            Self::DottedEighth => beat_ms * 0.75,
            Self::Eighth => beat_ms * 0.5,
            Self::QuarterTriplet => beat_ms * (2.0 / 3.0),
        };
        ms.clamp(60.0, 950.0)
    }
}

#[derive(Debug, Clone)]
pub struct DuckingStereoDelay {
    sample_rate: f32,
    buf_l: Vec<f32>,
    buf_r: Vec<f32>,
    write_pos: usize,
    // Dark tape tone shaping in feedback path
    hp_l: OnePoleHp,
    lp_l: OnePoleLp,
    hp_r: OnePoleHp,
    lp_r: OnePoleLp,
    // Input ducking envelope follower (precomputed exp coeffs)
    duck_att: f32,
    duck_rel: f32,
    duck_env: f32,
    duck_gain: f32,
    // Click-free send ramp for true Trails Spillover
    send_mix: f32,
    tail_env: f32,
}

impl DuckingStereoDelay {
    pub fn new(sample_rate: f32) -> Self {
        let sr = sample_rate.max(8000.0);
        let max_samples = ((1.25 * sr) as usize).max(4096).next_power_of_two();
        Self {
            sample_rate: sr,
            buf_l: vec![0.0; max_samples],
            buf_r: vec![0.0; max_samples],
            write_pos: 0,
            hp_l: OnePoleHp::new(sr as f64, 220.0),
            lp_l: OnePoleLp::new(sr as f64, 3000.0),
            hp_r: OnePoleHp::new(sr as f64, 220.0),
            lp_r: OnePoleLp::new(sr as f64, 2700.0),
            duck_att: (-1.0 / (0.006 * sr)).exp(),
            duck_rel: (-1.0 / (0.210 * sr)).exp(),
            duck_env: 0.0,
            duck_gain: 1.0,
            send_mix: 0.0,
            tail_env: 0.0,
        }
    }

    pub fn set_sample_rate(&mut self, sample_rate: f32) {
        let sr = sample_rate.max(8000.0);
        self.sample_rate = sr;
        let max_samples = ((1.25 * sr) as usize).max(4096).next_power_of_two();
        self.buf_l.resize(max_samples, 0.0);
        self.buf_r.resize(max_samples, 0.0);
        self.buf_l.fill(0.0);
        self.buf_r.fill(0.0);
        self.write_pos = 0;
        self.hp_l.set_cutoff(sr as f64, 220.0);
        self.lp_l.set_cutoff(sr as f64, 3000.0);
        self.hp_r.set_cutoff(sr as f64, 220.0);
        self.lp_r.set_cutoff(sr as f64, 2700.0);
        self.duck_att = (-1.0 / (0.006 * sr)).exp();
        self.duck_rel = (-1.0 / (0.210 * sr)).exp();
        self.tail_env = 0.0;
    }

    pub fn reset(&mut self) {
        self.buf_l.fill(0.0);
        self.buf_r.fill(0.0);
        self.write_pos = 0;
        self.hp_l.reset();
        self.lp_l.reset();
        self.hp_r.reset();
        self.lp_r.reset();
        self.duck_env = 0.0;
        self.duck_gain = 1.0;
        self.send_mix = 0.0;
        self.tail_env = 0.0;
    }

    #[inline(always)]
    fn read_linear(buf: &[f32], write_pos: usize, delay_samples: f32) -> f32 {
        let mask = buf.len() - 1;
        let max_d = (buf.len() - 2) as f32;
        let d = delay_samples.clamp(1.0, max_d);
        let d_int = d as usize;
        let frac = d - d_int as f32;
        let idx0 = write_pos.wrapping_sub(d_int) & mask;
        let idx1 = write_pos.wrapping_sub(d_int + 1) & mask;
        buf[idx0] + (buf[idx1] - buf[idx0]) * frac
    }

    /// Process a stereo sample pair `(left, right)` with True Trails Spillover.
    ///
    /// Returns `((out_l, out_r), ducking_reduction_db)`.
    #[inline(always)]
    pub fn process(
        &mut self,
        left: f32,
        right: f32,
        enabled: bool,
        time_ms: f32,
        feedback: f32,
        mix: f32,
        duck_amount: f32,
    ) -> ((f32, f32), f32) {
        let target = if enabled { 1.0 } else { 0.0 };
        let ramp = 1.0 / (0.018 * self.sample_rate).max(1.0);
        if (target - self.send_mix).abs() <= ramp {
            self.send_mix = target;
        } else if target > self.send_mix {
            self.send_mix += ramp;
        } else {
            self.send_mix -= ramp;
        }

        // Fast idle bypass once send is OFF and remaining stereo trails have decayed
        if self.send_mix <= 1e-5 && self.tail_env < 1e-6 {
            self.duck_gain += (1.0 - self.duck_gain) * 0.01;
            return ((left, right), 0.0);
        }

        // 1. Track input envelope for smooth lead/clean ducking
        let level = left.abs().max(right.abs());
        if level > self.duck_env {
            self.duck_env = self.duck_att * self.duck_env + (1.0 - self.duck_att) * level;
        } else {
            self.duck_env = self.duck_rel * self.duck_env + (1.0 - self.duck_rel) * level;
        }

        let duck_amt = duck_amount.clamp(0.0, 1.0);
        let thresh = 0.045;
        let target_duck = if duck_amt > 0.005 && self.duck_env > thresh {
            let ratio = ((self.duck_env - thresh) / 0.16).clamp(0.0, 1.0);
            1.0 - ratio * duck_amt * 0.80
        } else {
            1.0
        };
        self.duck_gain += (target_duck - self.duck_gain) * 0.008;

        // 2. Read stereo ping-pong delay taps (L = time, R = 0.75 * time)
        let d_l = time_ms.clamp(60.0, 950.0) * 0.001 * self.sample_rate;
        let d_r = (time_ms.clamp(60.0, 950.0) * 0.75) * 0.001 * self.sample_rate;

        let tap_l = Self::read_linear(&self.buf_l, self.write_pos, d_l);
        let tap_r = Self::read_linear(&self.buf_r, self.write_pos, d_r);

        // Dark 3 kHz tape filtering + subtle warmth in cross-fed ping-pong feedback
        let fb = feedback.clamp(0.0, 0.78);
        let filt_l = self.lp_l.process(self.hp_l.process(tap_l));
        let filt_r = self.lp_r.process(self.hp_r.process(tap_r));

        // Trails Spillover: `send_mix` gates ONLY the new input feed, letting existing echoes finish!
        let mono_in = 0.5 * (left + right) * self.send_mix;
        let write_l = (mono_in + filt_r * fb).tanh();
        let write_r = (mono_in * 0.65 + filt_l * fb).tanh();

        let mask = self.buf_l.len() - 1;
        self.buf_l[self.write_pos] = write_l;
        self.buf_r[self.write_pos] = write_r;
        self.write_pos = (self.write_pos + 1) & mask;

        // Track remaining tail energy so idle bypass kicks in cleanly after trails fade out
        let tap_mag = filt_l.abs().max(filt_r.abs()).max(mono_in.abs());
        self.tail_env = self.tail_env * 0.9999 + tap_mag * 0.001;

        let wet_scale = mix.clamp(0.0, 0.75) * self.duck_gain;
        let out_l = left + filt_l * wet_scale;
        let out_r = right + filt_r * wet_scale;
        let duck_gr_db = (-20.0 * self.duck_gain.max(0.05).log10()).max(0.0);

        ((out_l, out_r), duck_gr_db)
    }
}
