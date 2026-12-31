//! Plugin parameters, persistent IR state, and lock-free UI/audio telemetry.

use crate::dsp::amp::{AmpChannel, BoostMode, DualAmpVoice};
use crate::dsp::cab::{BuiltinCab, IrSwapPacket, align_ir_to_reference};
use crate::dsp::chorus::ChorusMode;
use crate::dsp::delay::DelaySubdivision;
use crate::dsp::harmonizer::{HarmInterval, HarmScale};
use crate::dsp::reverb::ReverbMode;
use crate::dsp::tremolo::TremMode;
use crate::preset::ChannelBank;
use nice_plug::prelude::*;
use nice_plug_egui::EguiEditorState;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64};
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
    #[id = "alnico_blue"]
    #[name = "Alnico 2x12 Blue"]
    AlnicoBlue,
    #[id = "greenback_4x12"]
    #[name = "Greenback 4x12 Vintage"]
    GreenbackVintage,
    #[id = "acoustic_dread"]
    #[name = "Acoustic Dreadnought"]
    AcousticDread,
    #[id = "acoustic_concert"]
    #[name = "Acoustic Concert"]
    AcousticConcert,
}

impl From<CabPresetParam> for BuiltinCab {
    fn from(value: CabPresetParam) -> Self {
        match value {
            CabPresetParam::ObsidianV30 => BuiltinCab::ObsidianV30,
            CabPresetParam::ShadowDark => BuiltinCab::ShadowDark,
            CabPresetParam::GlassOpen => BuiltinCab::GlassOpen,
            CabPresetParam::AlnicoBlue => BuiltinCab::AlnicoBlue,
            CabPresetParam::GreenbackVintage => BuiltinCab::GreenbackVintage,
            CabPresetParam::AcousticDread => BuiltinCab::AcousticDread,
            CabPresetParam::AcousticConcert => BuiltinCab::AcousticConcert,
        }
    }
}

#[derive(Enum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChorusModeParam {
    #[id = "stereo"]
    #[name = "Stereo BBD"]
    Stereo,
    #[id = "jc120"]
    #[name = "JC-120 Split"]
    Jc120,
}

impl From<ChorusModeParam> for ChorusMode {
    fn from(value: ChorusModeParam) -> Self {
        match value {
            ChorusModeParam::Stereo => ChorusMode::Stereo,
            ChorusModeParam::Jc120 => ChorusMode::Jc120,
        }
    }
}

#[derive(Enum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReverbModeParam {
    #[id = "hall"]
    #[name = "Studio Hall"]
    Hall,
    #[id = "spring"]
    #[name = "Twin Spring"]
    Spring,
}

impl From<ReverbModeParam> for ReverbMode {
    fn from(value: ReverbModeParam) -> Self {
        match value {
            ReverbModeParam::Hall => ReverbMode::Hall,
            ReverbModeParam::Spring => ReverbMode::Spring,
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

#[derive(Enum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum TremModeParam {
    #[id = "optical"]
    #[name = "Optical"]
    Optical,
    #[id = "harmonic"]
    #[name = "Harmonic"]
    Harmonic,
    #[id = "chop"]
    #[name = "Chop"]
    Chop,
}

impl From<TremModeParam> for TremMode {
    fn from(value: TremModeParam) -> Self {
        match value {
            TremModeParam::Optical => TremMode::Optical,
            TremModeParam::Harmonic => TremMode::Harmonic,
            TremModeParam::Chop => TremMode::Chop,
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
    /// Monotonic counter incremented on preset/factory loads so audio thread clears stale MIDI overrides.
    pub preset_load_epoch: AtomicU64,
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
            preset_load_epoch: AtomicU64::new(0),
            active_ir_label: Mutex::new(BuiltinCab::ObsidianV30.name().to_string()),
            active_ir_b_label: Mutex::new(BuiltinCab::GreenbackVintage.name().to_string()),
            ir_status_msg: Mutex::new("Built-in studio cab active".to_string()),
        }
    }
}

/// Snapshot of the IR configuration currently installed (or queued for install) on the audio thread.
/// Shared between `Obsidian7::activate()`, off-RT `SyncCabs` tasks, and `ObsidianEguiApp` so
/// closed-editor DAW automation and `set_state()` recalls stay in sync without redundant rebuilds.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LoadedIrMeta {
    pub sample_rate_hz: u32,
    pub cab_a_preset: Option<BuiltinCab>,
    pub cab_a_custom: Option<String>,
    pub cab_b_preset: Option<BuiltinCab>,
    pub cab_b_custom: Option<String>,
    pub auto_align: bool,
    pub initialized: bool,
}

/// Non-blocking latest-wins IR hot-swap bridge:
/// - Producers (GUI or background task) write into per-slot latest-wins mailboxes (`pending_slots`),
///   immediately freeing any superseded unread IR on the producer thread so rapid preset loads or
///   suspended audio never drop the newest IR for either slot.
/// - Audio thread takes pending slots via `try_lock()` (nanosecond pointer move, never blocks,
///   zero allocations) and pushes consumed `IrSwapPacket`s into `from_audio` so deallocation
///   NEVER happens on the real-time audio thread.
pub struct IrSwapGuiHandle {
    pending_slots: Mutex<[Option<IrSwapPacket>; 2]>,
    pub from_audio: Mutex<rtrb::Consumer<IrSwapPacket>>,
    pub last_ir_a: Mutex<Vec<f32>>,
    pub last_ir_b_raw: Mutex<Vec<f32>>,
    pub loaded_meta: Mutex<LoadedIrMeta>,
}

impl IrSwapGuiHandle {
    pub fn new_pair() -> (Arc<Self>, rtrb::Producer<IrSwapPacket>) {
        let (recycle_tx, from_audio) = rtrb::RingBuffer::new(32);
        let handle = Arc::new(Self {
            pending_slots: Mutex::new([None, None]),
            from_audio: Mutex::new(from_audio),
            last_ir_a: Mutex::new(Vec::new()),
            last_ir_b_raw: Mutex::new(Vec::new()),
            loaded_meta: Mutex::new(LoadedIrMeta::default()),
        });
        (handle, recycle_tx)
    }

    pub fn drain_recycled(&self) {
        if let Ok(mut rx) = self.from_audio.lock() {
            while rx.pop().is_ok() {}
        }
    }

    /// Clear any pending unread IRs (e.g., on `activate()` sample-rate change so old-SR IRs are never installed).
    pub fn clear_pending(&self) {
        if let Ok(mut slots) = self.pending_slots.lock() {
            slots[0] = None;
            slots[1] = None;
        }
        self.drain_recycled();
    }

    /// Non-blocking real-time take of pending slot updates (`[slot_a, slot_b]`).
    /// Never blocks or allocates; returns `[None, None]` if the producer briefly holds the mailbox lock.
    #[inline]
    pub fn try_take_pending(&self) -> [Option<IrSwapPacket>; 2] {
        if let Ok(mut slots) = self.pending_slots.try_lock() {
            [slots[0].take(), slots[1].take()]
        } else {
            [None, None]
        }
    }

    fn set_slot(&self, slot: usize, packet: IrSwapPacket) {
        self.drain_recycled();
        if let Ok(mut slots) = self.pending_slots.lock() {
            slots[slot] = Some(packet);
        }
    }

    pub fn send_ir(&self, ir: Vec<f32>, auto_align: bool) {
        self.send_ir_optional_stereo(ir, None, auto_align);
    }

    pub fn send_stereo_ir(&self, ir_l: Vec<f32>, ir_r: Vec<f32>, auto_align: bool) {
        self.send_ir_optional_stereo(ir_l, Some(ir_r), auto_align);
    }

    fn send_ir_optional_stereo(
        &self,
        ir_l: Vec<f32>,
        ir_r: Option<Vec<f32>>,
        auto_align: bool,
    ) {
        if let Ok(mut a) = self.last_ir_a.lock() {
            *a = ir_l.clone();
        }
        let pkt_a = IrSwapPacket {
            slot: 0,
            samples: ir_l,
            samples_r: ir_r,
        };
        if auto_align {
            let raw_b = self.last_ir_b_raw.lock().map(|v| v.clone()).unwrap_or_default();
            if !raw_b.is_empty() {
                let aligned_b = align_ir_to_reference(&pkt_a.samples, &raw_b);
                self.drain_recycled();
                if let Ok(mut slots) = self.pending_slots.lock() {
                    slots[0] = Some(pkt_a);
                    slots[1] = Some(IrSwapPacket::mono(1, aligned_b));
                }
                return;
            }
        }
        self.set_slot(0, pkt_a);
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
        self.set_slot(1, IrSwapPacket::mono(1, to_send));
    }

    /// Atomically publish both Cab A and Cab B IRs in a single latest-wins handoff,
    /// aligning the new Cab B directly against the new Cab A (zero wasted alignment on stale Cab B).
    pub fn send_both_irs(&self, ir_a: Vec<f32>, ir_b_raw: Vec<f32>, auto_align: bool) {
        self.send_both_stereo_irs(ir_a, None, ir_b_raw, auto_align);
    }

    pub fn send_both_stereo_irs(
        &self,
        ir_a_l: Vec<f32>,
        ir_a_r: Option<Vec<f32>>,
        ir_b_raw: Vec<f32>,
        auto_align: bool,
    ) {
        let ir_b = if auto_align && !ir_a_l.is_empty() {
            align_ir_to_reference(&ir_a_l, &ir_b_raw)
        } else {
            ir_b_raw.clone()
        };
        if let Ok(mut a) = self.last_ir_a.lock() {
            *a = ir_a_l.clone();
        }
        if let Ok(mut b) = self.last_ir_b_raw.lock() {
            *b = ir_b_raw;
        }
        self.drain_recycled();
        if let Ok(mut slots) = self.pending_slots.lock() {
            slots[0] = Some(IrSwapPacket {
                slot: 0,
                samples: ir_a_l,
                samples_r: ir_a_r,
            });
            slots[1] = Some(IrSwapPacket::mono(1, ir_b));
        }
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
        self.set_slot(1, IrSwapPacket::mono(1, to_send));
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

    // --- Pre-amp Stompbox: Auto-Engage Wah ---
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

    #[id = "chorus_mode"]
    pub chorus_mode: EnumParam<ChorusModeParam>,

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

    #[id = "rev_mode"]
    pub reverb_mode: EnumParam<ReverbModeParam>,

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

    #[id = "harm_spread"]
    pub harm_spread: FloatParam,

    #[id = "harm_twin"]
    pub harm_twin_rig: BoolParam,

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

    // --- 3-Mode Vintage Optical / Harmonic / Chop Stereo Tremolo ---
    #[id = "trem_on"]
    pub trem_enabled: BoolParam,

    #[id = "trem_mode"]
    pub trem_mode: EnumParam<TremModeParam>,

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
    Arc::new(|s| {
        s.trim()
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite())
            .map(|v| (v / 10.0).clamp(0.0, 1.0))
    })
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
        let def = crate::preset::ObsidianPreset::default();
        Self {
            channel: EnumParam::new("Channel", def.channel_param()),

            input_db: FloatParam::new(
                "Input",
                def.input_db,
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
                def.gate_thresh_db,
                FloatRange::Linear {
                    min: -80.0,
                    max: -20.0,
                },
            )
            .with_smoother(SmoothingStyle::Linear(8.0))
            .with_value_to_string(Arc::new(|v| {
                if v <= -79.5 {
                    "OFF".to_string()
                } else {
                    format!("{v:.1} dB")
                }
            }))
            .with_string_to_value(Arc::new(|s| {
                let trimmed = s.trim();
                if trimmed.eq_ignore_ascii_case("off") {
                    return Some(-80.0);
                }
                let num = trimmed
                    .strip_suffix("dB")
                    .or_else(|| trimmed.strip_suffix("db"))
                    .or_else(|| trimmed.strip_suffix("DB"))
                    .unwrap_or(trimmed)
                    .trim();
                num.parse::<f32>()
                    .ok()
                    .filter(|v| v.is_finite())
                    .map(|v| v.clamp(-80.0, -20.0))
            })),

            gate_release_ms: FloatParam::new(
                "Gate Release",
                def.gate_release_ms,
                FloatRange::Skewed {
                    min: 15.0,
                    max: 250.0,
                    factor: FloatRange::skew_factor(-1.2),
                },
            )
            .with_smoother(SmoothingStyle::Linear(10.0))
            .with_unit(" ms")
            .with_value_to_string(formatters::v2s_f32_rounded(0)),

            wah_enabled: BoolParam::new("Wah Engage", def.wah_enabled),
            wah_auto_engage: BoolParam::new("Wah Auto-Engage", def.wah_auto_engage),

            wah_pos: FloatParam::new(
                "Wah Pedal",
                def.wah_pos,
                FloatRange::Linear { min: 0.0, max: 1.0 },
            )
            .with_smoother(SmoothingStyle::Linear(8.0))
            .with_value_to_string(formatters::v2s_f32_percentage(0))
            .with_string_to_value(formatters::s2v_f32_percentage()),

            wah_q: FloatParam::new("Wah Q", def.wah_q, FloatRange::Linear { min: 0.0, max: 1.0 })
                .with_smoother(SmoothingStyle::Linear(12.0))
                .with_value_to_string(format_ten_scale())
                .with_string_to_value(parse_ten_scale()),

            comp_enabled: BoolParam::new("Compressor", def.comp_enabled),

            comp_amount: FloatParam::new(
                "Comp Sustain",
                def.comp_amount,
                FloatRange::Linear { min: 0.0, max: 1.0 },
            )
            .with_smoother(SmoothingStyle::Linear(12.0))
            .with_value_to_string(formatters::v2s_f32_percentage(0))
            .with_string_to_value(formatters::s2v_f32_percentage()),

            comp_mix: FloatParam::new(
                "Comp Blend",
                def.comp_mix,
                FloatRange::Linear { min: 0.0, max: 1.0 },
            )
            .with_smoother(SmoothingStyle::Linear(12.0))
            .with_value_to_string(formatters::v2s_f32_percentage(0))
            .with_string_to_value(formatters::s2v_f32_percentage()),

            boost: BoolParam::new("Pre-Boost", def.boost),
            boost_mode: EnumParam::new("Boost Pedal", def.boost_mode_param()),

            tight_hz: FloatParam::new(
                "Tight HPF",
                def.tight_hz,
                FloatRange::Skewed {
                    min: 60.0,
                    max: 350.0,
                    factor: FloatRange::skew_factor(-1.0),
                },
            )
            .with_smoother(SmoothingStyle::Logarithmic(15.0))
            .with_unit(" Hz")
            .with_value_to_string(formatters::v2s_f32_rounded(0)),

            gain: FloatParam::new("Gain", def.gain, FloatRange::Linear { min: 0.0, max: 1.0 })
                .with_smoother(SmoothingStyle::Linear(12.0))
                .with_value_to_string(format_ten_scale())
                .with_string_to_value(parse_ten_scale()),

            dual_amp_enabled: BoolParam::new("Dual Amp", def.dual_amp_enabled),
            dual_amp_voice: EnumParam::new("Amp B Voice", def.dual_voice_param()),
            dual_amp_blend: FloatParam::new(
                "Amp B Blend",
                def.dual_amp_blend,
                FloatRange::Linear { min: 0.0, max: 1.0 },
            )
            .with_smoother(SmoothingStyle::Linear(15.0))
            .with_value_to_string(formatters::v2s_f32_percentage(0))
            .with_string_to_value(formatters::s2v_f32_percentage()),

            bass: FloatParam::new("Bass", def.bass, FloatRange::Linear { min: 0.0, max: 1.0 })
                .with_smoother(SmoothingStyle::Linear(15.0))
                .with_value_to_string(format_ten_scale())
                .with_string_to_value(parse_ten_scale()),

            mid: FloatParam::new("Mid", def.mid, FloatRange::Linear { min: 0.0, max: 1.0 })
                .with_smoother(SmoothingStyle::Linear(15.0))
                .with_value_to_string(format_ten_scale())
                .with_string_to_value(parse_ten_scale()),

            treble: FloatParam::new("Treble", def.treble, FloatRange::Linear { min: 0.0, max: 1.0 })
                .with_smoother(SmoothingStyle::Linear(15.0))
                .with_value_to_string(format_ten_scale())
                .with_string_to_value(parse_ten_scale()),

            depth: FloatParam::new("Depth", def.depth, FloatRange::Linear { min: 0.0, max: 1.0 })
                .with_smoother(SmoothingStyle::Linear(15.0))
                .with_value_to_string(format_ten_scale())
                .with_string_to_value(parse_ten_scale()),

            presence: FloatParam::new(
                "Presence",
                def.presence,
                FloatRange::Linear { min: 0.0, max: 1.0 },
            )
            .with_smoother(SmoothingStyle::Linear(15.0))
            .with_value_to_string(format_ten_scale())
            .with_string_to_value(parse_ten_scale()),

            mark_eq_enabled: BoolParam::new("Mark V 5-Band EQ", def.mark_eq_enabled),
            mark_eq_80: make_geq_band("GEQ 80 Hz"),
            mark_eq_240: make_geq_band("GEQ 240 Hz"),
            mark_eq_750: make_geq_band("GEQ 750 Hz"),
            mark_eq_2200: make_geq_band("GEQ 2200 Hz"),
            mark_eq_6600: make_geq_band("GEQ 6600 Hz"),

            chug_tamer: FloatParam::new(
                "Low-Mid Tamer",
                def.chug_tamer,
                FloatRange::Linear { min: 0.0, max: 1.0 },
            )
            .with_smoother(SmoothingStyle::Linear(15.0))
            .with_value_to_string(formatters::v2s_f32_percentage(0))
            .with_string_to_value(formatters::s2v_f32_percentage()),

            room_thump: BoolParam::new("Room Thump (Live Low-End)", def.room_thump),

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

            chorus_mode: EnumParam::new("Chorus Mode", ChorusModeParam::Stereo),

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

            reverb_mode: EnumParam::new("Reverb Mode", ReverbModeParam::Hall),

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
                def.harm_mix,
                FloatRange::Linear { min: 0.0, max: 1.0 },
            )
            .with_smoother(SmoothingStyle::Linear(15.0))
            .with_value_to_string(formatters::v2s_f32_percentage(0))
            .with_string_to_value(formatters::s2v_f32_percentage()),

            harm_spread: FloatParam::new(
                "Harmony Spread",
                def.harm_spread,
                FloatRange::Linear { min: 0.0, max: 1.0 },
            )
            .with_smoother(SmoothingStyle::Linear(20.0))
            .with_value_to_string(formatters::v2s_f32_percentage(0))
            .with_string_to_value(formatters::s2v_f32_percentage()),

            harm_twin_rig: BoolParam::new("Harmony Twin Rig", def.harm_twin_rig),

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

            trem_mode: EnumParam::new("Tremolo Mode", TremModeParam::Optical),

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preset::ObsidianPreset;

    #[test]
    fn parse_ten_scale_rejects_non_finite_strings() {
        let parser = parse_ten_scale();
        assert_eq!(parser("NaN"), None);
        assert_eq!(parser("nan"), None);
        assert_eq!(parser("inf"), None);
        assert_eq!(parser("-inf"), None);
        assert_eq!(parser("INFINITY"), None);
        assert!((parser("5.0").unwrap() - 0.5).abs() < 1e-6);
        assert!((parser("12.0").unwrap() - 1.0).abs() < 1e-6);
        assert!((parser("-2.0").unwrap() - 0.0).abs() < 1e-6);
    }

    #[test]
    fn obsidian_params_defaults_match_obsidian_preset_defaults() {
        let params = ObsidianParams::default();
        let preset = ObsidianPreset::default();

        assert_eq!(params.channel.value(), preset.channel_param());
        assert!((params.input_db.value() - preset.input_db).abs() < 1e-6);
        assert!((params.gate_thresh_db.value() - preset.gate_thresh_db).abs() < 1e-6);
        assert!((params.gate_release_ms.value() - preset.gate_release_ms).abs() < 1e-6);
        assert_eq!(params.boost.value(), preset.boost);
        assert_eq!(params.boost_mode.value(), preset.boost_mode_param());
        assert!((params.tight_hz.value() - preset.tight_hz).abs() < 1e-6);
        assert!((params.gain.value() - preset.gain).abs() < 1e-6);
        assert!((params.chug_tamer.value() - preset.chug_tamer).abs() < 1e-6);
        assert_eq!(params.room_thump.value(), preset.room_thump);
        assert!((params.bass.value() - preset.bass).abs() < 1e-6);
        assert!((params.mid.value() - preset.mid).abs() < 1e-6);
        assert!((params.treble.value() - preset.treble).abs() < 1e-6);
        assert!((params.depth.value() - preset.depth).abs() < 1e-6);
        assert!((params.presence.value() - preset.presence).abs() < 1e-6);
    }

    #[test]
    fn gate_thresh_db_formats_and_parses_off_cleanly() {
        let params = ObsidianParams::default();
        let off_str = params.gate_thresh_db.normalized_value_to_string(0.0, true);
        assert_eq!(off_str, "OFF");
        let mid_str = params
            .gate_thresh_db
            .normalized_value_to_string(params.gate_thresh_db.preview_normalized(-50.0), true);
        assert_eq!(mid_str, "-50.0 dB");

        let parsed_off = params
            .gate_thresh_db
            .string_to_normalized_value("off")
            .expect("parse off");
        assert!((params.gate_thresh_db.preview_plain(parsed_off) + 80.0).abs() < 1e-5);
        let parsed_off_upper = params
            .gate_thresh_db
            .string_to_normalized_value("OFF")
            .expect("parse OFF");
        assert!((params.gate_thresh_db.preview_plain(parsed_off_upper) + 80.0).abs() < 1e-5);
        let parsed_db = params
            .gate_thresh_db
            .string_to_normalized_value("-52.5 dB")
            .expect("parse -52.5 dB");
        assert!((params.gate_thresh_db.preview_plain(parsed_db) + 52.5).abs() < 1e-4);
        assert_eq!(params.gate_thresh_db.string_to_normalized_value("NaN"), None);
    }

    #[test]
    fn ir_swap_handle_latest_wins_and_send_both_irs_never_drops_newest() {
        let (handle, _recycle_tx) = IrSwapGuiHandle::new_pair();
        for i in 1..=25u32 {
            handle.send_both_irs(vec![i as f32; 8], vec![(i * 10) as f32; 8], false);
        }
        let [a, b] = handle.try_take_pending();
        assert_eq!(a.unwrap().samples[0], 25.0);
        assert_eq!(b.unwrap().samples[0], 250.0);
        // Second take is empty
        let [a2, b2] = handle.try_take_pending();
        assert!(a2.is_none() && b2.is_none());
    }
}
