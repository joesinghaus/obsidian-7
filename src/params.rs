//! Plugin parameters, persistent IR state, and lock-free UI/audio telemetry.

use crate::dsp::amp::{AmpChannel, BoostMode, DualAmpVoice};
use crate::dsp::cab::{BuiltinCab, IrSwapPacket, align_ir_to_reference};
use crate::dsp::delay::DelaySubdivision;
use crate::dsp::harmonizer::{HarmInterval, HarmScale};
use crate::preset::ChannelBank;
use nice_plug::prelude::*;
use nice_plug_egui::EguiEditorState;
use std::sync::atomic::{AtomicBool, AtomicI32};
use std::sync::{Arc, Mutex};

#[derive(Enum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelParam {
    #[id = "acoustic"]
    #[name = "Acoustic"]
    Acoustic,
    #[id = "clean"]
    #[name = "Clean"]
    Clean,
    #[id = "crunch"]
    #[name = "Crunch"]
    Crunch,
    #[id = "rhythm"]
    #[name = "Rhythm"]
    Rhythm,
    #[id = "lead"]
    #[name = "Lead"]
    Lead,
}

impl From<ChannelParam> for AmpChannel {
    fn from(value: ChannelParam) -> Self {
        match value {
            ChannelParam::Acoustic => AmpChannel::Acoustic,
            ChannelParam::Clean => AmpChannel::Clean,
            ChannelParam::Crunch => AmpChannel::Crunch,
            ChannelParam::Rhythm => AmpChannel::Rhythm,
            ChannelParam::Lead => AmpChannel::Lead,
        }
    }
}

#[derive(Enum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoostModeParam {
    #[id = "od808"]
    #[name = "OD808"]
    Od808,
    #[id = "grind33"]
    #[name = "Grind 33"]
    Grind33,
    #[id = "tc_pre"]
    #[name = "TC Pre"]
    TcPre,
    #[id = "rat_fuzz"]
    #[name = "RAT Fuzz"]
    RatFuzz,
}

impl From<BoostModeParam> for BoostMode {
    fn from(value: BoostModeParam) -> Self {
        match value {
            BoostModeParam::Od808 => BoostMode::Od808,
            BoostModeParam::Grind33 => BoostMode::Grind33,
            BoostModeParam::TcPre => BoostMode::TcPre,
            BoostModeParam::RatFuzz => BoostMode::RatFuzz,
        }
    }
}

#[derive(Enum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum DualVoiceParam {
    #[id = "grind_5150"]
    #[name = "5150 Grind"]
    Grind5150,
    #[id = "recto_modern"]
    #[name = "Recto Wall"]
    RectoModern,
    #[id = "clean_clarity"]
    #[name = "Clean Blend"]
    CleanClarity,
    #[id = "valvestate_8100"]
    #[name = "8100 Dry"]
    Valvestate8100,
}

impl From<DualVoiceParam> for DualAmpVoice {
    fn from(value: DualVoiceParam) -> Self {
        match value {
            DualVoiceParam::Grind5150 => DualAmpVoice::Grind5150,
            DualVoiceParam::RectoModern => DualAmpVoice::RectoModern,
            DualVoiceParam::CleanClarity => DualAmpVoice::CleanClarity,
            DualVoiceParam::Valvestate8100 => DualAmpVoice::Valvestate8100,
        }
    }
}

#[derive(Enum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum CabPresetParam {
    #[id = "obsidian_v30"]
    #[name = "Obsidian 4x12 V30"]
    ObsidianV30,
    #[id = "shadow_dark"]
    #[name = "Shadow 4x12 Dark"]
    ShadowDark,
    #[id = "glass_open"]
    #[name = "Glass 2x12 Open"]
    GlassOpen,
    #[id = "greenback_4x12"]
    #[name = "Greenback 4x12 Vintage"]
    GreenbackVintage,
    #[id = "acoustic_dread"]
    #[name = "Acoustic Dreadnought"]
    AcousticDread,
}

impl From<CabPresetParam> for BuiltinCab {
    fn from(value: CabPresetParam) -> Self {
        match value {
            CabPresetParam::ObsidianV30 => BuiltinCab::ObsidianV30,
            CabPresetParam::ShadowDark => BuiltinCab::ShadowDark,
            CabPresetParam::GlassOpen => BuiltinCab::GlassOpen,
            CabPresetParam::GreenbackVintage => BuiltinCab::GreenbackVintage,
            CabPresetParam::AcousticDread => BuiltinCab::AcousticDread,
        }
    }
}

#[derive(Enum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarmScaleParam {
    #[id = "nat_min"]
    #[name = "Natural Minor"]
    NaturalMinor,
    #[id = "harm_min"]
    #[name = "Harmonic Minor"]
    HarmonicMinor,
    #[id = "phrygian"]
    #[name = "Phrygian"]
    Phrygian,
    #[id = "phryg_dom"]
    #[name = "Phrygian Dom"]
    PhrygianDom,
    #[id = "dorian"]
    #[name = "Dorian"]
    Dorian,
    #[id = "major"]
    #[name = "Major"]
    Major,
}

impl From<HarmScaleParam> for HarmScale {
    fn from(value: HarmScaleParam) -> Self {
        match value {
            HarmScaleParam::NaturalMinor => HarmScale::NaturalMinor,
            HarmScaleParam::HarmonicMinor => HarmScale::HarmonicMinor,
            HarmScaleParam::Phrygian => HarmScale::Phrygian,
            HarmScaleParam::PhrygianDom => HarmScale::PhrygianDom,
            HarmScaleParam::Dorian => HarmScale::Dorian,
            HarmScaleParam::Major => HarmScale::Major,
        }
    }
}

#[derive(Enum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarmIntervalParam {
    #[id = "oct_down"]
    #[name = "-Oct"]
    OctDown,
    #[id = "fifth_down"]
    #[name = "-5th"]
    FifthDown,
    #[id = "third_down"]
    #[name = "-3rd"]
    ThirdDown,
    #[id = "third_up"]
    #[name = "+3rd"]
    ThirdUp,
    #[id = "fifth_up"]
    #[name = "+5th"]
    FifthUp,
    #[id = "sixth_up"]
    #[name = "+6th"]
    SixthUp,
    #[id = "oct_up"]
    #[name = "+Oct"]
    OctUp,
}

impl From<HarmIntervalParam> for HarmInterval {
    fn from(value: HarmIntervalParam) -> Self {
        match value {
            HarmIntervalParam::OctDown => HarmInterval::OctDown,
            HarmIntervalParam::FifthDown => HarmInterval::FifthDown,
            HarmIntervalParam::ThirdDown => HarmInterval::ThirdDown,
            HarmIntervalParam::ThirdUp => HarmInterval::ThirdUp,
            HarmIntervalParam::FifthUp => HarmInterval::FifthUp,
            HarmIntervalParam::SixthUp => HarmInterval::SixthUp,
            HarmIntervalParam::OctUp => HarmInterval::OctUp,
        }
    }
}

#[derive(Enum, PartialEq, Eq, Clone, Copy, Debug)]
pub enum DelaySyncParam {
    #[id = "free"]
    #[name = "Free (ms)"]
    Free,
    #[id = "quarter"]
    #[name = "1/4"]
    Quarter,
    #[id = "dotted_eighth"]
    #[name = "1/8D"]
    DottedEighth,
    #[id = "eighth"]
    #[name = "1/8"]
    Eighth,
    #[id = "quarter_triplet"]
    #[name = "1/4T"]
    QuarterTriplet,
}

impl From<DelaySyncParam> for DelaySubdivision {
    fn from(v: DelaySyncParam) -> Self {
        match v {
            DelaySyncParam::Free => DelaySubdivision::Free,
            DelaySyncParam::Quarter => DelaySubdivision::Quarter,
            DelaySyncParam::DottedEighth => DelaySubdivision::DottedEighth,
            DelaySyncParam::Eighth => DelaySubdivision::Eighth,
            DelaySyncParam::QuarterTriplet => DelaySubdivision::QuarterTriplet,
        }
    }
}

pub const KEY_NAMES: [&str; 12] = [
    "C", "C#", "D", "Eb", "E", "F", "F#", "G", "Ab", "A", "Bb", "B",
];

pub fn midi_note_name(midi: i32) -> String {
    if !(0..=127).contains(&midi) {
        return "--".to_string();
    }
    let name = KEY_NAMES[(midi.rem_euclid(12)) as usize];
    let oct = (midi / 12) - 1;
    format!("{name}{oct}")
}

/// Lock-free telemetry shared between the audio thread and egui editor.
pub struct SharedTelemetry {
    pub input_peak: AtomicF32,
    pub input_peak_hold: AtomicF32,
    pub output_peak: AtomicF32,
    pub gate_gain: AtomicF32,
    pub comp_gr_db: AtomicF32,
    pub chug_gr_db: AtomicF32,
    pub delay_duck_db: AtomicF32,
    pub wah_active: AtomicBool,
    /// Detected clean-DI MIDI note for Harmonizer display (-1 = idle) & active semitone shift.
    pub harm_detected_midi: AtomicI32,
    pub harm_shift_st: AtomicF32,
    /// Pending MIDI Program Change scene (0=Acoustic, 1=Clean, 2=Rhythm, 3=Lead, -1=none).
    pub pending_midi_scene: AtomicI32,
    /// Pending FCB1010 stompbox CC updates (`[boost, geq, doubler, chorus, delay, reverb, room_thump, harm, phaser, trem, comp]`).
    pub pending_midi_fx: [AtomicI32; 11],
    /// Built-in Chromatic Tuner + Silent Mute-to-Tune (controlled via GUI button or MIDI CC 65).
    pub tuner_enabled: AtomicBool,
    pub tuner_mute: AtomicBool,
    pub tuner_freq_hz: AtomicF32,
    pub tuner_midi: AtomicI32,
    pub tuner_cents: AtomicF32,
    pub sample_rate: AtomicF32,
    pub host_bpm: AtomicF32,
    /// GUI-only display metadata (never locked on the audio thread).
    pub active_ir_label: Mutex<String>,
    pub active_ir_b_label: Mutex<String>,
    pub ir_status_msg: Mutex<String>,
}

impl Default for SharedTelemetry {
    fn default() -> Self {
        Self {
            input_peak: AtomicF32::new(0.0),
            input_peak_hold: AtomicF32::new(0.0),
            output_peak: AtomicF32::new(0.0),
            gate_gain: AtomicF32::new(1.0),
            comp_gr_db: AtomicF32::new(0.0),
            chug_gr_db: AtomicF32::new(0.0),
            delay_duck_db: AtomicF32::new(0.0),
            wah_active: AtomicBool::new(false),
            harm_detected_midi: AtomicI32::new(-1),
            harm_shift_st: AtomicF32::new(0.0),
            pending_midi_scene: AtomicI32::new(-1),
            pending_midi_fx: [
                AtomicI32::new(-1),
                AtomicI32::new(-1),
                AtomicI32::new(-1),
                AtomicI32::new(-1),
                AtomicI32::new(-1),
                AtomicI32::new(-1),
                AtomicI32::new(-1),
                AtomicI32::new(-1),
                AtomicI32::new(-1),
                AtomicI32::new(-1),
                AtomicI32::new(-1),
            ],
            tuner_enabled: AtomicBool::new(false),
            tuner_mute: AtomicBool::new(true),
            tuner_freq_hz: AtomicF32::new(0.0),
            tuner_midi: AtomicI32::new(-1),
            tuner_cents: AtomicF32::new(0.0),
            sample_rate: AtomicF32::new(48_000.0),
            host_bpm: AtomicF32::new(120.0),
            active_ir_label: Mutex::new(BuiltinCab::ObsidianV30.name().to_string()),
            active_ir_b_label: Mutex::new(BuiltinCab::GreenbackVintage.name().to_string()),
            ir_status_msg: Mutex::new("Built-in studio cab active".to_string()),
        }
    }
}

/// Lock-free IR hot-swap bridge:
/// - GUI pushes new IR buffers into `to_audio`.
/// - Audio thread installs them via `FFTConvolver::set_response` and pushes the
///   consumed `Vec<f32>` into `from_audio` so deallocation NEVER happens on the
///   real-time audio thread.
pub struct IrSwapGuiHandle {
    pub to_audio: Mutex<rtrb::Producer<IrSwapPacket>>,
    pub from_audio: Mutex<rtrb::Consumer<IrSwapPacket>>,
    pub last_ir_a: Mutex<Vec<f32>>,
    pub last_ir_b_raw: Mutex<Vec<f32>>,
}

impl IrSwapGuiHandle {
    pub fn drain_recycled(&self) {
        if let Ok(mut rx) = self.from_audio.lock() {
            while rx.pop().is_ok() {}
        }
    }

    fn push_packet(&self, slot: u8, samples: Vec<f32>) {
        self.drain_recycled();
        if let Ok(mut tx) = self.to_audio.lock() {
            let _ = tx.push(IrSwapPacket { slot, samples });
        }
    }

    pub fn send_ir(&self, ir: Vec<f32>, auto_align: bool) {
        if let Ok(mut a) = self.last_ir_a.lock() {
            *a = ir.clone();
        }
        self.push_packet(0, ir);
        // Re-align Cab B to the newly loaded Cab A when auto-align is active
        if auto_align {
            self.realign_b(true);
        }
    }

    pub fn send_ir_b(&self, ir_b_raw: Vec<f32>, auto_align: bool) {
        if let Ok(mut b) = self.last_ir_b_raw.lock() {
            *b = ir_b_raw.clone();
        }
        let to_send = if auto_align {
            let ref_a = self.last_ir_a.lock().map(|v| v.clone()).unwrap_or_default();
            if ref_a.is_empty() {
                ir_b_raw
            } else {
                align_ir_to_reference(&ref_a, &ir_b_raw)
            }
        } else {
            ir_b_raw
        };
        self.push_packet(1, to_send);
    }

    pub fn realign_b(&self, auto_align: bool) {
        let raw_b = self.last_ir_b_raw.lock().map(|v| v.clone()).unwrap_or_default();
        if raw_b.is_empty() {
            return;
        }
        let to_send = if auto_align {
            let ref_a = self.last_ir_a.lock().map(|v| v.clone()).unwrap_or_default();
            if ref_a.is_empty() {
                raw_b
            } else {
                align_ir_to_reference(&ref_a, &raw_b)
            }
        } else {
            raw_b
        };
        self.push_packet(1, to_send);
    }
}

#[derive(Params)]
pub struct ObsidianParams {
    #[id = "channel"]
    pub channel: EnumParam<ChannelParam>,

    #[id = "input_db"]
    pub input_db: FloatParam,

    #[id = "gate_thresh"]
    pub gate_thresh_db: FloatParam,

    #[id = "gate_rel"]
    pub gate_release_ms: FloatParam,

    // --- Pre-amp Stompboxes: Drop-Tune & Auto-Engage Wah ---
    #[id = "drop_semi"]
    pub drop_semitones: IntParam,

    #[id = "drop_mix"]
    pub drop_mix: FloatParam,

    #[id = "wah_on"]
    pub wah_enabled: BoolParam,

    #[id = "wah_auto"]
    pub wah_auto_engage: BoolParam,

    #[id = "wah_pos"]
    pub wah_pos: FloatParam,

    #[id = "wah_q"]
    pub wah_q: FloatParam,

    // --- Pre-Amp Parallel Compressor (Cali76 / studio FET-optical) ---
    #[id = "comp_on"]
    pub comp_enabled: BoolParam,

    #[id = "comp_amt"]
    pub comp_amount: FloatParam,

    #[id = "comp_mix"]
    pub comp_mix: FloatParam,

    // --- Preamp & Switchable Boost ---
    #[id = "boost"]
    pub boost: BoolParam,

    #[id = "boost_mode"]
    pub boost_mode: EnumParam<BoostModeParam>,

    #[id = "tight_hz"]
    pub tight_hz: FloatParam,

    #[id = "gain"]
    pub gain: FloatParam,

    // --- Parallel Dual-Amp Blending ---
    #[id = "dual_on"]
    pub dual_amp_enabled: BoolParam,

    #[id = "dual_voice"]
    pub dual_amp_voice: EnumParam<DualVoiceParam>,

    #[id = "dual_blend"]
    pub dual_amp_blend: FloatParam,

    // --- Tone Stack & Power Amp ---
    #[id = "bass"]
    pub bass: FloatParam,

    #[id = "mid"]
    pub mid: FloatParam,

    #[id = "treble"]
    pub treble: FloatParam,

    #[id = "depth"]
    pub depth: FloatParam,

    #[id = "presence"]
    pub presence: FloatParam,

    // --- Mesa Mark V-Style 5-Band Graphic EQ (80 / 240 / 750 / 2200 / 6600 Hz) ---
    #[id = "geq_on"]
    pub mark_eq_enabled: BoolParam,

    #[id = "geq_80"]
    pub mark_eq_80: FloatParam,

    #[id = "geq_240"]
    pub mark_eq_240: FloatParam,

    #[id = "geq_750"]
    pub mark_eq_750: FloatParam,

    #[id = "geq_2200"]
    pub mark_eq_2200: FloatParam,

    #[id = "geq_6600"]
    pub mark_eq_6600: FloatParam,

    // --- Post-Cab Chug Control & Live/Studio Low-End ---
    #[id = "chug_tamer"]
    pub chug_tamer: FloatParam,

    #[id = "room_thump"]
    pub room_thump: BoolParam,

    // --- Post-Cab Stereo FX Rack (Doubler | Chorus | Delay | Reverb) ---
    #[id = "doubler_on"]
    pub doubler_enabled: BoolParam,

    #[id = "doubler_ms"]
    pub doubler_spread_ms: FloatParam,

    #[id = "chorus_on"]
    pub chorus_enabled: BoolParam,

    #[id = "chorus_rate"]
    pub chorus_rate_hz: FloatParam,

    #[id = "chorus_depth"]
    pub chorus_depth: FloatParam,

    #[id = "chorus_mix"]
    pub chorus_mix: FloatParam,

    #[id = "delay_on"]
    pub delay_enabled: BoolParam,

    #[id = "delay_sync"]
    pub delay_sync: EnumParam<DelaySyncParam>,

    #[id = "delay_ms"]
    pub delay_time_ms: FloatParam,

    #[id = "delay_fb"]
    pub delay_feedback: FloatParam,

    #[id = "delay_mix"]
    pub delay_mix: FloatParam,

    #[id = "delay_duck"]
    pub delay_duck: FloatParam,

    #[id = "rev_on"]
    pub reverb_enabled: BoolParam,

    #[id = "rev_decay"]
    pub reverb_decay: FloatParam,

    #[id = "rev_tone"]
    pub reverb_tone_hz: FloatParam,

    #[id = "rev_mix"]
    pub reverb_mix: FloatParam,

    #[id = "rev_shim"]
    pub reverb_shimmer: FloatParam,

    // --- Intelligent Diatonic Harmonizer (Clean-DI tracked, Post-Cab twin-guitar shifter) ---
    #[id = "harm_on"]
    pub harm_enabled: BoolParam,

    #[id = "harm_key"]
    pub harm_key: IntParam,

    #[id = "harm_scale"]
    pub harm_scale: EnumParam<HarmScaleParam>,

    #[id = "harm_int"]
    pub harm_interval: EnumParam<HarmIntervalParam>,

    #[id = "harm_mix"]
    pub harm_mix: FloatParam,

    // --- 4-Stage Analog Stereo Phaser (MXR Phase 90 lineage) ---
    #[id = "phaser_on"]
    pub phaser_enabled: BoolParam,

    #[id = "phaser_rate"]
    pub phaser_rate_hz: FloatParam,

    #[id = "phaser_depth"]
    pub phaser_depth: FloatParam,

    #[id = "phaser_fb"]
    pub phaser_feedback: FloatParam,

    #[id = "phaser_mix"]
    pub phaser_mix: FloatParam,

    // --- Vintage Optical & Stereo Auto-Pan Tremolo ---
    #[id = "trem_on"]
    pub trem_enabled: BoolParam,

    #[id = "trem_rate"]
    pub trem_rate_hz: FloatParam,

    #[id = "trem_depth"]
    pub trem_depth: FloatParam,

    #[id = "trem_stereo"]
    pub trem_stereo: FloatParam,

    // --- Cabinet & Master ---
    #[id = "cab_on"]
    pub cab_enabled: BoolParam,

    #[id = "cab_preset"]
    pub builtin_cab: EnumParam<CabPresetParam>,

    #[id = "dual_cab_on"]
    pub dual_cab_enabled: BoolParam,

    #[id = "cab_b_preset"]
    pub builtin_cab_b: EnumParam<CabPresetParam>,

    #[id = "cab_blend"]
    pub cab_blend: FloatParam,

    #[id = "cab_spread"]
    pub cab_spread: FloatParam,

    #[id = "cab_align"]
    pub cab_auto_align: BoolParam,

    #[id = "oversample"]
    pub oversample_4x: BoolParam,

    #[id = "output_db"]
    pub output_db: FloatParam,

    /// Persisted path to a user-loaded custom `.wav` cabinet IR (Cab A).
    #[persist = "custom_ir_path"]
    pub custom_ir_path: Arc<Mutex<Option<String>>>,

    /// Persisted path to a user-loaded custom `.wav` cabinet IR (Cab B).
    #[persist = "custom_ir_b_path"]
    pub custom_ir_b_path: Arc<Mutex<Option<String>>>,

    /// Persisted per-channel Amp + EQ & Cab memory bank across all 5 channels.
    #[persist = "channel_bank"]
    pub channel_bank: Arc<Mutex<ChannelBank>>,

    /// Editor window sizing/open state (not serialized as a DAW param).
    pub editor_state: Arc<EguiEditorState>,
}

type FloatParserFn = Arc<dyn Fn(&str) -> Option<f32> + Send + Sync>;

fn format_ten_scale() -> Arc<dyn Fn(f32) -> String + Send + Sync> {
    Arc::new(|v| format!("{:.1}", v * 10.0))
}

fn parse_ten_scale() -> FloatParserFn {
    Arc::new(|s| s.trim().parse::<f32>().ok().map(|v| (v / 10.0).clamp(0.0, 1.0)))
}

fn make_geq_band(name: &str) -> FloatParam {
    FloatParam::new(
        name,
        0.0,
        FloatRange::Linear {
            min: -12.0,
            max: 12.0,
        },
    )
    .with_smoother(SmoothingStyle::Linear(12.0))
    .with_unit(" dB")
    .with_value_to_string(Arc::new(|v| format!("{v:+.1}")))
}

impl Default for ObsidianParams {
    fn default() -> Self {
        Self {
            channel: EnumParam::new("Channel", ChannelParam::Rhythm),

            input_db: FloatParam::new(
                "Input",
                0.0,
                FloatRange::Linear {
                    min: -18.0,
                    max: 18.0,
                },
            )
            .with_smoother(SmoothingStyle::Linear(10.0))
            .with_unit(" dB")
            .with_value_to_string(formatters::v2s_f32_rounded(1)),

            gate_thresh_db: FloatParam::new(
                "Gate Threshold",
                -56.0,
                FloatRange::Linear {
                    min: -80.0,
                    max: -20.0,
                },
            )
            .with_smoother(SmoothingStyle::Linear(8.0))
            .with_unit(" dB")
            .with_value_to_string(Arc::new(|v| {
                if v <= -79.5 {
                    "OFF".to_string()
                } else {
                    format!("{v:.1}")
                }
            })),

            gate_release_ms: FloatParam::new(
                "Gate Release",
                55.0,
                FloatRange::Skewed {
                    min: 15.0,
                    max: 250.0,
                    factor: FloatRange::skew_factor(-1.2),
                },
            )
            .with_smoother(SmoothingStyle::Linear(10.0))
            .with_unit(" ms")
            .with_value_to_string(formatters::v2s_f32_rounded(0)),

            drop_semitones: IntParam::new("Drop Tune", 0, IntRange::Linear { min: -12, max: 12 })
                .with_value_to_string(Arc::new(|v| {
                    if v == 0 {
                        "OFF".to_string()
                    } else {
                        format!("{v:+} st")
                    }
                })),

            drop_mix: FloatParam::new(
                "Drop Mix",
                1.0,
                FloatRange::Linear { min: 0.0, max: 1.0 },
            )
            .with_smoother(SmoothingStyle::Linear(12.0))
            .with_value_to_string(formatters::v2s_f32_percentage(0))
            .with_string_to_value(formatters::s2v_f32_percentage()),

            wah_enabled: BoolParam::new("Wah Engage", false),
            wah_auto_engage: BoolParam::new("Wah Auto-Engage", true),

            wah_pos: FloatParam::new(
                "Wah Pedal",
                0.0,
                FloatRange::Linear { min: 0.0, max: 1.0 },
            )
            .with_smoother(SmoothingStyle::Linear(8.0))
            .with_value_to_string(formatters::v2s_f32_percentage(0))
            .with_string_to_value(formatters::s2v_f32_percentage()),

            wah_q: FloatParam::new("Wah Q", 0.50, FloatRange::Linear { min: 0.0, max: 1.0 })
                .with_smoother(SmoothingStyle::Linear(12.0))
                .with_value_to_string(format_ten_scale())
                .with_string_to_value(parse_ten_scale()),

            comp_enabled: BoolParam::new("Compressor", false),

            comp_amount: FloatParam::new(
                "Comp Sustain",
                0.45,
                FloatRange::Linear { min: 0.0, max: 1.0 },
            )
            .with_smoother(SmoothingStyle::Linear(12.0))
            .with_value_to_string(formatters::v2s_f32_percentage(0))
            .with_string_to_value(formatters::s2v_f32_percentage()),

            comp_mix: FloatParam::new(
                "Comp Blend",
                0.70,
                FloatRange::Linear { min: 0.0, max: 1.0 },
            )
            .with_smoother(SmoothingStyle::Linear(12.0))
            .with_value_to_string(formatters::v2s_f32_percentage(0))
            .with_string_to_value(formatters::s2v_f32_percentage()),

            boost: BoolParam::new("Pre-Boost", true),
            boost_mode: EnumParam::new("Boost Pedal", BoostModeParam::Od808),

            tight_hz: FloatParam::new(
                "Tight HPF",
                195.0,
                FloatRange::Skewed {
                    min: 60.0,
                    max: 350.0,
                    factor: FloatRange::skew_factor(-1.0),
                },
            )
            .with_smoother(SmoothingStyle::Logarithmic(15.0))
            .with_unit(" Hz")
            .with_value_to_string(formatters::v2s_f32_rounded(0)),

            gain: FloatParam::new("Gain", 0.58, FloatRange::Linear { min: 0.0, max: 1.0 })
                .with_smoother(SmoothingStyle::Linear(12.0))
                .with_value_to_string(format_ten_scale())
                .with_string_to_value(parse_ten_scale()),

            dual_amp_enabled: BoolParam::new("Dual Amp", false),
            dual_amp_voice: EnumParam::new("Amp B Voice", DualVoiceParam::Grind5150),
            dual_amp_blend: FloatParam::new(
                "Amp B Blend",
                0.35,
                FloatRange::Linear { min: 0.0, max: 1.0 },
            )
            .with_smoother(SmoothingStyle::Linear(15.0))
            .with_value_to_string(formatters::v2s_f32_percentage(0))
            .with_string_to_value(formatters::s2v_f32_percentage()),

            bass: FloatParam::new("Bass", 0.54, FloatRange::Linear { min: 0.0, max: 1.0 })
                .with_smoother(SmoothingStyle::Linear(15.0))
                .with_value_to_string(format_ten_scale())
                .with_string_to_value(parse_ten_scale()),

            mid: FloatParam::new("Mid", 0.56, FloatRange::Linear { min: 0.0, max: 1.0 })
                .with_smoother(SmoothingStyle::Linear(15.0))
                .with_value_to_string(format_ten_scale())
                .with_string_to_value(parse_ten_scale()),

            treble: FloatParam::new("Treble", 0.56, FloatRange::Linear { min: 0.0, max: 1.0 })
                .with_smoother(SmoothingStyle::Linear(15.0))
                .with_value_to_string(format_ten_scale())
                .with_string_to_value(parse_ten_scale()),

            depth: FloatParam::new("Depth", 0.58, FloatRange::Linear { min: 0.0, max: 1.0 })
                .with_smoother(SmoothingStyle::Linear(15.0))
                .with_value_to_string(format_ten_scale())
                .with_string_to_value(parse_ten_scale()),

            presence: FloatParam::new("Presence", 0.54, FloatRange::Linear { min: 0.0, max: 1.0 })
                .with_smoother(SmoothingStyle::Linear(15.0))
                .with_value_to_string(format_ten_scale())
                .with_string_to_value(parse_ten_scale()),

            mark_eq_enabled: BoolParam::new("Mark V 5-Band EQ", false),
            mark_eq_80: make_geq_band("GEQ 80 Hz"),
            mark_eq_240: make_geq_band("GEQ 240 Hz"),
            mark_eq_750: make_geq_band("GEQ 750 Hz"),
            mark_eq_2200: make_geq_band("GEQ 2200 Hz"),
            mark_eq_6600: make_geq_band("GEQ 6600 Hz"),

            chug_tamer: FloatParam::new(
                "Low-Mid Tamer",
                0.50,
                FloatRange::Linear { min: 0.0, max: 1.0 },
            )
            .with_smoother(SmoothingStyle::Linear(15.0))
            .with_value_to_string(formatters::v2s_f32_percentage(0))
            .with_string_to_value(formatters::s2v_f32_percentage()),

            room_thump: BoolParam::new("Room Thump (Live Low-End)", true),

            doubler_enabled: BoolParam::new("Live Doubler", false),

            doubler_spread_ms: FloatParam::new(
                "Doubler Spread",
                15.0,
                FloatRange::Linear {
                    min: 6.0,
                    max: 28.0,
                },
            )
            .with_smoother(SmoothingStyle::Linear(25.0))
            .with_unit(" ms")
            .with_value_to_string(formatters::v2s_f32_rounded(1)),

            chorus_enabled: BoolParam::new("Analog Chorus", false),

            chorus_rate_hz: FloatParam::new(
                "Chorus Rate",
                0.65,
                FloatRange::Skewed {
                    min: 0.15,
                    max: 4.0,
                    factor: FloatRange::skew_factor(-1.1),
                },
            )
            .with_smoother(SmoothingStyle::Linear(20.0))
            .with_unit(" Hz")
            .with_value_to_string(formatters::v2s_f32_rounded(2)),

            chorus_depth: FloatParam::new(
                "Chorus Depth",
                0.55,
                FloatRange::Linear { min: 0.0, max: 1.0 },
            )
            .with_smoother(SmoothingStyle::Linear(15.0))
            .with_value_to_string(formatters::v2s_f32_percentage(0))
            .with_string_to_value(formatters::s2v_f32_percentage()),

            chorus_mix: FloatParam::new(
                "Chorus Mix",
                0.42,
                FloatRange::Linear { min: 0.0, max: 1.0 },
            )
            .with_smoother(SmoothingStyle::Linear(15.0))
            .with_value_to_string(formatters::v2s_f32_percentage(0))
            .with_string_to_value(formatters::s2v_f32_percentage()),

            delay_enabled: BoolParam::new("Stereo Delay", false),

            delay_sync: EnumParam::new("Delay Sync", DelaySyncParam::Free),

            delay_time_ms: FloatParam::new(
                "Delay Time",
                380.0,
                FloatRange::Skewed {
                    min: 80.0,
                    max: 900.0,
                    factor: FloatRange::skew_factor(-0.8),
                },
            )
            .with_smoother(SmoothingStyle::Linear(30.0))
            .with_unit(" ms")
            .with_value_to_string(formatters::v2s_f32_rounded(0)),

            delay_feedback: FloatParam::new(
                "Delay Feedback",
                0.38,
                FloatRange::Linear {
                    min: 0.0,
                    max: 0.75,
                },
            )
            .with_smoother(SmoothingStyle::Linear(15.0))
            .with_value_to_string(formatters::v2s_f32_percentage(0))
            .with_string_to_value(formatters::s2v_f32_percentage()),

            delay_mix: FloatParam::new(
                "Delay Mix",
                0.30,
                FloatRange::Linear {
                    min: 0.0,
                    max: 0.65,
                },
            )
            .with_smoother(SmoothingStyle::Linear(15.0))
            .with_value_to_string(formatters::v2s_f32_percentage(0))
            .with_string_to_value(formatters::s2v_f32_percentage()),

            delay_duck: FloatParam::new(
                "Delay Ducking",
                0.65,
                FloatRange::Linear { min: 0.0, max: 1.0 },
            )
            .with_smoother(SmoothingStyle::Linear(15.0))
            .with_value_to_string(formatters::v2s_f32_percentage(0))
            .with_string_to_value(formatters::s2v_f32_percentage()),

            reverb_enabled: BoolParam::new("Studio Reverb", false),

            reverb_decay: FloatParam::new(
                "Reverb Decay",
                0.62,
                FloatRange::Linear {
                    min: 0.20,
                    max: 0.90,
                },
            )
            .with_smoother(SmoothingStyle::Linear(20.0))
            .with_value_to_string(formatters::v2s_f32_percentage(0))
            .with_string_to_value(formatters::s2v_f32_percentage()),

            reverb_tone_hz: FloatParam::new(
                "Reverb Tone",
                4200.0,
                FloatRange::Skewed {
                    min: 1500.0,
                    max: 8000.0,
                    factor: FloatRange::skew_factor(-0.9),
                },
            )
            .with_smoother(SmoothingStyle::Logarithmic(20.0))
            .with_unit(" Hz")
            .with_value_to_string(formatters::v2s_f32_rounded(0)),

            reverb_mix: FloatParam::new(
                "Reverb Mix",
                0.24,
                FloatRange::Linear {
                    min: 0.0,
                    max: 0.60,
                },
            )
            .with_smoother(SmoothingStyle::Linear(15.0))
            .with_value_to_string(formatters::v2s_f32_percentage(0))
            .with_string_to_value(formatters::s2v_f32_percentage()),

            reverb_shimmer: FloatParam::new(
                "Reverb Shimmer",
                0.0,
                FloatRange::Linear { min: 0.0, max: 1.0 },
            )
            .with_smoother(SmoothingStyle::Linear(20.0))
            .with_value_to_string(formatters::v2s_f32_percentage(0))
            .with_string_to_value(formatters::s2v_f32_percentage()),

            harm_enabled: BoolParam::new("Harmonizer", false),

            harm_key: IntParam::new("Harmony Key", 4, IntRange::Linear { min: 0, max: 11 })
                .with_value_to_string(Arc::new(|v| {
                    KEY_NAMES[(v.rem_euclid(12)) as usize].to_string()
                })),

            harm_scale: EnumParam::new("Harmony Scale", HarmScaleParam::NaturalMinor),

            harm_interval: EnumParam::new("Harmony Interval", HarmIntervalParam::ThirdUp),

            harm_mix: FloatParam::new(
                "Harmony Mix",
                0.45,
                FloatRange::Linear { min: 0.0, max: 1.0 },
            )
            .with_smoother(SmoothingStyle::Linear(15.0))
            .with_value_to_string(formatters::v2s_f32_percentage(0))
            .with_string_to_value(formatters::s2v_f32_percentage()),

            phaser_enabled: BoolParam::new("Analog Phaser", false),

            phaser_rate_hz: FloatParam::new(
                "Phaser Rate",
                0.45,
                FloatRange::Skewed {
                    min: 0.10,
                    max: 5.0,
                    factor: FloatRange::skew_factor(-1.1),
                },
            )
            .with_smoother(SmoothingStyle::Linear(20.0))
            .with_unit(" Hz")
            .with_value_to_string(formatters::v2s_f32_rounded(2)),

            phaser_depth: FloatParam::new(
                "Phaser Depth",
                0.65,
                FloatRange::Linear { min: 0.0, max: 1.0 },
            )
            .with_smoother(SmoothingStyle::Linear(15.0))
            .with_value_to_string(formatters::v2s_f32_percentage(0))
            .with_string_to_value(formatters::s2v_f32_percentage()),

            phaser_feedback: FloatParam::new(
                "Phaser Feedback",
                0.45,
                FloatRange::Linear { min: 0.0, max: 0.85 },
            )
            .with_smoother(SmoothingStyle::Linear(15.0))
            .with_value_to_string(formatters::v2s_f32_percentage(0))
            .with_string_to_value(formatters::s2v_f32_percentage()),

            phaser_mix: FloatParam::new(
                "Phaser Mix",
                0.50,
                FloatRange::Linear { min: 0.0, max: 1.0 },
            )
            .with_smoother(SmoothingStyle::Linear(15.0))
            .with_value_to_string(formatters::v2s_f32_percentage(0))
            .with_string_to_value(formatters::s2v_f32_percentage()),

            trem_enabled: BoolParam::new("Tremolo", false),

            trem_rate_hz: FloatParam::new(
                "Tremolo Rate",
                3.8,
                FloatRange::Skewed {
                    min: 0.4,
                    max: 12.0,
                    factor: FloatRange::skew_factor(-0.9),
                },
            )
            .with_smoother(SmoothingStyle::Linear(20.0))
            .with_unit(" Hz")
            .with_value_to_string(formatters::v2s_f32_rounded(1)),

            trem_depth: FloatParam::new(
                "Tremolo Depth",
                0.68,
                FloatRange::Linear { min: 0.0, max: 1.0 },
            )
            .with_smoother(SmoothingStyle::Linear(15.0))
            .with_value_to_string(formatters::v2s_f32_percentage(0))
            .with_string_to_value(formatters::s2v_f32_percentage()),

            trem_stereo: FloatParam::new(
                "Tremolo Stereo",
                0.50,
                FloatRange::Linear { min: 0.0, max: 1.0 },
            )
            .with_smoother(SmoothingStyle::Linear(15.0))
            .with_value_to_string(formatters::v2s_f32_percentage(0))
            .with_string_to_value(formatters::s2v_f32_percentage()),

            cab_enabled: BoolParam::new("Cab Sim", true),
            builtin_cab: EnumParam::new("Built-in Cab", CabPresetParam::ObsidianV30),
            dual_cab_enabled: BoolParam::new("Dual Cab", false),
            builtin_cab_b: EnumParam::new("Cab B", CabPresetParam::GreenbackVintage),
            cab_blend: FloatParam::new("Cab Blend", 0.50, FloatRange::Linear { min: 0.0, max: 1.0 })
                .with_smoother(SmoothingStyle::Linear(15.0))
                .with_value_to_string(formatters::v2s_f32_percentage(0))
                .with_string_to_value(formatters::s2v_f32_percentage()),
            cab_spread: FloatParam::new(
                "Cab Spread",
                0.0,
                FloatRange::Linear { min: 0.0, max: 1.0 },
            )
            .with_smoother(SmoothingStyle::Linear(15.0))
            .with_value_to_string(formatters::v2s_f32_percentage(0))
            .with_string_to_value(formatters::s2v_f32_percentage()),
            cab_auto_align: BoolParam::new("Cab Phase Align", true),
            oversample_4x: BoolParam::new("4x Oversampling", true),

            output_db: FloatParam::new(
                "Output",
                0.0,
                FloatRange::Linear {
                    min: -24.0,
                    max: 12.0,
                },
            )
            .with_smoother(SmoothingStyle::Linear(10.0))
            .with_unit(" dB")
            .with_value_to_string(formatters::v2s_f32_rounded(1)),

            custom_ir_path: Arc::new(Mutex::new(None)),
            custom_ir_b_path: Arc::new(Mutex::new(None)),
            channel_bank: Arc::new(Mutex::new(ChannelBank::default())),
            editor_state: EguiEditorState::from_size(
                nice_plug::editor::dpi::LogicalSize::new(880.0_f32, 586.0_f32),
                1.0,
            ),
        }
    }
}
