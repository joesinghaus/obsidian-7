//! Intelligent Diatonic Pitch Harmonizer for 7-String Metal & Prog Guitar.
//!
//! Architecture (pro studio / Eventide / Fractal style):
//! - **Clean-DI Sidechain Pitch Tracker:** Tracks the player's fundamental from the
//!   clean gated DI (before amp distortion!) using ~12 kHz-decimated YIN normalized
//!   autocorrelation with parabolic interpolation (`50 Hz` Drop-A / low B1 .. `1500 Hz`).
//! - **Scale-Aware Diatonic Quantizer:** Maps the detected note onto all 12 keys and
//!   6 metal/prog scales (`Natural Minor`, `Harmonic Minor`, `Phrygian`, `Phrygian Dom`,
//!   `Dorian`, `Major`) and computes the exact semitone shift for `+3rd`, `-3rd`,
//!   `+5th`, `-5th`, `+6th`, `+Oct`, or `-Oct`.
//! - **Pitch-Synchronous TD-PSOLA / WSOLA Twin-Guitar Shifter:**
//!   - Locks dual-head Hann crossfade offsets to exact integer multiples of the detected
//!     fundamental period `k · T0` (with a fast WSOLA correlation fallback for chords /
//!     transients), eliminating 25–55 Hz out-of-phase splice warble on `+1 Oct` & large shifts.
//!   - Uses 4-point Catmull-Rom/Hermite interpolation + pre-shift anti-aliasing LPF
//!     (scaled to `1 / ratio`) to prevent Nyquist foldback at `2x` read speed.
//!   - Applies shift-proportional post-shift formant/cab taming so `+1 Oct` stays warm
//!     inside the 4x12 speaker envelope instead of shifting cab fizz into `6–10 kHz`,
//!     while `-1 Oct` stays tight below 80 Hz.
//! - **100% Real-Time Safe:** Zero heap allocations in `process()`.

use crate::dsp::amp::{AmpControl, MetalAmp};
use crate::dsp::cab::CabConvolver;
use crate::dsp::flush_denormal_f32;
use crate::dsp::mark_eq::MarkGraphicEq;
use crate::dsp::sneap_eq::PostCabPolish;
use crate::dsp::svf::{OnePoleLp, SvfMode, TptSvf};
use std::f32::consts::PI;

const BUF_LEN: usize = 16_384;
const BUF_MASK: usize = BUF_LEN - 1;
/// Minimum read delay in samples (keeps 4-point Hermite strictly in the past).
const D_MIN: f32 = 8.0;
const D_MARGIN: f32 = 24.0;
/// Decimated YIN ring buffer (scaled to ~12 kHz across 44.1..192 kHz, covering down to 50 Hz Drop-A/G#).
const YIN_TARGET_SR: f32 = 12_000.0;
const YIN_WIN: usize = 256;
const YIN_MAX_LAG: usize = 240; // ~50 Hz at 12 kHz (covers Drop-A 55 Hz & 7-string low B1 61.74 Hz)
const YIN_MIN_LAG: usize = 6;   // ~2000 Hz at 12 kHz
const YIN_HOP: usize = 96;      // ~8 ms analysis cadence at 12 kHz
const YIN_BUF_LEN: usize = YIN_WIN + YIN_MAX_LAG + 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarmScale {
    NaturalMinor = 0,
    HarmonicMinor = 1,
    Phrygian = 2,
    PhrygianDom = 3,
    Dorian = 4,
    Major = 5,
}

impl HarmScale {
    /// 7 scale degrees in semitones relative to tonic `0`.
    pub fn degrees(self) -> &'static [i32; 7] {
        match self {
            HarmScale::NaturalMinor => &[0, 2, 3, 5, 7, 8, 10],
            HarmScale::HarmonicMinor => &[0, 2, 3, 5, 7, 8, 11],
            HarmScale::Phrygian => &[0, 1, 3, 5, 7, 8, 10],
            HarmScale::PhrygianDom => &[0, 1, 4, 5, 7, 8, 10],
            HarmScale::Dorian => &[0, 2, 3, 5, 7, 9, 10],
            HarmScale::Major => &[0, 2, 4, 5, 7, 9, 11],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarmInterval {
    OctDown = 0,   // -12 st
    FifthDown = 1, // -4 scale degrees (typically -7 st)
    ThirdDown = 2, // -2 scale degrees (-3 or -4 st)
    ThirdUp = 3,   // +2 scale degrees (+3 or +4 st)
    FifthUp = 4,   // +4 scale degrees (+7 or +6 st)
    SixthUp = 5,   // +5 scale degrees (+8 or +9 st)
    OctUp = 6,     // +12 st
}

/// Compute the exact diatonic semitone offset for a detected MIDI note, tonic key (`0=C..11=B`),
/// scale, and requested harmony interval.
pub fn diatonic_shift_semitones(
    midi_note: i32,
    key_root: i32,
    scale: HarmScale,
    interval: HarmInterval,
) -> f32 {
    match interval {
        HarmInterval::OctDown => return -12.0,
        HarmInterval::OctUp => return 12.0,
        _ => {}
    }

    let step_delta: i32 = match interval {
        HarmInterval::FifthDown => -4,
        HarmInterval::ThirdDown => -2,
        HarmInterval::ThirdUp => 2,
        HarmInterval::FifthUp => 4,
        HarmInterval::SixthUp => 5,
        HarmInterval::OctDown | HarmInterval::OctUp => unreachable!(),
    };

    let degs = scale.degrees();
    let rel = (midi_note - key_root).rem_euclid(12);

    // Find nearest scale degree index (handles exact scale notes and chromatic passing tones)
    let mut best_idx = 0usize;
    let mut best_dist = 99_i32;
    for (idx, &d) in degs.iter().enumerate() {
        let raw = (rel - d).abs();
        let dist = raw.min(12 - raw);
        if dist < best_dist {
            best_dist = dist;
            best_idx = idx;
        }
    }

    let target_step = best_idx as i32 + step_delta;
    let oct_shift = target_step.div_euclid(7);
    let target_idx = target_step.rem_euclid(7) as usize;

    let src_deg = degs[best_idx];
    let dst_deg = degs[target_idx] + oct_shift * 12;
    (dst_deg - src_deg) as f32
}

#[derive(Debug, Clone)]
pub struct DiatonicHarmonizer {
    sr: f32,

    // Clean-DI pitch tracker state
    side_lp: OnePoleLp,
    yin_decim: usize,
    decim_cnt: usize,
    yin_buf: Vec<f32>,
    yin_write: usize,
    yin_hop_cnt: usize,
    yin_diff: Vec<f32>,
    last_midi_note: i32,
    candidate_midi: i32,
    candidate_streak: u8,
    has_pitch: bool,
    pitch_confident: bool,
    detected_period: f32,

    // Smooth shift, spread & wet state
    target_semitones: f32,
    smooth_semitones: f32,
    spread_smooth: f32,
    wet_smooth: f32,
    glide_coeff: f32,
    wet_coeff: f32,
    spread_coeff: f32,

    // Pitch-synchronous dual-head stereo grain shifter (TD-PSOLA / WSOLA)
    buf_l: Vec<f32>,
    buf_r: Vec<f32>,
    write_pos: usize,
    phase: f32,
    d1: f32,
    d2: f32,
    window_samples: f32,
    buffers_cleared: bool,

    // Pre-shift anti-aliasing LPF (prevents Nyquist foldback at >1x read speed)
    aa_lp_l: TptSvf,
    aa_lp_r: TptSvf,
    // Post-shift cab/formant taming filters (de-chipmunks +Oct, tightens -Oct)
    tone_lp_l: TptSvf,
    tone_lp_r: TptSvf,
    tone_shelf_l: TptSvf,
    tone_shelf_r: TptSvf,
    sub_hp_l: TptSvf,
    sub_hp_r: TptSvf,
    last_filter_st: f32,
}

impl DiatonicHarmonizer {
    pub fn new(sample_rate: f32) -> Self {
        let sr = sample_rate.max(8000.0);
        let mut h = Self {
            sr,
            side_lp: OnePoleLp::new(sr as f64, 1100.0),
            yin_decim: 4,
            decim_cnt: 0,
            yin_buf: vec![0.0; YIN_BUF_LEN],
            yin_write: 0,
            yin_hop_cnt: 0,
            yin_diff: vec![0.0; YIN_MAX_LAG + 1],
            last_midi_note: 52, // E3 default fallback
            candidate_midi: 52,
            candidate_streak: 0,
            has_pitch: false,
            pitch_confident: false,
            detected_period: sr / 220.0,
            target_semitones: 3.0,
            smooth_semitones: 3.0,
            spread_smooth: 0.5,
            wet_smooth: 0.0,
            glide_coeff: 0.004,
            wet_coeff: 0.0025,
            spread_coeff: 0.001,
            buf_l: vec![0.0; BUF_LEN],
            buf_r: vec![0.0; BUF_LEN],
            write_pos: 0,
            phase: 0.0,
            d1: 2144.0,
            d2: 1088.0,
            window_samples: 2112.0, // ~44 ms @ 48 kHz
            buffers_cleared: true,
            aa_lp_l: TptSvf::new(sr as f64, SvfMode::LowPass, 14_000.0, 0.707, 0.0),
            aa_lp_r: TptSvf::new(sr as f64, SvfMode::LowPass, 14_000.0, 0.707, 0.0),
            tone_lp_l: TptSvf::new(sr as f64, SvfMode::LowPass, 12_000.0, 0.707, 0.0),
            tone_lp_r: TptSvf::new(sr as f64, SvfMode::LowPass, 12_000.0, 0.707, 0.0),
            tone_shelf_l: TptSvf::new(sr as f64, SvfMode::HighShelf, 2_400.0, 0.707, 0.0),
            tone_shelf_r: TptSvf::new(sr as f64, SvfMode::HighShelf, 2_400.0, 0.707, 0.0),
            sub_hp_l: TptSvf::new(sr as f64, SvfMode::HighPass, 35.0, 0.707, 0.0),
            sub_hp_r: TptSvf::new(sr as f64, SvfMode::HighPass, 35.0, 0.707, 0.0),
            last_filter_st: f32::NAN,
        };
        h.set_sample_rate(sample_rate);
        h
    }

    pub fn set_sample_rate(&mut self, sample_rate: f32) {
        self.sr = sample_rate.max(8000.0);
        self.yin_decim = (self.sr / YIN_TARGET_SR).round().max(1.0) as usize;
        self.decim_cnt = 0;
        self.side_lp.set_cutoff(self.sr as f64, 1100.0);
        // 44 ms Hann window (capped to 6144 samples at 192 kHz) keeps splice cadence smooth
        // while staying well inside the 16384-sample ring buffer with stereo spread headroom.
        self.window_samples = (self.sr * 0.044).clamp(512.0, 6144.0);
        self.glide_coeff = (1.0 - (-1.0 / (0.006 * self.sr)).exp()).clamp(1e-4, 0.5);
        self.wet_coeff = (1.0 - (-1.0 / (0.008 * self.sr)).exp()).clamp(1e-4, 0.5);
        self.spread_coeff = (1.0 - (-1.0 / (0.020 * self.sr)).exp()).clamp(1e-4, 0.5);
        self.detected_period = (self.sr / 220.0).clamp(16.0, 4096.0);
        self.d1 = D_MIN + D_MARGIN + self.window_samples;
        self.d2 = D_MIN + D_MARGIN + self.window_samples * 0.5;

        let sr64 = self.sr as f64;
        self.aa_lp_l.set_sample_rate(sr64);
        self.aa_lp_r.set_sample_rate(sr64);
        self.tone_lp_l.set_sample_rate(sr64);
        self.tone_lp_r.set_sample_rate(sr64);
        self.tone_shelf_l.set_sample_rate(sr64);
        self.tone_shelf_r.set_sample_rate(sr64);
        self.sub_hp_l.set_sample_rate(sr64);
        self.sub_hp_r.set_sample_rate(sr64);
        self.last_filter_st = f32::NAN;
    }

    pub fn reset(&mut self) {
        self.side_lp.reset();
        self.decim_cnt = 0;
        self.yin_buf.fill(0.0);
        self.yin_write = 0;
        self.yin_hop_cnt = 0;
        self.yin_diff.fill(0.0);
        self.candidate_streak = 0;
        self.has_pitch = false;
        self.pitch_confident = false;
        self.detected_period = (self.sr / 220.0).clamp(16.0, 4096.0);
        self.buf_l.fill(0.0);
        self.buf_r.fill(0.0);
        self.write_pos = 0;
        self.phase = 0.0;
        self.d1 = D_MIN + D_MARGIN + self.window_samples;
        self.d2 = D_MIN + D_MARGIN + self.window_samples * 0.5;
        self.wet_smooth = 0.0;
        self.buffers_cleared = true;
        self.aa_lp_l.reset();
        self.aa_lp_r.reset();
        self.tone_lp_l.reset();
        self.tone_lp_r.reset();
        self.tone_shelf_l.reset();
        self.tone_shelf_r.reset();
        self.sub_hp_l.reset();
        self.sub_hp_r.reset();
        self.last_filter_st = f32::NAN;
    }

    /// Feed one sample from the clean gated DI so pitch tracking stays laser-accurate
    /// even under crushing high-gain rhythm/lead distortion.
    #[inline(always)]
    pub fn analyze_di(&mut self, di_sample: f32) {
        let lp = self.side_lp.process(di_sample);
        self.decim_cnt += 1;
        if self.decim_cnt < self.yin_decim {
            return;
        }
        self.decim_cnt = 0;

        self.yin_buf[self.yin_write] = lp;
        self.yin_write += 1;
        if self.yin_write >= YIN_BUF_LEN {
            self.yin_write = 0;
        }

        self.yin_hop_cnt += 1;
        if self.yin_hop_cnt >= YIN_HOP {
            self.yin_hop_cnt = 0;
            self.run_yin_detector();
        }
    }

    /// Fast zero-allocation YIN fundamental estimator on the ~12 kHz-decimated clean DI buffer.
    fn run_yin_detector(&mut self) {
        // Compute recent window energy; ignore silence/noise below ~-50 dBFS
        let mut energy = 0.0_f32;
        for i in 0..YIN_WIN {
            let idx = (self.yin_write + YIN_BUF_LEN - 1 - i) % YIN_BUF_LEN;
            let s = self.yin_buf[idx];
            energy += s * s;
        }
        let rms = (energy / YIN_WIN as f32).sqrt();
        if rms < 0.0032 {
            self.candidate_streak = 0;
            self.pitch_confident = false;
            return;
        }

        let decim_sr = self.sr / self.yin_decim as f32;
        let max_lag = YIN_MAX_LAG.min((decim_sr / 48.0).ceil() as usize);
        let min_lag = ((decim_sr / 1500.0).floor() as usize).max(YIN_MIN_LAG);
        self.yin_diff[0] = 1.0;

        let mut running_sum = 0.0_f32;
        let mut best_tau = 0usize;
        let mut best_val = 1.0_f32;
        let threshold = 0.22_f32;

        // Stride 2 over YIN_WIN halves CPU cost while keeping < 1 cent accuracy
        for tau in 1..=max_lag {
            let mut sum = 0.0_f32;
            let mut i = 0;
            while i < YIN_WIN {
                let i0 = (self.yin_write + YIN_BUF_LEN - 1 - i) % YIN_BUF_LEN;
                let i1 = (i0 + YIN_BUF_LEN - tau) % YIN_BUF_LEN;
                let d = self.yin_buf[i0] - self.yin_buf[i1];
                sum += d * d;
                i += 2;
            }
            running_sum += sum;
            let cmnd = if running_sum > 1e-12 {
                sum * (tau as f32) / running_sum
            } else {
                1.0
            };
            self.yin_diff[tau] = cmnd;

            if tau >= min_lag {
                if cmnd < threshold {
                    // Pick local minimum of first dip below threshold (avoids octave errors!)
                    if best_tau == 0 || cmnd < best_val {
                        best_val = cmnd;
                        best_tau = tau;
                    }
                } else if best_tau > 0 {
                    break;
                }
            }
        }

        if best_tau == 0 {
            self.pitch_confident = false;
            return;
        }

        // Parabolic interpolation around best_tau
        let tau_f = if best_tau > min_lag && best_tau < max_lag {
            let s0 = self.yin_diff[best_tau - 1];
            let s1 = self.yin_diff[best_tau];
            let s2 = self.yin_diff[best_tau + 1];
            let denom = s0 - 2.0 * s1 + s2;
            if denom.abs() > 1e-6 {
                let shift = (0.5 * (s0 - s2) / denom).clamp(-0.5, 0.5);
                best_tau as f32 + shift
            } else {
                best_tau as f32
            }
        } else {
            best_tau as f32
        };

        let freq = decim_sr / tau_f.max(1.0);
        if !(48.0..=1500.0).contains(&freq) {
            self.pitch_confident = false;
            return;
        }

        // Continuous sub-sample fundamental period for phase-locked TD-PSOLA grain crossfades
        self.detected_period = (self.sr / freq).clamp(16.0, 4096.0);
        self.pitch_confident = best_val < 0.18;

        let midi = (69.0 + 12.0 * (freq / 440.0).log2()).round() as i32;
        if midi == self.candidate_midi {
            self.candidate_streak = self.candidate_streak.saturating_add(1);
        } else {
            self.candidate_midi = midi;
            self.candidate_streak = 1;
        }

        // Require 2 consecutive matching frames (~16 ms) for rock-solid note lock
        if self.candidate_streak >= 2 || !self.has_pitch {
            self.last_midi_note = midi;
            self.has_pitch = true;
        }
    }

    /// 4-point Catmull-Rom / Hermite interpolation (eliminates linear-interp HF hash at 2x speed).
    #[inline(always)]
    fn read_hermite(buf: &[f32], pos: f32) -> f32 {
        let mut p = pos;
        while p < 0.0 {
            p += BUF_LEN as f32;
        }
        let i1 = (p as usize) & BUF_MASK;
        let i0 = (i1 + BUF_LEN - 1) & BUF_MASK;
        let i2 = (i1 + 1) & BUF_MASK;
        let i3 = (i1 + 2) & BUF_MASK;
        let f = p - p.floor();

        let y0 = buf[i0];
        let y1 = buf[i1];
        let y2 = buf[i2];
        let y3 = buf[i3];

        let c0 = y1;
        let c1 = 0.5 * (y2 - y0);
        let c2 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
        let c3 = 0.5 * (y3 - y0) + 1.5 * (y1 - y2);
        ((c3 * f + c2) * f + c1) * f + c0
    }

    /// Update pre-shift anti-aliasing & post-shift formant/cab-taming filters when shift changes.
    #[inline(always)]
    fn update_shifter_filters(&mut self, shift_st: f32, ratio: f32) {
        if (shift_st - self.last_filter_st).abs() < 0.05 {
            return;
        }
        self.last_filter_st = shift_st;

        // 1. Pre-shift anti-aliasing LPF: strongly suppresses > fs/(2*ratio) before reading at >1x
        let nyq_guard = (0.44 * self.sr).max(3000.0);
        let aa_fc = if ratio > 1.02 {
            (0.34 * self.sr / ratio).clamp(2200.0, nyq_guard)
        } else {
            nyq_guard
        };
        self.aa_lp_l
            .set_params(SvfMode::LowPass, aa_fc as f64, 0.707, 0.0);
        self.aa_lp_r
            .set_params(SvfMode::LowPass, aa_fc as f64, 0.707, 0.0);

        // 2. Post-shift cab formant tamer on upward shifts:
        //    +3rd (+3 st): LPF ~7.8 kHz, shelf 0 dB -> preserves crisp twin-guitar bite.
        //    +Oct (+12 st): LPF ~4.6 kHz, shelf -3.5 dB @ 2.4 kHz -> stays inside 4x12 cab warmth!
        let up_norm = (shift_st / 12.0).clamp(0.0, 1.0);
        let tone_fc = (11_500.0 * (4_600.0_f32 / 11_500.0).powf(up_norm)).min(nyq_guard);
        let shelf_db = -3.5 * ((shift_st - 4.0) / 8.0).clamp(0.0, 1.0);
        self.tone_lp_l
            .set_params(SvfMode::LowPass, tone_fc as f64, 0.707, 0.0);
        self.tone_lp_r
            .set_params(SvfMode::LowPass, tone_fc as f64, 0.707, 0.0);
        self.tone_shelf_l
            .set_params(SvfMode::HighShelf, 2_400.0, 0.707, shelf_db as f64);
        self.tone_shelf_r
            .set_params(SvfMode::HighShelf, 2_400.0, 0.707, shelf_db as f64);

        // 3. Downward-shift sub-rumble tightener (-1 Oct tightens <82 Hz flub on 7-string low B)
        let dn_norm = (-shift_st / 12.0).clamp(0.0, 1.0);
        let sub_fc = 30.0 + 52.0 * dn_norm;
        self.sub_hp_l
            .set_params(SvfMode::HighPass, sub_fc as f64, 0.707, 0.0);
        self.sub_hp_r
            .set_params(SvfMode::HighPass, sub_fc as f64, 0.707, 0.0);
    }

    /// Compute the phase-aligned starting delay for a head whose Hann weight just hit `0.0`.
    /// - When YIN is locked on a single note (`pitch_confident`), locks `d_new - other_d` to an
    ///   exact integer multiple `k * T0` of the fundamental period (zero crossfade comb warble!).
    /// - Otherwise (chords / transients), runs a tiny 33-lag WSOLA correlation snap.
    fn compute_aligned_reset_delay(&self, other_d: f32, ratio: f32, max_stereo_off: f32) -> f32 {
        let d_max_safe = (BUF_LEN as f32) - max_stereo_off - 16.0;
        let min_low = D_MIN + D_MARGIN;

        if ratio >= 1.0 {
            let min_start = (min_low + self.window_samples).min(d_max_safe - 32.0);
            if self.pitch_confident && self.detected_period >= 16.0 && self.detected_period <= 4096.0
            {
                let t0 = self.detected_period;
                let k = ((min_start - other_d) / t0).ceil().max(0.0);
                let mut cand = other_d + k * t0;
                if cand > d_max_safe {
                    let steps_back = ((cand - d_max_safe) / t0).ceil();
                    cand -= steps_back * t0;
                }
                return cand.clamp(min_start, d_max_safe);
            }
            let nom = (min_start + 128.0).min(d_max_safe - 128.0);
            self.wsola_snap(other_d, nom, min_start, d_max_safe)
        } else {
            let max_start = (d_max_safe - self.window_samples - D_MARGIN).max(min_low + 32.0);
            if self.pitch_confident && self.detected_period >= 16.0 && self.detected_period <= 4096.0
            {
                let t0 = self.detected_period;
                let k = ((other_d - min_low) / t0).floor();
                let mut cand = other_d - k * t0;
                if cand > max_start {
                    let steps_back = ((cand - max_start) / t0).ceil();
                    cand -= steps_back * t0;
                }
                return cand.clamp(min_low, max_start);
            }
            let nom = (min_low + 128.0).min(max_start - 128.0).max(min_low);
            self.wsola_snap(other_d, nom, min_low, max_start)
        }
    }

    /// Lightweight 33-lag WSOLA waveform phase snap used only when YIN is unlocked (chords/attacks).
    fn wsola_snap(&self, other_d: f32, nom: f32, d_lo: f32, d_hi: f32) -> f32 {
        let wp = self.write_pos as isize;
        let ref_base = wp - other_d.round() as isize;
        let step = (8.0 * self.sr / 48_000.0).round().max(1.0) as isize;
        let stride = (4.0 * self.sr / 48_000.0).round().max(1.0) as isize;

        let mut best_d = nom.clamp(d_lo, d_hi);
        let mut best_corr = f32::NEG_INFINITY;

        for m in -16..=16_isize {
            let cand = nom + (m * step) as f32;
            if cand < d_lo || cand > d_hi {
                continue;
            }
            let cand_base = wp - cand.round() as isize;
            let mut dot = 0.0_f32;
            for j in 0..16_isize {
                let off = j * stride;
                let idx_a = (ref_base - off).rem_euclid(BUF_LEN as isize) as usize;
                let idx_b = (cand_base - off).rem_euclid(BUF_LEN as isize) as usize;
                dot += self.buf_l[idx_a] * self.buf_l[idx_b];
            }
            if dot > best_corr {
                best_corr = dot;
                best_d = cand;
            }
        }
        best_d
    }

    /// Process post-cab stereo audio, blending the diatonic harmony voice with `mix` and
    /// stereo-spreading the shifted voice via `spread` (`0.0` = centered mono .. `1.0` = wide stereo).
    /// Returns `((left, right), detected_midi_note, active_semitone_shift)`.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub fn process(
        &mut self,
        in_l: f32,
        in_r: f32,
        enabled: bool,
        key_root: i32,
        scale: HarmScale,
        interval: HarmInterval,
        mix: f32,
        spread: f32,
    ) -> ((f32, f32), i32, f32) {
        let target_wet = if enabled { mix.clamp(0.0, 1.0) } else { 0.0 };
        self.wet_smooth =
            flush_denormal_f32(self.wet_smooth + (target_wet - self.wet_smooth) * self.wet_coeff);

        if self.wet_smooth < 1e-4 && !enabled {
            if !self.buffers_cleared {
                self.buf_l.fill(0.0);
                self.buf_r.fill(0.0);
                self.write_pos = 0;
                self.phase = 0.0;
                self.d1 = D_MIN + D_MARGIN + self.window_samples;
                self.d2 = D_MIN + D_MARGIN + self.window_samples * 0.5;
                self.wet_smooth = 0.0;
                self.aa_lp_l.reset();
                self.aa_lp_r.reset();
                self.tone_lp_l.reset();
                self.tone_lp_r.reset();
                self.tone_shelf_l.reset();
                self.tone_shelf_r.reset();
                self.sub_hp_l.reset();
                self.sub_hp_r.reset();
                self.buffers_cleared = true;
            }
            return (
                (in_l, in_r),
                if self.has_pitch {
                    self.last_midi_note
                } else {
                    -1
                },
                0.0,
            );
        }

        // Update target semitone shift from locked DI note + key/scale/interval
        let note_for_calc = if self.has_pitch {
            self.last_midi_note
        } else {
            key_root + 48
        };
        self.target_semitones = diatonic_shift_semitones(note_for_calc, key_root, scale, interval);

        let target_spread = spread.clamp(0.0, 1.0);
        if self.buffers_cleared {
            // Snap cleanly on wake from idle bypass (avoids initial pitch-glide & spread swoop)
            self.smooth_semitones = self.target_semitones;
            self.spread_smooth = target_spread;
            self.phase = 0.0;
            let init_ratio = 2.0_f32.powf(self.smooth_semitones / 12.0);
            if init_ratio >= 1.0 {
                self.d1 = D_MIN + D_MARGIN + self.window_samples;
                self.d2 = D_MIN + D_MARGIN + self.window_samples * 0.5;
            } else {
                self.d1 = D_MIN + D_MARGIN;
                self.d2 = D_MIN + D_MARGIN + self.window_samples * 0.5;
            }
            self.buffers_cleared = false;
        } else {
            // Smooth glide (~6 ms) avoids clicks when interval flips between +3 and +4 semitones
            self.smooth_semitones +=
                (self.target_semitones - self.smooth_semitones) * self.glide_coeff;
            self.spread_smooth = flush_denormal_f32(
                self.spread_smooth + (target_spread - self.spread_smooth) * self.spread_coeff,
            );
        }

        let ratio = 2.0_f32.powf(self.smooth_semitones / 12.0);
        self.update_shifter_filters(self.smooth_semitones, ratio);

        // Pre-shift anti-aliasing filter (keeps buffers warm & kills > fs/(2*ratio) foldback)
        let filt_l = self.aa_lp_l.process(in_l);
        let filt_r = self.aa_lp_r.process(in_r);
        let write_l = if ratio > 1.02 { filt_l } else { in_l };
        let write_r = if ratio > 1.02 { filt_r } else { in_r };
        self.buf_l[self.write_pos] = write_l;
        self.buf_r[self.write_pos] = write_r;

        // Monotonic master crossfade phasor in [0, 1); w1 == 0 at wrap 1->0, w2 == 0 at 0.5.
        let max_stereo_off = (self.sr * 0.016).min(2048.0);
        let prev_phase = self.phase;
        let phase_inc = (1.0 - ratio).abs() / self.window_samples;
        self.phase += phase_inc;

        // Advance both read heads at exact pitch-shift rate (preserves constant d1 - d2 phase lock!)
        let d_step = 1.0 - ratio;
        self.d1 += d_step;
        self.d2 += d_step;

        if self.phase >= 1.0 {
            self.phase -= 1.0;
            // Head 1 Hann weight just crossed 0.0 -> snap Head 1 phase-locked to Head 2
            self.d1 = self.compute_aligned_reset_delay(self.d2, ratio, max_stereo_off);
        }
        if prev_phase < 0.5 && self.phase >= 0.5 {
            // Head 2 Hann weight just crossed 0.0 -> snap Head 2 phase-locked to Head 1
            self.d2 = self.compute_aligned_reset_delay(self.d1, ratio, max_stereo_off);
        }

        let p1 = self.phase;
        let p2 = (self.phase + 0.5).rem_euclid(1.0);
        let w1 = 0.5 - 0.5 * (2.0 * PI * p1).cos();
        let w2 = 0.5 - 0.5 * (2.0 * PI * p2).cos();

        // User-controlled smooth stereo Haas spread on the shifted voice (0 ms = mono .. 16 ms = wide)
        let stereo_off = self.spread_smooth * max_stereo_off;
        let max_read = (BUF_LEN as f32) - stereo_off - 4.0;
        let d1_safe = self.d1.clamp(4.0, max_read);
        let d2_safe = self.d2.clamp(4.0, max_read);

        let wp = self.write_pos as f32;
        let mut hl = Self::read_hermite(&self.buf_l, wp - d1_safe) * w1
            + Self::read_hermite(&self.buf_l, wp - d2_safe) * w2;
        let mut hr = Self::read_hermite(&self.buf_r, wp - d1_safe - stereo_off) * w1
            + Self::read_hermite(&self.buf_r, wp - d2_safe - stereo_off) * w2;

        // Post-shift cab formant taming (warm 4x12 ceiling on +Oct, tight sub HPF on -Oct)
        let tl_lp = self.tone_lp_l.process(hl);
        let tr_lp = self.tone_lp_r.process(hr);
        let tl_sh = self.tone_shelf_l.process(tl_lp);
        let tr_sh = self.tone_shelf_r.process(tr_lp);
        let tl_hp = self.sub_hp_l.process(hl);
        let tr_hp = self.sub_hp_r.process(hr);
        if self.smooth_semitones > 0.5 {
            hl = tl_sh;
            hr = tr_sh;
        } else if self.smooth_semitones < -0.5 {
            hl = tl_hp;
            hr = tr_hp;
        }

        self.write_pos = (self.write_pos + 1) & BUF_MASK;

        // Equal-power-ish dry/wet blend so engaging harmony keeps punchy lead level
        let dry_g = (1.0 - self.wet_smooth * 0.45).clamp(0.45, 1.0);
        let wet_g = self.wet_smooth * 0.92;
        let out_l = in_l * dry_g + hl * wet_g;
        let out_r = in_r * dry_g + hr * wet_g;

        (
            (out_l, out_r),
            if self.has_pitch {
                self.last_midi_note
            } else {
                -1
            },
            self.target_semitones,
        )
    }

    /// Pre-amp clean-DI mono pitch shifter for Twin-Guitar Rig mode (Option A).
    /// Runs the same pitch-locked TD-PSOLA/WSOLA + 4-pt Hermite + pre-shift anti-aliasing engine
    /// on the clean pre-distortion guitar signal, outputting 100% wet shifted clean DI with ZERO
    /// post-cab formant filtering so the dedicated 2nd Amp + Cab IR provides authentic speaker tone.
    #[inline(always)]
    pub fn process_clean_mono(
        &mut self,
        clean_in: f32,
        enabled: bool,
        key_root: i32,
        scale: HarmScale,
        interval: HarmInterval,
    ) -> (f32, i32, f32) {
        if !enabled {
            if !self.buffers_cleared {
                self.reset();
            }
            return (0.0, -1, 0.0);
        }

        let note_for_calc = if self.has_pitch {
            self.last_midi_note
        } else {
            key_root + 48
        };
        self.target_semitones = diatonic_shift_semitones(note_for_calc, key_root, scale, interval);

        if self.buffers_cleared {
            self.smooth_semitones = self.target_semitones;
            self.phase = 0.0;
            let init_ratio = 2.0_f32.powf(self.smooth_semitones / 12.0);
            if init_ratio >= 1.0 {
                self.d1 = D_MIN + D_MARGIN + self.window_samples;
                self.d2 = D_MIN + D_MARGIN + self.window_samples * 0.5;
            } else {
                self.d1 = D_MIN + D_MARGIN;
                self.d2 = D_MIN + D_MARGIN + self.window_samples * 0.5;
            }
            self.buffers_cleared = false;
        } else {
            self.smooth_semitones +=
                (self.target_semitones - self.smooth_semitones) * self.glide_coeff;
        }

        let ratio = 2.0_f32.powf(self.smooth_semitones / 12.0);
        self.update_shifter_filters(self.smooth_semitones, ratio);

        let filt = self.aa_lp_l.process(clean_in);
        self.buf_l[self.write_pos] = if ratio > 1.02 { filt } else { clean_in };

        let prev_phase = self.phase;
        let phase_inc = (1.0 - ratio).abs() / self.window_samples;
        self.phase += phase_inc;

        let d_step = 1.0 - ratio;
        self.d1 += d_step;
        self.d2 += d_step;

        if self.phase >= 1.0 {
            self.phase -= 1.0;
            self.d1 = self.compute_aligned_reset_delay(self.d2, ratio, 0.0);
        }
        if prev_phase < 0.5 && self.phase >= 0.5 {
            self.d2 = self.compute_aligned_reset_delay(self.d1, ratio, 0.0);
        }

        let p1 = self.phase;
        let p2 = (self.phase + 0.5).rem_euclid(1.0);
        let w1 = 0.5 - 0.5 * (2.0 * PI * p1).cos();
        let w2 = 0.5 - 0.5 * (2.0 * PI * p2).cos();

        let max_read = (BUF_LEN as f32) - 4.0;
        let d1_safe = self.d1.clamp(4.0, max_read);
        let d2_safe = self.d2.clamp(4.0, max_read);

        let wp = self.write_pos as f32;
        let shifted = Self::read_hermite(&self.buf_l, wp - d1_safe) * w1
            + Self::read_hermite(&self.buf_l, wp - d2_safe) * w2;

        self.write_pos = (self.write_pos + 1) & BUF_MASK;

        (
            shifted,
            if self.has_pitch {
                self.last_midi_note
            } else {
                -1
            },
            self.target_semitones,
        )
    }
}

const TWIN_SPREAD_LEN: usize = 4096;
const TWIN_SPREAD_MASK: usize = TWIN_SPREAD_LEN - 1;

/// Dedicated Pre-Amp Split Twin-Guitar Harmonizer Rig (Option A).
///
/// Active ONLY when `harm_enabled && harm_twin_rig` (0% CPU when disabled):
/// `Clean DI -> Pitch-Locked Shifter -> Dedicated Mono MetalAmp -> MarkGraphicEq ->`
/// `CabConvolver (synced to Cab A) -> PostCabPolish -> Stereo Haas Spread + Merge before StereoFxChain`.
pub struct TwinHarmonyRig {
    pub shifter: DiatonicHarmonizer,
    pub amp: MetalAmp,
    pub mark_eq: MarkGraphicEq,
    pub cab: CabConvolver,
    pub foh_polish: PostCabPolish,
    pub iem_polish: PostCabPolish,
    pub block_buf: Vec<f32>,
    spread_buf_foh: Vec<f32>,
    spread_buf_iem: Vec<f32>,
    spread_write: usize,
    spread_smooth: f32,
    wet_smooth: f32,
    spread_coeff: f32,
    wet_coeff: f32,
    sr: f32,
    active: bool,
    pub last_midi: i32,
    pub last_st: f32,
}

impl TwinHarmonyRig {
    pub fn new(sample_rate: f32, max_block_size: usize, initial_ir: &[f32]) -> Self {
        let sr = sample_rate.max(8000.0);
        let mut cab = CabConvolver::new();
        cab.prepare(max_block_size.max(256), initial_ir);
        let mut rig = Self {
            shifter: DiatonicHarmonizer::new(sr),
            amp: MetalAmp::new(sr as f64),
            mark_eq: MarkGraphicEq::new(sr as f64),
            cab,
            foh_polish: PostCabPolish::new(sr),
            iem_polish: PostCabPolish::new(sr),
            block_buf: vec![0.0; max_block_size.max(256)],
            spread_buf_foh: vec![0.0; TWIN_SPREAD_LEN],
            spread_buf_iem: vec![0.0; TWIN_SPREAD_LEN],
            spread_write: 0,
            spread_smooth: 0.5,
            wet_smooth: 0.0,
            spread_coeff: 0.001,
            wet_coeff: 0.0025,
            sr,
            active: false,
            last_midi: -1,
            last_st: 0.0,
        };
        rig.update_rates(sr);
        rig
    }

    fn update_rates(&mut self, sample_rate: f32) {
        self.sr = sample_rate.max(8000.0);
        self.wet_coeff = (1.0 - (-1.0 / (0.008 * self.sr)).exp()).clamp(1e-4, 0.5);
        self.spread_coeff = (1.0 - (-1.0 / (0.020 * self.sr)).exp()).clamp(1e-4, 0.5);
    }

    pub fn prepare(&mut self, sample_rate: f32, max_block_size: usize, initial_ir: &[f32]) {
        self.update_rates(sample_rate);
        self.shifter.set_sample_rate(self.sr);
        self.amp.set_sample_rate(self.sr as f64);
        self.mark_eq.set_sample_rate(self.sr as f64);
        self.cab.prepare(max_block_size.max(256), initial_ir);
        self.foh_polish.set_sample_rate(self.sr);
        self.iem_polish.set_sample_rate(self.sr);
        if self.block_buf.len() < max_block_size.max(256) {
            self.block_buf.resize(max_block_size.max(256), 0.0);
        }
        self.reset();
    }

    pub fn set_ir_realtime(&mut self, ir: &[f32]) {
        self.cab.set_ir_realtime(ir);
    }

    pub fn reset(&mut self) {
        self.shifter.reset();
        self.amp.reset();
        self.mark_eq.reset();
        self.cab.reset();
        self.foh_polish.reset();
        self.iem_polish.reset();
        self.block_buf.fill(0.0);
        self.spread_buf_foh.fill(0.0);
        self.spread_buf_iem.fill(0.0);
        self.spread_write = 0;
        self.wet_smooth = 0.0;
        self.active = false;
        self.last_midi = -1;
        self.last_st = 0.0;
    }

    /// Returns `true` while Twin Rig is enabled OR smoothly ramping down to silence (~20–30 ms).
    /// Once faded out (`wet_smooth < 1e-4`), resets state automatically and returns `false`
    /// so Twin Rig uses 0% CPU when idle while guaranteeing click-free turn-off & mode switches.
    #[inline(always)]
    pub fn prepare_block(&mut self, target_active: bool) -> bool {
        if target_active {
            return true;
        }
        if self.active && self.wet_smooth >= 1e-4 {
            return true;
        }
        if self.active {
            self.reset();
        }
        false
    }

    /// Stage A (per-sample): pitch-shift clean pre-amp DI and run dedicated mono Amp + Mark V EQ.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub fn process_pre_cab_sample(
        &mut self,
        idx: usize,
        gated_di: f32,
        comped_di: f32,
        ctrl: &AmpControl,
        mark_eq_on: bool,
        geq_gains: [f32; 5],
        key_root: i32,
        scale: HarmScale,
        interval: HarmInterval,
    ) {
        if !self.active {
            self.active = true;
            self.wet_smooth = 0.0;
        }
        self.shifter.analyze_di(gated_di);
        let (shifted_clean, midi, st) =
            self.shifter
                .process_clean_mono(comped_di, true, key_root, scale, interval);
        self.last_midi = midi;
        self.last_st = st;

        // Single focused voice on the harmony amp (skip parallel 3rd amp B to save ~40% CPU)
        let harm_ctrl = AmpControl {
            dual_amp: false,
            ..*ctrl
        };
        let amped = self.amp.process(shifted_clean, &harm_ctrl);
        let pre_cab = self.mark_eq.process(amped, mark_eq_on, geq_gains);
        if idx < self.block_buf.len() {
            self.block_buf[idx] = pre_cab;
        }
    }

    /// Stage B (per-block): zero-latency partitioned FFT convolution through synced Cab A IR.
    #[inline(always)]
    pub fn process_cab_block(&mut self, frames: usize, cab_enabled: bool) {
        if cab_enabled && frames > 0 {
            let n = frames.min(self.block_buf.len());
            self.cab.process_block_in_place(&mut self.block_buf[..n]);
        }
    }

    #[inline(always)]
    fn read_spread_hermite(buf: &[f32], pos: f32) -> f32 {
        let mut p = pos;
        while p < 0.0 {
            p += TWIN_SPREAD_LEN as f32;
        }
        let i1 = (p as usize) & TWIN_SPREAD_MASK;
        let i0 = (i1 + TWIN_SPREAD_LEN - 1) & TWIN_SPREAD_MASK;
        let i2 = (i1 + 1) & TWIN_SPREAD_MASK;
        let i3 = (i1 + 2) & TWIN_SPREAD_MASK;
        let f = p - p.floor();

        let y0 = buf[i0];
        let y1 = buf[i1];
        let y2 = buf[i2];
        let y3 = buf[i3];

        let c0 = y1;
        let c1 = 0.5 * (y2 - y0);
        let c2 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
        let c3 = 0.5 * (y3 - y0) + 1.5 * (y1 - y2);
        ((c3 * f + c2) * f + c1) * f + c0
    }

    /// Stage C (per-sample): apply PostCabPolish, Volume Swell, smooth Stereo Haas Spread, and
    /// return `((dry_g, wet_g), (foh_hl, foh_hr), (iem_hl, iem_hr))` to blend with main guitar.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub fn process_post_cab_sample(
        &mut self,
        idx: usize,
        chug_tamer: f32,
        cab_enabled: bool,
        primary_room_thump: bool,
        iem_room_thump: bool,
        run_split_iem: bool,
        swell: f32,
        target_active: bool,
        mix: f32,
        spread: f32,
    ) -> ((f32, f32), (f32, f32), (f32, f32)) {
        let raw_cab = self.block_buf.get(idx).copied().unwrap_or(0.0);
        let cab_s = if raw_cab.is_finite() { raw_cab } else { 0.0 };

        let target_wet = if target_active {
            mix.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let target_spread = spread.clamp(0.0, 1.0);
        if self.wet_smooth == 0.0 {
            self.spread_smooth = target_spread;
        } else {
            self.spread_smooth = flush_denormal_f32(
                self.spread_smooth + (target_spread - self.spread_smooth) * self.spread_coeff,
            );
        }
        self.wet_smooth =
            flush_denormal_f32(self.wet_smooth + (target_wet - self.wet_smooth) * self.wet_coeff);

        let max_stereo_off = (self.sr * 0.016).min(2048.0);
        let stereo_off = self.spread_smooth * max_stereo_off;
        let wp = self.spread_write;

        let foh_s = self
            .foh_polish
            .process(cab_s, chug_tamer, cab_enabled, primary_room_thump)
            .0
            * swell;
        self.spread_buf_foh[wp] = foh_s;
        let foh_hr = if stereo_off > 1e-3 {
            Self::read_spread_hermite(&self.spread_buf_foh, wp as f32 - stereo_off)
        } else {
            foh_s
        };

        let (iem_hl, iem_hr) = if run_split_iem {
            let iem_s = self
                .iem_polish
                .process(cab_s, chug_tamer, cab_enabled, iem_room_thump)
                .0
                * swell;
            self.spread_buf_iem[wp] = iem_s;
            let hr = if stereo_off > 1e-3 {
                Self::read_spread_hermite(&self.spread_buf_iem, wp as f32 - stereo_off)
            } else {
                iem_s
            };
            (iem_s, hr)
        } else {
            (foh_s, foh_hr)
        };

        self.spread_write = (wp + 1) & TWIN_SPREAD_MASK;

        let dry_g = (1.0 - self.wet_smooth * 0.45).clamp(0.45, 1.0);
        let wet_g = self.wet_smooth * 0.92;
        ((dry_g, wet_g), (foh_s, foh_hr), (iem_hl, iem_hr))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    fn dft_mag_at_hz(samples: &[f32], sr: f32, freq_hz: f32) -> f32 {
        let n = samples.len() as f32;
        let mut re = 0.0_f64;
        let mut im = 0.0_f64;
        let w = (TAU as f64) * (freq_hz as f64) / (sr as f64);
        for (i, &s) in samples.iter().enumerate() {
            // Hann window to avoid spectral leakage
            let win = 0.5 - 0.5 * ((TAU as f64) * (i as f64) / (n as f64)).cos();
            let v = (s as f64) * win;
            let ang = w * (i as f64);
            re += v * ang.cos();
            im -= v * ang.sin();
        }
        (re * re + im * im).sqrt() as f32 / (0.5 * n)
    }

    #[test]
    fn harmonizer_tracks_low_7string_strings_at_48k_88k_96k_192k_and_clears_on_bypass() {
        for &sr in &[48_000.0_f32, 88_200.0, 96_000.0, 192_000.0] {
            let mut h = DiatonicHarmonizer::new(sr);
            let samples = (sr * 0.25) as usize;
            let mut detected = -1;
            // Drop-A (A1 = 55.0 Hz, MIDI 33) & 7-string Low B1 (61.74 Hz, MIDI 35)
            for &(freq, expected_midi) in &[(55.0_f32, 33), (61.7354, 35)] {
                h.reset();
                for n in 0..samples {
                    let s = 0.35 * (TAU * freq * n as f32 / sr).sin();
                    h.analyze_di(s);
                    let ((yl, yr), m, _) = h.process(
                        s,
                        s,
                        true,
                        9,
                        HarmScale::NaturalMinor,
                        HarmInterval::ThirdUp,
                        0.5,
                        0.5,
                    );
                    assert!(yl.is_finite() && yr.is_finite());
                    detected = m;
                }
                assert_eq!(
                    detected, expected_midi,
                    "sr={sr} freq={freq}: expected MIDI {expected_midi}, got {detected}"
                );
            }
        }

        // Verify disabling clears stale delay ring so re-enabling in silence leaks zero audio
        let sr = 48_000.0_f32;
        let mut h = DiatonicHarmonizer::new(sr);
        for n in 0..6000 {
            let s = 0.4 * (TAU * 440.0 * n as f32 / sr).sin();
            h.process(
                s,
                s,
                true,
                9,
                HarmScale::NaturalMinor,
                HarmInterval::ThirdUp,
                0.8,
                0.5,
            );
        }
        // Let wet_smooth ramp fully down into idle bypass
        for _ in 0..8000 {
            h.process(
                0.0,
                0.0,
                false,
                9,
                HarmScale::NaturalMinor,
                HarmInterval::ThirdUp,
                0.8,
                0.5,
            );
        }
        // Re-enable with exact silence -> must output exact silence (no stale buffer replay)
        let mut leak = 0.0_f32;
        for _ in 0..2048 {
            let ((yl, yr), _, _) = h.process(
                0.0,
                0.0,
                true,
                9,
                HarmScale::NaturalMinor,
                HarmInterval::ThirdUp,
                0.8,
                0.5,
            );
            leak = leak.max(yl.abs().max(yr.abs()));
        }
        assert!(leak < 1e-6, "stale audio leaked on harmonizer re-enable: {leak}");
    }

    #[test]
    fn octave_up_is_phase_locked_with_low_warble_and_clean_pitch() {
        let sr = 48_000.0_f32;
        let mut h = DiatonicHarmonizer::new(sr);
        let f0 = 220.0_f32; // A3 -> +1 Oct = 440 Hz
        let mut wet_only = Vec::with_capacity(24_000);

        for n in 0..36_000 {
            // Pure fundamental + 2nd/3rd harmonics like a real guitar note
            let s = 0.30 * (TAU * f0 * n as f32 / sr).sin()
                + 0.12 * (TAU * 2.0 * f0 * n as f32 / sr).sin()
                + 0.06 * (TAU * 3.0 * f0 * n as f32 / sr).sin();
            h.analyze_di(s);
            let ((yl, _yr), _, st) = h.process(
                s,
                s,
                true,
                9,
                HarmScale::NaturalMinor,
                HarmInterval::OctUp,
                1.0,
                0.0,
            );
            assert!((st - 12.0).abs() < 1e-3);
            if n >= 12_000 {
                // Subtract dry component (dry_g = 0.55 at mix=1.0) to inspect pure shifted voice
                wet_only.push(yl - s * 0.55);
            }
        }

        // Dominant shifted fundamental at 440 Hz should tower >25 dB above splice-rate warble sidebands
        let mag_440 = dft_mag_at_hz(&wet_only, sr, 440.0);
        let mut max_sideband = 1e-9_f32;
        for &sb in &[417.3_f32, 462.7, 394.5, 485.5] {
            max_sideband = max_sideband.max(dft_mag_at_hz(&wet_only, sr, sb));
        }
        let snr_db = 20.0 * (mag_440 / max_sideband).log10();
        assert!(
            snr_db > 25.0,
            "+1 Oct splice warble sidebands too loud: 440 Hz / sideband = {snr_db:.1} dB"
        );

        // Steady-state 15 ms RMS envelope ripple must stay tight (< 0.6 dB; naive shifter > 6 dB)
        let win = 720usize;
        let mut min_rms = f32::INFINITY;
        let mut max_rms = 0.0_f32;
        for chunk in wet_only.chunks_exact(win) {
            let rms = (chunk.iter().map(|v| v * v).sum::<f32>() / win as f32).sqrt();
            min_rms = min_rms.min(rms);
            max_rms = max_rms.max(rms);
        }
        let ripple_db = 20.0 * (max_rms / min_rms.max(1e-9)).log10();
        assert!(
            ripple_db < 0.6,
            "+1 Oct amplitude warble ripple too high: {ripple_db:.2} dB"
        );
    }

    #[test]
    fn octave_up_tames_high_formant_fizz_and_spread_controls_stereo_width() {
        let sr = 48_000.0_f32;

        // 1. High-frequency aliasing suppression: 16 kHz input @ 2x would fold to 16 kHz/8 kHz without AA
        let mut h_aa = DiatonicHarmonizer::new(sr);
        let mut alias_energy = 0.0_f64;
        for n in 0..12_000 {
            let s = 0.4 * (TAU * 16_000.0 * n as f32 / sr).sin();
            let ((yl, _), _, _) = h_aa.process(
                s,
                s,
                true,
                9,
                HarmScale::NaturalMinor,
                HarmInterval::OctUp,
                1.0,
                0.0,
            );
            if n >= 6_000 {
                let wet = (yl - s * 0.55) as f64;
                alias_energy += wet * wet;
            }
        }
        let alias_rms = (alias_energy / 6_000.0).sqrt();
        assert!(
            alias_rms < 0.05,
            "pre-shift anti-aliasing did not suppress 16 kHz 2x foldback: rms={alias_rms:.4}"
        );

        // 2. Spread = 0.0 -> exact mono (L == R); Spread = 1.0 -> clear L/R stereo decorrelation
        let mut h_mono = DiatonicHarmonizer::new(sr);
        let mut h_wide = DiatonicHarmonizer::new(sr);
        let mut max_mono_diff = 0.0_f32;
        let mut wide_diff_energy = 0.0_f64;
        for n in 0..16_000 {
            let s = 0.35 * (TAU * 220.0 * n as f32 / sr).sin();
            h_mono.analyze_di(s);
            h_wide.analyze_di(s);
            let ((ml, mr), _, _) = h_mono.process(
                s,
                s,
                true,
                9,
                HarmScale::NaturalMinor,
                HarmInterval::OctUp,
                0.8,
                0.0,
            );
            let ((wl, wr), _, _) = h_wide.process(
                s,
                s,
                true,
                9,
                HarmScale::NaturalMinor,
                HarmInterval::OctUp,
                0.8,
                1.0,
            );
            if n >= 8_000 {
                max_mono_diff = max_mono_diff.max((ml - mr).abs());
                let d = (wl - wr) as f64;
                wide_diff_energy += d * d;
            }
        }
        assert!(
            max_mono_diff < 1e-6,
            "spread=0.0 must be bit-exact centered mono, got diff={max_mono_diff}"
        );
        let wide_rms = (wide_diff_energy / 8_000.0).sqrt();
        assert!(
            wide_rms > 0.05,
            "spread=1.0 must produce audible stereo separation, got diff rms={wide_rms:.4}"
        );
    }

    #[test]
    fn octave_down_and_chord_wsola_fallback_stay_finite_across_sample_rates() {
        for &sr in &[44_100.0_f32, 48_000.0, 96_000.0, 192_000.0] {
            let mut h = DiatonicHarmonizer::new(sr);
            // Multi-note dissonant cluster (exercises WSOLA fallback when YIN isn't single-note locked)
            for n in 0..8192 {
                let t = n as f32 / sr;
                let s = 0.2 * (TAU * 110.0 * t).sin()
                    + 0.2 * (TAU * 164.81 * t).sin()
                    + 0.15 * (TAU * 233.08 * t).sin();
                h.analyze_di(s);
                let interval = if n < 4096 {
                    HarmInterval::OctDown
                } else {
                    HarmInterval::OctUp
                };
                let ((yl, yr), _, _) = h.process(
                    s,
                    s,
                    true,
                    9,
                    HarmScale::NaturalMinor,
                    interval,
                    0.7,
                    0.75,
                );
                assert!(yl.is_finite() && yr.is_finite(), "non-finite at sr={sr}");
            }
        }
    }

    #[test]
    fn twin_harmony_rig_shifts_clean_di_through_second_amp_and_cab_cleanly() {
        use crate::dsp::amp::AmpChannel;
        use crate::dsp::cab::{BuiltinCab, synthesize_builtin_ir};

        let sr = 48_000.0_f32;
        let ir = synthesize_builtin_ir(BuiltinCab::ObsidianV30, sr as f64);
        let mut rig = TwinHarmonyRig::new(sr, 256, &ir);
        let ctrl = AmpControl {
            channel: AmpChannel::Lead,
            gain: 0.65,
            dual_amp: true, // TwinHarmonyRig must ignore dual_amp internally
            ..AmpControl::default()
        };

        let mut foh_l_out = Vec::new();
        let mut wide_diff = 0.0_f64;
        let mut mono_diff = 0.0_f32;

        // 1. Run 220 Hz clean DI at +1 Oct with spread=0.0 (centered) then spread=1.0 (wide)
        let block = 128usize;
        for b in 0..200 {
            let spread = if b < 100 { 0.0 } else { 1.0 };
            for i in 0..block {
                let n = b * block + i;
                let di = 0.15 * (TAU * 220.0 * n as f32 / sr).sin();
                rig.process_pre_cab_sample(
                    i,
                    di,
                    di,
                    &ctrl,
                    false,
                    [0.0; 5],
                    9,
                    HarmScale::NaturalMinor,
                    HarmInterval::OctUp,
                );
            }
            rig.process_cab_block(block, true);
            for i in 0..block {
                let ((_dg, _wg), (hl, hr), (_il, _ir)) = rig.process_post_cab_sample(
                    i, 0.3, true, true, false, false, 1.0, true, 0.8, spread,
                );
                assert!(hl.is_finite() && hr.is_finite());
                if (40..95).contains(&b) {
                    mono_diff = mono_diff.max((hl - hr).abs());
                    foh_l_out.push(hl);
                } else if b >= 140 {
                    let d = (hl - hr) as f64;
                    wide_diff += d * d;
                }
            }
        }

        assert_eq!(rig.last_midi, 57, "TwinHarmonyRig must lock A3 (MIDI 57)");
        assert!((rig.last_st - 12.0).abs() < 1e-3);
        assert!(mono_diff < 1e-6, "Twin Rig spread=0 must be centered mono, got {mono_diff}");
        assert!(wide_diff > 0.05, "Twin Rig spread=1 must spread stereo cleanly");

        // Verify real amp+cab octave voice carries strong 440 Hz fundamental (shifted up from 220 Hz)
        let mag_220 = dft_mag_at_hz(&foh_l_out, sr, 220.0);
        let mag_440 = dft_mag_at_hz(&foh_l_out, sr, 440.0);
        assert!(
            mag_440 > mag_220 * 5.0 && mag_440 > 0.02,
            "Twin Rig +1 Oct should center cleanly at 440 Hz (mag_440={mag_440:.4}, mag_220={mag_220:.4})"
        );

        // Verify click-free ramp-down on turn-off (no hard cut) followed by full idle reset (0% CPU)
        let mut prev_mix = foh_l_out.last().copied().unwrap_or(0.0) * 0.736;
        let mut max_off_jump = 0.0_f32;
        let mut faded_blocks = 0usize;
        while rig.prepare_block(false) && faded_blocks < 100 {
            for i in 0..block {
                let di = 0.15 * (TAU * 220.0 * i as f32 / sr).sin();
                rig.process_pre_cab_sample(
                    i,
                    di,
                    di,
                    &ctrl,
                    false,
                    [0.0; 5],
                    9,
                    HarmScale::NaturalMinor,
                    HarmInterval::OctUp,
                );
            }
            rig.process_cab_block(block, true);
            for i in 0..block {
                let ((_dg, wg), (hl, _hr), _) = rig.process_post_cab_sample(
                    i, 0.3, true, true, false, false, 1.0, false, 0.8, 0.5,
                );
                let wet_sig = hl * wg;
                if faded_blocks == 0 && i == 0 {
                    prev_mix = wet_sig;
                } else {
                    max_off_jump = max_off_jump.max((wet_sig - prev_mix).abs());
                    prev_mix = wet_sig;
                }
            }
            faded_blocks += 1;
        }
        assert!(
            !rig.prepare_block(false),
            "TwinHarmonyRig must finish ramping down to idle within 100 blocks (~267 ms)"
        );
        assert!(
            faded_blocks >= 4,
            "TwinHarmonyRig should ramp smoothly across multiple blocks on turn-off (got {faded_blocks})"
        );
        assert!(
            max_off_jump < 0.25,
            "TwinHarmonyRig turn-off jump too large: {max_off_jump}"
        );

        // Re-enabling in silence after idle reset leaks zero audio
        let mut leak = 0.0_f32;
        for i in 0..block {
            rig.process_pre_cab_sample(
                i,
                0.0,
                0.0,
                &ctrl,
                false,
                [0.0; 5],
                9,
                HarmScale::NaturalMinor,
                HarmInterval::OctUp,
            );
        }
        rig.process_cab_block(block, true);
        for i in 0..block {
            let (_, (hl, hr), _) = rig.process_post_cab_sample(
                i, 0.3, true, true, false, false, 1.0, true, 0.8, 0.5,
            );
            leak = leak.max(hl.abs().max(hr.abs()));
        }
        assert!(leak < 1e-5, "TwinHarmonyRig leaked stale audio after idle reset: {leak}");
    }
}
