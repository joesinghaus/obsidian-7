//! Studio Live Stereo Doubler for single-guitar tracking & jamming.
//!
//! Inspired by TC Mimiq / Eventide MicroPitch studio double-tracking:
//! - **4-point Catmull-Rom / Hermite cubic interpolation** (`read_hermite`) on all
//!   fractional delay taps so slow timing & pitch modulation has zero high-frequency
//!   damping wobble.
//! - **Tight live-feel L channel (`~0.55–1.15 ms`)** with subtle quasi-aperiodic
//!   2-sine micro-drift so pick attack stays locked to the guitarist's hands.
//! - **Organic 2nd-guitarist R channel**:
//!   - Smoothed `spread_ms` parameter tracking (zero zipper noise on drags).
//!   - 3-oscillator incommensurate multi-sine human timing wander (`0.29 / 0.67 / 1.13 Hz`).
//!   - Subtle `+7.5 cents` dual-head equal-power Hann micro-pitch shifter (`51.7 ms` window,
//!     crossfade rate `~0.084 Hz` — artifact-free continuous phase rotation that eliminates
//!     static Haas comb-filter notches in mono).
//!   - Complementary `±1.2 dB` L/R mic-angle tonal tilt (`1750 Hz` bell) and 4-stage
//!     all-pass phase decorrelation on R (with denormal flushing).
//!   - Equal-power `-12 dB` tight pick-attack body anchor on R (from R's own pre-allpass
//!     signal, zero L/R crosstalk) keeping mono collapse `< 2.5 dB` and preserving centered
//!     attack punch while stereo width remains huge.
//! - **True zero-CPU idle bypass** that clears all buffers cleanly on bypass settle.

use crate::dsp::flush_denormal_f32;
use crate::dsp::svf::{SvfMode, TptSvf};
use std::f32::consts::{PI, TAU};

/// Micro-pitch detune on the synthesized 2nd guitarist (R channel) in cents.
/// `+7.5 cents` (`ratio ≈ 1.00434`) smoothly rotates phase across all guitar
/// harmonics like Eventide MicroPitch / TC Mimiq without audible pitch sourness.
const MICRO_DETUNE_CENTS: f32 = 7.5;
/// Dual-head micro-shifter window length in seconds (`51.7 ms` => `~0.084 Hz` crossfade rate;
/// non-harmonic half-window `25.85 ms` avoids aligning with E/A/B guitar periods).
const SHIFTER_WINDOW_SEC: f32 = 0.0517;
/// 4-stage all-pass decorrelation frequencies across the guitar presence band (Hz).
const ALLPASS_FREQS_HZ: [f32; 4] = [280.0, 680.0, 1550.0, 3400.0];
/// Equal-power tight pick-attack anchor on R (`-12 dB` tight + `93.75%` power doubled):
/// `TIGHT_R_GAIN^2 + DOUBLED_R_GAIN^2 == 1.0` for exact unity RMS balance on R.
const TIGHT_R_GAIN: f32 = 0.25;
const DOUBLED_R_GAIN: f32 = 0.968_245_86; // sqrt(1.0 - 0.25^2)

/// Simple 1st-order all-pass filter for mono-friendly phase decorrelation.
#[derive(Debug, Clone, Default)]
struct FirstOrderAllPass {
    a: f32,
    x1: f32,
    y1: f32,
}

impl FirstOrderAllPass {
    fn new(sample_rate: f32, freq_hz: f32) -> Self {
        let mut s = Self::default();
        s.set_freq(sample_rate, freq_hz);
        s
    }

    fn set_freq(&mut self, sample_rate: f32, freq_hz: f32) {
        let tan_w = (PI * freq_hz.clamp(50.0, sample_rate * 0.42) / sample_rate).tan();
        self.a = (tan_w - 1.0) / (tan_w + 1.0);
    }

    fn reset(&mut self) {
        self.x1 = 0.0;
        self.y1 = 0.0;
    }

    #[inline(always)]
    fn process(&mut self, x: f32) -> f32 {
        let y = flush_denormal_f32(self.a * x + self.x1 - self.a * self.y1);
        self.x1 = flush_denormal_f32(x);
        self.y1 = y;
        y
    }
}

#[derive(Debug, Clone)]
pub struct StereoDoubler {
    sample_rate: f32,
    buf_l: Vec<f32>,
    buf_r: Vec<f32>,
    buf_r_tight: Vec<f32>,
    write_pos: usize,
    write_pos_tight: usize,

    // Incommensurate quasi-aperiodic LFO phases (L: 2 oscillators, R: 3 oscillators)
    lfo_l: [f32; 2],
    lfo_r: [f32; 3],

    // Dual-head equal-power Hann micro-pitch shifter state (R channel)
    shifter_phase: f32,
    shifter_inc: f32,
    shifter_win_samples: f32,

    // Smooth spread_ms parameter tracker (eliminates zipper noise)
    smooth_spread_ms: f32,
    spread_coeff: f32,

    // Complementary subtle mic-angle tonal tilt (L vs R)
    tilt_l: TptSvf,
    tilt_r: TptSvf,

    // 4-stage all-pass phase decorrelators on R channel
    ap_r: [FirstOrderAllPass; 4],

    // Click-free engagement crossfade
    mix: f32,
    buffers_cleared: bool,
}

impl StereoDoubler {
    #[inline]
    fn calc_shifter_params(sr: f32) -> (f32, f32) {
        let ratio = 2.0_f32.powf(MICRO_DETUNE_CENTS / 1200.0);
        let win_samples = (SHIFTER_WINDOW_SEC * sr).max(64.0);
        let inc = (ratio - 1.0) / win_samples;
        (inc, win_samples)
    }

    #[inline]
    fn calc_spread_coeff(sr: f32) -> f32 {
        // 60 ms time constant -> smooth tape-like glide with zero zipper noise
        1.0 - (-1.0 / (0.060 * sr)).exp()
    }

    #[inline]
    fn main_buf_len(sr: f32) -> usize {
        // 120 ms headroom covers max spread (35 ms) + wander + 51.7 ms shifter window + margin
        ((0.120 * sr) as usize).max(1024).next_power_of_two()
    }

    #[inline]
    fn tight_buf_len(sr: f32) -> usize {
        // 6 ms headroom for tight L-matched delay (0.55..1.15 ms)
        ((0.006 * sr) as usize).max(64).next_power_of_two()
    }

    pub fn new(sample_rate: f32) -> Self {
        let sr = sample_rate.max(8000.0);
        let main_len = Self::main_buf_len(sr);
        let tight_len = Self::tight_buf_len(sr);
        let (shifter_inc, shifter_win_samples) = Self::calc_shifter_params(sr);
        Self {
            sample_rate: sr,
            buf_l: vec![0.0; main_len],
            buf_r: vec![0.0; main_len],
            buf_r_tight: vec![0.0; tight_len],
            write_pos: 0,
            write_pos_tight: 0,
            lfo_l: [0.0, 2.1],
            lfo_r: [0.7, 2.3, 4.1],
            shifter_phase: 0.5,
            shifter_inc,
            shifter_win_samples,
            smooth_spread_ms: 15.0,
            spread_coeff: Self::calc_spread_coeff(sr),
            tilt_l: TptSvf::new(sr as f64, SvfMode::Bell, 1750.0, 0.85, 1.2),
            tilt_r: TptSvf::new(sr as f64, SvfMode::Bell, 1750.0, 0.85, -1.2),
            ap_r: [
                FirstOrderAllPass::new(sr, ALLPASS_FREQS_HZ[0]),
                FirstOrderAllPass::new(sr, ALLPASS_FREQS_HZ[1]),
                FirstOrderAllPass::new(sr, ALLPASS_FREQS_HZ[2]),
                FirstOrderAllPass::new(sr, ALLPASS_FREQS_HZ[3]),
            ],
            mix: 0.0,
            buffers_cleared: true,
        }
    }

    pub fn set_sample_rate(&mut self, sample_rate: f32) {
        let sr = sample_rate.max(8000.0);
        self.sample_rate = sr;
        let main_len = Self::main_buf_len(sr);
        let tight_len = Self::tight_buf_len(sr);
        self.buf_l.resize(main_len, 0.0);
        self.buf_r.resize(main_len, 0.0);
        self.buf_r_tight.resize(tight_len, 0.0);
        self.buf_l.fill(0.0);
        self.buf_r.fill(0.0);
        self.buf_r_tight.fill(0.0);
        self.write_pos = 0;
        self.write_pos_tight = 0;

        let (shifter_inc, shifter_win_samples) = Self::calc_shifter_params(sr);
        self.shifter_inc = shifter_inc;
        self.shifter_win_samples = shifter_win_samples;
        self.shifter_phase = 0.5;
        self.spread_coeff = Self::calc_spread_coeff(sr);

        self.tilt_l.set_sample_rate(sr as f64);
        self.tilt_r.set_sample_rate(sr as f64);
        for (ap, &freq) in self.ap_r.iter_mut().zip(ALLPASS_FREQS_HZ.iter()) {
            ap.set_freq(sr, freq);
            ap.reset();
        }
        self.tilt_l.reset();
        self.tilt_r.reset();
        self.buffers_cleared = true;
    }

    pub fn reset(&mut self) {
        self.buf_l.fill(0.0);
        self.buf_r.fill(0.0);
        self.buf_r_tight.fill(0.0);
        self.write_pos = 0;
        self.write_pos_tight = 0;
        self.lfo_l = [0.0, 2.1];
        self.lfo_r = [0.7, 2.3, 4.1];
        self.shifter_phase = 0.5;
        self.smooth_spread_ms = 15.0;
        self.tilt_l.reset();
        self.tilt_r.reset();
        for ap in &mut self.ap_r {
            ap.reset();
        }
        self.mix = 0.0;
        self.buffers_cleared = true;
    }

    /// 4-point Catmull-Rom / Hermite cubic interpolation on a power-of-two ring buffer.
    ///
    /// `write_pos` points to the sample written at the current tick (`delay = 0`).
    /// Clamping `delay_samples >= 1.0` keeps all 4 taps strictly in causal history.
    #[inline(always)]
    fn read_hermite(buf: &[f32], write_pos: usize, delay_samples: f32) -> f32 {
        let mask = buf.len() - 1;
        let max_d = (buf.len() - 3) as f32;
        let d = if delay_samples.is_finite() {
            delay_samples.clamp(1.0, max_d)
        } else {
            1.0
        };
        let d_int = d as usize;
        let frac = d - d_int as f32;

        let idx_m1 = write_pos.wrapping_sub(d_int - 1) & mask;
        let idx0 = write_pos.wrapping_sub(d_int) & mask;
        let idx1 = write_pos.wrapping_sub(d_int + 1) & mask;
        let idx2 = write_pos.wrapping_sub(d_int + 2) & mask;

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

    /// Process a stereo sample pair `(left, right)`.
    ///
    /// - When `enabled == false`, smoothly ramps to bit-transparent pass-through and clears
    ///   all internal buffers once settled (0% idle CPU).
    /// - When `enabled == true`, synthesizes a wide, organic L/R double-tracked stereo image.
    /// - `spread_ms`: Right-side timing offset in milliseconds (`6.0..=28.0 ms`).
    #[inline(always)]
    pub fn process(&mut self, left: f32, right: f32, enabled: bool, spread_ms: f32) -> (f32, f32) {
        let target_spread = if spread_ms.is_finite() {
            spread_ms.clamp(4.0, 35.0)
        } else {
            15.0
        };

        let target = if enabled { 1.0 } else { 0.0 };
        let ramp = 1.0 / (0.015 * self.sample_rate).max(1.0);
        if (target - self.mix).abs() <= ramp {
            self.mix = target;
        } else if target > self.mix {
            self.mix += ramp;
        } else {
            self.mix -= ramp;
        }

        // True zero-cost bypass when fully off (clear stale delay/filter states once on idle entry)
        if self.mix <= 1e-5 {
            if !self.buffers_cleared {
                self.buf_l.fill(0.0);
                self.buf_r.fill(0.0);
                self.buf_r_tight.fill(0.0);
                self.write_pos = 0;
                self.write_pos_tight = 0;
                self.shifter_phase = 0.5;
                self.tilt_l.reset();
                self.tilt_r.reset();
                for ap in &mut self.ap_r {
                    ap.reset();
                }
                self.mix = 0.0;
                self.buffers_cleared = true;
            }
            // Pre-track spread while idle so enabling starts directly at target with zero pitch swoop
            self.smooth_spread_ms = target_spread;
            return (left, right);
        }
        self.buffers_cleared = false;

        // Smooth spread_ms parameter tracking (no zipper noise while dragging SPREAD)
        self.smooth_spread_ms += self.spread_coeff * (target_spread - self.smooth_spread_ms);

        // Advance incommensurate multi-sine LFOs (quasi-aperiodic human timing wander)
        let inv_sr_tau = TAU / self.sample_rate;
        self.lfo_l[0] = (self.lfo_l[0] + 0.31 * inv_sr_tau) % TAU;
        self.lfo_l[1] = (self.lfo_l[1] + 0.73 * inv_sr_tau) % TAU;
        self.lfo_r[0] = (self.lfo_r[0] + 0.29 * inv_sr_tau) % TAU;
        self.lfo_r[1] = (self.lfo_r[1] + 0.67 * inv_sr_tau) % TAU;
        self.lfo_r[2] = (self.lfo_r[2] + 1.13 * inv_sr_tau) % TAU;

        // Advance dual-head micro-pitch shifter phase (+7.5 cents upward shift)
        self.shifter_phase += self.shifter_inc;
        if self.shifter_phase >= 1.0 {
            self.shifter_phase -= 1.0;
        }

        // Preserve stereo L/R independence (Cab A stays on L, Cab B stays on R — zero L/R bleed).
        // Complementary +/-1.2 dB mic-angle tonal tilt + 4-stage all-pass dispersion on R.
        let src_l = flush_denormal_f32(self.tilt_l.process(left));
        let tilted_r = flush_denormal_f32(self.tilt_r.process(right));
        let mut src_r = tilted_r;
        for ap in &mut self.ap_r {
            src_r = ap.process(src_r);
        }
        src_r = flush_denormal_f32(src_r);

        let mask = self.buf_l.len() - 1;
        let mask_tight = self.buf_r_tight.len() - 1;
        self.buf_l[self.write_pos] = src_l;
        self.buf_r[self.write_pos] = src_r;
        self.buf_r_tight[self.write_pos_tight] = tilted_r;

        let ms_to_samples = 0.001 * self.sample_rate;

        // L channel stays ultra-tight (~0.55..1.15 ms) so live playing feel stays immediate
        let delay_l_ms = 0.85 + 0.20 * self.lfo_l[0].sin() + 0.10 * self.lfo_l[1].sin();
        let delay_l_samp = delay_l_ms * ms_to_samples;

        // R channel base spread + 3-sine quasi-aperiodic human timing wander (+/-0.95 ms)
        // Map spread_ms (4..35 ms) smoothly into base offset so default 15 ms lands in the
        // tight studio sweet spot (~35 ms effective center with the 51.7 ms micro-shifter window).
        let base_r_ms = 2.0 + (self.smooth_spread_ms - 4.0) * 0.70;
        let wander_r_ms = 0.48 * self.lfo_r[0].sin()
            + 0.30 * self.lfo_r[1].sin()
            + 0.17 * self.lfo_r[2].sin();
        let base_r_samp = (base_r_ms + wander_r_ms).max(1.0) * ms_to_samples;

        // Dual-head equal-power sqrt-Hann micro-pitch shifter (+7.5 cents, 51.7 ms window):
        // w1^2 + w2^2 == 1.0 identically (zero L/R loudness breathing across the 12s cycle)
        // and both weights hit exact 0.0 at head wraparound.
        let ph1 = self.shifter_phase;
        let ph2 = if ph1 >= 0.5 { ph1 - 0.5 } else { ph1 + 0.5 };
        let (w1, c1) = (PI * ph1).sin_cos();
        let w2 = c1.abs();

        let d_r1 = base_r_samp + (1.0 - ph1) * self.shifter_win_samples;
        let d_r2 = base_r_samp + (1.0 - ph2) * self.shifter_win_samples;

        let wet_l = Self::read_hermite(&self.buf_l, self.write_pos, delay_l_samp);
        let doubled_r = w1 * Self::read_hermite(&self.buf_r, self.write_pos, d_r1)
            + w2 * Self::read_hermite(&self.buf_r, self.write_pos, d_r2);
        let tight_r = Self::read_hermite(&self.buf_r_tight, self.write_pos_tight, delay_l_samp);
        let wet_r = TIGHT_R_GAIN * tight_r + DOUBLED_R_GAIN * doubled_r;

        self.write_pos = (self.write_pos + 1) & mask;
        self.write_pos_tight = (self.write_pos_tight + 1) & mask_tight;

        let out_l = left * (1.0 - self.mix) + wet_l * self.mix;
        let out_r = right * (1.0 - self.mix) + wet_r * self.mix;
        (out_l, out_r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rms_db(samples: &[f32]) -> f32 {
        let mean_sq = samples
            .iter()
            .map(|&x| (x as f64) * (x as f64))
            .sum::<f64>()
            / samples.len().max(1) as f64;
        if mean_sq <= 1e-12 {
            -120.0
        } else {
            (10.0 * mean_sq.log10()) as f32
        }
    }

    fn gen_harmonic_guitar(len: usize, sr: f32, freqs: &[f32]) -> Vec<f32> {
        (0..len)
            .map(|i| {
                let t = i as f32 / sr;
                let mut s = 0.0_f32;
                for &f in freqs {
                    s += 0.45 * (TAU * f * t).sin()
                        + 0.30 * (TAU * f * 2.0 * t + 0.3).sin()
                        + 0.16 * (TAU * f * 3.0 * t + 0.7).sin()
                        + 0.09 * (TAU * f * 4.0 * t + 1.1).sin();
                }
                (s / freqs.len().max(1) as f32) * 0.35
            })
            .collect()
    }

    fn measure_stereo_metrics(l: &[f32], r: &[f32]) -> (f32, f32, f32, f32, f32) {
        let l_db = rms_db(l);
        let r_db = rms_db(r);
        let stereo_db = 0.5 * (l_db + r_db);
        let mono: Vec<f32> = l.iter().zip(r.iter()).map(|(&a, &b)| 0.5 * (a + b)).collect();
        let diff: Vec<f32> = l.iter().zip(r.iter()).map(|(&a, &b)| 0.5 * (a - b)).collect();
        let mono_db = rms_db(&mono);
        let diff_db = rms_db(&diff);
        let loss_db = stereo_db - mono_db;
        let num: f64 = l.iter().zip(r.iter()).map(|(&a, &b)| a as f64 * b as f64).sum();
        let den = (l.iter().map(|&a| (a as f64).powi(2)).sum::<f64>()
            * r.iter().map(|&b| (b as f64).powi(2)).sum::<f64>())
        .sqrt()
        .max(1e-12);
        let corr = (num / den) as f32;
        (l_db, r_db, loss_db, corr, diff_db)
    }

    #[test]
    fn doubler_clears_stale_buffer_on_idle_bypass() {
        let sr = 48_000.0_f32;
        let mut d = StereoDoubler::new(sr);
        for n in 0..4096 {
            let x = 0.5 * (TAU * 330.0 * n as f32 / sr).sin();
            d.process(x, x, true, 20.0);
        }
        // Bypass until fully settled (> 15 ms)
        for _ in 0..2048 {
            d.process(0.0, 0.0, false, 20.0);
        }
        // Re-enable in silence -> zero stale audio may leak
        let mut leak = 0.0_f32;
        for _ in 0..2048 {
            let (yl, yr) = d.process(0.0, 0.0, true, 20.0);
            leak = leak.max(yl.abs().max(yr.abs()));
        }
        assert!(leak < 1e-6, "stale audio leaked on doubler re-enable: {leak}");
    }

    #[test]
    fn doubler_widens_mono_and_keeps_mono_collapse_clean() {
        let sr = 48_000.0_f32;
        let chords: [(&str, &[f32]); 3] = [
            ("7-str B1 power chord", &[61.74, 92.5, 123.47, 185.0]),
            ("Std-E power chord", &[82.41, 123.47, 164.81, 246.94]),
            ("Lead mid chord", &[220.0, 329.63, 440.0, 659.25]),
        ];

        for (label, freqs) in chords {
            let mut d = StereoDoubler::new(sr);
            let input = gen_harmonic_guitar(48_000, sr, freqs);
            let mut out_l = Vec::with_capacity(input.len());
            let mut out_r = Vec::with_capacity(input.len());
            for &x in &input {
                let (yl, yr) = d.process(x, x, true, 15.0);
                assert!(yl.is_finite() && yr.is_finite());
                out_l.push(yl);
                out_r.push(yr);
            }
            let (l_db, r_db, loss_db, _corr, diff_db) =
                measure_stereo_metrics(&out_l[16_000..], &out_r[16_000..]);
            // Strong stereo widening (substantial L-R difference energy)
            assert!(
                diff_db > l_db - 6.0,
                "{label}: stereo width too narrow (side={diff_db:.1} dB vs L={l_db:.1} dB)"
            );
            // Healthy mono compatibility (< 3.5 dB collapse loss, no static anti-phase comb)
            assert!(
                loss_db < 3.5,
                "{label}: excessive mono collapse loss {loss_db:.2} dB"
            );
            // Tight L/R loudness balance
            assert!(
                (l_db - r_db).abs() < 2.0,
                "{label}: L/R loudness imbalance L={l_db:.1} vs R={r_db:.1}"
            );
        }
    }

    #[test]
    fn doubler_micro_pitch_eliminates_static_mono_comb_notches() {
        let sr = 48_000.0_f32;
        // Probe frequencies spanning the guitar body & presence range (including frequencies
        // that would hit exact destructive cancellation on any fixed ~15..35 ms Haas delay).
        let probe_freqs = [
            165.0_f32, 240.0, 330.0, 440.0, 587.0, 740.0, 988.0, 1320.0, 1760.0, 2400.0,
        ];
        // Run 2.0 seconds so micro-pitch rotation sweeps through full cycles across all probes
        let n_total = (2.0 * sr) as usize;
        let skip = (0.3 * sr) as usize;

        for &f in &probe_freqs {
            let mut d = StereoDoubler::new(sr);
            let mut l_sq = 0.0_f64;
            let mut r_sq = 0.0_f64;
            let mut m_sq = 0.0_f64;
            for n in 0..n_total {
                let x = 0.35 * (TAU * f * n as f32 / sr).sin();
                let (yl, yr) = d.process(x, x, true, 15.0);
                if n >= skip {
                    let m = 0.5 * (yl + yr);
                    l_sq += (yl as f64) * (yl as f64);
                    r_sq += (yr as f64) * (yr as f64);
                    m_sq += (m as f64) * (m as f64);
                }
            }
            let stereo_pow = 0.5 * (l_sq + r_sq);
            let loss_db = (10.0 * (stereo_pow / m_sq.max(1e-12)).log10()) as f32;
            // Static Haas delay creates -15..-40 dB comb notches at (k+0.5)/delay_s;
            // micro-detune keeps every frequency well clear of deep static notches.
            assert!(
                loss_db < 4.5,
                "static comb-filter notch detected at {f} Hz: mono loss = {loss_db:.2} dB"
            );
        }
    }

    #[test]
    fn hermite_interpolation_preserves_high_frequency_amplitude() {
        let sr = 48_000.0_f32;
        let freq = 6_000.0_f32; // 1/8 Nyquist where linear interpolation drops > 1.5 dB at 0.5 frac
        let len = 512usize;
        let mut buf = vec![0.0_f32; len];
        for (i, slot) in buf.iter_mut().enumerate() {
            *slot = (TAU * freq * i as f32 / sr).sin();
        }
        // Sample halfway between integers (delay = 20.5 samples)
        let write_pos = 200usize;
        let y_herm = StereoDoubler::read_hermite(&buf, write_pos, 20.5);
        let expected = (TAU * freq * (write_pos as f32 - 20.5) / sr).sin();
        assert!(
            (y_herm - expected).abs() < 0.03,
            "4-pt Hermite high-frequency error too large: got {y_herm}, expected {expected}"
        );
    }

    #[test]
    fn doubler_smooth_spread_sweep_has_no_zipper_clicks() {
        let sr = 48_000.0_f32;
        let mut d = StereoDoubler::new(sr);
        let input = gen_harmonic_guitar(24_000, sr, &[110.0, 164.81, 220.0]);
        let mut prev_l = 0.0_f32;
        let mut prev_r = 0.0_f32;
        let mut max_jump_l = 0.0_f32;
        let mut max_jump_r = 0.0_f32;

        for (i, &x) in input.iter().enumerate() {
            // Abruptly step and sweep spread_ms across its full range (6..28 ms)
            let spread = if i < 6_000 {
                6.0
            } else if i < 12_000 {
                28.0
            } else {
                6.0 + 22.0 * (0.5 + 0.5 * (TAU * 3.0 * i as f32 / sr).sin())
            };
            let (yl, yr) = d.process(x, x, true, spread);
            assert!(yl.is_finite() && yr.is_finite());
            if i > 1000 {
                max_jump_l = max_jump_l.max((yl - prev_l).abs());
                max_jump_r = max_jump_r.max((yr - prev_r).abs());
            }
            prev_l = yl;
            prev_r = yr;
        }
        assert!(
            max_jump_l < 0.15 && max_jump_r < 0.15,
            "zipper/click during spread sweep: max_jump_l={max_jump_l:.4}, max_jump_r={max_jump_r:.4}"
        );
    }

    #[test]
    fn doubler_stable_across_sample_rates() {
        for &sr in &[44_100.0_f32, 48_000.0, 96_000.0, 192_000.0] {
            let mut d = StereoDoubler::new(48_000.0);
            d.set_sample_rate(sr);
            // 1.0 s window so micro-pitch rotation averages cleanly at every sample rate
            let n_samples = sr as usize;
            let input = gen_harmonic_guitar(n_samples, sr, &[82.41, 123.47, 164.81, 329.63]);
            let mut out_l = Vec::with_capacity(n_samples);
            let mut out_r = Vec::with_capacity(n_samples);
            let mut peak = 0.0_f32;
            for &x in &input {
                let (yl, yr) = d.process(x, x, true, 16.0);
                assert!(yl.is_finite() && yr.is_finite(), "non-finite at {sr} Hz");
                peak = peak.max(yl.abs()).max(yr.abs());
                out_l.push(yl);
                out_r.push(yr);
            }
            let tail_start = n_samples / 3;
            let (l_db, r_db, loss_db, corr, diff_db) =
                measure_stereo_metrics(&out_l[tail_start..], &out_r[tail_start..]);
            assert!(peak < 2.0, "unstable gain at {sr} Hz: peak={peak}");
            assert!(
                diff_db > l_db - 6.0,
                "missing stereo width at {sr} Hz (side={diff_db:.1} vs L={l_db:.1})"
            );
            assert!(
                loss_db < 3.5,
                "excessive mono loss at {sr} Hz: {loss_db:.2} dB (L={l_db:.1}, R={r_db:.1}, corr={corr:+.2})"
            );
        }
    }
}
