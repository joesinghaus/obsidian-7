//! Shared rack parameter state, curated presets, persistent user preset bank,
//! and lock-free telemetry/IR bridges between the audio thread, MIDI thread,
//! and the embedded Android PWA WebSocket server.

use crate::dsp::amp::{AmpChannel, BoostMode, DualAmpVoice};
use crate::dsp::cab::{BuiltinCab, load_wav_ir, synthesize_builtin_ir};
use atomic_float::AtomicF32;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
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

    // Chug Control & Stereo FX
    pub chug_tamer: f32,
    pub doubler_enabled: bool,
    pub doubler_spread_ms: f32,
    pub chorus_enabled: bool,
    pub chorus_rate_hz: f32,
    pub chorus_depth: f32,
    pub chorus_mix: f32,
    pub delay_enabled: bool,
    pub delay_time_ms: f32,
    pub delay_feedback: f32,
    pub delay_mix: f32,
    pub delay_duck: f32,
    pub reverb_enabled: bool,
    pub reverb_decay: f32,
    pub reverb_tone_hz: f32,
    pub reverb_mix: f32,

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
            chug_tamer: 0.50,
            doubler_enabled: false,
            doubler_spread_ms: 15.0,
            chorus_enabled: false,
            chorus_rate_hz: 0.65,
            chorus_depth: 0.55,
            chorus_mix: 0.42,
            delay_enabled: false,
            delay_time_ms: 380.0,
            delay_feedback: 0.38,
            delay_mix: 0.30,
            delay_duck: 0.65,
            reverb_enabled: false,
            reverb_decay: 0.62,
            reverb_tone_hz: 4200.0,
            reverb_mix: 0.24,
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
                BuiltinCab::GlassOpen
            }
            "lead" => {
                self.boost = true;
                self.tight_hz = 160.0;
                self.gain = 0.66;
                self.bass = 0.50;
                self.mid = 0.65;
                self.treble = 0.55;
                self.depth = 0.52;
                self.presence = 0.56;
                self.gate_thresh_db = -54.0;
                self.chug_tamer = 0.30;
                self.chorus_enabled = false;
                self.delay_enabled = true;
                self.delay_time_ms = 380.0;
                self.delay_feedback = 0.40;
                self.delay_mix = 0.32;
                self.delay_duck = 0.70;
                self.reverb_enabled = true;
                self.reverb_decay = 0.58;
                self.reverb_tone_hz = 3600.0;
                self.reverb_mix = 0.18;
                self.builtin_cab = "shadow_dark".to_string();
                self.active_ir_name = BuiltinCab::ShadowDark.name().to_string();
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
            "lead" => [1.0, 1.5, 3.0, 2.5, 0.0],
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
        self.delay_time_ms = self.delay_time_ms.clamp(80.0, 900.0);
        self.delay_feedback = self.delay_feedback.clamp(0.0, 0.75);
        self.delay_mix = self.delay_mix.clamp(0.0, 0.65);
        self.delay_duck = self.delay_duck.clamp(0.0, 1.0);
        self.reverb_decay = self.reverb_decay.clamp(0.20, 0.90);
        self.reverb_tone_hz = self.reverb_tone_hz.clamp(1500.0, 8000.0);
        self.reverb_mix = self.reverb_mix.clamp(0.0, 0.60);
        self.output_db = self.output_db.clamp(-24.0, 12.0);
        self.swell_pedal = self.swell_pedal.clamp(0.0, 1.0);
        self.foh_trim_db = self.foh_trim_db.clamp(-24.0, 12.0);
        self.iem_trim_db = self.iem_trim_db.clamp(-24.0, 12.0);
    }
}

/// Real-time lock-free telemetry written by the audio thread and read by WebSockets.
pub struct RackTelemetry {
    pub in_peak: AtomicF32,
    pub foh_peak: AtomicF32,
    pub iem_peak: AtomicF32,
    pub gate_gain: AtomicF32,
    pub chug_gr_db: AtomicF32,
    pub delay_duck_db: AtomicF32,
    pub cpu_pct: AtomicF32,
    pub wah_active: AtomicBool,
    pub sample_rate: AtomicF32,
    pub output_channels: AtomicF32,
}

impl Default for RackTelemetry {
    fn default() -> Self {
        Self {
            in_peak: AtomicF32::new(0.0),
            foh_peak: AtomicF32::new(0.0),
            iem_peak: AtomicF32::new(0.0),
            gate_gain: AtomicF32::new(1.0),
            chug_gr_db: AtomicF32::new(0.0),
            delay_duck_db: AtomicF32::new(0.0),
            cpu_pct: AtomicF32::new(0.0),
            wah_active: AtomicBool::new(false),
            sample_rate: AtomicF32::new(48_000.0),
            output_channels: AtomicF32::new(2.0),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct TelemetrySnapshot {
    pub in_peak: f32,
    pub foh_peak: f32,
    pub iem_peak: f32,
    pub gate_open: bool,
    pub chug_gr_db: f32,
    pub delay_duck_db: f32,
    pub wah_active: bool,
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
    pub presets_path: PathBuf,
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
        let (ir_tx, ir_rx) = rtrb::RingBuffer::new(8);
        let (ir_recycle_tx, ir_recycle_rx) = rtrb::RingBuffer::new(8);
        let (ws_tx, _) = broadcast::channel(64);

        let presets_path = default_presets_path();
        let presets = load_presets_disk(&presets_path);

        let shared = Arc::new(Self {
            params: RwLock::new(RackParams::default()),
            telemetry: RackTelemetry::default(),
            audio_device_name: RwLock::new("Initializing...".to_string()),
            midi_device_name: RwLock::new("No MIDI controller".to_string()),
            presets: RwLock::new(presets),
            presets_path,
            ir_tx: Mutex::new(ir_tx),
            ir_recycle_rx: Mutex::new(ir_recycle_rx),
            ws_tx,
        });
        (shared, ir_rx, ir_recycle_tx)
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

    pub fn load_custom_ir_bytes(&self, filename: &str, bytes: &[u8]) -> Result<String, String> {
        let tmp = std::env::temp_dir().join(format!("obsidian7_upload_{filename}"));
        std::fs::write(&tmp, bytes).map_err(|e| format!("Failed writing temp IR: {e}"))?;
        let sr = self.telemetry.sample_rate.load(Ordering::Relaxed).max(8000.0) as f64;
        let res = load_wav_ir(&tmp, sr);
        let _ = std::fs::remove_file(&tmp);
        let loaded = res?;
        let label = loaded.name.clone();
        self.push_ir(loaded.samples);
        if let Ok(mut p) = self.params.write() {
            p.active_ir_name = label.clone();
        }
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
        if let Ok(txt) = serde_json::to_string(&ServerEvent::State { params, presets }) {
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
            foh_peak: self.telemetry.foh_peak.load(Ordering::Relaxed),
            iem_peak: self.telemetry.iem_peak.load(Ordering::Relaxed),
            gate_open: self.telemetry.gate_gain.load(Ordering::Relaxed) > 0.5,
            chug_gr_db: self.telemetry.chug_gr_db.load(Ordering::Relaxed),
            delay_duck_db: self.telemetry.delay_duck_db.load(Ordering::Relaxed),
            wah_active: self.telemetry.wah_active.load(Ordering::Relaxed),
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
        if let Ok(mut p) = self.params.write() {
            *p = loaded;
        }
        self.load_builtin_cab(cab);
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
}

fn default_presets_path() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home)
        .join(".config")
        .join("obsidian-7")
        .join("presets.json")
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
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("Failed creating config dir: {e}"))?;
    }
    let json = serde_json::to_string_pretty(map).map_err(|e| e.to_string())?;
    std::fs::write(path, json).map_err(|e| e.to_string())
}
