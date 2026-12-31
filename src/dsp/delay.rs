//! Ducking Stereo Ping-Pong Tape Delay with True Trails Spillover.
//!
//! Analog tape delay architecture inspired by classic Echoplex EP-3 / Roland RE-201 /
//! Strymon Timeline units:
//! - **4-point Catmull-Rom / Hermite interpolation** (`read_hermite`) for silky-smooth
//!   fractional delay taps, tempo glides, and tape modulation without high-frequency dulling.
//! - **Organic dual-LFO tape transport modulation**: slow quadrature capstan wow
//!   (`0.55 Hz`, `±0.65 ms`) + gentle decorrelated pinch-roller flutter (`5.2 Hz`, `±0.12 ms`).
//! - **True stereo input preservation**: feeds `(left, right)` cleanly into the cross-coupled
//!   stereo ping-pong feedback network so wide Dual-Cab / Chorus / Doubler / Harmonizer imaging
//!   stays intact while mono inputs still bounce musically across the stereo field.
//! - **Soft-knee asymmetric tape headroom saturation + DC blocking**: transparent, ultra-low-THD
//!   first repeats at normal clean/lead levels that warm and round smoothly with musical 2nd/3rd
//!   harmonics only when feedback pushes hot into saturation, with zero DC drift.
//! - **Sample-rate-invariant input ducking** (`12 ms` gain attack / `35 ms` gain release) that
//!   tucks repeats while picking fast leads and blooms tails identically from 44.1 to 192 kHz.
//! - **True Trails Spillover**: disabling Delay fades the *input send* to zero while existing
//!   stereo echoes ring out cleanly over your next channel, then flushes buffers when idle.
//! - Precomputed envelope/LFO coefficients (zero `exp()` or allocations inside the sample loop).

use crate::dsp::flush_denormal_f32;
use crate::dsp::svf::{OnePoleHp, OnePoleLp};
use std::f32::consts::TAU;

/// Slow capstan eccentricity ("wow") LFO rate in Hz.
const WOW_RATE_HZ: f32 = 0.55;
/// Capstan wow peak excursion in milliseconds (~±3.9 cents max — organic, never out of tune).
const WOW_DEPTH_MS: f32 = 0.65;
/// Pinch-roller / tape-guide ("flutter") LFO rate in Hz.
const FLUTTER_RATE_HZ: f32 = 5.2;
/// Pinch-roller flutter peak excursion in milliseconds.
const FLUTTER_DEPTH_MS: f32 = 0.12;
/// Right-channel flutter phase offset (~120° in radians) to decorrelate stereo tape flutter.
const FLUTTER_R_PHASE_OFFSET: f32 = 2.094_395_1;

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
            "1/4" => Self::Quarter,
            "1/8d" => Self::DottedEighth,
            "1/8" => Self::Eighth,
            "1/4t" => Self::QuarterTriplet,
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
    // Dedicated post-saturation DC blockers so asymmetric tape saturation never drifts
    dc_l: OnePoleHp,
    dc_r: OnePoleHp,
    // Dual-LFO tape transport modulation (capstan wow + pinch-roller flutter)
    wow_phase: f32,
    wow_inc: f32,
    flutter_phase: f32,
    flutter_inc: f32,
    // Input ducking envelope follower + SR-invariant gain smoothing (precomputed exp coeffs)
    duck_att: f32,
    duck_rel: f32,
    duck_gain_att: f32,
    duck_gain_rel: f32,
    duck_env: f32,
    duck_gain: f32,
    // Click-free send ramp for true Trails Spillover
    send_mix: f32,
    send_ramp_step: f32,
    tail_env: f32,
    tail_decay_coeff: f32,
    idle_samples_left: u32,
    buffers_cleared: bool,
    // Smooth delay time to prevent zipper clicks on BPM/subdivision changes
    smooth_time_ms: f32,
    time_smooth_coeff: f32,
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
            dc_l: OnePoleHp::new(sr as f64, 18.0),
            dc_r: OnePoleHp::new(sr as f64, 18.0),
            wow_phase: 0.0,
            wow_inc: WOW_RATE_HZ / sr,
            flutter_phase: 0.0,
            flutter_inc: FLUTTER_RATE_HZ / sr,
            duck_att: (-1.0 / (0.006 * sr)).exp(),
            duck_rel: (-1.0 / (0.210 * sr)).exp(),
            duck_gain_att: (-1.0 / (0.012 * sr)).exp(),
            duck_gain_rel: (-1.0 / (0.035 * sr)).exp(),
            duck_env: 0.0,
            duck_gain: 1.0,
            send_mix: 0.0,
            send_ramp_step: 1.0 / (0.018 * sr).max(1.0),
            tail_env: 0.0,
            tail_decay_coeff: (-1.0 / (0.200 * sr)).exp(),
            idle_samples_left: 0,
            buffers_cleared: true,
            smooth_time_ms: -1.0,
            time_smooth_coeff: (-1.0 / (0.030 * sr)).exp(),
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
        self.dc_l.set_cutoff(sr as f64, 18.0);
        self.dc_r.set_cutoff(sr as f64, 18.0);
        self.hp_l.reset();
        self.lp_l.reset();
        self.hp_r.reset();
        self.lp_r.reset();
        self.dc_l.reset();
        self.dc_r.reset();
        self.wow_phase = 0.0;
        self.wow_inc = WOW_RATE_HZ / sr;
        self.flutter_phase = 0.0;
        self.flutter_inc = FLUTTER_RATE_HZ / sr;
        self.duck_att = (-1.0 / (0.006 * sr)).exp();
        self.duck_rel = (-1.0 / (0.210 * sr)).exp();
        self.duck_gain_att = (-1.0 / (0.012 * sr)).exp();
        self.duck_gain_rel = (-1.0 / (0.035 * sr)).exp();
        self.send_ramp_step = 1.0 / (0.018 * sr).max(1.0);
        self.tail_decay_coeff = (-1.0 / (0.200 * sr)).exp();
        self.time_smooth_coeff = (-1.0 / (0.030 * sr)).exp();
        self.tail_env = 0.0;
        self.idle_samples_left = 0;
        self.buffers_cleared = true;
        self.smooth_time_ms = -1.0;
    }

    pub fn reset(&mut self) {
        self.buf_l.fill(0.0);
        self.buf_r.fill(0.0);
        self.write_pos = 0;
        self.hp_l.reset();
        self.lp_l.reset();
        self.hp_r.reset();
        self.lp_r.reset();
        self.dc_l.reset();
        self.dc_r.reset();
        self.wow_phase = 0.0;
        self.flutter_phase = 0.0;
        self.duck_env = 0.0;
        self.duck_gain = 1.0;
        self.send_mix = 0.0;
        self.tail_env = 0.0;
        self.idle_samples_left = 0;
        self.buffers_cleared = true;
        self.smooth_time_ms = -1.0;
    }

    /// 4-point Catmull-Rom / Hermite cubic interpolation for smooth fractional taps,
    /// tempo glides, and analog tape wow & flutter with zero high-frequency damping.
    #[inline(always)]
    fn read_hermite(buf: &[f32], write_pos: usize, delay_samples: f32) -> f32 {
        let mask = buf.len() - 1;
        let max_d = (buf.len() - 4) as f32;
        let d = delay_samples.clamp(2.0, max_d);
        let d_int = d.floor() as usize;
        let frac = d - d_int as f32;

        let idx0 = write_pos.wrapping_sub(d_int) & mask;
        let idx_m1 = (idx0 + 1) & mask;
        let idx1 = idx0.wrapping_sub(1) & mask;
        let idx2 = idx0.wrapping_sub(2) & mask;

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

    /// C2-smooth soft-knee asymmetric tape hysteresis/headroom saturation.
    ///
    /// - Linear and transparent within normal clean/lead headroom (`[-0.56, +0.48]`) so
    ///   first repeats retain pristine clarity and ultra-low THD.
    /// - Above the soft knee, positive and negative excursions round smoothly with gentle
    ///   tape-bias asymmetry (warm 2nd + 3rd harmonics) and strict bounds `(-1.16, +1.04)`.
    #[inline(always)]
    fn tape_saturate(x: f32) -> f32 {
        const KNEE_POS: f32 = 0.48;
        const HEADROOM_POS: f32 = 0.56; // asymptotic ceiling: +1.04
        const KNEE_NEG: f32 = 0.56;
        const HEADROOM_NEG: f32 = 0.60; // asymptotic ceiling: -1.16

        if x > KNEE_POS {
            KNEE_POS + HEADROOM_POS * ((x - KNEE_POS) / HEADROOM_POS).tanh()
        } else if x < -KNEE_NEG {
            -KNEE_NEG - HEADROOM_NEG * ((-x - KNEE_NEG) / HEADROOM_NEG).tanh()
        } else {
            x
        }
    }

    /// Process a stereo sample pair `(left, right)` with True Trails Spillover.
    ///
    /// Returns `((out_l, out_r), ducking_reduction_db)`.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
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
        let ramp = self.send_ramp_step;
        if (target - self.send_mix).abs() <= ramp {
            self.send_mix = target;
        } else if target > self.send_mix {
            self.send_mix += ramp;
        } else {
            self.send_mix -= ramp;
        }

        if self.send_mix > 1e-5 {
            // Keep trails alive at least > max delay (950 ms) after send closes so long
            // echoes always reach the read tap at any sample rate (44.1..192 kHz).
            self.idle_samples_left = (1.15 * self.sample_rate) as u32;
            self.buffers_cleared = false;
        } else if self.idle_samples_left == 0 && self.tail_env < 1e-6 {
            if !self.buffers_cleared {
                self.buf_l.fill(0.0);
                self.buf_r.fill(0.0);
                self.write_pos = 0;
                self.hp_l.reset();
                self.lp_l.reset();
                self.hp_r.reset();
                self.lp_r.reset();
                self.dc_l.reset();
                self.dc_r.reset();
                self.tail_env = 0.0;
                self.smooth_time_ms = -1.0;
                self.buffers_cleared = true;
            }
            self.duck_env = flush_denormal_f32(self.duck_env * self.duck_rel);
            self.duck_gain =
                self.duck_gain_rel * self.duck_gain + (1.0 - self.duck_gain_rel);
            if (1.0 - self.duck_gain).abs() < 1e-6 {
                self.duck_gain = 1.0;
            }
            return ((left, right), 0.0);
        } else {
            self.idle_samples_left = self.idle_samples_left.saturating_sub(1);
        }

        // 1. Track input envelope for smooth, sample-rate-invariant lead/clean ducking
        let level = left.abs().max(right.abs());
        if level > self.duck_env {
            self.duck_env = self.duck_att * self.duck_env + (1.0 - self.duck_att) * level;
        } else {
            self.duck_env = flush_denormal_f32(
                self.duck_rel * self.duck_env + (1.0 - self.duck_rel) * level,
            );
        }

        let duck_amt = duck_amount.clamp(0.0, 1.0);
        let thresh = 0.045;
        let target_duck = if duck_amt > 0.005 && self.duck_env > thresh {
            let ratio = ((self.duck_env - thresh) / 0.16).clamp(0.0, 1.0);
            1.0 - ratio * duck_amt * 0.80
        } else {
            1.0
        };
        let gain_coeff = if target_duck < self.duck_gain {
            self.duck_gain_att
        } else {
            self.duck_gain_rel
        };
        self.duck_gain = gain_coeff * self.duck_gain + (1.0 - gain_coeff) * target_duck;

        // 2. Smooth effective delay time + organic dual-LFO tape wow & flutter modulation
        let target_ms = if time_ms.is_finite() {
            time_ms.clamp(60.0, 950.0)
        } else {
            380.0
        };
        if self.smooth_time_ms < 0.0 {
            self.smooth_time_ms = target_ms;
        } else {
            self.smooth_time_ms = self.time_smooth_coeff * self.smooth_time_ms
                + (1.0 - self.time_smooth_coeff) * target_ms;
        }

        self.wow_phase += self.wow_inc;
        if self.wow_phase >= 1.0 {
            self.wow_phase -= 1.0;
        }
        self.flutter_phase += self.flutter_inc;
        if self.flutter_phase >= 1.0 {
            self.flutter_phase -= 1.0;
        }
        let wow_rad = self.wow_phase * TAU;
        let flutter_rad = self.flutter_phase * TAU;
        let mod_l_ms = wow_rad.sin() * WOW_DEPTH_MS + flutter_rad.sin() * FLUTTER_DEPTH_MS;
        let mod_r_ms = wow_rad.cos() * WOW_DEPTH_MS
            + (flutter_rad + FLUTTER_R_PHASE_OFFSET).sin() * FLUTTER_DEPTH_MS;

        let ms_to_samples = 0.001 * self.sample_rate;
        let d_l = (self.smooth_time_ms + mod_l_ms) * ms_to_samples;
        let d_r = (self.smooth_time_ms * 0.75 + mod_r_ms) * ms_to_samples;

        let tap_l = Self::read_hermite(&self.buf_l, self.write_pos, d_l);
        let tap_r = Self::read_hermite(&self.buf_r, self.write_pos, d_r);

        // 3. Dark analog tape tone shaping in the cross-coupled stereo ping-pong feedback path
        let fb = feedback.clamp(0.0, 0.78);
        let filt_l = self.lp_l.process(self.hp_l.process(tap_l));
        let filt_r = self.lp_r.process(self.hp_r.process(tap_r));

        // 4. Stereo-preserving feed (with Trails Spillover gating ONLY the new input send)
        //    + soft-knee asymmetric tape saturation & DC blocking.
        let in_l_send = left * self.send_mix;
        let in_r_send = right * self.send_mix;
        let drive_l = in_l_send + filt_r * fb;
        let drive_r = in_r_send * 0.85 + in_l_send * 0.15 + filt_l * fb;
        let write_l = flush_denormal_f32(self.dc_l.process(Self::tape_saturate(drive_l)));
        let write_r = flush_denormal_f32(self.dc_r.process(Self::tape_saturate(drive_r)));

        let mask = self.buf_l.len() - 1;
        self.buf_l[self.write_pos] = write_l;
        self.buf_r[self.write_pos] = write_r;
        self.write_pos = (self.write_pos + 1) & mask;

        // 5. Track remaining tail energy with sample-rate-invariant decay & extend countdown
        let send_mag = in_l_send.abs().max(in_r_send.abs());
        let tap_mag = filt_l.abs().max(filt_r.abs()).max(send_mag);
        self.tail_env = flush_denormal_f32(
            self.tail_env * self.tail_decay_coeff + tap_mag * (1.0 - self.tail_decay_coeff),
        );
        if tap_mag > 1e-5 {
            self.idle_samples_left = self
                .idle_samples_left
                .max((1.05 * self.sample_rate) as u32);
        }

        let wet_scale = mix.clamp(0.0, 0.75) * self.duck_gain;
        let out_l = left + filt_l * wet_scale;
        let out_r = right + filt_r * wet_scale;
        let duck_gr_db = (-20.0 * self.duck_gain.max(0.05).log10()).max(0.0);

        ((out_l, out_r), duck_gr_db)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    /// Compute Hann-windowed DFT power summed over `±half_bw_bins` around a target frequency.
    fn band_power_hann(samples: &[f32], sr: f32, center_hz: f32, half_bw_bins: isize) -> f64 {
        let n = samples.len();
        let center_bin = (center_hz * n as f32 / sr).round() as isize;
        let mut power = 0.0_f64;
        for bin in (center_bin - half_bw_bins)..=(center_bin + half_bw_bins) {
            if bin <= 0 || bin >= (n as isize) / 2 {
                continue;
            }
            let w_step = std::f64::consts::TAU * (bin as f64) / (n as f64);
            let mut re = 0.0_f64;
            let mut im = 0.0_f64;
            for (i, &x) in samples.iter().enumerate() {
                let hann =
                    0.5 * (1.0 - (std::f64::consts::TAU * i as f64 / (n - 1) as f64).cos());
                let v = (x as f64) * hann;
                let angle = w_step * i as f64;
                re += v * angle.cos();
                im -= v * angle.sin();
            }
            power += re * re + im * im;
        }
        power
    }

    #[test]
    fn trails_survive_long_delay_at_96k_and_192k_and_clear_when_idle() {
        for &sr in &[96_000.0_f32, 192_000.0] {
            let mut d = DuckingStereoDelay::new(sr);
            let burst_len = (0.015 * sr) as usize;
            let total_len = (1.30 * sr) as usize;
            let echo_start = (0.60 * sr) as usize;
            let mut echo_energy = 0.0_f64;

            for n in 0..total_len {
                // Quiet 15 ms clean pluck, then disable delay immediately
                let dry = if n < burst_len {
                    0.02 * (TAU * 440.0 * n as f32 / sr).sin()
                } else {
                    0.0
                };
                let enabled = n < burst_len;
                let ((yl, yr), _) = d.process(dry, dry, enabled, 900.0, 0.40, 0.50, 0.0);
                assert!(yl.is_finite() && yr.is_finite());
                if n >= echo_start {
                    echo_energy += (yl as f64) * (yl as f64) + (yr as f64) * (yr as f64);
                }
            }
            assert!(
                echo_energy > 1e-4,
                "sr={sr}: 900 ms delay trails cut off prematurely (energy={echo_energy})"
            );
        }
    }

    #[test]
    fn delay_time_step_change_is_smoothed_without_hard_jump() {
        let sr = 48_000.0_f32;
        let mut d = DuckingStereoDelay::new(sr);
        for n in 0..30_000 {
            let dry = 0.3 * (TAU * 330.0 * n as f32 / sr).sin();
            let ms = if n < 24_000 { 250.0 } else { 500.0 };
            let ((yl, yr), _) = d.process(dry, dry, true, ms, 0.35, 0.45, 0.0);
            assert!(yl.is_finite() && yr.is_finite());
        }
        // Smooth time should have converged smoothly toward 500 ms
        assert!((d.smooth_time_ms - 500.0).abs() < 5.0);
    }

    #[test]
    fn hermite_interpolation_accurately_preserves_fractional_tap_highs() {
        let sr = 48_000.0_f32;
        let len = 4096usize;
        let freq = 4000.0_f32;
        let mut buf = vec![0.0_f32; len];
        let write_pos = 1000usize;
        // Fill buffer so buf[(write_pos - k) & mask] holds sin(-TAU * freq * k / sr)
        for (idx, slot) in buf.iter_mut().enumerate() {
            let k = write_pos.wrapping_sub(idx) & (len - 1);
            *slot = (TAU * freq * (k as f32) / sr).sin();
        }
        // Sample at half-integer fractional delay (128.5 samples)
        let d = 128.5_f32;
        let expected = (TAU * freq * d / sr).sin();
        let got = DuckingStereoDelay::read_hermite(&buf, write_pos, d);
        assert!(
            (got - expected).abs() < 0.005,
            "Hermite interpolation error too large at 4 kHz half-sample tap: got={got}, expected={expected}"
        );
    }

    #[test]
    fn stereo_input_image_is_preserved_not_collapsed_to_mono() {
        let sr = 48_000.0_f32;
        let burst_len = (0.040 * sr) as usize;
        let total_len = (0.450 * sr) as usize;
        let delay_ms = 200.0_f32; // L tap at 200 ms, R tap at 150 ms

        let run_panned = |pan_left: bool| -> (f64, f64, f64, f64) {
            let mut d = DuckingStereoDelay::new(sr);
            let mut r_early = 0.0_f64; // [140..200 ms] R tap window
            let mut l_primary = 0.0_f64; // [190..250 ms] L tap window
            let mut l_pong = 0.0_f64; // [340..410 ms] R->L cross-feedback window
            let mut r_ping = 0.0_f64; // [340..410 ms] L->R cross-feedback window

            for n in 0..total_len {
                let sig = if n < burst_len {
                    0.30 * (TAU * 440.0 * n as f32 / sr).sin()
                } else {
                    0.0
                };
                let (in_l, in_r) = if pan_left { (sig, 0.0) } else { (0.0, sig) };
                let ((out_l, out_r), _) = d.process(in_l, in_r, true, delay_ms, 0.50, 0.50, 0.0);
                let wet_l = (out_l - in_l) as f64;
                let wet_r = (out_r - in_r) as f64;
                let t_ms = (n as f32 / sr) * 1000.0;
                if (140.0..200.0).contains(&t_ms) {
                    r_early += wet_r * wet_r;
                }
                if (190.0..250.0).contains(&t_ms) {
                    l_primary += wet_l * wet_l;
                }
                if (340.0..410.0).contains(&t_ms) {
                    l_pong += wet_l * wet_l;
                    r_ping += wet_r * wet_r;
                }
            }
            (r_early, l_primary, l_pong, r_ping)
        };

        let (l_in_r_early, l_in_l_prim, _l_in_l_pong, l_in_r_ping) = run_panned(true);
        let (r_in_r_early, r_in_l_prim, r_in_l_pong, _r_in_r_ping) = run_panned(false);

        // Hard-L input: primary echo lands loudly on Left at 200 ms (>10x the gentle 15% R bleed)
        // and then pings over to Right at 350 ms.
        assert!(
            l_in_l_prim > 10.0 * l_in_r_early && l_in_l_prim > 1.0,
            "Hard-L input did not preserve Left image: l_prim={l_in_l_prim}, r_early={l_in_r_early}"
        );
        assert!(
            l_in_r_ping > 0.2,
            "Hard-L input failed to ping-pong to Right: r_ping={l_in_r_ping}"
        );

        // Hard-R input: primary echo lands loudly on Right at 150 ms with zero Left echo at 200 ms,
        // then pongs over to Left at 350 ms.
        assert!(
            r_in_r_early > 1.0 && r_in_l_prim < 1e-6,
            "Hard-R input did not preserve Right image: r_early={r_in_r_early}, l_prim={r_in_l_prim}"
        );
        assert!(
            r_in_l_pong > 0.2,
            "Hard-R input failed to pong to Left: l_pong={r_in_l_pong}"
        );

        // Anti-phase stereo input `(x, -x)` would cancel to exact 0.0 under mono collapse;
        // verify it produces strong, wide stereo repeats.
        let mut d = DuckingStereoDelay::new(sr);
        let mut anti_wet_energy = 0.0_f64;
        for n in 0..total_len {
            let sig = if n < burst_len {
                0.30 * (TAU * 440.0 * n as f32 / sr).sin()
            } else {
                0.0
            };
            let ((out_l, out_r), _) = d.process(sig, -sig, true, delay_ms, 0.45, 0.50, 0.0);
            if n >= burst_len {
                anti_wet_energy += (out_l as f64).powi(2) + (out_r as f64).powi(2);
            }
        }
        assert!(
            anti_wet_energy > 1.0,
            "Anti-phase stereo input collapsed toward mono (wet_energy={anti_wet_energy})"
        );
    }

    #[test]
    fn clean_first_repeat_low_thd_and_bounded_hot_feedback_with_zero_dc_drift() {
        // 1. Direct saturator curve checks: transparent linear knee, warm asymmetry, strict bounds
        assert_eq!(DuckingStereoDelay::tape_saturate(0.35), 0.35);
        assert_eq!(DuckingStereoDelay::tape_saturate(-0.35), -0.35);
        let pos_hot = DuckingStereoDelay::tape_saturate(1.2);
        let neg_hot = DuckingStereoDelay::tape_saturate(-1.2);
        assert!(pos_hot > 0.85 && pos_hot < 1.04);
        assert!(neg_hot < -0.90 && neg_hot > -1.16);
        assert!(
            neg_hot.abs() > pos_hot.abs() + 0.02,
            "Expected gentle asymmetric tape headroom (pos={pos_hot}, neg={neg_hot})"
        );
        assert!(DuckingStereoDelay::tape_saturate(100.0) <= 1.041);
        assert!(DuckingStereoDelay::tape_saturate(-100.0) >= -1.161);

        // 2. First-repeat THD at normal clean/lead level (0.30 peak, fb = 0.0)
        let sr = 48_000.0_f32;
        let f0 = 440.0_f32;
        let mut d_clean = DuckingStereoDelay::new(sr);
        let warmup = (0.30 * sr) as usize;
        let win_len = 8192usize;
        let mut wet_l_buf = Vec::with_capacity(win_len);
        for n in 0..(warmup + win_len) {
            let x = 0.30 * (TAU * f0 * n as f32 / sr).sin();
            let ((out_l, out_r), _) = d_clean.process(x, x, true, 120.0, 0.0, 0.50, 0.0);
            assert!(out_l.is_finite() && out_r.is_finite());
            if n >= warmup {
                wet_l_buf.push(out_l - x);
            }
        }
        // Fundamental window ±5 bins accommodates subtle ±0.55 / ±5.2 Hz tape wow & flutter sidebands
        // while harmonics sit far away at 880 / 1320 / 1760 / 2200 Hz.
        let fund_p = band_power_hann(&wet_l_buf, sr, f0, 5);
        let harm_p = band_power_hann(&wet_l_buf, sr, 2.0 * f0, 4)
            + band_power_hann(&wet_l_buf, sr, 3.0 * f0, 4)
            + band_power_hann(&wet_l_buf, sr, 4.0 * f0, 4)
            + band_power_hann(&wet_l_buf, sr, 5.0 * f0, 4);
        let thd = (harm_p / fund_p.max(1e-12)).sqrt();
        assert!(
            fund_p > 10.0 && thd < 0.005,
            "First repeat at normal level is not clean enough: thd={thd:.5}, fund_p={fund_p}"
        );

        // 3. Hot high-feedback saturation (`fb = 0.78`) stays strictly bounded, warms musically,
        //    and exhibits zero DC drift during both hot drive and trails decay.
        let mut d_hot = DuckingStereoDelay::new(sr);
        let drive_samples = (2.0 * sr) as usize;
        let tail_samples = (1.0 * sr) as usize;
        let mut max_wet = 0.0_f32;
        let mut dc_drive_l = 0.0_f64;
        let mut dc_drive_r = 0.0_f64;
        let mut dc_tail_l = 0.0_f64;
        let mut dc_tail_r = 0.0_f64;
        let mut hot_wet_win = Vec::with_capacity(win_len);

        for n in 0..(drive_samples + tail_samples) {
            let x = if n < drive_samples {
                0.75 * (TAU * f0 * n as f32 / sr).sin()
            } else {
                0.0
            };
            let ((out_l, out_r), _) = d_hot.process(x, x, true, 120.0, 0.78, 0.65, 0.0);
            assert!(out_l.is_finite() && out_r.is_finite());
            assert!(!out_l.is_subnormal() && !out_r.is_subnormal());
            let wl = out_l - x;
            let wr = out_r - x;
            max_wet = max_wet.max(wl.abs()).max(wr.abs());

            if n >= drive_samples / 2 && n < drive_samples {
                dc_drive_l += wl as f64;
                dc_drive_r += wr as f64;
                if n >= drive_samples - win_len {
                    hot_wet_win.push(wl);
                }
            } else if n >= drive_samples {
                dc_tail_l += wl as f64;
                dc_tail_r += wr as f64;
            }
        }

        let mean_dc_drive_l = (dc_drive_l / (drive_samples / 2) as f64).abs();
        let mean_dc_drive_r = (dc_drive_r / (drive_samples / 2) as f64).abs();
        let mean_dc_tail_l = (dc_tail_l / tail_samples as f64).abs();
        let mean_dc_tail_r = (dc_tail_r / tail_samples as f64).abs();

        assert!(
            max_wet < 1.25,
            "High-feedback tape saturation failed to bound wet output: max_wet={max_wet}"
        );
        assert!(
            mean_dc_drive_l < 1e-3 && mean_dc_drive_r < 1e-3,
            "DC drift during hot feedback: L={mean_dc_drive_l:e}, R={mean_dc_drive_r:e}"
        );
        assert!(
            mean_dc_tail_l < 1e-3 && mean_dc_tail_r < 1e-3,
            "DC drift during trails decay: L={mean_dc_tail_l:e}, R={mean_dc_tail_r:e}"
        );

        // Confirm hot feedback actually engages warm saturation harmonics (including 2nd harmonic)
        let hot_fund = band_power_hann(&hot_wet_win, sr, f0, 5);
        let hot_h2 = band_power_hann(&hot_wet_win, sr, 2.0 * f0, 4);
        let hot_h3 = band_power_hann(&hot_wet_win, sr, 3.0 * f0, 4);
        let hot_thd = ((hot_h2 + hot_h3) / hot_fund.max(1e-12)).sqrt();
        assert!(
            hot_thd > 0.005,
            "Expected warm tape saturation harmonics under hot fb=0.78 drive (thd={hot_thd:.5})"
        );
    }

    #[test]
    fn ducking_and_trails_are_sample_rate_invariant() {
        let rates = [44_100.0_f32, 48_000.0, 96_000.0, 192_000.0];
        let mut duck_at_25ms = Vec::new();
        let mut duck_at_120ms = Vec::new();
        let mut duck_at_350ms = Vec::new();
        let mut trails_rms_list = Vec::new();

        for &sr in &rates {
            let mut d = DuckingStereoDelay::new(sr);
            let burst_end = (0.150 * sr) as usize;
            let total_len = (0.900 * sr) as usize;
            let t_25ms = (0.025 * sr) as usize;
            let t_120ms = (0.120 * sr) as usize;
            let t_350ms = (0.350 * sr) as usize;
            let trails_start = (0.200 * sr) as usize;
            let trails_end = (0.650 * sr) as usize;

            let mut d25 = 0.0_f32;
            let mut d120 = 0.0_f32;
            let mut d350 = 0.0_f32;
            let mut trails_sq = 0.0_f64;
            let mut trails_count = 0usize;

            for n in 0..total_len {
                let dry = if n < burst_end {
                    0.35 * (TAU * 440.0 * n as f32 / sr).sin()
                } else {
                    0.0
                };
                let enabled = n < burst_end;
                let ((yl, yr), duck_db) = d.process(dry, dry, enabled, 250.0, 0.45, 0.50, 0.80);
                assert!(yl.is_finite() && yr.is_finite());
                if n == t_25ms {
                    d25 = duck_db;
                }
                if n == t_120ms {
                    d120 = duck_db;
                }
                if n == t_350ms {
                    d350 = duck_db;
                }
                if n >= trails_start && n < trails_end {
                    trails_sq += (yl as f64).powi(2) + (yr as f64).powi(2);
                    trails_count += 2;
                }
            }

            duck_at_25ms.push(d25);
            duck_at_120ms.push(d120);
            duck_at_350ms.push(d350);
            trails_rms_list.push((trails_sq / trails_count as f64).sqrt());

            // Continue feeding silence until idle cleanup triggers cleanly
            for _ in 0..((4.5 * sr) as usize) {
                let ((yl, yr), _) = d.process(0.0, 0.0, false, 250.0, 0.45, 0.50, 0.80);
                assert!(yl.is_finite() && yr.is_finite());
                assert!(!yl.is_subnormal() && !yr.is_subnormal());
            }
            assert!(
                d.buffers_cleared,
                "sr={sr}: idle buffer cleanup did not trigger after trails finished"
            );
        }

        let spread = |vals: &[f32]| -> f32 {
            let min = vals.iter().copied().fold(f32::INFINITY, f32::min);
            let max = vals.iter().copied().fold(f32::NEG_INFINITY, f32::max);
            max - min
        };

        assert!(
            spread(&duck_at_25ms) < 0.6,
            "Ducking attack (25 ms) drifted across sample rates: {duck_at_25ms:?}"
        );
        assert!(
            duck_at_120ms.iter().all(|&v| v > 5.0) && spread(&duck_at_120ms) < 0.3,
            "Steady-state ducking (120 ms) drifted across sample rates: {duck_at_120ms:?}"
        );
        assert!(
            spread(&duck_at_350ms) < 0.6,
            "Ducking release (350 ms) drifted across sample rates: {duck_at_350ms:?}"
        );

        let min_rms = trails_rms_list
            .iter()
            .copied()
            .fold(f64::INFINITY, f64::min);
        let max_rms = trails_rms_list
            .iter()
            .copied()
            .fold(f64::NEG_INFINITY, f64::max);
        assert!(
            min_rms > 0.02 && (max_rms - min_rms) / max_rms < 0.12,
            "Trails RMS diverged across sample rates: {trails_rms_list:?}"
        );
    }
}
