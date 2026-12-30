//! Real-time, sample-accurate studio click / metronome synthesizer for Obsidian-7's IEM monitor bus.
//!
//! Designed to cut cleanly over high-gain 7-string metal guitars without harsh ear fatigue:
//! - Short percussive pitch-enveloped sine/woodblock voice with subtle 1.2 ms upper-harmonic attack ping.
//! - Three dynamic accent tiers (strong downbeat, subtle secondary accent in 6/8 & 7/8, regular pulse).
//! - Zero allocations, zero locks, subnormal-free, and strictly bounded within `-1.0..=1.0`.

use std::f32::consts::TAU;

const MIN_BPM: f32 = 40.0;
const MAX_BPM: f32 = 260.0;
const DEFAULT_BPM: f32 = 120.0;

const MIN_LEVEL_DB: f32 = -36.0;
const MAX_LEVEL_DB: f32 = 0.0;
const DEFAULT_LEVEL_DB: f32 = -6.0;

const MIN_SAMPLE_RATE: f32 = 8_000.0;
const MAX_SAMPLE_RATE: f32 = 384_000.0;
const DEFAULT_SAMPLE_RATE: f32 = 48_000.0;

/// Natural log of 10 (`-20 dB` amplitude decay ratio).
const LN_10: f32 = std::f32::consts::LN_10;

/// Supported time signatures for the IEM click track.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetronomeMeter {
    FourFour,
    ThreeFour,
    FiveFour,
    SixEight,
    SevenEight,
}

impl MetronomeMeter {
    /// Parses a meter identifier such as `"4/4"`, `"3/4"`, `"5/4"`, `"6/8"`, or `"7/8"`.
    /// Unknown values default to [`MetronomeMeter::FourFour`].
    pub fn from_str_id(s: &str) -> Self {
        match s.trim() {
            "4/4" => Self::FourFour,
            "3/4" => Self::ThreeFour,
            "5/4" => Self::FiveFour,
            "6/8" => Self::SixEight,
            "7/8" => Self::SevenEight,
            _ => Self::FourFour,
        }
    }

    /// Canonical string identifier for this meter.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FourFour => "4/4",
            Self::ThreeFour => "3/4",
            Self::FiveFour => "5/4",
            Self::SixEight => "6/8",
            Self::SevenEight => "7/8",
        }
    }

    /// Number of clicks per bar.
    pub fn beats_per_bar(self) -> u8 {
        match self {
            Self::FourFour => 4,
            Self::ThreeFour => 3,
            Self::FiveFour => 5,
            Self::SixEight => 6,
            Self::SevenEight => 7,
        }
    }

    /// Click subdivision multiplier relative to quarter-note BPM.
    ///
    /// Quarter-note meters (`4/4`, `3/4`, `5/4`) click at `1.0x` BPM;
    /// eighth-note meters (`6/8`, `7/8`) click eighth notes at `2.0x` BPM.
    pub fn pulse_multiplier(self) -> f32 {
        match self {
            Self::FourFour | Self::ThreeFour | Self::FiveFour => 1.0,
            Self::SixEight | Self::SevenEight => 2.0,
        }
    }

    /// Accent tier for a 0-based beat index within the bar:
    /// - `2`: strong downbeat (beat 0)
    /// - `1`: subtle secondary accent (beat 3 in `6/8`, beat 4 in `7/8`)
    /// - `0`: regular pulse
    pub fn accent_level(self, beat_zero_based: u8) -> u8 {
        if beat_zero_based == 0 {
            2
        } else if (self == Self::SixEight && beat_zero_based == 3)
            || (self == Self::SevenEight && beat_zero_based == 4)
        {
            1
        } else {
            0
        }
    }
}

/// Per-sample output from [`Metronome::process_sample`].
#[derive(Debug, Clone, Copy, Default)]
pub struct MetronomeTick {
    /// Synthesized mono click sample in `-1.0..=1.0` (`0.0` when disabled).
    pub sample: f32,
    /// Active 1-based beat number (`1..=beats_per_bar`), or `0` when disabled.
    pub beat: u8,
    /// Total beats in the current meter's bar.
    pub beats_per_bar: u8,
    /// `true` on accented beats (strong downbeat or secondary accent).
    pub accent: bool,
}

/// Sample-accurate studio click synthesizer with zero runtime allocations.
#[derive(Debug, Clone)]
pub struct Metronome {
    sample_rate: f32,
    inv_sample_rate: f32,

    active: bool,
    beat_index: u8,
    beat_elapsed_samples: f64,

    // Percussive woodblock voice state
    base_hz: f32,
    body_phase: f32,
    ping_phase: f32,
    body_env: f32,
    ping_env: f32,
    pitch_env: f32,
    body_amp: f32,
    ping_amp: f32,
    body_decay_ms: f32,
    body_decay_coeff: f32,
    ping_decay_coeff: f32,
    pitch_decay_coeff: f32,

    // Output gain smoothing (zipper-free live level changes)
    gain_smooth: f32,
    gain_smooth_coeff: f32,
}

impl Metronome {
    /// Creates a new metronome configured for `sample_rate` Hz.
    pub fn new(sample_rate: f32) -> Self {
        let mut m = Self {
            sample_rate: DEFAULT_SAMPLE_RATE,
            inv_sample_rate: 1.0 / DEFAULT_SAMPLE_RATE,
            active: false,
            beat_index: 0,
            beat_elapsed_samples: 0.0,
            base_hz: 980.0,
            body_phase: 0.0,
            ping_phase: 0.0,
            body_env: 0.0,
            ping_env: 0.0,
            pitch_env: 0.0,
            body_amp: 0.0,
            ping_amp: 0.0,
            body_decay_ms: 10.0,
            body_decay_coeff: 0.0,
            ping_decay_coeff: 0.0,
            pitch_decay_coeff: 0.0,
            gain_smooth: 1.0,
            gain_smooth_coeff: 0.0,
        };
        m.set_sample_rate(sample_rate);
        m
    }

    /// Updates the sample rate and recalculates envelope decay coefficients.
    pub fn set_sample_rate(&mut self, sample_rate: f32) {
        let sr = if sample_rate.is_finite() {
            sample_rate.clamp(MIN_SAMPLE_RATE, MAX_SAMPLE_RATE)
        } else {
            DEFAULT_SAMPLE_RATE
        };
        self.sample_rate = sr;
        self.inv_sample_rate = 1.0 / sr;
        self.body_decay_coeff = Self::decay_coeff_for_ms(self.body_decay_ms, sr);
        // 1.2 ms upper-harmonic attack ping time constant
        self.ping_decay_coeff = (-1.0 / (0.0012 * sr)).exp();
        // 1.5 ms downward woodblock pitch-transient time constant
        self.pitch_decay_coeff = (-1.0 / (0.0015 * sr)).exp();
        // 2.0 ms gain smoother to eliminate zipper noise during live level changes
        self.gain_smooth_coeff = (-1.0 / (0.002 * sr)).exp();
    }

    /// Resets playback phase, beat counter, and voice envelopes to the idle state.
    pub fn reset(&mut self) {
        self.active = false;
        self.beat_index = 0;
        self.beat_elapsed_samples = 0.0;
        self.body_phase = 0.0;
        self.ping_phase = 0.0;
        self.body_env = 0.0;
        self.ping_env = 0.0;
        self.pitch_env = 0.0;
        self.body_amp = 0.0;
        self.ping_amp = 0.0;
    }

    /// Generates one sample of the click track along with beat/accent telemetry.
    #[inline]
    pub fn process_sample(
        &mut self,
        enabled: bool,
        bpm: f32,
        meter: MetronomeMeter,
        level_db: f32,
    ) -> MetronomeTick {
        let beats_per_bar = meter.beats_per_bar();

        if !enabled {
            if self.active || self.body_env > 0.0 || self.ping_env > 0.0 {
                self.reset();
            }
            return MetronomeTick {
                sample: 0.0,
                beat: 0,
                beats_per_bar,
                accent: false,
            };
        }

        let clamped_bpm = if bpm.is_finite() {
            bpm.clamp(MIN_BPM, MAX_BPM)
        } else {
            DEFAULT_BPM
        };
        let clamped_level_db = if level_db.is_finite() {
            level_db.clamp(MIN_LEVEL_DB, MAX_LEVEL_DB)
        } else {
            DEFAULT_LEVEL_DB
        };
        let target_gain = 10.0_f32.powf(clamped_level_db / 20.0);

        let samples_per_pulse = (self.sample_rate as f64) * 60.0
            / ((clamped_bpm as f64) * (meter.pulse_multiplier() as f64));

        if !self.active {
            // Fire Beat 1 immediately on disabled -> enabled transition.
            self.active = true;
            self.beat_index = 0;
            self.beat_elapsed_samples = 0.0;
            self.gain_smooth = target_gain;
            self.trigger_voice(meter.accent_level(0));
        } else {
            // Wrap beat index safely if the user switched to a shorter meter live.
            if self.beat_index >= beats_per_bar {
                self.beat_index %= beats_per_bar;
            }

            if self.beat_elapsed_samples >= samples_per_pulse {
                self.beat_elapsed_samples -= samples_per_pulse;
                // Guard against large live BPM increases leaving elapsed > 1 full new period.
                if self.beat_elapsed_samples >= samples_per_pulse {
                    self.beat_elapsed_samples = 0.0;
                }
                self.beat_index = (self.beat_index + 1) % beats_per_bar;
                self.trigger_voice(meter.accent_level(self.beat_index));
            }

            self.gain_smooth =
                self.gain_smooth_coeff * self.gain_smooth + (1.0 - self.gain_smooth_coeff) * target_gain;
        }

        // Advance sample counter for the current beat.
        self.beat_elapsed_samples += 1.0;

        let raw = self.render_voice_sample();
        let out = (raw * self.gain_smooth).clamp(-1.0, 1.0);
        let sample = if out.is_finite() { out } else { 0.0 };

        MetronomeTick {
            sample,
            beat: self.beat_index + 1,
            beats_per_bar,
            accent: meter.accent_level(self.beat_index) > 0,
        }
    }

    #[inline]
    fn decay_coeff_for_ms(decay_ms: f32, sample_rate: f32) -> f32 {
        // Reaches -20 dB (10% amplitude) at `decay_ms`.
        let tau_s = (decay_ms * 0.001) / LN_10;
        (-1.0 / (tau_s * sample_rate)).exp()
    }

    #[inline]
    fn trigger_voice(&mut self, accent_level: u8) {
        let (base_hz, decay_ms, body_amp, ping_amp) = match accent_level {
            2 => (1680.0_f32, 13.0_f32, 0.72_f32, 0.20_f32),
            1 => (1260.0_f32, 11.0_f32, 0.56_f32, 0.15_f32),
            _ => (980.0_f32, 10.0_f32, 0.44_f32, 0.11_f32),
        };

        self.base_hz = base_hz;
        self.body_decay_ms = decay_ms;
        self.body_decay_coeff = Self::decay_coeff_for_ms(decay_ms, self.sample_rate);
        self.body_amp = body_amp;
        self.ping_amp = ping_amp;

        self.body_phase = 0.0;
        self.ping_phase = 0.0;
        self.body_env = 1.0;
        self.ping_env = 1.0;
        self.pitch_env = 1.0;
    }

    #[inline]
    fn render_voice_sample(&mut self) -> f32 {
        if self.body_env <= 1e-6 && self.ping_env <= 1e-6 {
            self.body_env = 0.0;
            self.ping_env = 0.0;
            self.pitch_env = 0.0;
            return 0.0;
        }

        let nyquist_guard = self.sample_rate * 0.45;
        let body_hz = (self.base_hz * (1.0 + 0.22 * self.pitch_env)).min(nyquist_guard);
        let ping_hz = (self.base_hz * 2.4).min(nyquist_guard);

        self.body_phase += body_hz * self.inv_sample_rate;
        if self.body_phase >= 1.0 {
            self.body_phase -= 1.0;
        }
        self.ping_phase += ping_hz * self.inv_sample_rate;
        if self.ping_phase >= 1.0 {
            self.ping_phase -= 1.0;
        }

        let body = (TAU * self.body_phase).sin() * self.body_env * self.body_amp;
        let ping = (TAU * self.ping_phase).sin() * self.ping_env * self.ping_amp;

        self.body_env *= self.body_decay_coeff;
        self.ping_env *= self.ping_decay_coeff;
        self.pitch_env *= self.pitch_decay_coeff;

        if self.body_env < 1e-6 {
            self.body_env = 0.0;
        }
        if self.ping_env < 1e-6 {
            self.ping_env = 0.0;
        }
        if self.pitch_env < 1e-6 {
            self.pitch_env = 0.0;
        }

        body + ping
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_outputs_exact_zero() {
        let mut metro = Metronome::new(48_000.0);

        for meter in [
            MetronomeMeter::FourFour,
            MetronomeMeter::ThreeFour,
            MetronomeMeter::FiveFour,
            MetronomeMeter::SixEight,
            MetronomeMeter::SevenEight,
        ] {
            let tick = metro.process_sample(false, 120.0, meter, 0.0);
            assert_eq!(tick.sample.to_bits(), 0.0_f32.to_bits());
            assert_eq!(tick.beat, 0);
            assert_eq!(tick.beats_per_bar, meter.beats_per_bar());
            assert!(!tick.accent);
        }

        // Enabling then disabling must immediately reset and output bit-exact 0.0.
        let active_tick = metro.process_sample(true, 120.0, MetronomeMeter::FourFour, 0.0);
        assert_eq!(active_tick.beat, 1);
        assert!(active_tick.sample.abs() > 0.0);

        for _ in 0..128 {
            let off_tick = metro.process_sample(false, 120.0, MetronomeMeter::FourFour, 0.0);
            assert_eq!(off_tick.sample.to_bits(), 0.0_f32.to_bits());
            assert_eq!(off_tick.beat, 0);
            assert_eq!(off_tick.beats_per_bar, 4);
            assert!(!off_tick.accent);
        }
    }

    #[test]
    fn enable_fires_downbeat_immediately_and_tracks_exact_tempo() {
        // 4/4 at 120 BPM @ 48 kHz => exactly 24,000 samples per quarter-note beat.
        let mut metro = Metronome::new(48_000.0);
        let mut beat_starts = Vec::new();
        let mut prev_beat = 0u8;

        for i in 0..96_005usize {
            let tick = metro.process_sample(true, 120.0, MetronomeMeter::FourFour, 0.0);
            if i == 0 {
                assert_eq!(tick.beat, 1, "Beat 1 must fire immediately on enable");
                assert!(tick.accent, "Beat 1 must be accented");
                assert!(
                    tick.sample.abs() > 0.05,
                    "Beat 1 audio click must start immediately on sample 0"
                );
            }
            if tick.beat != prev_beat {
                beat_starts.push((i, tick.beat, tick.accent));
                prev_beat = tick.beat;
            }
        }

        assert_eq!(
            beat_starts,
            vec![
                (0, 1, true),
                (24_000, 2, false),
                (48_000, 3, false),
                (72_000, 4, false),
                (96_000, 1, true),
            ]
        );

        // 7/8 at 120 BPM @ 48 kHz => exactly 12,000 samples per eighth-note pulse.
        metro.reset();
        let mut seventh_starts = Vec::new();
        prev_beat = 0;

        for i in 0..84_005usize {
            let tick = metro.process_sample(true, 120.0, MetronomeMeter::SevenEight, 0.0);
            if tick.beat != prev_beat {
                seventh_starts.push((i, tick.beat, tick.accent));
                prev_beat = tick.beat;
            }
        }

        assert_eq!(
            seventh_starts,
            vec![
                (0, 1, true),
                (12_000, 2, false),
                (24_000, 3, false),
                (36_000, 4, false),
                (48_000, 5, true), // subtle secondary accent (0-based beat 4)
                (60_000, 6, false),
                (72_000, 7, false),
                (84_000, 1, true),
            ]
        );
    }

    #[test]
    fn accent_beat_is_louder_than_regular_beat() {
        let mut metro = Metronome::new(48_000.0);
        let mut beat_peaks = [0.0_f32; 7];

        // Measure peak amplitude of each beat in 7/8 (covers accent levels 2, 1, and 0).
        for _ in 0..(12_000 * 7) {
            let tick = metro.process_sample(true, 120.0, MetronomeMeter::SevenEight, 0.0);
            let idx = (tick.beat - 1) as usize;
            beat_peaks[idx] = beat_peaks[idx].max(tick.sample.abs());
        }

        let downbeat_peak = beat_peaks[0]; // accent_level = 2
        let secondary_peak = beat_peaks[4]; // accent_level = 1 (beat 5 in 7/8)
        let regular_peak = beat_peaks[1]; // accent_level = 0

        assert!(
            downbeat_peak > secondary_peak * 1.15,
            "downbeat ({downbeat_peak}) should be louder than secondary accent ({secondary_peak})"
        );
        assert!(
            secondary_peak > regular_peak * 1.15,
            "secondary accent ({secondary_peak}) should be louder than regular beat ({regular_peak})"
        );
        assert!(
            downbeat_peak > regular_peak * 1.4,
            "downbeat ({downbeat_peak}) should be clearly louder than regular beat ({regular_peak})"
        );
    }

    #[test]
    fn level_db_scales_output_and_stays_bounded() {
        let measure_peak = |level_db: f32| -> f32 {
            let mut metro = Metronome::new(48_000.0);
            let mut peak = 0.0_f32;
            for _ in 0..2_000 {
                let tick = metro.process_sample(true, 120.0, MetronomeMeter::FourFour, level_db);
                assert!(tick.sample.is_finite());
                assert!(
                    (-1.0..=1.0).contains(&tick.sample),
                    "sample {} out of [-1, 1] at {} dB",
                    tick.sample,
                    level_db
                );
                peak = peak.max(tick.sample.abs());
            }
            peak
        };

        let peak_0db = measure_peak(0.0);
        let peak_plus12db = measure_peak(12.0); // clamped to 0 dB
        let peak_m6db = measure_peak(-6.0);
        let peak_m12db = measure_peak(-12.0);
        let peak_m36db = measure_peak(-36.0);
        let peak_m90db = measure_peak(-90.0); // clamped to -36 dB

        assert!(peak_0db > 0.5 && peak_0db <= 1.0);
        assert!((peak_plus12db - peak_0db).abs() < 1e-6);
        assert!((peak_m6db / peak_0db - 10.0_f32.powf(-6.0 / 20.0)).abs() < 1e-4);
        assert!((peak_m12db / peak_0db - 10.0_f32.powf(-12.0 / 20.0)).abs() < 1e-4);
        assert!((peak_m36db / peak_0db - 10.0_f32.powf(-36.0 / 20.0)).abs() < 1e-4);
        assert!((peak_m90db - peak_m36db).abs() < 1e-6);
    }

    #[test]
    fn all_meters_cycle_beats_cleanly_without_nans() {
        let meters = [
            ("4/4", MetronomeMeter::FourFour, 4u8, 1.0_f32),
            ("3/4", MetronomeMeter::ThreeFour, 3u8, 1.0_f32),
            ("5/4", MetronomeMeter::FiveFour, 5u8, 1.0_f32),
            ("6/8", MetronomeMeter::SixEight, 6u8, 2.0_f32),
            ("7/8", MetronomeMeter::SevenEight, 7u8, 2.0_f32),
        ];

        assert_eq!(MetronomeMeter::from_str_id("invalid"), MetronomeMeter::FourFour);

        for (id, meter, expected_beats, expected_mult) in meters {
            assert_eq!(MetronomeMeter::from_str_id(id), meter);
            assert_eq!(meter.as_str(), id);
            assert_eq!(meter.beats_per_bar(), expected_beats);
            assert_eq!(meter.pulse_multiplier(), expected_mult);

            let mut metro = Metronome::new(48_000.0);
            let samples_per_pulse = (48_000.0 * 60.0 / (150.0 * expected_mult)) as usize;
            let total_samples = samples_per_pulse * (expected_beats as usize) * 2 + 10;

            let mut observed_sequence = Vec::new();
            let mut prev_beat = 0u8;

            for _ in 0..total_samples {
                let tick = metro.process_sample(true, 150.0, meter, -3.0);
                assert!(tick.sample.is_finite());
                assert!((-1.0..=1.0).contains(&tick.sample));
                assert_eq!(tick.beats_per_bar, expected_beats);
                assert!((1..=expected_beats).contains(&tick.beat));
                assert_eq!(tick.accent, meter.accent_level(tick.beat - 1) > 0);

                if tick.beat != prev_beat {
                    observed_sequence.push(tick.beat);
                    prev_beat = tick.beat;
                }
            }

            let expected_sequence: Vec<u8> = (0..2)
                .flat_map(|_| 1..=expected_beats)
                .chain(std::iter::once(1))
                .collect();
            assert_eq!(
                observed_sequence, expected_sequence,
                "unexpected beat cycle for meter {id}"
            );
        }

        // Verify live BPM jumps, extreme clamps, NaN safety, and live meter shrinking.
        let mut metro = Metronome::new(44_100.0);
        for i in 0..40_000usize {
            let (bpm, meter, level) = match i {
                0..10_000 => (40.0, MetronomeMeter::SevenEight, -6.0),
                10_000..20_000 => (260.0, MetronomeMeter::ThreeFour, -12.0),
                20_000..30_000 => (999.0, MetronomeMeter::SixEight, 6.0),
                _ => (f32::NAN, MetronomeMeter::FiveFour, f32::NAN),
            };
            let tick = metro.process_sample(true, bpm, meter, level);
            assert!(tick.sample.is_finite());
            assert!((-1.0..=1.0).contains(&tick.sample));
            assert!((1..=meter.beats_per_bar()).contains(&tick.beat));
            assert_eq!(tick.beats_per_bar, meter.beats_per_bar());
        }
    }
}
