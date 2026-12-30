//! Intelligent Diatonic Pitch Harmonizer for 7-String Metal & Prog Guitar.
//!
//! Architecture (pro studio / Eventide / Fractal style):
//! - **Clean-DI Sidechain Pitch Tracker:** Tracks the player's fundamental from the
//!   clean gated DI (before amp distortion!) using 4x-decimated YIN normalized
//!   autocorrelation with parabolic interpolation (`60 Hz` low B1 .. `1350 Hz` E6).
//! - **Scale-Aware Diatonic Quantizer:** Maps the detected note onto all 12 keys and
//!   6 metal/prog scales (`Natural Minor`, `Harmonic Minor`, `Phrygian`, `Phrygian Dom`,
//!   `Dorian`, `Major`) and computes the exact semitone shift for `+3rd`, `-3rd`,
//!   `+5th`, `-5th`, `+6th`, `+Oct`, or `-Oct`.
//! - **Post-Cab Twin-Guitar Shifter:** Shifts the post-cab amp tone (zero high-gain
//!   intermodulation mud!) via a smooth dual-head Hann-windowed grain shifter with
//!   subtle stereo twin-guitar spread.
//! - **100% Real-Time Safe:** Zero heap allocations in `process()`.

use crate::dsp::svf::OnePoleLp;
use std::f32::consts::PI;

const BUF_LEN: usize = 8192;
const BUF_MASK: usize = BUF_LEN - 1;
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

    // Smooth shift state
    target_semitones: f32,
    smooth_semitones: f32,

    // Dual-head stereo grain shifter (on post-cab signal)
    buf_l: Vec<f32>,
    buf_r: Vec<f32>,
    write_pos: usize,
    phase: f32,
    window_samples: f32,
    wet_smooth: f32,
    buffers_cleared: bool,
}

impl DiatonicHarmonizer {
    pub fn new(sample_rate: f32) -> Self {
        let mut h = Self {
            sr: sample_rate.max(8000.0),
            side_lp: OnePoleLp::new(sample_rate.max(8000.0) as f64, 1100.0),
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
            target_semitones: 3.0,
            smooth_semitones: 3.0,
            buf_l: vec![0.0; BUF_LEN],
            buf_r: vec![0.0; BUF_LEN],
            write_pos: 0,
            phase: 0.0,
            window_samples: 1824.0, // ~38 ms @ 48 kHz
            wet_smooth: 0.0,
            buffers_cleared: true,
        };
        h.set_sample_rate(sample_rate);
        h
    }

    pub fn set_sample_rate(&mut self, sample_rate: f32) {
        self.sr = sample_rate.max(8000.0);
        self.yin_decim = (self.sr / YIN_TARGET_SR).round().max(1.0) as usize;
        self.decim_cnt = 0;
        self.side_lp.set_cutoff(self.sr as f64, 1100.0);
        // 38 ms Hann window gives smooth single-note harmony with low perceived latency
        self.window_samples = (self.sr * 0.038).clamp(512.0, 2800.0);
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
        self.buf_l.fill(0.0);
        self.buf_r.fill(0.0);
        self.write_pos = 0;
        self.phase = 0.0;
        self.wet_smooth = 0.0;
        self.buffers_cleared = true;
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

    /// Fast zero-allocation YIN fundamental estimator on the 4x-decimated clean DI buffer.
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
            return;
        }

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

    #[inline(always)]
    fn read_linear(buf: &[f32], pos: f32) -> f32 {
        let mut p = pos;
        while p < 0.0 {
            p += BUF_LEN as f32;
        }
        let i0 = (p as usize) & BUF_MASK;
        let i1 = (i0 + 1) & BUF_MASK;
        let frac = p - p.floor();
        buf[i0] + (buf[i1] - buf[i0]) * frac
    }

    /// Process post-cab stereo audio, blending the diatonic harmony voice with `mix`.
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
    ) -> ((f32, f32), i32, f32) {
        let target_wet = if enabled { mix.clamp(0.0, 1.0) } else { 0.0 };
        self.wet_smooth += (target_wet - self.wet_smooth) * 0.0025;

        if self.wet_smooth < 1e-4 && !enabled {
            if !self.buffers_cleared {
                self.buf_l.fill(0.0);
                self.buf_r.fill(0.0);
                self.write_pos = 0;
                self.wet_smooth = 0.0;
                self.buffers_cleared = true;
            }
            return (
                (in_l, in_r),
                if self.has_pitch { self.last_midi_note } else { -1 },
                0.0,
            );
        }
        self.buffers_cleared = false;

        // Update target semitone shift from locked DI note + key/scale/interval
        let note_for_calc = if self.has_pitch {
            self.last_midi_note
        } else {
            key_root + 48
        };
        self.target_semitones = diatonic_shift_semitones(note_for_calc, key_root, scale, interval);
        // Smooth glide (~12 ms) avoids clicks when interval flips between +3 and +4 semitones
        self.smooth_semitones += (self.target_semitones - self.smooth_semitones) * 0.004;

        self.buf_l[self.write_pos] = in_l;
        self.buf_r[self.write_pos] = in_r;

        let ratio = 2.0_f32.powf(self.smooth_semitones / 12.0);
        let phasor_inc = (1.0 - ratio) / self.window_samples;
        self.phase = (self.phase + phasor_inc).rem_euclid(1.0);

        let p1 = self.phase;
        let p2 = (self.phase + 0.5).rem_euclid(1.0);
        let w1 = 0.5 - 0.5 * (2.0 * PI * p1).cos();
        let w2 = 0.5 - 0.5 * (2.0 * PI * p2).cos();

        let wp = self.write_pos as f32;
        let d1 = p1 * self.window_samples + 4.0;
        let d2 = p2 * self.window_samples + 4.0;

        // Subtle ~9 ms micro-offset on R harmony voice gives lush twin-guitar stereo width
        let stereo_off = self.sr * 0.009;
        let hl = Self::read_linear(&self.buf_l, wp - d1) * w1
            + Self::read_linear(&self.buf_l, wp - d2) * w2;
        let hr = Self::read_linear(&self.buf_r, wp - d1 - stereo_off) * w1
            + Self::read_linear(&self.buf_r, wp - d2 - stereo_off) * w2;

        self.write_pos = (self.write_pos + 1) & BUF_MASK;

        // Equal-power-ish dry/wet blend so engaging harmony keeps punchy lead level
        let dry_g = (1.0 - self.wet_smooth * 0.45).clamp(0.45, 1.0);
        let wet_g = self.wet_smooth * 0.92;
        let out_l = in_l * dry_g + hl * wet_g;
        let out_r = in_r * dry_g + hr * wet_g;

        (
            (out_l, out_r),
            if self.has_pitch { self.last_midi_note } else { -1 },
            self.target_semitones,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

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
            h.process(s, s, true, 9, HarmScale::NaturalMinor, HarmInterval::ThirdUp, 0.8);
        }
        // Let wet_smooth ramp fully down into idle bypass
        for _ in 0..8000 {
            h.process(0.0, 0.0, false, 9, HarmScale::NaturalMinor, HarmInterval::ThirdUp, 0.8);
        }
        // Re-enable with exact silence -> must output exact silence (no stale buffer replay)
        let mut leak = 0.0_f32;
        for _ in 0..2048 {
            let ((yl, yr), _, _) =
                h.process(0.0, 0.0, true, 9, HarmScale::NaturalMinor, HarmInterval::ThirdUp, 0.8);
            leak = leak.max(yl.abs().max(yr.abs()));
        }
        assert!(leak < 1e-6, "stale audio leaked on harmonizer re-enable: {leak}");
    }
}
