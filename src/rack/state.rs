//! Shared rack parameter state, curated presets, persistent user preset bank,
//! and lock-free telemetry/IR bridges between the audio thread, MIDI thread,
//! and the embedded Android PWA WebSocket server.

use crate::dsp::amp::{AmpChannel, BoostMode, DualAmpVoice};
use crate::dsp::cab::{BuiltinCab, load_wav_ir, synthesize_builtin_ir};
use crate::dsp::delay::DelaySubdivision;
use crate::dsp::harmonizer::{HarmInterval, HarmScale};
use crate::rack::setlist::{
    SetlistState, SongEntry, TapTempoTracker, load_setlist_disk, save_setlist_disk,
};
use atomic_float::AtomicF32;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use tokio::sync::broadcast;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct RackParams {
    // Channel: "acoustic" | "clean" | "rhythm" | "lead"
    pub channel: String,
    pub auto_eq: bool,

    // Input & Gate
    pub input_db: f32,
    pub gate_thresh_db: f32,
    pub gate_release_ms: f32,

    // Pre-Amp Pedals
    pub drop_semitones: i32,
    pub drop_mix: f32,
    pub wah_enabled: bool,
    pub wah_auto_engage: bool,
    pub wah_pos: f32,
    pub wah_q: f32,

    // Preamp & Switchable Boost ("od808" | "grind33" | "tc_pre")
    pub boost: bool,
    pub boost_mode: String,
    pub tight_hz: f32,
    pub gain: f32,

    // Parallel Dual Amp ("grind_5150" | "recto_modern" | "clean_clarity")
    pub dual_amp_enabled: bool,
    pub dual_amp_voice: String,
    pub dual_amp_blend: f32,

    // Tone Stack & Power Amp
    pub bass: f32,
    pub mid: f32,
    pub treble: f32,
    pub depth: f32,
    pub presence: f32,
    pub oversample_4x: bool,

    // Mesa Mark V 5-Band Graphic EQ (-12..+12 dB)
    pub mark_eq_enabled: bool,
    pub mark_eq_80: f32,
    pub mark_eq_240: f32,
    pub mark_eq_750: f32,
    pub mark_eq_2200: f32,
    pub mark_eq_6600: f32,

    // Cabinet IR ("obsidian_v30" | "shadow_dark" | "glass_open" | "acoustic_dread")
    pub cab_enabled: bool,
    pub builtin_cab: String,
    pub active_ir_name: String,
    pub custom_ir_path: Option<String>,

    // Chug Control & Stereo FX
    pub chug_tamer: f32,
    pub doubler_enabled: bool,
    pub doubler_spread_ms: f32,
    pub chorus_enabled: bool,
    pub chorus_rate_hz: f32,
    pub chorus_depth: f32,
    pub chorus_mix: f32,
    pub delay_enabled: bool,
    pub delay_sync: String,
    pub bpm: f32,
    pub delay_time_ms: f32,
    pub delay_feedback: f32,
    pub delay_mix: f32,
    pub delay_duck: f32,
    pub reverb_enabled: bool,
    pub reverb_decay: f32,
    pub reverb_tone_hz: f32,
    pub reverb_mix: f32,
    pub reverb_shimmer: f32,

    // Intelligent Diatonic Harmonizer, 4-Stage Analog Phaser & Optical/Chop Tremolo
    pub harm_enabled: bool,
    pub harm_key: i32,
    pub harm_scale: String,
    pub harm_interval: String,
    pub harm_mix: f32,
    pub phaser_enabled: bool,
    pub phaser_rate_hz: f32,
    pub phaser_depth: f32,
    pub phaser_feedback: f32,
    pub phaser_mix: f32,
    pub trem_enabled: bool,
    pub trem_rate_hz: f32,
    pub trem_depth: f32,
    #[serde(alias = "trem_shape")]
    pub trem_stereo: f32,

    // Master & 4-Output FOH / IEM Independent Routing
    pub output_db: f32,
    pub swell_pedal: f32, // 0..1 (FCB1010 Pedal B / CC 7)
    pub foh_trim_db: f32,
    pub foh_room_thump: bool, // false = tight Mix Cut (78 Hz) for FOH PA
    pub foh_mute: bool,
    pub iem_trim_db: f32,
    pub iem_room_thump: bool, // true = Room Thump (48 Hz 4x12 feel) in your IEMs!
    pub iem_mute: bool,

    // Built-in test riff generator for phone testing without a guitar plugged in
    pub demo_loop: bool,
}

impl Default for RackParams {
    fn default() -> Self {
        Self {
            channel: "rhythm".to_string(),
            auto_eq: true,
            input_db: 0.0,
            gate_thresh_db: -56.0,
            gate_release_ms: 55.0,
            drop_semitones: 0,
            drop_mix: 1.0,
            wah_enabled: false,
            wah_auto_engage: true,
            wah_pos: 0.0,
            wah_q: 0.50,
            boost: true,
            boost_mode: "od808".to_string(),
            tight_hz: 195.0,
            gain: 0.58,
            dual_amp_enabled: false,
            dual_amp_voice: "grind_5150".to_string(),
            dual_amp_blend: 0.35,
            bass: 0.54,
            mid: 0.56,
            treble: 0.56,
            depth: 0.58,
            presence: 0.54,
            oversample_4x: true,
            mark_eq_enabled: false,
            mark_eq_80: 0.0,
            mark_eq_240: 0.0,
            mark_eq_750: 0.0,
            mark_eq_2200: 0.0,
            mark_eq_6600: 0.0,
            cab_enabled: true,
            builtin_cab: "obsidian_v30".to_string(),
            active_ir_name: BuiltinCab::ObsidianV30.name().to_string(),
            custom_ir_path: None,
            chug_tamer: 0.50,
            doubler_enabled: false,
            doubler_spread_ms: 15.0,
            chorus_enabled: false,
            chorus_rate_hz: 0.65,
            chorus_depth: 0.55,
            chorus_mix: 0.42,
            delay_enabled: false,
            delay_sync: "free".to_string(),
            bpm: 120.0,
            delay_time_ms: 380.0,
            delay_feedback: 0.38,
            delay_mix: 0.30,
            delay_duck: 0.65,
            reverb_enabled: false,
            reverb_decay: 0.62,
            reverb_tone_hz: 4200.0,
            reverb_mix: 0.24,
            reverb_shimmer: 0.0,
            harm_enabled: false,
            harm_key: 4,
            harm_scale: "nat_min".to_string(),
            harm_interval: "third_up".to_string(),
            harm_mix: 0.45,
            phaser_enabled: false,
            phaser_rate_hz: 0.45,
            phaser_depth: 0.65,
            phaser_feedback: 0.45,
            phaser_mix: 0.50,
            trem_enabled: false,
            trem_rate_hz: 3.8,
            trem_depth: 0.68,
            trem_stereo: 0.50,
            output_db: 0.0,
            swell_pedal: 1.0,
            foh_trim_db: 0.0,
            foh_room_thump: false,
            foh_mute: false,
            iem_trim_db: 0.0,
            iem_room_thump: true,
            iem_mute: false,
            demo_loop: false,
        }
    }
}

impl RackParams {
    pub fn amp_channel(&self) -> AmpChannel {
        match self.channel.as_str() {
            "acoustic" => AmpChannel::Acoustic,
            "clean" => AmpChannel::Clean,
            "lead" => AmpChannel::Lead,
            _ => AmpChannel::Rhythm,
        }
    }

    pub fn boost_mode_enum(&self) -> BoostMode {
        match self.boost_mode.as_str() {
            "grind33" => BoostMode::Grind33,
            "tc_pre" => BoostMode::TcPre,
            _ => BoostMode::Od808,
        }
    }

    pub fn dual_voice_enum(&self) -> DualAmpVoice {
        match self.dual_amp_voice.as_str() {
            "recto_modern" => DualAmpVoice::RectoModern,
            "clean_clarity" => DualAmpVoice::CleanClarity,
            _ => DualAmpVoice::Grind5150,
        }
    }

    pub fn builtin_cab_enum(&self) -> BuiltinCab {
        match self.builtin_cab.as_str() {
            "shadow_dark" => BuiltinCab::ShadowDark,
            "glass_open" => BuiltinCab::GlassOpen,
            "acoustic_dread" => BuiltinCab::AcousticDread,
            _ => BuiltinCab::ObsidianV30,
        }
    }

    pub fn harm_scale_enum(&self) -> HarmScale {
        match self.harm_scale.as_str() {
            "harm_min" => HarmScale::HarmonicMinor,
            "phrygian" => HarmScale::Phrygian,
            "phryg_dom" => HarmScale::PhrygianDom,
            "dorian" => HarmScale::Dorian,
            "major" => HarmScale::Major,
            _ => HarmScale::NaturalMinor,
        }
    }

    pub fn harm_interval_enum(&self) -> HarmInterval {
        match self.harm_interval.as_str() {
            "oct_down" => HarmInterval::OctDown,
            "fifth_down" => HarmInterval::FifthDown,
            "third_down" => HarmInterval::ThirdDown,
            "fifth_up" => HarmInterval::FifthUp,
            "sixth_up" => HarmInterval::SixthUp,
            "oct_up" => HarmInterval::OctUp,
            _ => HarmInterval::ThirdUp,
        }
    }

    pub fn delay_subdiv_enum(&self) -> DelaySubdivision {
        DelaySubdivision::from_str_id(&self.delay_sync)
    }

    pub fn effective_delay_ms(&self) -> f32 {
        self.delay_subdiv_enum().delay_ms(self.bpm, self.delay_time_ms)
    }

    /// Apply curated Nevermore-voiced channel defaults when switching channels with `auto_eq = true`.
    /// Returns `Some(BuiltinCab)` if the built-in cab IR should be hot-swapped.
    pub fn apply_channel_defaults(&mut self, channel: &str) -> Option<BuiltinCab> {
        self.channel = channel.to_string();
        if !self.auto_eq {
            return None;
        }
        let target_cab = match channel {
            "acoustic" => {
                self.boost = false;
                self.tight_hz = 85.0;
                self.gain = 0.55;
                self.bass = 0.52;
                self.mid = 0.44;
                self.treble = 0.58;
                self.depth = 0.50;
                self.presence = 0.56;
                self.gate_thresh_db = -68.0;
                self.chug_tamer = 0.10;
                self.chorus_enabled = true;
                self.chorus_rate_hz = 0.50;
                self.chorus_depth = 0.35;
                self.chorus_mix = 0.24;
                self.delay_enabled = false;
                self.reverb_enabled = true;
                self.reverb_decay = 0.66;
                self.reverb_tone_hz = 5200.0;
                self.reverb_mix = 0.28;
                self.builtin_cab = "acoustic_dread".to_string();
                self.active_ir_name = BuiltinCab::AcousticDread.name().to_string();
                self.custom_ir_path = None;
                BuiltinCab::AcousticDread
            }
            "clean" => {
                self.boost = false;
                self.tight_hz = 95.0;
                self.gain = 0.38;
                self.bass = 0.54;
                self.mid = 0.46;
                self.treble = 0.62;
                self.depth = 0.52;
                self.presence = 0.58;
                self.gate_thresh_db = -66.0;
                self.chug_tamer = 0.15;
                self.chorus_enabled = true;
                self.chorus_rate_hz = 0.65;
                self.chorus_depth = 0.55;
                self.chorus_mix = 0.42;
                self.delay_enabled = true;
                self.delay_time_ms = 420.0;
                self.delay_feedback = 0.42;
                self.delay_mix = 0.28;
                self.delay_duck = 0.45;
                self.reverb_enabled = true;
                self.reverb_decay = 0.68;
                self.reverb_tone_hz = 4800.0;
                self.reverb_mix = 0.24;
                self.builtin_cab = "glass_open".to_string();
                self.active_ir_name = BuiltinCab::GlassOpen.name().to_string();
                self.custom_ir_path = None;
                BuiltinCab::GlassOpen
            }
            "lead" => {
                self.boost = true;
                self.tight_hz = 135.0;
                self.gain = 0.72;
                self.bass = 0.54;
                self.mid = 0.56;
                self.treble = 0.58;
                self.depth = 0.54;
                self.presence = 0.56;
                self.gate_thresh_db = -56.0;
                self.chug_tamer = 0.25;
                self.chorus_enabled = false;
                self.delay_enabled = true;
                self.delay_time_ms = 380.0;
                self.delay_feedback = 0.40;
                self.delay_mix = 0.30;
                self.delay_duck = 0.68;
                self.reverb_enabled = true;
                self.reverb_decay = 0.62;
                self.reverb_tone_hz = 4200.0;
                self.reverb_mix = 0.20;
                self.builtin_cab = "shadow_dark".to_string();
                self.active_ir_name = BuiltinCab::ShadowDark.name().to_string();
                self.custom_ir_path = None;
                BuiltinCab::ShadowDark
            }
            _ => {
                self.boost = true;
                self.tight_hz = 195.0;
                self.gain = 0.58;
                self.bass = 0.54;
                self.mid = 0.56;
                self.treble = 0.56;
                self.depth = 0.58;
                self.presence = 0.54;
                self.gate_thresh_db = -56.0;
                self.chug_tamer = 0.50;
                self.chorus_enabled = false;
                self.delay_enabled = false;
                self.reverb_enabled = false;
                self.builtin_cab = "obsidian_v30".to_string();
                self.active_ir_name = BuiltinCab::ObsidianV30.name().to_string();
                self.custom_ir_path = None;
                BuiltinCab::ObsidianV30
            }
        };
        Some(target_cab)
    }

    pub fn apply_mark_eq_preset(&mut self, name: &str) {
        self.mark_eq_enabled = true;
        let g = match name {
            "v_scoop" => [3.5, 1.0, -5.5, 3.0, 2.0],
            "loomis" => [2.0, -1.5, 1.0, 3.5, 1.0],
            "lead" => [1.5, 1.0, 1.0, 3.0, 1.5],
            _ => [0.0, 0.0, 0.0, 0.0, 0.0],
        };
        self.mark_eq_80 = g[0];
        self.mark_eq_240 = g[1];
        self.mark_eq_750 = g[2];
        self.mark_eq_2200 = g[3];
        self.mark_eq_6600 = g[4];
    }

    pub fn clamp_all(&mut self) {
        self.input_db = self.input_db.clamp(-18.0, 18.0);
        self.gate_thresh_db = self.gate_thresh_db.clamp(-80.0, -20.0);
        self.gate_release_ms = self.gate_release_ms.clamp(15.0, 250.0);
        self.drop_semitones = self.drop_semitones.clamp(-12, 12);
        self.drop_mix = self.drop_mix.clamp(0.0, 1.0);
        self.wah_pos = self.wah_pos.clamp(0.0, 1.0);
        self.wah_q = self.wah_q.clamp(0.0, 1.0);
        self.tight_hz = self.tight_hz.clamp(60.0, 350.0);
        self.gain = self.gain.clamp(0.0, 1.0);
        self.dual_amp_blend = self.dual_amp_blend.clamp(0.0, 1.0);
        self.bass = self.bass.clamp(0.0, 1.0);
        self.mid = self.mid.clamp(0.0, 1.0);
        self.treble = self.treble.clamp(0.0, 1.0);
        self.depth = self.depth.clamp(0.0, 1.0);
        self.presence = self.presence.clamp(0.0, 1.0);
        self.mark_eq_80 = self.mark_eq_80.clamp(-12.0, 12.0);
        self.mark_eq_240 = self.mark_eq_240.clamp(-12.0, 12.0);
        self.mark_eq_750 = self.mark_eq_750.clamp(-12.0, 12.0);
        self.mark_eq_2200 = self.mark_eq_2200.clamp(-12.0, 12.0);
        self.mark_eq_6600 = self.mark_eq_6600.clamp(-12.0, 12.0);
        self.chug_tamer = self.chug_tamer.clamp(0.0, 1.0);
        self.doubler_spread_ms = self.doubler_spread_ms.clamp(6.0, 28.0);
        self.chorus_rate_hz = self.chorus_rate_hz.clamp(0.15, 4.0);
        self.chorus_depth = self.chorus_depth.clamp(0.0, 1.0);
        self.chorus_mix = self.chorus_mix.clamp(0.0, 1.0);
        self.bpm = self.bpm.clamp(40.0, 260.0);
        self.delay_time_ms = self.delay_time_ms.clamp(80.0, 900.0);
        self.delay_feedback = self.delay_feedback.clamp(0.0, 0.75);
        self.delay_mix = self.delay_mix.clamp(0.0, 0.65);
        self.delay_duck = self.delay_duck.clamp(0.0, 1.0);
        self.reverb_decay = self.reverb_decay.clamp(0.20, 0.90);
        self.reverb_tone_hz = self.reverb_tone_hz.clamp(1500.0, 8000.0);
        self.reverb_mix = self.reverb_mix.clamp(0.0, 0.60);
        self.reverb_shimmer = self.reverb_shimmer.clamp(0.0, 1.0);
        self.harm_key = self.harm_key.clamp(0, 11);
        self.harm_mix = self.harm_mix.clamp(0.0, 1.0);
        self.phaser_rate_hz = self.phaser_rate_hz.clamp(0.10, 5.0);
        self.phaser_depth = self.phaser_depth.clamp(0.0, 1.0);
        self.phaser_feedback = self.phaser_feedback.clamp(0.0, 0.85);
        self.phaser_mix = self.phaser_mix.clamp(0.0, 1.0);
        self.trem_rate_hz = self.trem_rate_hz.clamp(0.4, 12.0);
        self.trem_depth = self.trem_depth.clamp(0.0, 1.0);
        self.trem_stereo = self.trem_stereo.clamp(0.0, 1.0);
        self.output_db = self.output_db.clamp(-24.0, 12.0);
        self.swell_pedal = self.swell_pedal.clamp(0.0, 1.0);
        self.foh_trim_db = self.foh_trim_db.clamp(-24.0, 12.0);
        self.iem_trim_db = self.iem_trim_db.clamp(-24.0, 12.0);
    }
}

/// Real-time lock-free telemetry written by the audio thread and read by WebSockets.
pub struct RackTelemetry {
    pub in_peak: AtomicF32,
    pub in_peak_hold: AtomicF32,
    pub foh_peak: AtomicF32,
    pub iem_peak: AtomicF32,
    pub gate_gain: AtomicF32,
    pub chug_gr_db: AtomicF32,
    pub delay_duck_db: AtomicF32,
    pub cpu_pct: AtomicF32,
    pub wah_active: AtomicBool,
    pub harm_detected_midi: AtomicI32,
    pub harm_shift_st: AtomicF32,
    pub sample_rate: AtomicF32,
    pub output_channels: AtomicF32,
}

impl Default for RackTelemetry {
    fn default() -> Self {
        Self {
            in_peak: AtomicF32::new(0.0),
            in_peak_hold: AtomicF32::new(0.0),
            foh_peak: AtomicF32::new(0.0),
            iem_peak: AtomicF32::new(0.0),
            gate_gain: AtomicF32::new(1.0),
            chug_gr_db: AtomicF32::new(0.0),
            delay_duck_db: AtomicF32::new(0.0),
            cpu_pct: AtomicF32::new(0.0),
            wah_active: AtomicBool::new(false),
            harm_detected_midi: AtomicI32::new(-1),
            harm_shift_st: AtomicF32::new(0.0),
            sample_rate: AtomicF32::new(48_000.0),
            output_channels: AtomicF32::new(2.0),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct TelemetrySnapshot {
    pub in_peak: f32,
    pub in_peak_hold: f32,
    pub foh_peak: f32,
    pub iem_peak: f32,
    pub gate_open: bool,
    pub chug_gr_db: f32,
    pub delay_duck_db: f32,
    pub wah_active: bool,
    pub harm_detected_midi: i32,
    pub harm_shift_st: f32,
    pub cpu_pct: f32,
    pub sample_rate: u32,
    pub output_channels: u32,
    pub audio_device: String,
    pub midi_device: String,
}

/// Broadcast messages pushed to all connected Android PWA clients over WebSocket.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerEvent {
    State {
        params: RackParams,
        presets: Vec<String>,
        setlist: SetlistState,
    },
    Telemetry(TelemetrySnapshot),
    Notice {
        level: String,
        message: String,
    },
}

/// Shared state container owned by HTTP/WS handlers, MIDI thread, and audio controller.
pub struct RackShared {
    pub params: RwLock<RackParams>,
    pub telemetry: RackTelemetry,
    pub audio_device_name: RwLock<String>,
    pub midi_device_name: RwLock<String>,
    pub presets: RwLock<BTreeMap<String, RackParams>>,
    pub setlist: RwLock<SetlistState>,
    pub tap_tempo: Mutex<TapTempoTracker>,
    pub config_dir: PathBuf,
    pub presets_path: PathBuf,
    pub setlist_path: PathBuf,
    pub last_state_path: PathBuf,
    pub ir_tx: Mutex<rtrb::Producer<Vec<f32>>>,
    pub ir_recycle_rx: Mutex<rtrb::Consumer<Vec<f32>>>,
    pub ws_tx: broadcast::Sender<String>,
}

impl RackShared {
    pub fn new() -> (
        Arc<Self>,
        rtrb::Consumer<Vec<f32>>,
        rtrb::Producer<Vec<f32>>,
    ) {
        Self::new_in_dir(default_config_dir())
    }

    pub fn new_in_dir(
        config_dir: PathBuf,
    ) -> (
        Arc<Self>,
        rtrb::Consumer<Vec<f32>>,
        rtrb::Producer<Vec<f32>>,
    ) {
        let (ir_tx, ir_rx) = rtrb::RingBuffer::new(8);
        let (ir_recycle_tx, ir_recycle_rx) = rtrb::RingBuffer::new(8);
        let (ws_tx, _) = broadcast::channel(64);

        let presets_path = config_dir.join("presets.json");
        let setlist_path = config_dir.join("setlist.json");
        let last_state_path = config_dir.join("last_state.json");
        let presets = load_presets_disk(&presets_path);
        let setlist = load_setlist_disk(&setlist_path);
        let mut initial_params = load_last_state_disk(&last_state_path);
        initial_params.demo_loop = false; // Never auto-blare demo loop on boot

        let shared = Arc::new(Self {
            params: RwLock::new(initial_params),
            telemetry: RackTelemetry::default(),
            audio_device_name: RwLock::new("Initializing...".to_string()),
            midi_device_name: RwLock::new("No MIDI controller".to_string()),
            presets: RwLock::new(presets),
            setlist: RwLock::new(setlist),
            tap_tempo: Mutex::new(TapTempoTracker::new()),
            config_dir,
            presets_path,
            setlist_path,
            last_state_path,
            ir_tx: Mutex::new(ir_tx),
            ir_recycle_rx: Mutex::new(ir_recycle_rx),
            ws_tx,
        });
        (shared, ir_rx, ir_recycle_tx)
    }

    /// Build the boot-time cabinet IR: restores persisted custom `.wav` IR if set & readable,
    /// otherwise synthesizes the selected built-in cabinet IR.
    pub fn build_initial_ir(&self, sample_rate: f64) -> Vec<f32> {
        let snap = self.params.read().map(|p| p.clone()).unwrap_or_default();
        if let Some(ref path_str) = snap.custom_ir_path {
            if let Ok(loaded) = load_wav_ir(std::path::Path::new(path_str), sample_rate) {
                return loaded.samples;
            }
        }
        synthesize_builtin_ir(snap.builtin_cab_enum(), sample_rate)
    }

    /// Atomically persist the active rack state to `last_state.json` (power-loss safe).
    pub fn save_last_state(&self) {
        if let Ok(p) = self.params.read() {
            if let Ok(json) = serde_json::to_string_pretty(&*p) {
                let _ = atomic_write_file(&self.last_state_path, json.as_bytes());
            }
        }
    }

    pub fn push_ir(&self, samples: Vec<f32>) {
        if let Ok(mut rx) = self.ir_recycle_rx.lock() {
            while rx.pop().is_ok() {}
        }
        if let Ok(mut tx) = self.ir_tx.lock() {
            let _ = tx.push(samples);
        }
    }

    pub fn load_builtin_cab(&self, cab: BuiltinCab) {
        let sr = self.telemetry.sample_rate.load(Ordering::Relaxed).max(8000.0) as f64;
        let ir = synthesize_builtin_ir(cab, sr);
        self.push_ir(ir);
    }

    /// Save an uploaded `.wav` IR permanently into `<config_dir>/irs/` and hot-swap it live.
    pub fn load_custom_ir_bytes(&self, filename: &str, bytes: &[u8]) -> Result<String, String> {
        let ir_dir = self.config_dir.join("irs");
        std::fs::create_dir_all(&ir_dir).map_err(|e| format!("Failed creating IR dir: {e}"))?;

        let safe_name: String = filename
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let safe_name = if safe_name.to_lowercase().ends_with(".wav") {
            safe_name
        } else {
            format!("{safe_name}.wav")
        };

        let dest = ir_dir.join(&safe_name);
        atomic_write_file(&dest, bytes).map_err(|e| format!("Failed saving IR file: {e}"))?;

        let sr = self.telemetry.sample_rate.load(Ordering::Relaxed).max(8000.0) as f64;
        let loaded = match load_wav_ir(&dest, sr) {
            Ok(l) => l,
            Err(err) => {
                let _ = std::fs::remove_file(&dest);
                return Err(err);
            }
        };
        let label = loaded.name.clone();
        self.push_ir(loaded.samples);
        if let Ok(mut p) = self.params.write() {
            p.active_ir_name = label.clone();
            p.custom_ir_path = Some(dest.to_string_lossy().to_string());
        }
        self.save_last_state();
        self.broadcast_state();
        Ok(label)
    }

    pub fn broadcast_state(&self) {
        let params = self.params.read().map(|p| p.clone()).unwrap_or_default();
        let presets = self
            .presets
            .read()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        let setlist = self.setlist.read().map(|s| s.clone()).unwrap_or_default();
        if let Ok(txt) = serde_json::to_string(&ServerEvent::State {
            params,
            presets,
            setlist,
        }) {
            let _ = self.ws_tx.send(txt);
        }
    }

    pub fn broadcast_notice(&self, level: &str, message: impl Into<String>) {
        let ev = ServerEvent::Notice {
            level: level.to_string(),
            message: message.into(),
        };
        if let Ok(txt) = serde_json::to_string(&ev) {
            let _ = self.ws_tx.send(txt);
        }
    }

    pub fn telemetry_snapshot(&self) -> TelemetrySnapshot {
        TelemetrySnapshot {
            in_peak: self.telemetry.in_peak.load(Ordering::Relaxed),
            in_peak_hold: self.telemetry.in_peak_hold.load(Ordering::Relaxed),
            foh_peak: self.telemetry.foh_peak.load(Ordering::Relaxed),
            iem_peak: self.telemetry.iem_peak.load(Ordering::Relaxed),
            gate_open: self.telemetry.gate_gain.load(Ordering::Relaxed) > 0.5,
            chug_gr_db: self.telemetry.chug_gr_db.load(Ordering::Relaxed),
            delay_duck_db: self.telemetry.delay_duck_db.load(Ordering::Relaxed),
            wah_active: self.telemetry.wah_active.load(Ordering::Relaxed),
            harm_detected_midi: self.telemetry.harm_detected_midi.load(Ordering::Relaxed),
            harm_shift_st: self.telemetry.harm_shift_st.load(Ordering::Relaxed),
            cpu_pct: self.telemetry.cpu_pct.load(Ordering::Relaxed),
            sample_rate: self.telemetry.sample_rate.load(Ordering::Relaxed) as u32,
            output_channels: self.telemetry.output_channels.load(Ordering::Relaxed) as u32,
            audio_device: self
                .audio_device_name
                .read()
                .map(|s| s.clone())
                .unwrap_or_default(),
            midi_device: self
                .midi_device_name
                .read()
                .map(|s| s.clone())
                .unwrap_or_default(),
        }
    }

    pub fn save_user_preset(&self, name: &str) -> Result<(), String> {
        let clean = name.trim();
        if clean.is_empty() {
            return Err("Preset name cannot be empty".to_string());
        }
        let snap = self.params.read().map(|p| p.clone()).unwrap_or_default();
        if let Ok(mut map) = self.presets.write() {
            map.insert(clean.to_string(), snap);
            save_presets_disk(&self.presets_path, &map)?;
        }
        self.broadcast_state();
        Ok(())
    }

    pub fn load_user_preset(&self, name: &str) -> Result<(), String> {
        let loaded = self
            .presets
            .read()
            .ok()
            .and_then(|m| m.get(name).cloned())
            .ok_or_else(|| format!("Preset '{name}' not found"))?;
        let cab = loaded.builtin_cab_enum();
        let custom_ir = loaded.custom_ir_path.clone();
        if let Ok(mut p) = self.params.write() {
            *p = loaded;
        }
        let sr = self.telemetry.sample_rate.load(Ordering::Relaxed).max(8000.0) as f64;
        if let Some(ref path_str) = custom_ir {
            if let Ok(ir) = load_wav_ir(std::path::Path::new(path_str), sr) {
                self.push_ir(ir.samples);
            } else {
                self.load_builtin_cab(cab);
            }
        } else {
            self.load_builtin_cab(cab);
        }
        self.save_last_state();
        self.broadcast_state();
        Ok(())
    }

    pub fn delete_user_preset(&self, name: &str) -> Result<(), String> {
        if let Ok(mut map) = self.presets.write() {
            map.remove(name);
            save_presets_disk(&self.presets_path, &map)?;
        }
        self.broadcast_state();
        Ok(())
    }

    /// Recall a Song & Scene (`0..3`) with 0 ms glitch-free switching:
    /// - Preserves rack-local FOH/IEM output trims, mutes, Room Thump/Mix Cut routing, and demo loop.
    /// - Enforces song-wide globals (`harm_key`, `harm_scale`, `drop_semitones`, and `bpm` unless
    ///   `keep_live_bpm` is true while staying inside the same song after a live Tap Tempo).
    /// - Only hot-swaps the cabinet IR when the selected cab/WAV actually changes.
    pub fn recall_song_scene(
        &self,
        song_idx: usize,
        scene_idx: usize,
        keep_live_bpm: bool,
    ) -> Result<(String, String), String> {
        let sc_idx = scene_idx.min(3);
        let (song_name, scene_name, mut target, song_bpm, song_key, song_scale, song_drop) = {
            let mut sl = self.setlist.write().map_err(|_| "Setlist lock poisoned")?;
            if song_idx >= sl.songs.len() {
                return Err("Song index out of range".to_string());
            }
            sl.active_song_idx = song_idx;
            sl.active_scene_idx = sc_idx;
            let song = &sl.songs[song_idx];
            let scene = &song.scenes[sc_idx];
            let res = (
                song.name.clone(),
                scene.name.clone(),
                scene.params.clone(),
                song.bpm,
                song.harm_key,
                song.harm_scale.clone(),
                song.drop_semitones,
            );
            let _ = save_setlist_disk(&self.setlist_path, &sl);
            res
        };

        let (prev_cab, prev_custom_ir, live_bpm) = {
            let mut p = self.params.write().map_err(|_| "Params lock poisoned")?;
            let prev_cab = p.builtin_cab.clone();
            let prev_custom_ir = p.custom_ir_path.clone();
            let live_bpm = p.bpm;

            // Preserve soundcheck FOH/IEM trims & routing across every song/scene change!
            target.foh_trim_db = p.foh_trim_db;
            target.foh_room_thump = p.foh_room_thump;
            target.foh_mute = p.foh_mute;
            target.iem_trim_db = p.iem_trim_db;
            target.iem_room_thump = p.iem_room_thump;
            target.iem_mute = p.iem_mute;
            target.demo_loop = p.demo_loop;

            // Lock song-wide globals (keeping tapped live BPM when staying in the same song)
            target.bpm = if keep_live_bpm { live_bpm } else { song_bpm };
            target.harm_key = song_key;
            target.harm_scale = song_scale;
            target.drop_semitones = song_drop;
            target.clamp_all();
            *p = target.clone();
            (prev_cab, prev_custom_ir, target.bpm)
        };

        if !keep_live_bpm {
            if let Ok(mut tt) = self.tap_tempo.lock() {
                tt.reset();
            }
        }
        let _ = live_bpm;

        // Only swap cab IR if it actually changed (prevents redundant FFT swaps during fast scene changes)
        let cab_changed = target.builtin_cab != prev_cab || target.custom_ir_path != prev_custom_ir;
        if cab_changed {
            let sr = self.telemetry.sample_rate.load(Ordering::Relaxed).max(8000.0) as f64;
            if let Some(ref path_str) = target.custom_ir_path {
                if let Ok(ir) = load_wav_ir(std::path::Path::new(path_str), sr) {
                    self.push_ir(ir.samples);
                } else {
                    self.load_builtin_cab(target.builtin_cab_enum());
                }
            } else {
                self.load_builtin_cab(target.builtin_cab_enum());
            }
        }

        self.save_last_state();
        self.broadcast_state();
        Ok((song_name, scene_name))
    }

    pub fn step_song(&self, delta: isize) -> Result<(String, String), String> {
        let next_idx = {
            let sl = self.setlist.read().map_err(|_| "Setlist lock poisoned")?;
            if sl.songs.is_empty() {
                return Err("Setlist is empty".to_string());
            }
            let len = sl.songs.len() as isize;
            ((sl.active_song_idx as isize + delta).rem_euclid(len)) as usize
        };
        self.recall_song_scene(next_idx, 0, false)
    }

    /// Handle incoming MIDI Program Change (`0..=127`) from FCB1010 or compact 4-button controller.
    pub fn handle_midi_pc(&self, program: u8) {
        let song_mode = self
            .setlist
            .read()
            .map(|sl| (sl.song_mode_enabled, sl.active_song_idx, sl.resolve_midi_pc(program)))
            .ok();

        if let Some((true, prev_song_idx, Some((song_idx, scene_idx)))) = song_mode {
            let same_song = song_idx == prev_song_idx;
            let _ = self.recall_song_scene(song_idx, scene_idx, same_song);
            return;
        }

        // Classic 4-channel mode when Song Mode is OFF
        let ch = match program % 4 {
            0 => "acoustic",
            1 => "clean",
            2 => "rhythm",
            _ => "lead",
        };
        let cab_swap = self
            .params
            .write()
            .ok()
            .and_then(|mut p| p.apply_channel_defaults(ch));
        if let Some(cab) = cab_swap {
            self.load_builtin_cab(cab);
        }
        self.save_last_state();
        self.broadcast_state();
    }

    /// Register a live Tap Tempo tap (from MIDI CC 64 or PWA TAP button) and apply immediately.
    pub fn trigger_tap_tempo(&self) -> Option<f32> {
        let bpm = self.tap_tempo.lock().ok()?.tap_now()?;
        if let Ok(mut p) = self.params.write() {
            p.bpm = bpm;
        }
        self.save_last_state();
        self.broadcast_state();
        Some(bpm)
    }

    pub fn set_song_mode(&self, enabled: Option<bool>, midi_pc_mode: Option<String>) {
        if let Ok(mut sl) = self.setlist.write() {
            if let Some(en) = enabled {
                sl.song_mode_enabled = en;
            }
            if let Some(mode) = midi_pc_mode {
                sl.midi_pc_mode = if mode == "scenes4" {
                    "scenes4".to_string()
                } else {
                    "bank4".to_string()
                };
            }
            let _ = save_setlist_disk(&self.setlist_path, &sl);
        }
        self.broadcast_state();
    }

    /// Capture the current live tone (`RackParams`) into a song's scene slot (`0..3`).
    pub fn capture_current_to_scene(
        &self,
        song_idx: usize,
        scene_idx: usize,
        new_name: Option<String>,
    ) -> Result<String, String> {
        let sc_idx = scene_idx.min(3);
        let snap = self.params.read().map(|p| p.clone()).unwrap_or_default();
        let label = {
            let mut sl = self.setlist.write().map_err(|_| "Setlist lock poisoned")?;
            if song_idx >= sl.songs.len() {
                return Err("Song index out of range".to_string());
            }
            let song = &mut sl.songs[song_idx];
            if let Some(n) = new_name {
                let clean = n.trim();
                if !clean.is_empty() {
                    song.scenes[sc_idx].name = clean.to_string();
                }
            }
            song.scenes[sc_idx].params = snap;
            let lbl = format!("{} — Scene {}: {}", song.name, sc_idx + 1, song.scenes[sc_idx].name);
            save_setlist_disk(&self.setlist_path, &sl)?;
            lbl
        };
        self.broadcast_state();
        Ok(label)
    }

    pub fn add_song(
        &self,
        name: String,
        bpm: f32,
        harm_key: i32,
        harm_scale: String,
        drop_semitones: i32,
    ) -> Result<usize, String> {
        let clean = name.trim();
        if clean.is_empty() {
            return Err("Song name cannot be empty".to_string());
        }
        let idx = {
            let mut sl = self.setlist.write().map_err(|_| "Setlist lock poisoned")?;
            let id = format!(
                "song_{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis())
                    .unwrap_or(0)
            );
            let song = SongEntry::new_template(
                id,
                clean.to_string(),
                bpm,
                harm_key,
                &harm_scale,
                drop_semitones,
            );
            sl.songs.push(song);
            let idx = sl.songs.len() - 1;
            save_setlist_disk(&self.setlist_path, &sl)?;
            idx
        };
        let _ = self.recall_song_scene(idx, 0, false);
        Ok(idx)
    }

    pub fn update_song_meta(
        &self,
        song_idx: usize,
        name: String,
        bpm: f32,
        harm_key: i32,
        harm_scale: String,
        drop_semitones: i32,
        scene_names: Option<[String; 4]>,
    ) -> Result<(), String> {
        let is_active = {
            let mut sl = self.setlist.write().map_err(|_| "Setlist lock poisoned")?;
            if song_idx >= sl.songs.len() {
                return Err("Song index out of range".to_string());
            }
            let active = sl.active_song_idx == song_idx;
            let song = &mut sl.songs[song_idx];
            let clean = name.trim();
            if !clean.is_empty() {
                song.name = clean.to_string();
            }
            song.bpm = bpm.clamp(40.0, 260.0);
            song.harm_key = harm_key.clamp(0, 11);
            song.harm_scale = harm_scale.clone();
            song.drop_semitones = drop_semitones.clamp(-12, 12);
            if let Some(names) = scene_names {
                for (i, n) in names.into_iter().enumerate() {
                    let c = n.trim();
                    if !c.is_empty() {
                        song.scenes[i].name = c.to_string();
                    }
                }
            }
            for sc in &mut song.scenes {
                sc.params.bpm = song.bpm;
                sc.params.harm_key = song.harm_key;
                sc.params.harm_scale = song.harm_scale.clone();
                sc.params.drop_semitones = song.drop_semitones;
            }
            save_setlist_disk(&self.setlist_path, &sl)?;
            active
        };

        if is_active {
            if let Ok(mut p) = self.params.write() {
                p.bpm = bpm.clamp(40.0, 260.0);
                p.harm_key = harm_key.clamp(0, 11);
                p.harm_scale = harm_scale;
                p.drop_semitones = drop_semitones.clamp(-12, 12);
            }
            self.save_last_state();
        }
        self.broadcast_state();
        Ok(())
    }

    pub fn move_song(&self, from_idx: usize, to_idx: usize) -> Result<(), String> {
        {
            let mut sl = self.setlist.write().map_err(|_| "Setlist lock poisoned")?;
            if from_idx >= sl.songs.len() || to_idx >= sl.songs.len() {
                return Err("Song index out of range".to_string());
            }
            if from_idx != to_idx {
                let active_id = sl.songs[sl.active_song_idx].id.clone();
                let item = sl.songs.remove(from_idx);
                sl.songs.insert(to_idx, item);
                if let Some(new_active) = sl.songs.iter().position(|s| s.id == active_id) {
                    sl.active_song_idx = new_active;
                }
                save_setlist_disk(&self.setlist_path, &sl)?;
            }
        }
        self.broadcast_state();
        Ok(())
    }

    pub fn delete_song(&self, song_idx: usize) -> Result<(), String> {
        {
            let mut sl = self.setlist.write().map_err(|_| "Setlist lock poisoned")?;
            if sl.songs.len() <= 1 {
                return Err("Setlist must contain at least 1 song".to_string());
            }
            if song_idx >= sl.songs.len() {
                return Err("Song index out of range".to_string());
            }
            sl.songs.remove(song_idx);
            if sl.active_song_idx >= sl.songs.len() {
                sl.active_song_idx = sl.songs.len() - 1;
            }
            save_setlist_disk(&self.setlist_path, &sl)?;
        }
        self.broadcast_state();
        Ok(())
    }

    pub fn replace_setlist(&self, mut sl: SetlistState) -> Result<(), String> {
        sl.sanitize();
        let active_song = sl.active_song_idx;
        let active_scene = sl.active_scene_idx;
        {
            let mut guard = self.setlist.write().map_err(|_| "Setlist lock poisoned")?;
            save_setlist_disk(&self.setlist_path, &sl)?;
            *guard = sl;
        }
        let _ = self.recall_song_scene(active_song, active_scene, false);
        Ok(())
    }
}

fn default_config_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("OBSIDIAN7_CONFIG_DIR") {
        return PathBuf::from(dir);
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home).join(".config").join("obsidian-7")
}

fn load_last_state_disk(path: &PathBuf) -> RackParams {
    if let Ok(txt) = std::fs::read_to_string(path) {
        if let Ok(mut p) = serde_json::from_str::<RackParams>(&txt) {
            p.clamp_all();
            return p;
        }
    }
    RackParams::default()
}

fn atomic_write_file(path: &PathBuf, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("Failed creating dir: {e}"))?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes).map_err(|e| format!("Failed writing temp file: {e}"))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("Failed atomic rename: {e}"))
}

fn load_presets_disk(path: &PathBuf) -> BTreeMap<String, RackParams> {
    if let Ok(txt) = std::fs::read_to_string(path) {
        if let Ok(map) = serde_json::from_str(&txt) {
            return map;
        }
    }
    // Seed 3 factory rack presets out of the box
    let mut defaults = BTreeMap::new();
    let mut nevermore = RackParams::default();
    nevermore.apply_channel_defaults("rhythm");
    defaults.insert("Nevermore 7-String Rhythm".to_string(), nevermore);

    let mut drop_a = RackParams::default();
    drop_a.apply_channel_defaults("rhythm");
    drop_a.drop_semitones = -2;
    drop_a.boost_mode = "grind33".to_string();
    drop_a.dual_amp_enabled = true;
    drop_a.apply_mark_eq_preset("v_scoop");
    defaults.insert("Drop-A Mark V Dual Wall".to_string(), drop_a);

    let mut ballad = RackParams::default();
    ballad.apply_channel_defaults("acoustic");
    defaults.insert("Acoustic Intro + Hall".to_string(), ballad);
    defaults
}

fn save_presets_disk(path: &PathBuf, map: &BTreeMap<String, RackParams>) -> Result<(), String> {
    let json = serde_json::to_string_pretty(map).map_err(|e| e.to_string())?;
    atomic_write_file(path, json.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_ir_and_last_state_persist_across_rack_reboot() {
        let dir = std::env::temp_dir().join("obsidian7_rack_persist_test");
        let _ = std::fs::remove_dir_all(&dir);

        // Create a valid tiny WAV IR in memory
        let wav_path = dir.join("source.wav");
        std::fs::create_dir_all(&dir).unwrap();
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 48_000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let ir_data = synthesize_builtin_ir(BuiltinCab::ObsidianV30, 48_000.0);
        {
            let mut w = hound::WavWriter::create(&wav_path, spec).unwrap();
            for s in &ir_data {
                w.write_sample(*s).unwrap();
            }
            w.finalize().unwrap();
        }
        let wav_bytes = std::fs::read(&wav_path).unwrap();

        // Boot 1: tweak state & upload custom IR
        {
            let (shared, _rx, _tx) = RackShared::new_in_dir(dir.clone());
            if let Ok(mut p) = shared.params.write() {
                p.channel = "lead".to_string();
                p.mark_eq_750 = -5.5;
            }
            let label = shared
                .load_custom_ir_bytes("Mesa_V30_Live.wav", &wav_bytes)
                .expect("custom IR upload should succeed");
            assert!(label.contains("Mesa_V30_Live"));
        }

        // Boot 2: fresh RackShared instance must restore exact channel, EQ, and custom IR
        {
            let (restarted, _rx, _tx) = RackShared::new_in_dir(dir.clone());
            let p = restarted.params.read().unwrap().clone();
            assert_eq!(p.channel, "lead");
            assert!((p.mark_eq_750 + 5.5).abs() < 1e-4);
            assert!(p.custom_ir_path.as_deref().unwrap_or("").ends_with("Mesa_V30_Live.wav"));
            let restored_ir = restarted.build_initial_ir(48_000.0);
            assert_eq!(restored_ir.len(), ir_data.len());
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn song_mode_preserves_foh_iem_and_live_tap_bpm_within_song() {
        let dir = std::env::temp_dir().join("obsidian7_song_mode_test");
        let _ = std::fs::remove_dir_all(&dir);

        let (shared, _rx, _tx) = RackShared::new_in_dir(dir.clone());
        // Simulate soundcheck FOH/IEM trims
        {
            let mut p = shared.params.write().unwrap();
            p.foh_trim_db = -3.5;
            p.iem_trim_db = 2.0;
            p.foh_room_thump = false;
            p.iem_room_thump = true;
        }

        // Load Song 01 ("Destruction", 142 BPM, D Nat Min), Scene 1
        shared.recall_song_scene(0, 0, false).unwrap();
        {
            let p = shared.params.read().unwrap();
            assert!((p.bpm - 142.0).abs() < 1e-3);
            assert_eq!(p.harm_key, 2); // D
            assert!((p.foh_trim_db + 3.5).abs() < 1e-3);
            assert!((p.iem_trim_db - 2.0).abs() < 1e-3);
        }

        // Drummer speeds up: user overrides live BPM to 146.5, then hits MIDI PC 1 (Scene 2 of Song 01)
        shared.params.write().unwrap().bpm = 146.5;
        shared.handle_midi_pc(1);
        {
            let p = shared.params.read().unwrap();
            assert_eq!(p.channel, "lead");
            assert!((p.bpm - 146.5).abs() < 1e-3, "Live tapped BPM must persist across scenes inside same song");
            assert!((p.foh_trim_db + 3.5).abs() < 1e-3);
        }

        // Advance to Song 02 ("Drop-A Crusher", 118 BPM, Drop -2) via MIDI PC 4 (Bank 2, Scene 1)
        shared.handle_midi_pc(4);
        {
            let p = shared.params.read().unwrap();
            assert!((p.bpm - 118.0).abs() < 1e-3, "New song must restore its own saved BPM");
            assert_eq!(p.drop_semitones, -2);
            assert_eq!(p.harm_key, 9); // A
            assert!((p.foh_trim_db + 3.5).abs() < 1e-3);
            assert!((p.iem_trim_db - 2.0).abs() < 1e-3);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
