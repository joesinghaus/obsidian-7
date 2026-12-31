//! Shared rack parameter state, curated presets, persistent user preset bank,
//! and lock-free telemetry/IR bridges between the audio thread, MIDI thread,
//! and the embedded Android PWA WebSocket server.

use crate::dsp::amp::{AmpChannel, BoostMode, DualAmpVoice};
use crate::dsp::cab::{
    BuiltinCab, IrSwapPacket, align_ir_to_reference, load_wav_ir, synthesize_builtin_ir,
    synthesize_builtin_stereo_ir,
};
use crate::dsp::chorus::ChorusMode;
use crate::dsp::harmonizer::{HarmInterval, HarmScale};
use crate::dsp::looper::{LooperCommand, LooperState};
use crate::dsp::metronome::MetronomeMeter;
use crate::dsp::reverb::ReverbMode;
use crate::dsp::tremolo::TremMode;
use crate::midi_map::{
    CompiledMidiMap, MidiCcAction, MidiMap, atomic_write_bytes, backup_corrupt_json, channel_name,
    default_config_dir, sibling_tmp_path,
};
use crate::preset::{ChannelBank, ObsidianPreset};
use crate::rack::backing::{
    BackingCmd, BackingTrackBuffer, load_backing_wav, sanitize_track_filename,
    validate_backing_wav_bytes,
};
use crate::rack::recorder::AudioRecorderController;
use crate::rack::setlist::{
    MAX_SCENES_PER_SONG, SceneSlot, SetlistState, SongEntry, TapTempoTracker, load_setlist_disk,
    save_setlist_disk,
};
use crate::rack::telemetry_log::{TelemetryLogController, TelemetryWindow};
use atomic_float::AtomicF32;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::io::Write;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::sync::atomic::{
    AtomicBool, AtomicI32, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering,
};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{broadcast, watch};

/// Live rack parameters: flattens the single canonical `ObsidianPreset` tone/FX struct
/// alongside rack-only FOH/IEM routing, live tempo, and performance controls.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct RackParams {
    #[serde(flatten)]
    pub tone: ObsidianPreset,

    /// Per-channel Amp + EQ & Cab memory bank persisted across switches and reboots.
    pub channel_bank: ChannelBank,
    pub bpm: f32,

    // 4-Output FOH / IEM Independent Routing & Live Performance Controls
    pub swell_pedal: f32, // 0..1 (FCB1010 Pedal B / CC 7)
    pub foh_trim_db: f32,
    pub foh_room_thump: bool, // false = tight Mix Cut (78 Hz) for FOH PA
    pub foh_mute: bool,
    pub iem_trim_db: f32,
    pub iem_room_thump: bool, // true = Room Thump (48 Hz 4x12 feel) in your IEMs!
    pub iem_mute: bool,

    // Built-in Chromatic Tuner + Silent Mute-to-Tune (CC 65 / PWA top bar)
    pub tuner_enabled: bool,
    pub tuner_mute: bool,

    // IEM-only Studio Click / Metronome (never routed to FOH Outs 1-2 or WAV recorder)
    pub click_enabled: bool,
    pub click_meter: String,
    pub click_level_db: f32,

    // Post-FX Stereo Wet Looper playback trim (-24..+6 dB)
    pub looper_level_db: f32,

    // Built-in test riff generator / captured-DI hands-free re-amp looper
    pub demo_loop: bool,
    pub reamp_captured_di: bool,
}

impl Default for RackParams {
    fn default() -> Self {
        Self {
            tone: ObsidianPreset::default(),
            channel_bank: ChannelBank::default(),
            bpm: 120.0,
            swell_pedal: 1.0,
            foh_trim_db: 0.0,
            foh_room_thump: false,
            foh_mute: false,
            iem_trim_db: 0.0,
            iem_room_thump: true,
            iem_mute: false,
            tuner_enabled: false,
            tuner_mute: true,
            click_enabled: false,
            click_meter: "4/4".to_string(),
            click_level_db: -10.0,
            looper_level_db: 0.0,
            demo_loop: false,
            reamp_captured_di: false,
        }
    }
}

impl Deref for RackParams {
    type Target = ObsidianPreset;
    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.tone
    }
}

impl DerefMut for RackParams {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.tone
    }
}

impl RackParams {
    pub fn effective_delay_ms(&self) -> f32 {
        self.tone
            .delay_subdiv_enum()
            .delay_ms(self.bpm, self.tone.delay_time_ms)
    }

    pub fn click_meter_enum(&self) -> MetronomeMeter {
        MetronomeMeter::from_str_id(&self.click_meter)
    }

    /// Apply curated starter defaults (Amp/Cab + starter FX) for presets, scenes, or benchmarks.
    /// Returns the matching built-in cabinet preset.
    pub fn apply_channel_defaults(&mut self, channel: &str) -> BuiltinCab {
        let cab = self.tone.apply_channel_defaults(channel);
        *self.channel_bank.get_mut(&self.tone.channel) = self.tone.capture_channel_strip();
        cab
    }

    pub fn clamp_all(&mut self) {
        self.tone.clamp_all();
        self.channel_bank.clamp_all();
        self.bpm = if self.bpm.is_finite() {
            self.bpm.clamp(40.0, 260.0)
        } else {
            120.0
        };
        self.swell_pedal = if self.swell_pedal.is_finite() {
            self.swell_pedal.clamp(0.0, 1.0)
        } else {
            1.0
        };
        self.foh_trim_db = if self.foh_trim_db.is_finite() {
            self.foh_trim_db.clamp(-24.0, 12.0)
        } else {
            0.0
        };
        self.iem_trim_db = if self.iem_trim_db.is_finite() {
            self.iem_trim_db.clamp(-24.0, 12.0)
        } else {
            0.0
        };
        self.click_level_db = if self.click_level_db.is_finite() {
            self.click_level_db.clamp(-36.0, 0.0)
        } else {
            -10.0
        };
        self.click_meter = MetronomeMeter::from_str_id(&self.click_meter)
            .as_str()
            .to_string();
        self.looper_level_db = if self.looper_level_db.is_finite() {
            self.looper_level_db.clamp(-24.0, 6.0)
        } else {
            0.0
        };
    }
}

/// Zero-allocation, `Copy` real-time DSP parameter snapshot read by the audio callback.
///
/// Contains only POD scalars and pre-parsed enums (zero `String`s / heap pointers) so the
/// real-time audio thread never calls the global allocator or string-matches enums per block.
#[derive(Debug, Clone, Copy)]
pub struct RtRackParams {
    pub channel: AmpChannel,
    pub input_db: f32,
    pub output_db: f32,
    pub gate_thresh_db: f32,
    pub gate_release_ms: f32,
    pub wah_enabled: bool,
    pub wah_auto_engage: bool,
    pub wah_pos: f32,
    pub wah_q: f32,
    pub comp_enabled: bool,
    pub comp_amount: f32,
    pub comp_mix: f32,
    pub boost: bool,
    pub boost_mode: BoostMode,
    pub tight_hz: f32,
    pub gain: f32,
    pub dual_amp_enabled: bool,
    pub dual_amp_voice: DualAmpVoice,
    pub dual_amp_blend: f32,
    pub bass: f32,
    pub mid: f32,
    pub treble: f32,
    pub depth: f32,
    pub presence: f32,
    pub oversample_4x: bool,
    pub mark_eq_enabled: bool,
    pub mark_eq_80: f32,
    pub mark_eq_240: f32,
    pub mark_eq_750: f32,
    pub mark_eq_2200: f32,
    pub mark_eq_6600: f32,
    pub cab_enabled: bool,
    pub dual_cab_enabled: bool,
    pub cab_blend: f32,
    pub cab_spread: f32,
    pub chug_tamer: f32,
    pub doubler_enabled: bool,
    pub doubler_spread_ms: f32,
    pub chorus_enabled: bool,
    pub chorus_mode: ChorusMode,
    pub chorus_rate_hz: f32,
    pub chorus_depth: f32,
    pub chorus_mix: f32,
    pub delay_enabled: bool,
    pub delay_time_ms: f32,
    pub delay_feedback: f32,
    pub delay_mix: f32,
    pub delay_duck: f32,
    pub reverb_enabled: bool,
    pub reverb_mode: ReverbMode,
    pub reverb_decay: f32,
    pub reverb_tone_hz: f32,
    pub reverb_mix: f32,
    pub reverb_shimmer: f32,
    pub harm_enabled: bool,
    pub harm_key: i32,
    pub harm_scale: HarmScale,
    pub harm_interval: HarmInterval,
    pub harm_mix: f32,
    pub harm_spread: f32,
    pub harm_twin_rig: bool,
    pub phaser_enabled: bool,
    pub phaser_rate_hz: f32,
    pub phaser_depth: f32,
    pub phaser_feedback: f32,
    pub phaser_mix: f32,
    pub trem_enabled: bool,
    pub trem_mode: TremMode,
    pub trem_rate_hz: f32,
    pub trem_depth: f32,
    pub trem_stereo: f32,
    pub bpm: f32,
    pub swell_pedal: f32,
    pub foh_trim_db: f32,
    pub foh_room_thump: bool,
    pub foh_mute: bool,
    pub iem_trim_db: f32,
    pub iem_room_thump: bool,
    pub iem_mute: bool,
    pub tuner_enabled: bool,
    pub tuner_mute: bool,
    pub click_enabled: bool,
    pub click_meter: MetronomeMeter,
    pub click_level_db: f32,
    pub looper_level_db: f32,
    pub demo_loop: bool,
    pub reamp_captured_di: bool,
}

impl From<&RackParams> for RtRackParams {
    fn from(p: &RackParams) -> Self {
        Self {
            channel: p.amp_channel(),
            input_db: p.input_db,
            output_db: p.output_db,
            gate_thresh_db: p.gate_thresh_db,
            gate_release_ms: p.gate_release_ms,
            wah_enabled: p.wah_enabled,
            wah_auto_engage: p.wah_auto_engage,
            wah_pos: p.wah_pos,
            wah_q: p.wah_q,
            comp_enabled: p.comp_enabled,
            comp_amount: p.comp_amount,
            comp_mix: p.comp_mix,
            boost: p.boost,
            boost_mode: p.boost_mode_enum(),
            tight_hz: p.tight_hz,
            gain: p.gain,
            dual_amp_enabled: p.dual_amp_enabled,
            dual_amp_voice: p.dual_voice_enum(),
            dual_amp_blend: p.dual_amp_blend,
            bass: p.bass,
            mid: p.mid,
            treble: p.treble,
            depth: p.depth,
            presence: p.presence,
            oversample_4x: p.oversample_4x,
            mark_eq_enabled: p.mark_eq_enabled,
            mark_eq_80: p.mark_eq_80,
            mark_eq_240: p.mark_eq_240,
            mark_eq_750: p.mark_eq_750,
            mark_eq_2200: p.mark_eq_2200,
            mark_eq_6600: p.mark_eq_6600,
            cab_enabled: p.cab_enabled,
            dual_cab_enabled: p.dual_cab_enabled,
            cab_blend: p.cab_blend,
            cab_spread: p.cab_spread,
            chug_tamer: p.chug_tamer,
            doubler_enabled: p.doubler_enabled,
            doubler_spread_ms: p.doubler_spread_ms,
            chorus_enabled: p.chorus_enabled,
            chorus_mode: p.chorus_mode_enum(),
            chorus_rate_hz: p.chorus_rate_hz,
            chorus_depth: p.chorus_depth,
            chorus_mix: p.chorus_mix,
            delay_enabled: p.delay_enabled,
            delay_time_ms: p.effective_delay_ms(),
            delay_feedback: p.delay_feedback,
            delay_mix: p.delay_mix,
            delay_duck: p.delay_duck,
            reverb_enabled: p.reverb_enabled,
            reverb_mode: p.reverb_mode_enum(),
            reverb_decay: p.reverb_decay,
            reverb_tone_hz: p.reverb_tone_hz,
            reverb_mix: p.reverb_mix,
            reverb_shimmer: p.reverb_shimmer,
            harm_enabled: p.harm_enabled,
            harm_key: p.harm_key,
            harm_scale: p.harm_scale_enum(),
            harm_interval: p.harm_interval_enum(),
            harm_mix: p.harm_mix,
            harm_spread: p.harm_spread,
            harm_twin_rig: p.harm_twin_rig,
            phaser_enabled: p.phaser_enabled,
            phaser_rate_hz: p.phaser_rate_hz,
            phaser_depth: p.phaser_depth,
            phaser_feedback: p.phaser_feedback,
            phaser_mix: p.phaser_mix,
            trem_enabled: p.trem_enabled,
            trem_mode: p.trem_mode_enum(),
            trem_rate_hz: p.trem_rate_hz,
            trem_depth: p.trem_depth,
            trem_stereo: p.trem_stereo,
            bpm: p.bpm,
            swell_pedal: p.swell_pedal,
            foh_trim_db: p.foh_trim_db,
            foh_room_thump: p.foh_room_thump,
            foh_mute: p.foh_mute,
            iem_trim_db: p.iem_trim_db,
            iem_room_thump: p.iem_room_thump,
            iem_mute: p.iem_mute,
            tuner_enabled: p.tuner_enabled,
            tuner_mute: p.tuner_mute,
            click_enabled: p.click_enabled,
            click_meter: p.click_meter_enum(),
            click_level_db: p.click_level_db,
            looper_level_db: p.looper_level_db,
            demo_loop: p.demo_loop,
            reamp_captured_di: p.reamp_captured_di,
        }
    }
}

impl Default for RtRackParams {
    fn default() -> Self {
        Self::from(&RackParams::default())
    }
}

/// Real-time lock-free telemetry written by the audio thread and read by WebSockets.
pub struct RackTelemetry {
    pub in_peak: AtomicF32,
    pub in_peak_hold: AtomicF32,
    pub foh_peak: AtomicF32,
    pub iem_peak: AtomicF32,
    pub gate_gain: AtomicF32,
    pub comp_gr_db: AtomicF32,
    pub chug_gr_db: AtomicF32,
    pub delay_duck_db: AtomicF32,
    pub cpu_pct: AtomicF32,
    pub wah_active: AtomicBool,
    pub harm_detected_midi: AtomicI32,
    pub harm_shift_st: AtomicF32,
    pub sample_rate: AtomicF32,
    pub output_channels: AtomicF32,
    // Touring health & reliability telemetry (Pi 5 thermal, power, xruns, NaN guards, OverlayFS RO)
    pub xrun_count: AtomicU32,
    pub nan_recoveries: AtomicU32,
    pub cpu_temp_c: AtomicF32,
    pub throttled_or_undervolt: AtomicBool,
    pub readonly_fs: AtomicBool,
    // Chromatic Tuner live telemetry
    pub tuner_freq_hz: AtomicF32,
    pub tuner_midi: AtomicI32,
    pub tuner_cents: AtomicF32,
    // Output safety limiter gain reduction (dB, >= 0) & pre/post-cab peak diagnostics
    pub limiter_gr_db: AtomicF32,
    pub pre_cab_peak: AtomicF32,
    pub post_cab_peak: AtomicF32,
    // IEM Click / Metronome live beat indicator
    pub click_beat: AtomicU8,
    pub click_beats_per_bar: AtomicU8,
    // Post-FX Stereo Wet Looper live telemetry
    pub looper_state: AtomicU8,
    pub looper_pos_secs: AtomicF32,
    pub looper_len_secs: AtomicF32,
    pub looper_can_undo: AtomicBool,
    pub looper_undone: AtomicBool,
    pub looper_overdubs: AtomicU32,
    // Per-Song Stereo Backing / Intro Track live telemetry
    pub backing_loaded: AtomicBool,
    pub backing_playing: AtomicBool,
    pub backing_pos_secs: AtomicF32,
    pub backing_len_secs: AtomicF32,
}

impl Default for RackTelemetry {
    fn default() -> Self {
        Self {
            in_peak: AtomicF32::new(0.0),
            in_peak_hold: AtomicF32::new(0.0),
            foh_peak: AtomicF32::new(0.0),
            iem_peak: AtomicF32::new(0.0),
            gate_gain: AtomicF32::new(1.0),
            comp_gr_db: AtomicF32::new(0.0),
            chug_gr_db: AtomicF32::new(0.0),
            delay_duck_db: AtomicF32::new(0.0),
            cpu_pct: AtomicF32::new(0.0),
            wah_active: AtomicBool::new(false),
            harm_detected_midi: AtomicI32::new(-1),
            harm_shift_st: AtomicF32::new(0.0),
            sample_rate: AtomicF32::new(48_000.0),
            output_channels: AtomicF32::new(2.0),
            xrun_count: AtomicU32::new(0),
            nan_recoveries: AtomicU32::new(0),
            cpu_temp_c: AtomicF32::new(-1.0),
            throttled_or_undervolt: AtomicBool::new(false),
            readonly_fs: AtomicBool::new(false),
            tuner_freq_hz: AtomicF32::new(0.0),
            tuner_midi: AtomicI32::new(-1),
            tuner_cents: AtomicF32::new(0.0),
            limiter_gr_db: AtomicF32::new(0.0),
            pre_cab_peak: AtomicF32::new(0.0),
            post_cab_peak: AtomicF32::new(0.0),
            click_beat: AtomicU8::new(0),
            click_beats_per_bar: AtomicU8::new(4),
            looper_state: AtomicU8::new(LooperState::Empty as u8),
            looper_pos_secs: AtomicF32::new(0.0),
            looper_len_secs: AtomicF32::new(0.0),
            looper_can_undo: AtomicBool::new(false),
            looper_undone: AtomicBool::new(false),
            looper_overdubs: AtomicU32::new(0),
            backing_loaded: AtomicBool::new(false),
            backing_playing: AtomicBool::new(false),
            backing_pos_secs: AtomicF32::new(0.0),
            backing_len_secs: AtomicF32::new(0.0),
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
    pub comp_gr_db: f32,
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
    pub xrun_count: u32,
    pub nan_recoveries: u32,
    pub cpu_temp_c: f32,
    pub throttled_or_undervolt: bool,
    pub readonly_fs: bool,
    pub tuner_freq_hz: f32,
    pub tuner_midi: i32,
    pub tuner_cents: f32,
    pub limiter_gr_db: f32,
    pub pre_cab_peak: f32,
    pub post_cab_peak: f32,
    pub has_captured_di: bool,
    pub telemetry_log_enabled: bool,
    pub click_beat: u8,
    pub click_beats_per_bar: u8,
    pub recorder_enabled: bool,
    pub recorder_recording: bool,
    pub recorder_active_secs: f32,
    pub recorder_take_count: usize,
    pub looper_state: String,
    pub looper_pos_secs: f32,
    pub looper_len_secs: f32,
    pub looper_can_undo: bool,
    pub looper_undone: bool,
    pub looper_overdubs: u32,
    pub backing_loaded: bool,
    pub backing_playing: bool,
    pub backing_pos_secs: f32,
    pub backing_len_secs: f32,
}

/// Live incoming MIDI message captured for the PWA MIDI Monitor.
#[derive(Debug, Clone, Serialize)]
pub struct MidiMonitorEvent {
    pub ts_ms: u64,
    pub kind: String,
    pub channel: u8,
    pub number: u8,
    pub value: Option<u8>,
    pub mapped_action: Option<String>,
    pub learned: bool,
}

/// Active one-tap MIDI Learn target armed from the PWA.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MidiLearnTarget {
    Cc { action: MidiCcAction },
    Pc { channel: String },
}

/// Metadata entry for a built-in factory preset shared identically with VST3/CLAP.
#[derive(Debug, Clone, Serialize)]
pub struct FactoryPresetInfo {
    pub id: &'static str,
    pub name: &'static str,
}

pub fn factory_preset_list() -> Vec<FactoryPresetInfo> {
    ObsidianPreset::factory_preset_catalog()
        .iter()
        .map(|&(id, name)| FactoryPresetInfo { id, name })
        .collect()
}

/// Broadcast messages pushed to all connected Android PWA clients over WebSocket.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerEvent {
    State {
        params: Box<RackParams>,
        presets: Vec<String>,
        factory_presets: Vec<FactoryPresetInfo>,
        setlist: SetlistState,
        midi_map: MidiMap,
        midi_learn: Option<MidiLearnTarget>,
    },
    Telemetry(TelemetrySnapshot),
    MidiActivity(MidiMonitorEvent),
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
    pub midi_map: RwLock<MidiMap>,
    pub compiled_midi_map: RwLock<CompiledMidiMap>,
    pub midi_monitor: Mutex<VecDeque<MidiMonitorEvent>>,
    pub midi_learn: Mutex<Option<(MidiLearnTarget, Instant)>>,
    midi_monitor_last_expr_ms: AtomicU64,
    pub tap_tempo: Mutex<TapTempoTracker>,
    pub config_dir: PathBuf,
    pub presets_path: PathBuf,
    pub setlist_path: PathBuf,
    pub last_state_path: PathBuf,
    pub midi_map_path: PathBuf,
    pub ir_tx: Mutex<rtrb::Producer<IrSwapPacket>>,
    pub ir_recycle_rx: Mutex<rtrb::Consumer<IrSwapPacket>>,
    pub last_ir_a: Mutex<Vec<f32>>,
    pub last_ir_b_raw: Mutex<Vec<f32>>,
    // Lock-free 4-tap live capture buffer `[raw_di, pre_cab, post_cab, out_l, out_r]`
    pub capture_remaining: AtomicUsize,
    pub capture_buf: Mutex<Vec<[f32; 5]>>,
    // Last captured raw DI buffer for hands-free live re-amp looping (`Arc` swap, non-blocking read)
    pub captured_di: RwLock<Arc<Vec<f32>>>,
    pub last_capture_report: RwLock<Option<serde_json::Value>>,
    pub telemetry_log: TelemetryLogController,
    pub telemetry_log_rx: Mutex<Option<rtrb::Consumer<TelemetryWindow>>>,
    pub recorder: Arc<AudioRecorderController>,
    /// Wait-free (on RT audio consumer) ring queue for looper transport commands.
    looper_cmd_slots: [AtomicU8; 16],
    looper_cmd_head: AtomicUsize,
    looper_cmd_tail: AtomicUsize,
    looper_cmd_push_lock: Mutex<()>,
    /// Lock-free per-song backing-track buffer swap & command ring (zero RT alloc/dealloc).
    pub backing_tx: Mutex<Option<rtrb::Producer<Option<Arc<BackingTrackBuffer>>>>>,
    pub backing_recycle_rx: Mutex<Option<rtrb::Consumer<Arc<BackingTrackBuffer>>>>,
    backing_cmd_slots: [AtomicU8; 16],
    backing_cmd_head: AtomicUsize,
    backing_cmd_tail: AtomicUsize,
    backing_cmd_push_lock: Mutex<()>,
    pub backing_level_db: AtomicF32,
    pub backing_sync_click: AtomicBool,
    pub ws_tx: broadcast::Sender<String>,
    /// Graceful shutdown notifier (watched by `obsidian_rack` and WebSocket handlers).
    pub shutdown_tx: watch::Sender<bool>,
    /// Lock-free / zero-alloc `Copy` parameter snapshot read by the RT audio callback.
    rt_params: RwLock<RtRackParams>,
    midi_expr_last_broadcast_ms: AtomicU64,
}

impl RackShared {
    pub fn new() -> (
        Arc<Self>,
        rtrb::Consumer<IrSwapPacket>,
        rtrb::Producer<IrSwapPacket>,
    ) {
        let midi_env = std::env::var("OBSIDIAN_MIDI_MAP")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from);
        let log_env = std::env::var("OBSIDIAN_LOG_DIR")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from);
        let rec_env = std::env::var("OBSIDIAN_RECORD_DIR")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from);
        Self::new_with_all_options(default_config_dir(), midi_env, log_env, rec_env)
    }

    pub fn new_in_dir(
        config_dir: PathBuf,
    ) -> (
        Arc<Self>,
        rtrb::Consumer<IrSwapPacket>,
        rtrb::Producer<IrSwapPacket>,
    ) {
        Self::new_with_all_options(config_dir, None, None, None)
    }

    pub fn new_with_options(
        config_dir: PathBuf,
        midi_map_override: Option<PathBuf>,
        log_dir_override: Option<PathBuf>,
    ) -> (
        Arc<Self>,
        rtrb::Consumer<IrSwapPacket>,
        rtrb::Producer<IrSwapPacket>,
    ) {
        Self::new_with_all_options(config_dir, midi_map_override, log_dir_override, None)
    }

    pub fn new_with_all_options(
        config_dir: PathBuf,
        midi_map_override: Option<PathBuf>,
        log_dir_override: Option<PathBuf>,
        record_dir_override: Option<PathBuf>,
    ) -> (
        Arc<Self>,
        rtrb::Consumer<IrSwapPacket>,
        rtrb::Producer<IrSwapPacket>,
    ) {
        let (ir_tx, ir_rx) = rtrb::RingBuffer::new(16);
        let (ir_recycle_tx, ir_recycle_rx) = rtrb::RingBuffer::new(16);
        let (ws_tx, _) = broadcast::channel(64);
        let (shutdown_tx, _) = watch::channel(false);

        let presets_path = config_dir.join("presets.json");
        let setlist_path = config_dir.join("setlist.json");
        let last_state_path = config_dir.join("last_state.json");
        let midi_map_path = midi_map_override.unwrap_or_else(|| config_dir.join("midi_map.json"));
        let log_dir = log_dir_override.unwrap_or_else(|| config_dir.join("logs"));
        let record_dir = record_dir_override.unwrap_or_else(|| config_dir.join("recordings"));
        let presets = load_presets_disk(&presets_path);
        let setlist = load_setlist_disk(&setlist_path);
        let midi_map = MidiMap::load_or_default(&midi_map_path);
        if !midi_map_path.exists() {
            // Seed a clean default template file on first run (ignored if read-only filesystem)
            let _ = midi_map.save_atomic(&midi_map_path);
        }
        let compiled_midi_map = midi_map.compile();
        let mut initial_params = load_last_state_disk(&last_state_path);
        initial_params.demo_loop = false; // Never auto-blare demo loop on boot
        initial_params.reamp_captured_di = false;
        initial_params.tuner_enabled = false; // Never boot muted in tuner mode
        initial_params.click_enabled = false; // Never auto-start click on boot

        let recorder = Arc::new(AudioRecorderController::new(record_dir));
        recorder.set_channel_tag(&initial_params.channel);
        let initial_rt_params = RtRackParams::from(&initial_params);

        let shared = Arc::new(Self {
            params: RwLock::new(initial_params),
            telemetry: RackTelemetry::default(),
            audio_device_name: RwLock::new("Initializing...".to_string()),
            midi_device_name: RwLock::new("No MIDI controller".to_string()),
            presets: RwLock::new(presets),
            setlist: RwLock::new(setlist),
            midi_map: RwLock::new(midi_map),
            compiled_midi_map: RwLock::new(compiled_midi_map),
            midi_monitor: Mutex::new(VecDeque::with_capacity(24)),
            midi_learn: Mutex::new(None),
            midi_monitor_last_expr_ms: AtomicU64::new(0),
            tap_tempo: Mutex::new(TapTempoTracker::new()),
            config_dir,
            presets_path,
            setlist_path,
            last_state_path,
            midi_map_path,
            ir_tx: Mutex::new(ir_tx),
            ir_recycle_rx: Mutex::new(ir_recycle_rx),
            last_ir_a: Mutex::new(Vec::new()),
            last_ir_b_raw: Mutex::new(Vec::new()),
            capture_remaining: AtomicUsize::new(0),
            capture_buf: Mutex::new(Vec::new()),
            captured_di: RwLock::new(Arc::new(Vec::new())),
            last_capture_report: RwLock::new(None),
            telemetry_log: TelemetryLogController::new(log_dir),
            telemetry_log_rx: Mutex::new(None),
            recorder,
            looper_cmd_slots: std::array::from_fn(|_| AtomicU8::new(0)),
            looper_cmd_head: AtomicUsize::new(0),
            looper_cmd_tail: AtomicUsize::new(0),
            looper_cmd_push_lock: Mutex::new(()),
            backing_tx: Mutex::new(None),
            backing_recycle_rx: Mutex::new(None),
            backing_cmd_slots: std::array::from_fn(|_| AtomicU8::new(0)),
            backing_cmd_head: AtomicUsize::new(0),
            backing_cmd_tail: AtomicUsize::new(0),
            backing_cmd_push_lock: Mutex::new(()),
            backing_level_db: AtomicF32::new(-6.0),
            backing_sync_click: AtomicBool::new(false),
            ws_tx,
            shutdown_tx,
            rt_params: RwLock::new(initial_rt_params),
            midi_expr_last_broadcast_ms: AtomicU64::new(0),
        });
        (shared, ir_rx, ir_recycle_tx)
    }

    /// Notify all WebSocket and background tasks that the rack is shutting down.
    pub fn trigger_shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
    }

    /// Enqueue a looper command from MIDI / WebSocket / HTTP threads (wait-free on the RT audio reader).
    pub fn push_looper_cmd(&self, cmd: LooperCommand) {
        let Ok(_guard) = self.looper_cmd_push_lock.lock() else {
            return;
        };
        let head = self.looper_cmd_head.load(Ordering::Relaxed);
        let tail = self.looper_cmd_tail.load(Ordering::Acquire);
        if head.wrapping_sub(tail) >= self.looper_cmd_slots.len() {
            return;
        }
        self.looper_cmd_slots[head & 15].store(cmd as u8, Ordering::Relaxed);
        self.looper_cmd_head
            .store(head.wrapping_add(1), Ordering::Release);
    }

    /// Wait-free, zero-allocation pop of the next pending looper command on the RT audio thread.
    #[inline]
    pub fn pop_looper_cmd(&self) -> Option<LooperCommand> {
        let tail = self.looper_cmd_tail.load(Ordering::Relaxed);
        let head = self.looper_cmd_head.load(Ordering::Acquire);
        if tail == head {
            return None;
        }
        let raw = self.looper_cmd_slots[tail & 15].load(Ordering::Relaxed);
        self.looper_cmd_tail
            .store(tail.wrapping_add(1), Ordering::Release);
        LooperCommand::from_u8(raw)
    }

    /// Enqueue a backing-track transport command (wait-free on the RT audio reader).
    pub fn push_backing_cmd(&self, cmd: BackingCmd) {
        let Ok(_guard) = self.backing_cmd_push_lock.lock() else {
            return;
        };
        let head = self.backing_cmd_head.load(Ordering::Relaxed);
        let tail = self.backing_cmd_tail.load(Ordering::Acquire);
        if head.wrapping_sub(tail) >= self.backing_cmd_slots.len() {
            return;
        }
        self.backing_cmd_slots[head & 15].store(cmd as u8, Ordering::Relaxed);
        self.backing_cmd_head
            .store(head.wrapping_add(1), Ordering::Release);
    }

    /// Wait-free, zero-allocation pop of the next pending backing-track command on the RT thread.
    #[inline]
    pub fn pop_backing_cmd(&self) -> Option<BackingCmd> {
        let tail = self.backing_cmd_tail.load(Ordering::Relaxed);
        let head = self.backing_cmd_head.load(Ordering::Acquire);
        if tail == head {
            return None;
        }
        let raw = self.backing_cmd_slots[tail & 15].load(Ordering::Relaxed);
        self.backing_cmd_tail
            .store(tail.wrapping_add(1), Ordering::Release);
        BackingCmd::from_u8(raw)
    }

    /// Toggle backing-track playback for the active song. If `backing_sync_click` is enabled
    /// and playback is starting, arms IEM Click simultaneously so Beat 1 fires on sample 0.
    pub fn trigger_backing_play_toggle(&self) {
        if !self.telemetry.backing_loaded.load(Ordering::Relaxed) {
            return;
        }
        let is_playing = self.telemetry.backing_playing.load(Ordering::Relaxed);
        if !is_playing && self.backing_sync_click.load(Ordering::Relaxed) {
            if let Ok(mut p) = self.params.write() {
                p.click_enabled = true;
            }
            self.publish_rt_params();
            self.broadcast_state();
            self.push_backing_cmd(BackingCmd::StartFromTop);
        } else {
            self.push_backing_cmd(BackingCmd::PlayToggle);
        }
    }

    /// Load & push the active song's backing track WAV (or `None`) into the RT player ring,
    /// draining any previously-used buffers so deallocation always runs off the audio thread.
    pub fn sync_active_song_backing(&self) {
        if let Ok(mut rx_slot) = self.backing_recycle_rx.lock()
            && let Some(rx) = rx_slot.as_mut()
        {
            while rx.pop().is_ok() {}
        }

        let (track_file, level_db, sync_click) = self
            .setlist
            .read()
            .ok()
            .and_then(|sl| {
                let s = sl.songs.get(sl.active_song_idx)?;
                Some((s.backing_track.clone(), s.backing_level_db, s.backing_sync_click))
            })
            .unwrap_or((None, -6.0, false));

        self.backing_level_db
            .store(level_db.clamp(-24.0, 6.0), Ordering::Relaxed);
        self.backing_sync_click
            .store(sync_click, Ordering::Relaxed);

        let sr = self
            .telemetry
            .sample_rate
            .load(Ordering::Relaxed)
            .max(8_000.0) as f64;
        let loaded = track_file.and_then(|fname| {
            let path = self.config_dir.join("tracks").join(&fname);
            match load_backing_wav(&path, sr) {
                Ok(buf) => Some(Arc::new(buf)),
                Err(err) => {
                    eprintln!("Warning: could not load backing track '{fname}': {err}");
                    None
                }
            }
        });

        if let Ok(mut tx_slot) = self.backing_tx.lock()
            && let Some(tx) = tx_slot.as_mut()
        {
            let _ = tx.push(loaded);
        }
    }

    /// Save and attach a validated stereo/mono `.wav` backing track to `song_idx`.
    pub fn upload_song_backing_wav(
        &self,
        song_idx: usize,
        raw_filename: &str,
        bytes: &[u8],
    ) -> Result<(String, f32), String> {
        let (_sr, _ch, dur) = validate_backing_wav_bytes(bytes)?;
        let safe_name = sanitize_track_filename(raw_filename);
        let tracks_dir = self.config_dir.join("tracks");
        std::fs::create_dir_all(&tracks_dir)
            .map_err(|e| format!("Failed creating tracks dir: {e}"))?;
        let dest = tracks_dir.join(&safe_name);
        atomic_write_bytes(&dest, bytes)?;

        let is_active = {
            let mut sl = self.setlist.write().map_err(|_| "Setlist lock poisoned")?;
            let song = sl
                .songs
                .get_mut(song_idx)
                .ok_or_else(|| "Song index out of range".to_string())?;
            song.backing_track = Some(safe_name.clone());
            let active = sl.active_song_idx == song_idx;
            save_setlist_disk(&self.setlist_path, &sl)?;
            active
        };

        if is_active {
            self.sync_active_song_backing();
        }
        self.broadcast_state();
        Ok((safe_name, dur))
    }

    /// Detach the backing track from `song_idx` (and delete the file if no other song references it).
    pub fn remove_song_backing(&self, song_idx: usize) -> Result<(), String> {
        let (removed, still_used, is_active) = {
            let mut sl = self.setlist.write().map_err(|_| "Setlist lock poisoned")?;
            let song = sl
                .songs
                .get_mut(song_idx)
                .ok_or_else(|| "Song index out of range".to_string())?;
            let prev = song.backing_track.take();
            let active = sl.active_song_idx == song_idx;
            let used = prev.as_ref().is_some_and(|fname| {
                sl.songs
                    .iter()
                    .any(|s| s.backing_track.as_deref() == Some(fname.as_str()))
            });
            save_setlist_disk(&self.setlist_path, &sl)?;
            (prev, used, active)
        };

        if is_active {
            self.sync_active_song_backing();
        }
        if let Some(fname) = removed
            && !still_used
        {
            let _ = std::fs::remove_file(self.config_dir.join("tracks").join(fname));
        }
        self.broadcast_state();
        Ok(())
    }

    /// Update backing track playback options (`level_db`, `sync_click`) on `song_idx`.
    pub fn update_song_backing_opts(
        &self,
        song_idx: usize,
        level_db: f32,
        sync_click: bool,
    ) -> Result<(), String> {
        let clamped = if level_db.is_finite() {
            level_db.clamp(-24.0, 6.0)
        } else {
            -6.0
        };
        let is_active = {
            let mut sl = self.setlist.write().map_err(|_| "Setlist lock poisoned")?;
            let song = sl
                .songs
                .get_mut(song_idx)
                .ok_or_else(|| "Song index out of range".to_string())?;
            song.backing_level_db = clamped;
            song.backing_sync_click = sync_click;
            let active = sl.active_song_idx == song_idx;
            save_setlist_disk(&self.setlist_path, &sl)?;
            active
        };
        if is_active {
            self.backing_level_db.store(clamped, Ordering::Relaxed);
            self.backing_sync_click.store(sync_click, Ordering::Relaxed);
        }
        self.broadcast_state();
        Ok(())
    }

    /// Publish the current `params` into the zero-alloc `Copy` RT snapshot read by the audio thread.
    pub fn publish_rt_params(&self) {
        if let Ok(p) = self.params.read() {
            let rt = RtRackParams::from(&*p);
            drop(p);
            if let Ok(mut slot) = self.rt_params.write() {
                *slot = rt;
            }
        }
    }

    #[inline]
    fn publish_rt_params_from(&self, p: &RackParams) {
        let rt = RtRackParams::from(p);
        if let Ok(mut slot) = self.rt_params.write() {
            *slot = rt;
        }
    }

    /// Non-blocking, zero-allocation read of the latest `Copy` RT parameter snapshot.
    /// Returns `None` if a brief 50 ns update is in progress so the audio callback can keep its cached copy.
    #[inline]
    pub fn try_read_rt_params(&self) -> Option<RtRackParams> {
        self.rt_params.try_read().ok().map(|g| *g)
    }

    /// Blocking read used once during audio stream initialization to seed the callback cache.
    pub fn rt_params_snapshot(&self) -> RtRackParams {
        self.rt_params
            .read()
            .map(|g| *g)
            .unwrap_or_else(|_| {
                self.params
                    .read()
                    .map(|p| RtRackParams::from(&*p))
                    .unwrap_or_default()
            })
    }

    /// Build the boot-time Cab A IR pair (`(ir_l, Option<ir_r>)`): restores persisted custom
    /// `.wav` IR if set & readable, otherwise synthesizes the selected built-in cabinet IR
    /// (including true stereo dual-mic L/R pairs for built-in acoustic body cabs).
    pub fn build_initial_ir_pair(&self, sample_rate: f64) -> (Vec<f32>, Option<Vec<f32>>) {
        let snap = self.params.read().map(|p| p.clone()).unwrap_or_default();
        let (ir_l, ir_r) = if let Some(ref path_str) = snap.custom_ir_path {
            if let Ok(loaded) = load_wav_ir(std::path::Path::new(path_str), sample_rate) {
                (loaded.samples, None)
            } else if let Some((l, r)) =
                synthesize_builtin_stereo_ir(snap.builtin_cab_enum(), sample_rate)
            {
                (l, Some(r))
            } else {
                (synthesize_builtin_ir(snap.builtin_cab_enum(), sample_rate), None)
            }
        } else if let Some((l, r)) =
            synthesize_builtin_stereo_ir(snap.builtin_cab_enum(), sample_rate)
        {
            (l, Some(r))
        } else {
            (synthesize_builtin_ir(snap.builtin_cab_enum(), sample_rate), None)
        };
        if let Ok(mut a) = self.last_ir_a.lock() {
            *a = ir_l.clone();
        }
        (ir_l, ir_r)
    }

    /// Build the boot-time Cab A IR: restores persisted custom `.wav` IR if set & readable,
    /// otherwise synthesizes the selected built-in cabinet IR.
    pub fn build_initial_ir(&self, sample_rate: f64) -> Vec<f32> {
        self.build_initial_ir_pair(sample_rate).0
    }

    /// Build the boot-time Cab B IR (auto phase-aligned to Cab A when `cab_auto_align` is on).
    pub fn build_initial_ir_b(&self, sample_rate: f64) -> Vec<f32> {
        let snap = self.params.read().map(|p| p.clone()).unwrap_or_default();
        let raw_b = if let Some(ref path_str) = snap.custom_ir_b_path {
            load_wav_ir(std::path::Path::new(path_str), sample_rate)
                .map(|l| l.samples)
                .unwrap_or_else(|_| synthesize_builtin_ir(snap.builtin_cab_b_enum(), sample_rate))
        } else {
            synthesize_builtin_ir(snap.builtin_cab_b_enum(), sample_rate)
        };
        if let Ok(mut b) = self.last_ir_b_raw.lock() {
            *b = raw_b.clone();
        }
        if snap.cab_auto_align {
            let ref_a = self.last_ir_a.lock().map(|v| v.clone()).unwrap_or_default();
            if !ref_a.is_empty() {
                return align_ir_to_reference(&ref_a, &raw_b);
            }
        }
        raw_b
    }

    /// Atomically persist the active rack state to `last_state.json` (power-loss safe).
    pub fn save_last_state(&self) {
        if let Ok(p) = self.params.read() {
            let rt = RtRackParams::from(&*p);
            let json = serde_json::to_string_pretty(&*p).ok();
            drop(p);
            if let Ok(mut slot) = self.rt_params.write() {
                *slot = rt;
            }
            if let Some(json) = json {
                let _ = atomic_write_file(&self.last_state_path, json.as_bytes());
            }
        }
    }

    fn push_ir_packet(&self, slot: u8, samples: Vec<f32>, samples_r: Option<Vec<f32>>) {
        if let Ok(mut rx) = self.ir_recycle_rx.lock() {
            while rx.pop().is_ok() {}
        }
        if let Ok(mut tx) = self.ir_tx.lock() {
            let _ = tx.push(IrSwapPacket {
                slot,
                samples,
                samples_r,
            });
        }
    }

    pub fn push_ir(&self, samples: Vec<f32>) {
        if let Ok(mut a) = self.last_ir_a.lock() {
            *a = samples.clone();
        }
        self.push_ir_packet(0, samples, None);
        let auto_align = self.params.read().map(|p| p.cab_auto_align).unwrap_or(true);
        if auto_align {
            self.realign_cab_b();
        }
    }

    pub fn push_stereo_ir(&self, samples_l: Vec<f32>, samples_r: Vec<f32>) {
        if let Ok(mut a) = self.last_ir_a.lock() {
            *a = samples_l.clone();
        }
        self.push_ir_packet(0, samples_l, Some(samples_r));
        let auto_align = self.params.read().map(|p| p.cab_auto_align).unwrap_or(true);
        if auto_align {
            self.realign_cab_b();
        }
    }

    pub fn push_ir_b(&self, raw_samples: Vec<f32>) {
        if let Ok(mut b) = self.last_ir_b_raw.lock() {
            *b = raw_samples.clone();
        }
        let auto_align = self.params.read().map(|p| p.cab_auto_align).unwrap_or(true);
        let to_send = if auto_align {
            let ref_a = self.last_ir_a.lock().map(|v| v.clone()).unwrap_or_default();
            if ref_a.is_empty() {
                raw_samples
            } else {
                align_ir_to_reference(&ref_a, &raw_samples)
            }
        } else {
            raw_samples
        };
        self.push_ir_packet(1, to_send, None);
    }

    /// Re-send Cab B IR (aligned to Cab A if `cab_auto_align` is true, raw otherwise).
    pub fn realign_cab_b(&self) {
        let raw_b = self
            .last_ir_b_raw
            .lock()
            .map(|v| v.clone())
            .unwrap_or_default();
        if raw_b.is_empty() {
            return;
        }
        let auto_align = self.params.read().map(|p| p.cab_auto_align).unwrap_or(true);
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
        self.push_ir_packet(1, to_send, None);
    }

    /// Replace the lock-free IR hot-swap queues cleanly when the hardware watchdog
    /// opens or hot-reattaches an audio stream (zero locks on the audio thread!).
    pub fn swap_ir_channel(&self) -> (rtrb::Consumer<IrSwapPacket>, rtrb::Producer<IrSwapPacket>) {
        let (new_tx, new_rx) = rtrb::RingBuffer::<IrSwapPacket>::new(16);
        let (new_rec_tx, new_rec_rx) = rtrb::RingBuffer::<IrSwapPacket>::new(16);
        if let Ok(mut tx) = self.ir_tx.lock() {
            *tx = new_tx;
        }
        if let Ok(mut rx) = self.ir_recycle_rx.lock() {
            *rx = new_rec_rx;
        }
        (new_rx, new_rec_tx)
    }

    pub fn load_builtin_cab(&self, cab: BuiltinCab) {
        let sr = self.telemetry.sample_rate.load(Ordering::Relaxed).max(8000.0) as f64;
        if let Some((ir_l, ir_r)) = synthesize_builtin_stereo_ir(cab, sr) {
            self.push_stereo_ir(ir_l, ir_r);
        } else {
            let ir = synthesize_builtin_ir(cab, sr);
            self.push_ir(ir);
        }
    }

    pub fn load_builtin_cab_b(&self, cab: BuiltinCab) {
        let sr = self.telemetry.sample_rate.load(Ordering::Relaxed).max(8000.0) as f64;
        let ir = synthesize_builtin_ir(cab, sr);
        self.push_ir_b(ir);
    }

    /// Save an uploaded `.wav` IR permanently into `<config_dir>/irs/` and hot-swap it live.
    pub fn load_custom_ir_bytes(&self, filename: &str, bytes: &[u8]) -> Result<String, String> {
        self.load_custom_ir_slot_bytes(0, filename, bytes)
    }

    /// Save an uploaded `.wav` IR for Cab B (`slot = 1`) and hot-swap it live.
    pub fn load_custom_ir_b_bytes(&self, filename: &str, bytes: &[u8]) -> Result<String, String> {
        self.load_custom_ir_slot_bytes(1, filename, bytes)
    }

    fn load_custom_ir_slot_bytes(
        &self,
        slot: u8,
        filename: &str,
        bytes: &[u8],
    ) -> Result<String, String> {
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
        // Write and validate in a unique sibling temp file first so uploading a corrupt WAV
        // with the same filename never clobbers or deletes an existing valid IR.
        let tmp = sibling_tmp_path(&dest);
        let write_res = (|| -> std::io::Result<()> {
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(bytes)?;
            f.sync_all()?;
            Ok(())
        })();
        if let Err(e) = write_res {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("Failed saving temp IR file: {e}"));
        }

        let sr = self.telemetry.sample_rate.load(Ordering::Relaxed).max(8000.0) as f64;
        let loaded = match load_wav_ir(&tmp, sr) {
            Ok(l) => l,
            Err(err) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(err);
            }
        };
        if let Err(e) = std::fs::rename(&tmp, &dest) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("Failed committing IR file: {e}"));
        }
        let label = dest
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("Custom IR")
            .to_string();
        if slot == 0 {
            if let Ok(mut p) = self.params.write() {
                p.active_ir_name = label.clone();
                p.custom_ir_path = Some(dest.to_string_lossy().to_string());
            }
            self.publish_rt_params();
            self.push_ir(loaded.samples);
        } else {
            if let Ok(mut p) = self.params.write() {
                p.active_ir_b_name = label.clone();
                p.custom_ir_b_path = Some(dest.to_string_lossy().to_string());
                p.dual_cab_enabled = true;
            }
            self.publish_rt_params();
            self.push_ir_b(loaded.samples);
        }
        self.save_last_state();
        self.broadcast_state();
        Ok(label)
    }

    pub fn broadcast_state(&self) {
        let params = self.params.read().map(|p| p.clone()).unwrap_or_default();
        self.publish_rt_params_from(&params);
        let presets = self
            .presets
            .read()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        let setlist = self.setlist.read().map(|s| s.clone()).unwrap_or_default();
        let midi_map = self.get_midi_map();
        let midi_learn = self.active_midi_learn();
        if let Ok(txt) = serde_json::to_string(&ServerEvent::State {
            params: Box::new(params),
            presets,
            factory_presets: factory_preset_list(),
            setlist,
            midi_map,
            midi_learn,
        }) {
            let _ = self.ws_tx.send(txt);
        }
    }

    pub fn get_midi_map(&self) -> MidiMap {
        self.midi_map.read().map(|m| m.clone()).unwrap_or_default()
    }

    /// Return a `Copy` snapshot of the compiled O(1) MIDI lookup table (zero heap allocations).
    #[inline]
    pub fn get_compiled_midi_map(&self) -> CompiledMidiMap {
        self.compiled_midi_map
            .read()
            .map(|c| *c)
            .unwrap_or_default()
    }

    /// Validate, hot-reload, and atomically persist a new independent `midi_map.json`.
    pub fn replace_midi_map(&self, mut map: MidiMap) -> Result<MidiMap, String> {
        map.validate()?;
        map.sanitize();
        let compiled = map.compile();
        map.save_atomic(&self.midi_map_path)?;
        if let Ok(mut g) = self.midi_map.write() {
            *g = map.clone();
        }
        if let Ok(mut g) = self.compiled_midi_map.write() {
            *g = compiled;
        }
        self.broadcast_state();
        Ok(map)
    }

    /// Reset the independent MIDI map back to the default FCB1010 layout and persist.
    pub fn reset_midi_map(&self) -> Result<MidiMap, String> {
        self.replace_midi_map(MidiMap::default())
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
        let rec = self.recorder.status();
        TelemetrySnapshot {
            in_peak: self.telemetry.in_peak.load(Ordering::Relaxed),
            in_peak_hold: self.telemetry.in_peak_hold.load(Ordering::Relaxed),
            foh_peak: self.telemetry.foh_peak.load(Ordering::Relaxed),
            iem_peak: self.telemetry.iem_peak.load(Ordering::Relaxed),
            gate_open: self.telemetry.gate_gain.load(Ordering::Relaxed) > 0.5,
            comp_gr_db: self.telemetry.comp_gr_db.load(Ordering::Relaxed),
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
            xrun_count: self.telemetry.xrun_count.load(Ordering::Relaxed),
            nan_recoveries: self.telemetry.nan_recoveries.load(Ordering::Relaxed),
            cpu_temp_c: self.telemetry.cpu_temp_c.load(Ordering::Relaxed),
            throttled_or_undervolt: self
                .telemetry
                .throttled_or_undervolt
                .load(Ordering::Relaxed),
            readonly_fs: self.telemetry.readonly_fs.load(Ordering::Relaxed),
            tuner_freq_hz: self.telemetry.tuner_freq_hz.load(Ordering::Relaxed),
            tuner_midi: self.telemetry.tuner_midi.load(Ordering::Relaxed),
            tuner_cents: self.telemetry.tuner_cents.load(Ordering::Relaxed),
            limiter_gr_db: self.telemetry.limiter_gr_db.load(Ordering::Relaxed),
            pre_cab_peak: self.telemetry.pre_cab_peak.load(Ordering::Relaxed),
            post_cab_peak: self.telemetry.post_cab_peak.load(Ordering::Relaxed),
            has_captured_di: self
                .captured_di
                .read()
                .map(|b| !b.is_empty())
                .unwrap_or(false),
            telemetry_log_enabled: self.telemetry_log.is_enabled(),
            click_beat: self.telemetry.click_beat.load(Ordering::Relaxed),
            click_beats_per_bar: self.telemetry.click_beats_per_bar.load(Ordering::Relaxed),
            recorder_enabled: rec.enabled,
            recorder_recording: rec.recording_now,
            recorder_active_secs: rec.active_take_secs,
            recorder_take_count: rec.take_count,
            looper_state: LooperState::from_u8(self.telemetry.looper_state.load(Ordering::Relaxed))
                .as_str()
                .to_string(),
            looper_pos_secs: self.telemetry.looper_pos_secs.load(Ordering::Relaxed),
            looper_len_secs: self.telemetry.looper_len_secs.load(Ordering::Relaxed),
            looper_can_undo: self.telemetry.looper_can_undo.load(Ordering::Relaxed),
            looper_undone: self.telemetry.looper_undone.load(Ordering::Relaxed),
            looper_overdubs: self.telemetry.looper_overdubs.load(Ordering::Relaxed),
            backing_loaded: self.telemetry.backing_loaded.load(Ordering::Relaxed),
            backing_playing: self.telemetry.backing_playing.load(Ordering::Relaxed),
            backing_pos_secs: self.telemetry.backing_pos_secs.load(Ordering::Relaxed),
            backing_len_secs: self.telemetry.backing_len_secs.load(Ordering::Relaxed),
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

    fn clear_stale_custom_ir_a(&self, cab: BuiltinCab) {
        if let Ok(mut p) = self.params.write() {
            p.custom_ir_path = None;
            p.active_ir_name = cab.name().to_string();
            let ch = ChannelBank::canonical_channel(&p.tone.channel).to_string();
            let strip = p.tone.capture_channel_strip();
            *p.channel_bank.get_mut(&ch) = strip;
        }
    }

    fn clear_stale_custom_ir_b(&self, cab_b: BuiltinCab) {
        if let Ok(mut p) = self.params.write() {
            p.custom_ir_b_path = None;
            p.active_ir_b_name = cab_b.name().to_string();
            let ch = ChannelBank::canonical_channel(&p.tone.channel).to_string();
            let strip = p.tone.capture_channel_strip();
            *p.channel_bank.get_mut(&ch) = strip;
        }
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
        let cab_b = loaded.builtin_cab_b_enum();
        let custom_ir_b = loaded.custom_ir_b_path.clone();
        let loaded_channel = loaded.tone.channel.clone();
        if let Ok(mut p) = self.params.write() {
            // Snapshot outgoing channel tweaks into channel_bank before overwriting active tone.
            let mut preserved_bank = p.channel_bank.clone();
            let prev_ch = ChannelBank::canonical_channel(&p.tone.channel);
            *preserved_bank.get_mut(prev_ch) = p.tone.capture_channel_strip();

            // Preserve global DI input calibration, soundcheck FOH/IEM routing, trims, mutes, live swell, click & utility modes.
            let input_db = p.input_db;
            let foh_trim_db = p.foh_trim_db;
            let foh_room_thump = p.foh_room_thump;
            let foh_mute = p.foh_mute;
            let iem_trim_db = p.iem_trim_db;
            let iem_room_thump = p.iem_room_thump;
            let iem_mute = p.iem_mute;
            let swell_pedal = p.swell_pedal;
            let tuner_mute = p.tuner_mute;
            let click_enabled = p.click_enabled;
            let click_meter = p.click_meter.clone();
            let click_level_db = p.click_level_db;
            let demo_loop = p.demo_loop;
            let reamp_captured_di = p.reamp_captured_di;

            let mut next = loaded;
            next.input_db = input_db;
            next.foh_trim_db = foh_trim_db;
            next.foh_room_thump = foh_room_thump;
            next.foh_mute = foh_mute;
            next.iem_trim_db = iem_trim_db;
            next.iem_room_thump = iem_room_thump;
            next.iem_mute = iem_mute;
            next.swell_pedal = swell_pedal;
            next.tuner_enabled = false;
            next.tuner_mute = tuner_mute;
            next.click_enabled = click_enabled;
            next.click_meter = click_meter;
            next.click_level_db = click_level_db;
            next.demo_loop = demo_loop;
            next.reamp_captured_di = reamp_captured_di;
            next.clamp_all();
            *preserved_bank.get_mut(&next.tone.channel) = next.tone.capture_channel_strip();
            next.channel_bank = preserved_bank;
            *p = next;
        }
        self.publish_rt_params();
        self.recorder.set_channel_tag(&loaded_channel);
        let sr = self.telemetry.sample_rate.load(Ordering::Relaxed).max(8000.0) as f64;
        if let Some(ref path_str) = custom_ir {
            if let Ok(ir) = load_wav_ir(std::path::Path::new(path_str), sr) {
                self.push_ir(ir.samples);
            } else {
                self.clear_stale_custom_ir_a(cab);
                self.load_builtin_cab(cab);
            }
        } else {
            self.load_builtin_cab(cab);
        }
        if let Some(ref path_str) = custom_ir_b {
            if let Ok(ir_b) = load_wav_ir(std::path::Path::new(path_str), sr) {
                self.push_ir_b(ir_b.samples);
            } else {
                self.clear_stale_custom_ir_b(cab_b);
                self.load_builtin_cab_b(cab_b);
            }
        } else {
            self.load_builtin_cab_b(cab_b);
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

    /// Switch amp channel with per-channel Amp + EQ & Cab memory:
    /// saves the outgoing channel's strip into `channel_bank`, recalls the target channel's
    /// strip, preserves shared rig switches & all FX pedals, and only hot-swaps cab IRs
    /// that actually changed.
    pub fn switch_channel(&self, channel: &str) {
        let next = ChannelBank::canonical_channel(channel);
        let swap = {
            let Ok(mut p) = self.params.write() else {
                return;
            };
            let prev = ChannelBank::canonical_channel(&p.tone.channel);
            if prev == next {
                return;
            }
            let prev_strip = p.tone.capture_channel_strip();
            *p.channel_bank.get_mut(prev) = prev_strip.clone();

            let next_strip = p.channel_bank.get(next).clone();
            p.tone.channel = next.to_string();
            p.tone.apply_channel_strip(&next_strip);
            p.clamp_all();

            let cab_a_changed = next_strip.builtin_cab != prev_strip.builtin_cab
                || next_strip.custom_ir_path != prev_strip.custom_ir_path;
            let cab_b_changed = next_strip.builtin_cab_b != prev_strip.builtin_cab_b
                || next_strip.custom_ir_b_path != prev_strip.custom_ir_b_path;
            let align_changed = next_strip.cab_auto_align != prev_strip.cab_auto_align;

            let cab_a_enum = next_strip.builtin_cab_enum();
            let cab_b_enum = next_strip.builtin_cab_b_enum();

            (
                cab_a_changed,
                cab_a_enum,
                next_strip.custom_ir_path,
                cab_b_changed,
                cab_b_enum,
                next_strip.custom_ir_b_path,
                align_changed,
            )
        };

        let (
            cab_a_changed,
            cab_a_enum,
            custom_ir_a,
            cab_b_changed,
            cab_b_enum,
            custom_ir_b,
            align_changed,
        ) = swap;
        let sr = self
            .telemetry
            .sample_rate
            .load(Ordering::Relaxed)
            .max(8000.0) as f64;

        if cab_a_changed {
            if let Some(ref path_str) = custom_ir_a {
                if let Ok(ir) = load_wav_ir(std::path::Path::new(path_str), sr) {
                    self.push_ir(ir.samples);
                } else {
                    self.clear_stale_custom_ir_a(cab_a_enum);
                    self.load_builtin_cab(cab_a_enum);
                }
            } else {
                self.load_builtin_cab(cab_a_enum);
            }
        }
        if cab_b_changed {
            if let Some(ref path_str) = custom_ir_b {
                if let Ok(ir_b) = load_wav_ir(std::path::Path::new(path_str), sr) {
                    self.push_ir_b(ir_b.samples);
                } else {
                    self.clear_stale_custom_ir_b(cab_b_enum);
                    self.load_builtin_cab_b(cab_b_enum);
                }
            } else {
                self.load_builtin_cab_b(cab_b_enum);
            }
        } else if align_changed {
            self.realign_cab_b();
        }

        self.publish_rt_params();
        self.recorder.set_channel_tag(next);
        self.save_last_state();
        self.broadcast_state();
    }

    /// Load one of the curated built-in factory presets while preserving live FOH/IEM routing & trims.
    pub fn load_factory_preset(&self, id: &str) -> Result<String, String> {
        let preset = ObsidianPreset::factory_preset(id)
            .ok_or_else(|| format!("Unknown factory preset '{id}'"))?;
        let label = preset.name.clone().unwrap_or_else(|| id.to_string());
        let cab = preset.builtin_cab_enum();
        let cab_b = preset.builtin_cab_b_enum();
        let ch_tag = preset.channel.clone();
        if let Ok(mut p) = self.params.write() {
            let input_db = p.input_db;
            let prev_ch = ChannelBank::canonical_channel(&p.tone.channel).to_string();
            let prev_strip = p.tone.capture_channel_strip();
            *p.channel_bank.get_mut(&prev_ch) = prev_strip;

            p.tone = preset;
            p.tone.input_db = input_db;
            p.clamp_all();
            let strip = p.tone.capture_channel_strip();
            let ch = p.tone.channel.clone();
            *p.channel_bank.get_mut(&ch) = strip;
        }
        self.publish_rt_params();
        self.recorder.set_channel_tag(&ch_tag);
        self.load_builtin_cab(cab);
        self.load_builtin_cab_b(cab_b);
        self.save_last_state();
        self.broadcast_state();
        Ok(label)
    }

    /// Reset the active tone, all 5 channel memory slots, and cab IRs back to factory default
    /// while preserving soundcheck FOH/IEM routing & trims, setlist, user presets, and MIDI map.
    pub fn reset_to_default(&self) {
        let default_tone = ObsidianPreset::default();
        let cab = default_tone.builtin_cab_enum();
        let cab_b = default_tone.builtin_cab_b_enum();
        let ch_tag = default_tone.channel.clone();
        if let Ok(mut p) = self.params.write() {
            let input_db = p.input_db;
            p.tone = default_tone;
            p.tone.input_db = input_db;
            p.channel_bank = ChannelBank::default();
            p.bpm = 120.0;
            p.swell_pedal = 1.0;
            p.click_enabled = false;
            p.click_meter = "4/4".to_string();
            p.click_level_db = -10.0;
            p.clamp_all();
        }
        self.publish_rt_params();
        self.recorder.set_channel_tag(&ch_tag);
        self.load_builtin_cab(cab);
        self.load_builtin_cab_b(cab_b);
        self.save_last_state();
        self.broadcast_state();
    }

    /// Set the calibrated DI `input_db` globally and stamp it into every saved user preset
    /// and every setlist song scene so exported patches and DAW presets match your active guitar.
    pub fn apply_global_input_db(&self, input_db: f32) -> Result<(f32, usize, usize), String> {
        let clamped = if input_db.is_finite() {
            (input_db.clamp(-18.0, 18.0) * 2.0).round() / 2.0
        } else {
            0.0
        };
        if let Ok(mut p) = self.params.write() {
            p.input_db = clamped;
            p.clamp_all();
        }
        self.publish_rt_params();
        self.save_last_state();

        let mut presets_updated = 0usize;
        if let Ok(mut map) = self.presets.write() {
            for preset in map.values_mut() {
                preset.input_db = clamped;
                presets_updated += 1;
            }
            if presets_updated > 0 {
                let _ = save_presets_disk(&self.presets_path, &map);
            }
        }

        let mut scenes_updated = 0usize;
        if let Ok(mut sl) = self.setlist.write() {
            for song in &mut sl.songs {
                for scene in &mut song.scenes {
                    scene.params.input_db = clamped;
                    scenes_updated += 1;
                }
            }
            if scenes_updated > 0 {
                let _ = save_setlist_disk(&self.setlist_path, &sl);
            }
        }

        self.broadcast_state();
        Ok((clamped, presets_updated, scenes_updated))
    }

    /// Reload `last_state.json`, `presets.json`, `setlist.json`, `midi_map.json`, and active cab IRs
    /// from disk after restoring a rig backup `.zip`.
    pub fn reload_from_backup_disk(&self) {
        let mut loaded_params = load_last_state_disk(&self.last_state_path);
        loaded_params.demo_loop = false;
        loaded_params.reamp_captured_di = false;
        loaded_params.tuner_enabled = false;
        loaded_params.click_enabled = false;
        loaded_params.clamp_all();

        let cab = loaded_params.builtin_cab_enum();
        let custom_ir = loaded_params.custom_ir_path.clone();
        let cab_b = loaded_params.builtin_cab_b_enum();
        let custom_ir_b = loaded_params.custom_ir_b_path.clone();
        let loaded_channel = loaded_params.channel.clone();

        let loaded_presets = load_presets_disk(&self.presets_path);
        let loaded_setlist = load_setlist_disk(&self.setlist_path);
        let loaded_midi = MidiMap::load_or_default(&self.midi_map_path);
        let compiled_midi = loaded_midi.compile();

        if let Ok(mut p) = self.params.write() {
            *p = loaded_params;
        }
        if let Ok(mut m) = self.presets.write() {
            *m = loaded_presets;
        }
        if let Ok(mut s) = self.setlist.write() {
            *s = loaded_setlist;
        }
        if let Ok(mut mm) = self.midi_map.write() {
            *mm = loaded_midi;
        }
        if let Ok(mut cm) = self.compiled_midi_map.write() {
            *cm = compiled_midi;
        }

        self.publish_rt_params();
        self.recorder.set_channel_tag(&loaded_channel);
        let sr = self
            .telemetry
            .sample_rate
            .load(Ordering::Relaxed)
            .max(8000.0) as f64;
        if let Some(ref path_str) = custom_ir {
            if let Ok(ir) = load_wav_ir(std::path::Path::new(path_str), sr) {
                self.push_ir(ir.samples);
            } else {
                self.clear_stale_custom_ir_a(cab);
                self.load_builtin_cab(cab);
            }
        } else {
            self.load_builtin_cab(cab);
        }
        if let Some(ref path_str) = custom_ir_b {
            if let Ok(ir_b) = load_wav_ir(std::path::Path::new(path_str), sr) {
                self.push_ir_b(ir_b.samples);
            } else {
                self.clear_stale_custom_ir_b(cab_b);
                self.load_builtin_cab_b(cab_b);
            }
        } else {
            self.load_builtin_cab_b(cab_b);
        }
        self.sync_active_song_backing();
        self.broadcast_state();
    }

    /// Recall a Song & Scene (`0..song.scenes.len()`) with 0 ms glitch-free switching:
    /// - Preserves rack-local FOH/IEM output trims, mutes, Room Thump/Mix Cut routing, and demo loop.
    /// - Enforces song-wide globals (`harm_key`, `harm_scale`, and `bpm` unless
    ///   `keep_live_bpm` is true while staying inside the same song after a live Tap Tempo).
    /// - Only hot-swaps the cabinet IR when the selected cab/WAV actually changes.
    pub fn recall_song_scene(
        &self,
        song_idx: usize,
        scene_idx: usize,
        keep_live_bpm: bool,
    ) -> Result<(String, String), String> {
        let (song_name, scene_name, mut target, song_bpm, song_key, song_scale, song_changed) = {
            let mut sl = self.setlist.write().map_err(|_| "Setlist lock poisoned")?;
            if song_idx >= sl.songs.len() {
                return Err("Song index out of range".to_string());
            }
            let prev_song_idx = sl.active_song_idx;
            let song = &sl.songs[song_idx];
            if song.scenes.is_empty() {
                return Err("Song has no scenes".to_string());
            }
            let sc_idx = scene_idx.min(song.scenes.len() - 1);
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
                prev_song_idx != song_idx,
            );
            let _ = save_setlist_disk(&self.setlist_path, &sl);
            res
        };

        let (prev_cab, prev_custom_ir, prev_cab_b, prev_custom_ir_b, prev_align, live_bpm) = {
            let mut p = self.params.write().map_err(|_| "Params lock poisoned")?;
            let prev_cab = p.builtin_cab.clone();
            let prev_custom_ir = p.custom_ir_path.clone();
            let prev_cab_b = p.builtin_cab_b.clone();
            let prev_custom_ir_b = p.custom_ir_b_path.clone();
            let prev_align = p.cab_auto_align;
            let live_bpm = p.bpm;

            // Preserve global DI input trim, soundcheck FOH/IEM trims, routing & IEM click across every song/scene change!
            target.input_db = p.input_db;
            target.foh_trim_db = p.foh_trim_db;
            target.foh_room_thump = p.foh_room_thump;
            target.foh_mute = p.foh_mute;
            target.iem_trim_db = p.iem_trim_db;
            target.iem_room_thump = p.iem_room_thump;
            target.iem_mute = p.iem_mute;
            target.tuner_enabled = false;
            target.tuner_mute = p.tuner_mute;
            target.click_enabled = p.click_enabled;
            target.click_meter = p.click_meter.clone();
            target.click_level_db = p.click_level_db;
            target.demo_loop = p.demo_loop;
            target.reamp_captured_di = p.reamp_captured_di;

            // Lock song-wide globals (keeping tapped live BPM when staying in the same song)
            target.bpm = if keep_live_bpm { live_bpm } else { song_bpm };
            target.harm_key = song_key;
            target.harm_scale = song_scale;
            target.clamp_all();
            // Snapshot outgoing channel tweaks into channel_bank before installing the recalled scene.
            let mut preserved_bank = p.channel_bank.clone();
            let prev_ch = ChannelBank::canonical_channel(&p.tone.channel);
            *preserved_bank.get_mut(prev_ch) = p.tone.capture_channel_strip();
            *preserved_bank.get_mut(&target.tone.channel) = target.tone.capture_channel_strip();
            target.channel_bank = preserved_bank;
            *p = target.clone();
            (
                prev_cab,
                prev_custom_ir,
                prev_cab_b,
                prev_custom_ir_b,
                prev_align,
                target.bpm,
            )
        };
        self.publish_rt_params();

        if !keep_live_bpm
            && let Ok(mut tt) = self.tap_tempo.lock()
        {
            tt.reset();
        }
        if song_changed {
            self.sync_active_song_backing();
        }
        let _ = live_bpm;

        // Only swap cab IRs if they actually changed (prevents redundant FFT swaps during fast scene changes)
        let sr = self.telemetry.sample_rate.load(Ordering::Relaxed).max(8000.0) as f64;
        let cab_changed = target.builtin_cab != prev_cab || target.custom_ir_path != prev_custom_ir;
        if cab_changed {
            if let Some(ref path_str) = target.custom_ir_path {
                if let Ok(ir) = load_wav_ir(std::path::Path::new(path_str), sr) {
                    self.push_ir(ir.samples);
                } else {
                    self.clear_stale_custom_ir_a(target.builtin_cab_enum());
                    self.load_builtin_cab(target.builtin_cab_enum());
                }
            } else {
                self.load_builtin_cab(target.builtin_cab_enum());
            }
        }
        let cab_b_changed =
            target.builtin_cab_b != prev_cab_b || target.custom_ir_b_path != prev_custom_ir_b;
        if cab_b_changed {
            if let Some(ref path_str) = target.custom_ir_b_path {
                if let Ok(ir_b) = load_wav_ir(std::path::Path::new(path_str), sr) {
                    self.push_ir_b(ir_b.samples);
                } else {
                    self.clear_stale_custom_ir_b(target.builtin_cab_b_enum());
                    self.load_builtin_cab_b(target.builtin_cab_b_enum());
                }
            } else {
                self.load_builtin_cab_b(target.builtin_cab_b_enum());
            }
        } else if target.cab_auto_align != prev_align {
            self.realign_cab_b();
        }

        self.recorder.set_channel_tag(&target.tone.channel);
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

    /// Handle incoming MIDI Program Change (`0..=127`) from a foot controller.
    /// Uses Song Mode when enabled, or the compiled `midi_map.json` `program_channels` when OFF.
    pub fn handle_midi_pc(&self, program: u8) {
        let song_mode = self
            .setlist
            .read()
            .map(|sl| (sl.song_mode_enabled, sl.active_song_idx, sl.resolve_midi_pc(program)))
            .ok();

        if let Some((true, prev_song_idx, resolved)) = song_mode {
            if let Some((song_idx, scene_idx)) = resolved {
                let same_song = song_idx == prev_song_idx;
                let _ = self.recall_song_scene(song_idx, scene_idx, same_song);
            }
            // In Song Mode, out-of-range scene PCs are strictly ignored (never fall through to Preset Mode).
            return;
        }

        // Preset / Channel Mode when Song Mode is OFF — O(1) CompiledMidiMap lookup
        let compiled = self.get_compiled_midi_map();
        let Some(amp_ch) = compiled.program_channel(program) else {
            return;
        };
        let ch = channel_name(amp_ch);
        self.switch_channel(ch);
    }

    /// Return the currently armed MIDI Learn target, auto-expiring after 15 seconds.
    pub fn active_midi_learn(&self) -> Option<MidiLearnTarget> {
        let mut guard = self.midi_learn.lock().ok()?;
        if let Some((target, armed_at)) = guard.as_ref() {
            if armed_at.elapsed() <= Duration::from_secs(15) {
                return Some(target.clone());
            }
            *guard = None;
        }
        None
    }

    /// Arm or cancel one-tap MIDI Learn and notify connected PWAs.
    pub fn set_midi_learn(&self, target: Option<MidiLearnTarget>) -> Option<MidiLearnTarget> {
        if let Ok(mut guard) = self.midi_learn.lock() {
            *guard = target.clone().map(|t| (t, Instant::now()));
        }
        self.broadcast_state();
        target
    }

    pub fn recent_midi_events(&self) -> Vec<MidiMonitorEvent> {
        self.midi_monitor
            .lock()
            .map(|q| q.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn clear_midi_monitor(&self) {
        if let Ok(mut q) = self.midi_monitor.lock() {
            q.clear();
        }
    }

    fn record_midi_monitor(&self, ev: MidiMonitorEvent, throttle_continuous: bool) {
        if throttle_continuous {
            let last = self.midi_monitor_last_expr_ms.load(Ordering::Relaxed);
            if ev.ts_ms.saturating_sub(last) < 50 {
                return;
            }
            self.midi_monitor_last_expr_ms
                .store(ev.ts_ms, Ordering::Relaxed);
        }
        if let Ok(mut q) = self.midi_monitor.lock() {
            if q.len() >= 24 {
                q.pop_front();
            }
            q.push_back(ev.clone());
        }
        if let Ok(json) = serde_json::to_string(&ServerEvent::MidiActivity(ev)) {
            let _ = self.ws_tx.send(json);
        }
    }

    fn try_consume_midi_learn(&self, status: u8, channel_1: u8, data1: u8, data2: Option<u8>) -> bool {
        let (armed, expired) = {
            let mut guard = match self.midi_learn.lock() {
                Ok(g) => g,
                Err(_) => return false,
            };
            match guard.as_ref() {
                Some((target, at)) if at.elapsed() <= Duration::from_secs(15) => {
                    let matches = match target {
                        MidiLearnTarget::Cc { action } => {
                            if status != 0xB0 {
                                false
                            } else if let Some(val) = data2 {
                                // Ignore pedal-release 0 values for non-expression stomp/trigger CCs.
                                matches!(action, MidiCcAction::Wah | MidiCcAction::VolumeSwell)
                                    || val > 0
                            } else {
                                false
                            }
                        }
                        MidiLearnTarget::Pc { .. } => status == 0xC0,
                    };
                    if matches {
                        (guard.take().map(|(t, _)| t), false)
                    } else {
                        (None, false)
                    }
                }
                Some(_) => {
                    *guard = None;
                    (None, true)
                }
                None => (None, false),
            }
        };

        if expired {
            self.broadcast_state();
            return false;
        }

        let Some(target) = armed else {
            return false;
        };

        let ts_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);

        let mut map = self.midi_map.read().map(|m| m.clone()).unwrap_or_default();
        let (kind_str, action_label, notice) = match target {
            MidiLearnTarget::Cc { action } => {
                map.cc.retain(|_, v| *v != action);
                map.cc.insert(data1, action);
                let act_name = serde_json::to_value(action)
                    .ok()
                    .and_then(|v| v.as_str().map(|s| s.to_string()))
                    .unwrap_or_else(|| format!("{action:?}"));
                (
                    "cc".to_string(),
                    act_name.clone(),
                    format!("Learned CC {data1} -> {act_name}"),
                )
            }
            MidiLearnTarget::Pc { channel } => {
                let ch_norm = channel.to_ascii_lowercase();
                map.program_channels
                    .retain(|_, v| !v.eq_ignore_ascii_case(&ch_norm));
                map.program_channels.insert(data1, ch_norm.clone());
                (
                    "pc".to_string(),
                    ch_norm.clone(),
                    format!("Learned PC {data1} -> {}", ch_norm.to_uppercase()),
                )
            }
        };

        if let Err(err) = self.replace_midi_map(map) {
            self.broadcast_notice("err", format!("MIDI Learn failed: {err}"));
            return true;
        }
        self.record_midi_monitor(
            MidiMonitorEvent {
                ts_ms,
                kind: kind_str,
                channel: channel_1,
                number: data1,
                value: data2,
                mapped_action: Some(action_label),
                learned: true,
            },
            false,
        );
        self.broadcast_notice("ok", notice);
        true
    }

    /// Dispatch a raw MIDI byte packet (`0xC0` PC or `0xB0` CC) using the live compiled
    /// O(1) [`CompiledMidiMap`] table, updating the Live MIDI Monitor and honoring MIDI Learn.
    pub fn handle_midi_message(&self, msg: &[u8]) {
        if msg.is_empty() {
            return;
        }
        let status = msg[0] & 0xF0;
        let channel = msg[0] & 0x0F;
        let channel_1 = channel + 1;
        let ts_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);

        let compiled = self.get_compiled_midi_map();
        if !compiled.accepts_channel(channel) {
            if (status == 0xC0 && msg.len() >= 2) || (status == 0xB0 && msg.len() >= 3) {
                self.record_midi_monitor(
                    MidiMonitorEvent {
                        ts_ms,
                        kind: if status == 0xC0 { "pc" } else { "cc" }.to_string(),
                        channel: channel_1,
                        number: msg[1] & 0x7F,
                        value: (status == 0xB0).then(|| msg[2] & 0x7F),
                        mapped_action: Some("ignored (channel filter)".to_string()),
                        learned: false,
                    },
                    status == 0xB0,
                );
            }
            return;
        }

        if status == 0xC0
            && msg.len() >= 2
            && self.try_consume_midi_learn(status, channel_1, msg[1] & 0x7F, None)
        {
            return;
        }
        if status == 0xB0
            && msg.len() >= 3
            && self.try_consume_midi_learn(status, channel_1, msg[1] & 0x7F, Some(msg[2] & 0x7F))
        {
            return;
        }

        match status {
            // Program Change: Song Mode (1..10 dynamic scenes) or Preset Mode `program_channels`
            0xC0 if msg.len() >= 2 => {
                let pc = msg[1] & 0x7F;
                let mapped = if let Ok(sl) = self.setlist.read()
                    && sl.song_mode_enabled
                {
                    sl.resolve_midi_pc(pc)
                        .map(|(_, sc)| format!("Scene {}", sc + 1))
                } else {
                    compiled
                        .program_channel(pc)
                        .map(|c| channel_name(c).to_uppercase())
                };
                self.record_midi_monitor(
                    MidiMonitorEvent {
                        ts_ms,
                        kind: "pc".to_string(),
                        channel: channel_1,
                        number: pc,
                        value: None,
                        mapped_action: mapped.clone(),
                        learned: false,
                    },
                    false,
                );
                self.telemetry_log.emit_event(
                    "midi_pc",
                    serde_json::json!({ "channel": channel_1, "pc": pc, "mapped": mapped }),
                );
                self.handle_midi_pc(pc);
            }
            // Control Change (CC)
            0xB0 if msg.len() >= 3 => {
                let cc = msg[1] & 0x7F;
                let val_u7 = msg[2] & 0x7F;
                let action_opt = compiled.cc_action(cc);
                let is_expr = matches!(
                    action_opt,
                    Some(MidiCcAction::Wah | MidiCcAction::VolumeSwell)
                );
                let mapped = action_opt.and_then(|a| {
                    serde_json::to_value(a)
                        .ok()
                        .and_then(|v| v.as_str().map(|s| s.to_string()))
                });
                self.record_midi_monitor(
                    MidiMonitorEvent {
                        ts_ms,
                        kind: "cc".to_string(),
                        channel: channel_1,
                        number: cc,
                        value: Some(val_u7),
                        mapped_action: mapped.clone(),
                        learned: false,
                    },
                    is_expr,
                );
                let Some(action) = action_opt else {
                    return;
                };
                if !is_expr {
                    self.telemetry_log.emit_event(
                        "midi_cc",
                        serde_json::json!({ "channel": channel_1, "cc": cc, "value": val_u7, "action": mapped }),
                    );
                }
                let val_norm = (val_u7 as f32 / 127.0).clamp(0.0, 1.0);
                let on = compiled.is_toggle_on_u7(val_u7);

                match action {
                    MidiCcAction::PrevSong => {
                        if on {
                            let _ = self.step_song(-1);
                        }
                    }
                    MidiCcAction::NextSong => {
                        if on {
                            let _ = self.step_song(1);
                        }
                    }
                    MidiCcAction::TapTempo => {
                        if on {
                            let _ = self.trigger_tap_tempo();
                        }
                    }
                    MidiCcAction::Tuner => {
                        if let Ok(mut p) = self.params.write() {
                            p.tuner_enabled = on;
                        }
                        self.publish_rt_params();
                        self.broadcast_state();
                    }
                    MidiCcAction::ClickToggle => {
                        if on {
                            if let Ok(mut p) = self.params.write() {
                                p.click_enabled = !p.click_enabled;
                            }
                            self.publish_rt_params();
                            self.broadcast_state();
                        }
                    }
                    MidiCcAction::LooperRecPlay => {
                        if on {
                            self.push_looper_cmd(LooperCommand::RecPlay);
                        }
                    }
                    MidiCcAction::LooperStopClear => {
                        if on {
                            self.push_looper_cmd(LooperCommand::StopOrClear);
                        }
                    }
                    MidiCcAction::LooperUndo => {
                        if on {
                            self.push_looper_cmd(LooperCommand::UndoRedo);
                        }
                    }
                    MidiCcAction::BackingTrigger => {
                        if on {
                            self.trigger_backing_play_toggle();
                        }
                    }
                    MidiCcAction::Wah => {
                        if let Ok(mut p) = self.params.write() {
                            p.wah_pos = compiled.map_wah_norm(val_norm);
                        }
                        self.publish_rt_params();
                        self.broadcast_state_throttled_expr(ts_ms, val_u7);
                    }
                    MidiCcAction::VolumeSwell => {
                        if let Ok(mut p) = self.params.write() {
                            p.swell_pedal = compiled.map_swell_norm(val_norm);
                        }
                        self.publish_rt_params();
                        self.broadcast_state_throttled_expr(ts_ms, val_u7);
                    }
                    MidiCcAction::Boost
                    | MidiCcAction::MarkEq
                    | MidiCcAction::Doubler
                    | MidiCcAction::Chorus
                    | MidiCcAction::Delay
                    | MidiCcAction::Reverb
                    | MidiCcAction::RoomThump
                    | MidiCcAction::Harmonizer
                    | MidiCcAction::Phaser
                    | MidiCcAction::Tremolo
                    | MidiCcAction::Compressor => {
                        if let Ok(mut p) = self.params.write() {
                            match action {
                                MidiCcAction::Boost => p.boost = on,
                                MidiCcAction::MarkEq => p.mark_eq_enabled = on,
                                MidiCcAction::Doubler => p.doubler_enabled = on,
                                MidiCcAction::Chorus => p.chorus_enabled = on,
                                MidiCcAction::Delay => p.delay_enabled = on,
                                MidiCcAction::Reverb => p.reverb_enabled = on,
                                MidiCcAction::RoomThump => p.iem_room_thump = on,
                                MidiCcAction::Harmonizer => p.harm_enabled = on,
                                MidiCcAction::Phaser => p.phaser_enabled = on,
                                MidiCcAction::Tremolo => p.trem_enabled = on,
                                MidiCcAction::Compressor => p.comp_enabled = on,
                                _ => {}
                            }
                        }
                        self.publish_rt_params();
                        self.broadcast_state();
                    }
                }
            }
            _ => {}
        }
    }

    /// Coalesce continuous Wah / Volume Swell WebSocket state broadcasts to <= 20 Hz (50 ms)
    /// while always flushing exact pedal endpoints (`0` / `127`) immediately.
    fn broadcast_state_throttled_expr(&self, ts_ms: u64, val_u7: u8) {
        let is_endpoint = val_u7 == 0 || val_u7 == 127;
        let last = self.midi_expr_last_broadcast_ms.load(Ordering::Relaxed);
        if !is_endpoint && ts_ms.saturating_sub(last) < 50 {
            return;
        }
        self.midi_expr_last_broadcast_ms
            .store(ts_ms, Ordering::Relaxed);
        self.broadcast_state();
    }

    /// Register a live Tap Tempo tap (from MIDI CC 64 or PWA TAP button) and apply immediately.
    pub fn trigger_tap_tempo(&self) -> Option<f32> {
        let bpm = self.tap_tempo.lock().ok()?.tap_now()?;
        if let Ok(mut p) = self.params.write() {
            p.bpm = bpm;
        }
        self.publish_rt_params();
        self.save_last_state();
        self.broadcast_state();
        Some(bpm)
    }

    pub fn set_song_mode(&self, enabled: Option<bool>) {
        if let Ok(mut sl) = self.setlist.write() {
            if let Some(en) = enabled {
                sl.song_mode_enabled = en;
            }
            let _ = save_setlist_disk(&self.setlist_path, &sl);
        }
        self.broadcast_state();
    }

    /// Capture the current live tone (`RackParams`) into a song's scene slot.
    pub fn capture_current_to_scene(
        &self,
        song_idx: usize,
        scene_idx: usize,
        new_name: Option<String>,
    ) -> Result<String, String> {
        let snap = self.params.read().map(|p| p.clone()).unwrap_or_default();
        let label = {
            let mut sl = self.setlist.write().map_err(|_| "Setlist lock poisoned")?;
            if song_idx >= sl.songs.len() {
                return Err("Song index out of range".to_string());
            }
            let song = &mut sl.songs[song_idx];
            if song.scenes.is_empty() {
                return Err("Song has no scenes".to_string());
            }
            let sc_idx = scene_idx.min(song.scenes.len() - 1);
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

    /// Append a new scene (up to `MAX_SCENES_PER_SONG = 10`) to a song, capturing the current live tone.
    pub fn add_scene(&self, song_idx: usize, name: Option<String>) -> Result<String, String> {
        let mut snap = self.params.read().map(|p| p.clone()).unwrap_or_default();
        let label = {
            let mut sl = self.setlist.write().map_err(|_| "Setlist lock poisoned")?;
            if song_idx >= sl.songs.len() {
                return Err("Song index out of range".to_string());
            }
            let is_active = sl.active_song_idx == song_idx;
            let song = &mut sl.songs[song_idx];
            if song.scenes.len() >= MAX_SCENES_PER_SONG {
                return Err(format!("Maximum {MAX_SCENES_PER_SONG} scenes per song"));
            }
            let next_num = song.scenes.len() + 1;
            let sc_name = name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("SCENE {next_num}"));
            snap.bpm = song.bpm;
            snap.harm_key = song.harm_key;
            snap.harm_scale = song.harm_scale.clone();
            snap.clamp_all();
            song.scenes.push(SceneSlot {
                name: sc_name.clone(),
                params: snap,
            });
            let new_idx = song.scenes.len() - 1;
            let song_name = song.name.clone();
            if is_active {
                sl.active_scene_idx = new_idx;
            }
            save_setlist_disk(&self.setlist_path, &sl)?;
            format!("{song_name} — Added Scene {next_num}: {sc_name}")
        };
        self.broadcast_state();
        Ok(label)
    }

    /// Delete a scene from a song (always keeping at least 1 scene).
    pub fn delete_scene(&self, song_idx: usize, scene_idx: usize) -> Result<String, String> {
        let (label, recall_active) = {
            let mut sl = self.setlist.write().map_err(|_| "Setlist lock poisoned")?;
            if song_idx >= sl.songs.len() {
                return Err("Song index out of range".to_string());
            }
            let is_active = sl.active_song_idx == song_idx;
            let prev_active_scene = sl.active_scene_idx;
            let song = &mut sl.songs[song_idx];
            if song.scenes.len() <= 1 {
                return Err("Song must contain at least 1 scene".to_string());
            }
            if scene_idx >= song.scenes.len() {
                return Err("Scene index out of range".to_string());
            }
            let removed = song.scenes.remove(scene_idx);
            let new_len = song.scenes.len();
            let mut needs_recall = None;
            if is_active {
                if prev_active_scene == scene_idx {
                    sl.active_scene_idx = scene_idx.min(new_len - 1);
                    needs_recall = Some((song_idx, sl.active_scene_idx));
                } else if prev_active_scene > scene_idx {
                    sl.active_scene_idx = prev_active_scene - 1;
                }
            }
            save_setlist_disk(&self.setlist_path, &sl)?;
            (format!("Removed scene '{}'", removed.name), needs_recall)
        };
        if let Some((s_idx, sc_idx)) = recall_active {
            let _ = self.recall_song_scene(s_idx, sc_idx, true);
        } else {
            self.broadcast_state();
        }
        Ok(label)
    }

    /// Reorder a scene inside a song (updating `active_scene_idx` if needed).
    pub fn move_scene(
        &self,
        song_idx: usize,
        from_idx: usize,
        to_idx: usize,
    ) -> Result<(), String> {
        {
            let mut sl = self.setlist.write().map_err(|_| "Setlist lock poisoned")?;
            if song_idx >= sl.songs.len() {
                return Err("Song index out of range".to_string());
            }
            let is_active = sl.active_song_idx == song_idx;
            let prev_active = sl.active_scene_idx;
            let song = &mut sl.songs[song_idx];
            if from_idx >= song.scenes.len() || to_idx >= song.scenes.len() {
                return Err("Scene index out of range".to_string());
            }
            if from_idx != to_idx {
                let item = song.scenes.remove(from_idx);
                song.scenes.insert(to_idx, item);
                if is_active {
                    sl.active_scene_idx = if prev_active == from_idx {
                        to_idx
                    } else if from_idx < prev_active && prev_active <= to_idx {
                        prev_active - 1
                    } else if to_idx <= prev_active && prev_active < from_idx {
                        prev_active + 1
                    } else {
                        prev_active
                    };
                }
                save_setlist_disk(&self.setlist_path, &sl)?;
            }
        }
        self.broadcast_state();
        Ok(())
    }

    pub fn add_song(
        &self,
        name: String,
        bpm: f32,
        harm_key: i32,
        harm_scale: String,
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
        scene_names: Option<Vec<String>>,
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
            if let Some(names) = scene_names {
                for (i, n) in names.into_iter().enumerate().take(song.scenes.len()) {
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
            }
            save_setlist_disk(&self.setlist_path, &sl)?;
            active
        };

        if is_active {
            if let Ok(mut p) = self.params.write() {
                p.bpm = if bpm.is_finite() {
                    bpm.clamp(40.0, 260.0)
                } else {
                    120.0
                };
                p.harm_key = harm_key.clamp(0, 11);
                p.harm_scale = harm_scale;
            }
            self.publish_rt_params();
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
                let prev_active = sl.active_song_idx;
                let item = sl.songs.remove(from_idx);
                sl.songs.insert(to_idx, item);
                sl.active_song_idx = if prev_active == from_idx {
                    to_idx
                } else if from_idx < prev_active && prev_active <= to_idx {
                    prev_active - 1
                } else if to_idx <= prev_active && prev_active < from_idx {
                    prev_active + 1
                } else {
                    prev_active
                };
                save_setlist_disk(&self.setlist_path, &sl)?;
            }
        }
        self.broadcast_state();
        Ok(())
    }

    pub fn delete_song(&self, song_idx: usize) -> Result<(), String> {
        let recall_active = {
            let mut sl = self.setlist.write().map_err(|_| "Setlist lock poisoned")?;
            if sl.songs.len() <= 1 {
                return Err("Setlist must contain at least 1 song".to_string());
            }
            if song_idx >= sl.songs.len() {
                return Err("Song index out of range".to_string());
            }
            let prev_active = sl.active_song_idx;
            sl.songs.remove(song_idx);
            let mut needs_recall = None;
            if prev_active == song_idx {
                let next_song = song_idx.min(sl.songs.len() - 1);
                sl.active_song_idx = next_song;
                let max_sc = sl.songs[next_song].scenes.len().saturating_sub(1);
                sl.active_scene_idx = sl.active_scene_idx.min(max_sc);
                if sl.song_mode_enabled {
                    needs_recall = Some((sl.active_song_idx, sl.active_scene_idx));
                }
            } else if prev_active > song_idx {
                sl.active_song_idx = prev_active - 1;
            }
            save_setlist_disk(&self.setlist_path, &sl)?;
            needs_recall
        };
        if let Some((s_idx, sc_idx)) = recall_active {
            let _ = self.recall_song_scene(s_idx, sc_idx, false);
        } else {
            self.broadcast_state();
        }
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

fn load_last_state_disk(path: &Path) -> RackParams {
    if let Ok(txt) = std::fs::read_to_string(path) {
        match serde_json::from_str::<RackParams>(&txt) {
            Ok(mut p) => {
                p.clamp_all();
                return p;
            }
            Err(err) => {
                backup_corrupt_json(path, "last_state", &err);
            }
        }
    }
    RackParams::default()
}

pub(crate) fn atomic_write_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    atomic_write_bytes(path, bytes)
}

fn load_presets_disk(path: &Path) -> BTreeMap<String, RackParams> {
    if let Ok(txt) = std::fs::read_to_string(path) {
        match serde_json::from_str::<BTreeMap<String, RackParams>>(&txt) {
            Ok(mut map) => {
                for p in map.values_mut() {
                    p.clamp_all();
                }
                return map;
            }
            Err(err) => {
                backup_corrupt_json(path, "presets", &err);
            }
        }
    }
    // Start with a clean empty User Presets bank; curated tones live in Factory Presets.
    BTreeMap::new()
}

fn save_presets_disk(path: &Path, map: &BTreeMap<String, RackParams>) -> Result<(), String> {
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

        // Add a second song so we can test stepping between songs
        shared
            .add_song("Song 2".to_string(), 118.0, 9, "nat_min".to_string())
            .unwrap();

        // Load Song 01 ("Song 1", 120 BPM, E Nat Min), Scene 1
        shared.recall_song_scene(0, 0, false).unwrap();
        {
            let p = shared.params.read().unwrap();
            assert!((p.bpm - 120.0).abs() < 1e-3);
            assert_eq!(p.harm_key, 4); // E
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

        // Advance to Song 02 ("Song 2", 118 BPM, A Nat Min) via step_song(+1)
        shared.step_song(1).unwrap();
        {
            let p = shared.params.read().unwrap();
            assert!((p.bpm - 118.0).abs() < 1e-3, "New song must restore its own saved BPM");
            assert_eq!(p.harm_key, 9); // A
            assert!((p.foh_trim_db + 3.5).abs() < 1e-3);
            assert!((p.iem_trim_db - 2.0).abs() < 1e-3);
        }

        // Dynamic scenes: add up to 10 scenes, reorder, delete, and verify PC 0..N-1 recall
        for i in 5..=10 {
            shared
                .add_scene(1, Some(format!("EXTRA {i}")))
                .expect("add scene up to 10");
        }
        assert!(shared.add_scene(1, Some("OVERFLOW".to_string())).is_err());
        assert_eq!(shared.setlist.read().unwrap().songs[1].scenes.len(), 10);

        // Recall 10th scene via MIDI PC 9
        shared.handle_midi_pc(9);
        assert_eq!(shared.setlist.read().unwrap().active_scene_idx, 9);

        // Move scene 9 to index 0 -> active_scene_idx follows to 0
        shared.move_scene(1, 9, 0).unwrap();
        {
            let sl = shared.setlist.read().unwrap();
            assert_eq!(sl.active_scene_idx, 0);
            assert_eq!(sl.songs[1].scenes[0].name, "EXTRA 10");
        }

        // Delete down to 1 scene, then verify 1-scene floor is enforced
        for _ in 0..9 {
            shared.delete_scene(1, 0).unwrap();
        }
        assert_eq!(shared.setlist.read().unwrap().songs[1].scenes.len(), 1);
        assert!(shared.delete_scene(1, 0).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn midi_map_hot_reloads_and_persists_independently_across_reboot() {
        let dir = std::env::temp_dir().join("obsidian7_midi_map_rack_test");
        let _ = std::fs::remove_dir_all(&dir);

        // Boot 1: default midi_map.json is seeded on first run
        {
            let (shared, _rx, _tx) = RackShared::new_in_dir(dir.clone());
            assert!(dir.join("midi_map.json").is_file());
            assert_eq!(shared.get_midi_map(), MidiMap::default());

            // Disable Song Mode so PC uses program_channels
            shared.set_song_mode(Some(false));

            // Replace MIDI map live (Channel 2 only, inverted Wah on CC 1, Boost on CC 50 >= 100, PC 9 -> lead)
            let mut custom = MidiMap {
                version: 1,
                midi_channel: Some(2),
                toggle_threshold: 100,
                invert_wah: true,
                invert_swell: true,
                program_channels: BTreeMap::from([(9, "lead".to_string())]),
                cc: BTreeMap::from([
                    (1, MidiCcAction::Wah),
                    (2, MidiCcAction::VolumeSwell),
                    (50, MidiCcAction::Boost),
                ]),
            };
            shared.replace_midi_map(custom.clone()).expect("hot reload custom midi map");

            // Message on Channel 1 (0xB0) must be ignored
            shared.handle_midi_message(&[0xB0, 50, 127]);
            assert!(shared.params.read().unwrap().boost); // default boost is true, test turning OFF first

            // Turn boost OFF on Channel 2 (0xB1) with value 99 (< threshold 100)
            shared.handle_midi_message(&[0xB1, 50, 99]);
            assert!(!shared.params.read().unwrap().boost);

            // Message on Channel 1 (0xB0) trying to turn boost ON must be ignored
            shared.handle_midi_message(&[0xB0, 50, 127]);
            assert!(!shared.params.read().unwrap().boost);

            // Message on Channel 2 (0xB1) with value 100 (>= threshold) turns boost ON
            shared.handle_midi_message(&[0xB1, 50, 100]);
            assert!(shared.params.read().unwrap().boost);

            // Inverted Wah on CC 1 (0 -> 1.0) and inverted Swell on CC 2 (127 -> 0.0)
            shared.handle_midi_message(&[0xB1, 1, 0]);
            assert!((shared.params.read().unwrap().wah_pos - 1.0).abs() < 1e-4);
            shared.handle_midi_message(&[0xB1, 2, 127]);
            assert!(shared.params.read().unwrap().swell_pedal.abs() < 1e-4);

            // Custom PC 9 on Channel 2 (0xC1) switches to Lead channel
            shared.handle_midi_message(&[0xC1, 9]);
            assert_eq!(shared.params.read().unwrap().channel, "lead");

            // Loading a factory preset must NOT alter the independent MIDI map
            shared.load_factory_preset("atmospheric_black").unwrap();
            custom.sanitize();
            assert_eq!(shared.get_midi_map(), custom);
        }

        // Boot 2: fresh RackShared restores custom midi_map.json cleanly
        {
            let (restarted, _rx, _tx) = RackShared::new_in_dir(dir.clone());
            let loaded = restarted.get_midi_map();
            assert_eq!(loaded.midi_channel, Some(2));
            assert_eq!(loaded.toggle_threshold, 100);
            assert!(loaded.invert_wah);
            assert_eq!(loaded.cc.get(&50), Some(&MidiCcAction::Boost));
            assert_eq!(loaded.program_channels.get(&9).map(String::as_str), Some("lead"));

            // Reset restores default FCB1010 map
            restarted.reset_midi_map().unwrap();
            assert_eq!(restarted.get_midi_map(), MidiMap::default());
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reset_to_default_restores_factory_tone_and_preserves_routing() {
        let dir = std::env::temp_dir().join("obsidian7_reset_default_test");
        let _ = std::fs::remove_dir_all(&dir);

        {
            let (shared, mut ir_rx, _tx) = RackShared::new_in_dir(dir.clone());
            {
                let mut p = shared.params.write().unwrap();
                p.channel = "lead".to_string();
                p.gain = 0.91;
                p.comp_enabled = true;
                p.dual_amp_enabled = true;
                p.dual_cab_enabled = true;
                p.mark_eq_enabled = true;
                p.custom_ir_path = Some("/tmp/fake_a.wav".to_string());
                p.custom_ir_b_path = Some("/tmp/fake_b.wav".to_string());
                p.channel_bank.clean.gain = 0.85;
                p.bpm = 175.0;
                p.swell_pedal = 0.25;
                // Soundcheck routing that must be preserved
                p.foh_trim_db = -4.5;
                p.foh_room_thump = true;
                p.iem_trim_db = 3.0;
                p.iem_mute = true;
            }
            shared.save_user_preset("My Saved Tone").unwrap();

            shared.reset_to_default();

            let p = shared.params.read().unwrap();
            let def = ObsidianPreset::default();
            assert_eq!(p.channel, def.channel);
            assert!((p.gain - def.gain).abs() < 1e-5);
            assert!(!p.comp_enabled);
            assert!(!p.dual_amp_enabled);
            assert!(!p.dual_cab_enabled);
            assert!(!p.mark_eq_enabled);
            assert!(p.custom_ir_path.is_none());
            assert!(p.custom_ir_b_path.is_none());
            assert_eq!(p.channel_bank, ChannelBank::default());
            assert!((p.bpm - 120.0).abs() < 1e-5);
            assert!((p.swell_pedal - 1.0).abs() < 1e-5);
            // Preserved routing & saved presets
            assert!((p.foh_trim_db + 4.5).abs() < 1e-5);
            assert!(p.foh_room_thump);
            assert!((p.iem_trim_db - 3.0).abs() < 1e-5);
            assert!(p.iem_mute);
            assert!(shared.presets.read().unwrap().contains_key("My Saved Tone"));

            // Both Cab A (slot 0) and Cab B (slot 1) IR packets pushed
            let mut saw_a = false;
            let mut saw_b = false;
            while let Ok(pkt) = ir_rx.pop() {
                if pkt.slot == 0 {
                    saw_a = true;
                }
                if pkt.slot == 1 {
                    saw_b = true;
                }
            }
            assert!(saw_a && saw_b, "Both Cab A and Cab B IRs must reset");
        }

        // Verify persisted last_state.json reflects the reset across restart
        {
            let (restarted, _rx, _tx) = RackShared::new_in_dir(dir.clone());
            let p = restarted.params.read().unwrap();
            assert_eq!(p.channel, ObsidianPreset::default().channel);
            assert!((p.foh_trim_db + 4.5).abs() < 1e-5);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn per_channel_memory_saves_and_restores_amp_eq_cab_across_switches_and_reboot() {
        let dir = std::env::temp_dir().join("obsidian7_channel_memory_test");
        let _ = std::fs::remove_dir_all(&dir);

        {
            let (shared, mut ir_rx, _tx) = RackShared::new_in_dir(dir.clone());
            // Configure shared rig switches & FX, plus Rhythm-specific Amp/EQ/Cab tweaks
            {
                let mut p = shared.params.write().unwrap();
                p.input_db = 3.5;
                p.output_db = -2.0;
                p.oversample_4x = false;
                p.cab_enabled = false;
                p.delay_enabled = true;
                p.delay_time_ms = 430.0;
                p.reverb_enabled = true;

                p.gain = 0.86;
                p.comp_enabled = true;
                p.dual_amp_enabled = true;
                p.mark_eq_enabled = true;
                p.mark_eq_750 = -5.5;
                p.dual_cab_enabled = true;
                p.builtin_cab_b = "shadow_dark".to_string();
                p.chug_tamer = 0.72;
                p.gate_thresh_db = -49.0;
            }

            // Switch Rhythm -> Clean: saves Rhythm, loads Clean defaults, keeps FX & rig switches
            shared.switch_channel("clean");
            {
                let p = shared.params.read().unwrap();
                assert_eq!(p.channel, "clean");
                assert!((p.gain - 0.38).abs() < 1e-5);
                assert!(!p.comp_enabled);
                assert!(!p.dual_amp_enabled);
                assert!(!p.mark_eq_enabled);
                assert!(!p.dual_cab_enabled);
                assert_eq!(p.builtin_cab, "glass_open");
                // Shared FX & rig switches untouched
                assert!((p.input_db - 3.5).abs() < 1e-5);
                assert!((p.output_db + 2.0).abs() < 1e-5);
                assert!(!p.oversample_4x);
                assert!(!p.cab_enabled);
                assert!(p.delay_enabled);
                assert!((p.delay_time_ms - 430.0).abs() < 1e-5);
                assert!(p.reverb_enabled);
            }

            // Customize Clean's compressor & treble
            {
                let mut p = shared.params.write().unwrap();
                p.comp_enabled = true;
                p.comp_amount = 0.66;
                p.treble = 0.78;
            }

            // Drain IR queue, then switch back to Rhythm -> Rhythm tweaks & Cab B restored!
            while ir_rx.pop().is_ok() {}
            shared.switch_channel("rhythm");
            {
                let p = shared.params.read().unwrap();
                assert_eq!(p.channel, "rhythm");
                assert!((p.gain - 0.86).abs() < 1e-5);
                assert!(p.comp_enabled);
                assert!(p.dual_amp_enabled);
                assert!(p.mark_eq_enabled);
                assert!((p.mark_eq_750 + 5.5).abs() < 1e-5);
                assert!(p.dual_cab_enabled);
                assert_eq!(p.builtin_cab_b, "shadow_dark");
                assert!((p.chug_tamer - 0.72).abs() < 1e-5);
                assert!((p.gate_thresh_db + 49.0).abs() < 1e-5);
                // Shared FX still intact
                assert!(p.delay_enabled);
                assert!(p.reverb_enabled);
            }
            let mut saw_a = false;
            let mut saw_b = false;
            while let Ok(pkt) = ir_rx.pop() {
                if pkt.slot == 0 {
                    saw_a = true;
                }
                if pkt.slot == 1 {
                    saw_b = true;
                }
            }
            assert!(saw_a && saw_b, "Both Cab A and Cab B should hot-swap back for Rhythm");
        }

        // Reboot persistence: Clean's custom strip must survive across restart in last_state.json
        {
            let (restarted, _rx, _tx) = RackShared::new_in_dir(dir.clone());
            restarted.switch_channel("clean");
            let p = restarted.params.read().unwrap();
            assert_eq!(p.channel, "clean");
            assert!(p.comp_enabled);
            assert!((p.comp_amount - 0.66).abs() < 1e-5);
            assert!((p.treble - 0.78).abs() < 1e-5);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn midi_monitor_and_one_tap_learn_work_and_persist() {
        let dir = std::env::temp_dir().join(format!(
            "obsidian7_midi_learn_test_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);

        {
            let (shared, _rx, _tx) = RackShared::new_in_dir(dir.clone());
            // Normal incoming unmapped CC (70) appears in monitor
            shared.handle_midi_message(&[0xB0, 70, 127]);
            let evs = shared.recent_midi_events();
            assert_eq!(evs.len(), 1);
            assert_eq!(evs[0].kind, "cc");
            assert_eq!(evs[0].number, 70);
            assert_eq!(evs[0].mapped_action, None);
            assert!(!evs[0].learned);

            // Arm MIDI Learn for Compressor -> release value 0 is ignored, press 127 binds cleanly
            shared.set_midi_learn(Some(MidiLearnTarget::Cc {
                action: MidiCcAction::Compressor,
            }));
            assert!(shared.active_midi_learn().is_some());
            shared.handle_midi_message(&[0xB0, 70, 0]);
            assert!(
                shared.active_midi_learn().is_some(),
                "Pedal release (value 0) must not trigger non-expression CC Learn"
            );
            shared.handle_midi_message(&[0xB0, 70, 127]);
            assert!(shared.active_midi_learn().is_none(), "Learn should auto-disarm after capture");
            assert_eq!(
                shared.get_midi_map().cc.get(&70),
                Some(&MidiCcAction::Compressor)
            );
            assert!(
                !shared.params.read().unwrap().comp_enabled,
                "Learn intercept should not misfire the effect during binding"
            );

            // Next stomp on CC 70 now toggles Compressor live!
            shared.handle_midi_message(&[0xB0, 70, 127]);
            assert!(shared.params.read().unwrap().comp_enabled);
            let last_ev = shared.recent_midi_events().pop().unwrap();
            assert_eq!(last_ev.mapped_action.as_deref(), Some("compressor"));
        }

        // Reboot persistence: learned CC 70 -> Compressor persists in midi_map.json
        {
            let (restarted, _rx, _tx) = RackShared::new_in_dir(dir.clone());
            assert_eq!(
                restarted.get_midi_map().cc.get(&70),
                Some(&MidiCcAction::Compressor)
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn midi_looper_ccs_and_wet_replay_work_across_foh_and_iem_without_click() {
        use crate::rack::engine::RackDspProcessor;
        let dir = std::env::temp_dir().join(format!(
            "obsidian7_looper_rack_test_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);

        let (shared, _rx, _tx) = RackShared::new_in_dir(dir.clone());
        let mut map = shared.get_midi_map();
        map.cc.insert(71, MidiCcAction::LooperRecPlay);
        map.cc.insert(72, MidiCcAction::LooperStopClear);
        map.cc.insert(73, MidiCcAction::LooperUndo);
        shared.replace_midi_map(map).unwrap();

        // Verify serde serialization names
        assert_eq!(
            serde_json::to_string(&MidiCcAction::LooperRecPlay).unwrap(),
            "\"looper_rec_play\""
        );
        assert_eq!(
            serde_json::to_string(&MidiCcAction::LooperStopClear).unwrap(),
            "\"looper_stop_clear\""
        );
        assert_eq!(
            serde_json::to_string(&MidiCcAction::LooperUndo).unwrap(),
            "\"looper_undo\""
        );

        let sr = 48_000.0_f32;
        let ir = synthesize_builtin_ir(BuiltinCab::ObsidianV30, sr as f64);
        let mut dsp = RackDspProcessor::new(sr, &ir);
        {
            let mut p = shared.params.write().unwrap();
            p.apply_channel_defaults("clean");
            p.click_enabled = true;
            p.click_level_db = -3.0;
        }
        shared.publish_rt_params();

        // Trigger Rec via MIDI CC 71 (release 0 ignored)
        shared.handle_midi_message(&[0xB0, 71, 127]);
        shared.handle_midi_message(&[0xB0, 71, 0]);

        let block = 512usize;
        let mut out = vec![0.0_f32; block * 4];
        let mut phase = 0usize;
        // Record ~0.35s of clean guitar tone (33 blocks * 512 = 16896 samples)
        for _ in 0..33 {
            let mut mono = vec![0.0_f32; block];
            for s in &mut mono {
                *s = 0.25 * (std::f32::consts::TAU * 220.0 * phase as f32 / sr).sin();
                phase += 1;
            }
            let rt = shared.rt_params_snapshot();
            dsp.process_block_rt(&mono, &mut out, 4, &rt, &shared);
        }
        assert_eq!(shared.telemetry_snapshot().looper_state, "recording");

        // Trigger Play via MIDI CC 71, switch channel to Lead, mute live guitar via tuner_mute, turn off click
        shared.handle_midi_message(&[0xB0, 71, 127]);
        {
            let mut p = shared.params.write().unwrap();
            p.apply_channel_defaults("lead");
            p.tuner_enabled = true;
            p.tuner_mute = true;
            p.click_enabled = false;
        }
        shared.publish_rt_params();

        let silence = vec![0.0_f32; block];
        let mut foh_energy = 0.0_f64;
        let mut iem_energy = 0.0_f64;
        for b in 0..20 {
            let rt = shared.rt_params_snapshot();
            dsp.process_block_rt(&silence, &mut out, 4, &rt, &shared);
            if b >= 2 {
                for f in 0..block {
                    foh_energy += (out[f * 4] as f64).powi(2) + (out[f * 4 + 1] as f64).powi(2);
                    iem_energy += (out[f * 4 + 2] as f64).powi(2) + (out[f * 4 + 3] as f64).powi(2);
                }
            }
        }
        let snap = shared.telemetry_snapshot();
        assert_eq!(snap.looper_state, "playing");
        assert!(snap.looper_len_secs > 0.30);
        assert!(
            foh_energy > 0.5 && iem_energy > 0.5,
            "Recorded wet loop must replay cleanly on both FOH and IEM even with live muted: foh={foh_energy} iem={iem_energy}"
        );

        // Stop then Clear via CC 72
        shared.handle_midi_message(&[0xB0, 72, 127]);
        dsp.process_block_rt(&silence, &mut out, 4, &shared.rt_params_snapshot(), &shared);
        assert_eq!(shared.telemetry_snapshot().looper_state, "stopped");
        shared.handle_midi_message(&[0xB0, 72, 127]);
        dsp.process_block_rt(&silence, &mut out, 4, &shared.rt_params_snapshot(), &shared);
        assert_eq!(shared.telemetry_snapshot().looper_state, "empty");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn midi_click_toggle_flips_click_enabled() {
        let dir = std::env::temp_dir().join(format!(
            "obsidian7_midi_click_toggle_test_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);

        let (shared, _rx, _tx) = RackShared::new_in_dir(dir.clone());

        // Verify serde serialization name is "click_toggle"
        let serialized = serde_json::to_string(&MidiCcAction::ClickToggle).unwrap();
        assert_eq!(serialized, "\"click_toggle\"");
        assert_eq!(
            serde_json::from_str::<MidiCcAction>("\"click_toggle\"").unwrap(),
            MidiCcAction::ClickToggle
        );

        // Bind CC 66 -> ClickToggle
        let mut map = shared.get_midi_map();
        map.cc.insert(66, MidiCcAction::ClickToggle);
        shared.replace_midi_map(map).unwrap();

        let mut ws_rx = shared.ws_tx.subscribe();
        assert!(!shared.params.read().unwrap().click_enabled);

        // Pedal press (127 >= 64) flips click_enabled ON and emits WS state update
        shared.handle_midi_message(&[0xB0, 66, 127]);
        assert!(shared.params.read().unwrap().click_enabled);
        let mut saw_on_state = false;
        while let Ok(msg) = ws_rx.try_recv() {
            if msg.contains("\"type\":\"state\"") && msg.contains("\"click_enabled\":true") {
                saw_on_state = true;
            }
        }
        assert!(saw_on_state, "expected WS state broadcast with click_enabled=true");

        // Pedal release (0 < 64) must NOT double-toggle
        shared.handle_midi_message(&[0xB0, 66, 0]);
        assert!(shared.params.read().unwrap().click_enabled);

        // Second press (127) flips click_enabled back OFF and emits WS state update
        shared.handle_midi_message(&[0xB0, 66, 127]);
        assert!(!shared.params.read().unwrap().click_enabled);
        let mut saw_off_state = false;
        while let Ok(msg) = ws_rx.try_recv() {
            if msg.contains("\"type\":\"state\"") && msg.contains("\"click_enabled\":false") {
                saw_off_state = true;
            }
        }
        assert!(saw_off_state, "expected WS state broadcast with click_enabled=false");

        // Verify click settings survive scene recall and user preset load, and reset on reset_to_default
        {
            let mut p = shared.params.write().unwrap();
            p.click_enabled = true;
            p.click_meter = "7/8".to_string();
            p.click_level_db = -4.5;
        }
        shared.recall_song_scene(0, 1, true).unwrap();
        {
            let p = shared.params.read().unwrap();
            assert!(p.click_enabled);
            assert_eq!(p.click_meter, "7/8");
            assert!((p.click_level_db + 4.5).abs() < 1e-4);
        }
        shared.reset_to_default();
        {
            let p = shared.params.read().unwrap();
            assert!(!p.click_enabled);
            assert_eq!(p.click_meter, "4/4");
            assert!((p.click_level_db + 10.0).abs() < 1e-4);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn song_mode_out_of_range_pc_is_ignored_and_never_falls_through() {
        let dir = std::env::temp_dir().join(format!(
            "obsidian7_song_pc_oob_test_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);

        let (shared, _rx, _tx) = RackShared::new_in_dir(dir.clone());
        // Truncate Song 0 to 2 scenes (PC 0 = Rhythm, PC 1 = Lead)
        shared.delete_scene(0, 3).unwrap();
        shared.delete_scene(0, 2).unwrap();
        shared.recall_song_scene(0, 0, false).unwrap();
        assert_eq!(shared.params.read().unwrap().channel, "rhythm");

        // PC 4 maps to "lead" in Preset Mode, but Song Mode is ON and Song 0 only has 2 scenes!
        shared.handle_midi_pc(4);
        assert_eq!(
            shared.params.read().unwrap().channel,
            "rhythm",
            "Out-of-range PC in Song Mode must never fall through to Preset Mode channel switch"
        );
        assert_eq!(shared.setlist.read().unwrap().active_scene_idx, 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_user_preset_preserves_live_rig_io_and_outgoing_channel_bank() {
        let dir = std::env::temp_dir().join(format!(
            "obsidian7_user_preset_preserve_test_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);

        let (shared, _rx, _tx) = RackShared::new_in_dir(dir.clone());
        // Save a Clean preset while demo_loop, tuner_enabled, and different FOH/IEM trims are active
        {
            let mut p = shared.params.write().unwrap();
            p.apply_channel_defaults("clean");
            p.gain = 0.31;
            p.foh_trim_db = 6.0;
            p.foh_mute = false;
            p.iem_trim_db = -12.0;
            p.iem_mute = true;
            p.swell_pedal = 0.15;
            p.demo_loop = true;
            p.tuner_enabled = true;
        }
        shared.save_user_preset("Saved Clean").unwrap();

        // Dial soundcheck FOH/IEM trims & custom Rhythm tweaks without switching channels first
        {
            let mut p = shared.params.write().unwrap();
            p.apply_channel_defaults("rhythm");
            p.gain = 0.89;
            p.foh_trim_db = -7.5;
            p.foh_mute = true;
            p.foh_room_thump = true;
            p.iem_trim_db = 2.5;
            p.iem_mute = false;
            p.iem_room_thump = false;
            p.swell_pedal = 0.72;
            p.demo_loop = false;
            p.tuner_enabled = false;
        }

        // Load user preset -> must preserve live rig I/O and snapshot outgoing Rhythm tweaks
        shared.load_user_preset("Saved Clean").unwrap();
        {
            let p = shared.params.read().unwrap();
            assert_eq!(p.channel, "clean");
            assert!((p.gain - 0.31).abs() < 1e-5);
            assert!((p.foh_trim_db + 7.5).abs() < 1e-5);
            assert!(p.foh_mute);
            assert!(p.foh_room_thump);
            assert!((p.iem_trim_db - 2.5).abs() < 1e-5);
            assert!(!p.iem_mute);
            assert!(!p.iem_room_thump);
            assert!((p.swell_pedal - 0.72).abs() < 1e-5);
            assert!(!p.demo_loop);
            assert!(!p.tuner_enabled);
            assert!(
                (p.channel_bank.rhythm.gain - 0.89).abs() < 1e-5,
                "Outgoing Rhythm tweaks must be snapshotted into channel_bank"
            );
        }

        // Lock-free RtRackParams snapshot reflects loaded preset immediately
        let rt = shared.try_read_rt_params().expect("rt_params readable");
        assert_eq!(rt.channel, AmpChannel::Clean);
        assert!(rt.foh_mute);
        assert!((rt.foh_trim_db + 7.5).abs() < 1e-5);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn delete_song_and_move_song_keep_active_indices_valid_and_in_sync() {
        let dir = std::env::temp_dir().join(format!(
            "obsidian7_delete_move_song_test_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);

        let (shared, _rx, _tx) = RackShared::new_in_dir(dir.clone());
        shared
            .add_song("Song 2".to_string(), 118.0, 9, "nat_min".to_string())
            .unwrap();
        shared
            .add_song("Song 3".to_string(), 86.0, 4, "nat_min".to_string())
            .unwrap();
        // Add extra scenes to Song 0 so it has 6 scenes while Song 1 has 4 scenes
        shared.add_scene(0, Some("S5".to_string())).unwrap();
        shared.add_scene(0, Some("S6".to_string())).unwrap();
        shared.recall_song_scene(0, 5, false).unwrap();
        assert_eq!(shared.setlist.read().unwrap().active_scene_idx, 5);

        // Delete active Song 0 -> shifts to Song 1 (now idx 0), clamps active_scene_idx to 3, recalls Song 1 BPM (118)
        shared.delete_song(0).unwrap();
        {
            let sl = shared.setlist.read().unwrap();
            assert_eq!(sl.active_song_idx, 0);
            assert_eq!(sl.active_scene_idx, 3);
            assert_eq!(sl.songs[0].name, "Song 2");
        }
        assert!((shared.params.read().unwrap().bpm - 118.0).abs() < 1e-3);

        // Select Song index 1 (Song 3), then delete Song index 0 -> active_song_idx decrements to 0
        shared.recall_song_scene(1, 0, false).unwrap();
        shared.delete_song(0).unwrap();
        {
            let sl = shared.setlist.read().unwrap();
            assert_eq!(sl.active_song_idx, 0);
            assert_eq!(sl.songs[0].name, "Song 3");
        }

        // Duplicate IDs in setlist still track active song accurately on move_song
        shared
            .add_song("Dup A".to_string(), 130.0, 0, "nat_min".to_string())
            .unwrap();
        shared
            .add_song("Dup B".to_string(), 150.0, 0, "nat_min".to_string())
            .unwrap();
        {
            let mut sl = shared.setlist.write().unwrap();
            sl.songs[1].id = "dup_id".to_string();
            sl.songs[2].id = "dup_id".to_string();
            sl.active_song_idx = 2;
        }
        shared.move_song(2, 0).unwrap();
        {
            let sl = shared.setlist.read().unwrap();
            assert_eq!(sl.active_song_idx, 0);
            assert_eq!(sl.songs[0].name, "Dup B");
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn midi_learn_respects_channel_filter_and_expr_broadcasts_are_throttled() {
        let dir = std::env::temp_dir().join(format!(
            "obsidian7_midi_filter_throttle_test_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);

        let (shared, _rx, _tx) = RackShared::new_in_dir(dir.clone());
        let mut map = shared.get_midi_map();
        map.midi_channel = Some(2); // Listen only to MIDI Channel 2 (status 0xB1 / 0xC1)
        shared.replace_midi_map(map).unwrap();

        shared.set_midi_learn(Some(MidiLearnTarget::Cc {
            action: MidiCcAction::ClickToggle,
        }));
        // Message on Ch 1 (0xB0) must be ignored by MIDI Learn
        shared.handle_midi_message(&[0xB0, 88, 127]);
        assert!(shared.active_midi_learn().is_some());
        assert_ne!(
            shared.get_midi_map().cc.get(&88),
            Some(&MidiCcAction::ClickToggle)
        );
        // Message on Ch 2 (0xB1) succeeds
        shared.handle_midi_message(&[0xB1, 88, 127]);
        assert!(shared.active_midi_learn().is_none());
        assert_eq!(
            shared.get_midi_map().cc.get(&88),
            Some(&MidiCcAction::ClickToggle)
        );

        // Rapid continuous Wah CC ticks on Ch 2 should update RT params every tick while throttling WS broadcasts
        let mut ws_rx = shared.ws_tx.subscribe();
        for v in 1..=60u8 {
            shared.handle_midi_message(&[0xB1, 4, v]);
        }
        let rt = shared.try_read_rt_params().unwrap();
        assert!((rt.wah_pos - (60.0 / 127.0)).abs() < 1e-3);
        let mut state_msgs = 0usize;
        while let Ok(msg) = ws_rx.try_recv() {
            if msg.contains("\"type\":\"state\"") {
                state_msgs += 1;
            }
        }
        assert!(
            state_msgs <= 3,
            "expected throttled WS state broadcasts during 60 rapid Wah ticks, got {state_msgs}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_ir_upload_preserves_existing_valid_ir_and_corrupt_json_creates_backup() {
        let dir = std::env::temp_dir().join(format!(
            "obsidian7_corrupt_guard_test_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // Corrupt last_state.json and presets.json should be backed up to .corrupt.bak
        let ls_path = dir.join("last_state.json");
        let pr_path = dir.join("presets.json");
        std::fs::write(&ls_path, b"{ bad state").unwrap();
        std::fs::write(&pr_path, b"{ bad presets").unwrap();

        let (shared, _rx, _tx) = RackShared::new_in_dir(dir.clone());
        assert!(dir.join("last_state.json.corrupt.bak").is_file());
        assert!(dir.join("presets.json.corrupt.bak").is_file());

        // Build a valid tiny WAV IR and upload it
        let wav_path = dir.join("good_src.wav");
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
        let label = shared
            .load_custom_ir_bytes("KeepMe.wav", &wav_bytes)
            .expect("initial valid IR upload");
        assert_eq!(label, "KeepMe");
        let saved_ir = dir.join("irs").join("KeepMe.wav");
        assert!(saved_ir.is_file());

        // Uploading corrupt bytes with the SAME filename must fail WITHOUT deleting or overwriting KeepMe.wav
        assert!(
            shared
                .load_custom_ir_bytes("KeepMe.wav", b"not a wav file")
                .is_err()
        );
        assert!(saved_ir.is_file(), "existing valid IR must not be deleted");
        assert_eq!(std::fs::read(&saved_ir).unwrap(), wav_bytes);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn input_db_stays_global_across_presets_and_scenes_and_applies_to_all() {
        let dir = std::env::temp_dir().join("obsidian7_global_input_db_test");
        let _ = std::fs::remove_dir_all(&dir);
        let (shared, _rx, _tx) = RackShared::new_in_dir(dir.clone());

        // Save a user preset with 0.0 dB input trim
        shared.save_user_preset("OldPatch").unwrap();

        // Calibrate global DI trim to +4.5 dB
        let (db, presets_n, scenes_n) = shared.apply_global_input_db(4.6).unwrap();
        assert!((db - 4.5).abs() < 1e-5);
        assert!(presets_n >= 1);
        assert!(scenes_n >= 1);

        // Factory preset, user preset, reset, and song scene recalls must all preserve +4.5 dB!
        shared.load_factory_preset("tech_grind").unwrap();
        assert!((shared.params.read().unwrap().input_db - 4.5).abs() < 1e-5);

        shared.load_user_preset("OldPatch").unwrap();
        assert!((shared.params.read().unwrap().input_db - 4.5).abs() < 1e-5);

        shared.recall_song_scene(0, 0, false).unwrap();
        assert!((shared.params.read().unwrap().input_db - 4.5).abs() < 1e-5);

        shared.reset_to_default();
        assert!((shared.params.read().unwrap().input_db - 4.5).abs() < 1e-5);

        // Verify saved user preset & setlist scenes were stamped with +4.5 dB
        let saved = shared.presets.read().unwrap().get("OldPatch").unwrap().input_db;
        assert!((saved - 4.5).abs() < 1e-5);
        let sc_db = shared.setlist.read().unwrap().songs[0].scenes[0].params.input_db;
        assert!((sc_db - 4.5).abs() < 1e-5);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn song_backing_track_plays_into_foh_and_iem_and_syncs_click_on_trigger() {
        let dir = std::env::temp_dir().join("obsidian7_backing_integration_test");
        let _ = std::fs::remove_dir_all(&dir);
        let (shared, _rx, _tx) = RackShared::new_in_dir(dir.clone());
        let ir = synthesize_builtin_ir(BuiltinCab::ObsidianV30, 48_000.0);
        let mut dsp = crate::rack::engine::RackDspProcessor::new(48_000.0, &ir);
        dsp.attach_backing(&shared);

        // Build a short stereo WAV intro pad (200 ms @ 48 kHz)
        let mut cur = std::io::Cursor::new(Vec::new());
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 48_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        {
            let mut w = hound::WavWriter::new(&mut cur, spec).unwrap();
            for i in 0..9_600 {
                let s = ((2.0 * std::f32::consts::PI * 220.0 * i as f32 / 48_000.0).sin()
                    * 0.6
                    * 32_767.0) as i16;
                w.write_sample(s).unwrap();
                w.write_sample(-s).unwrap();
            }
            w.finalize().unwrap();
        }
        let wav_bytes = cur.into_inner();
        let (fname, dur) = shared
            .upload_song_backing_wav(0, "ambient_intro.wav", &wav_bytes)
            .unwrap();
        assert_eq!(fname, "ambient_intro.wav");
        assert!((dur - 0.2).abs() < 0.01);

        // Enable Beat-1 Click sync on Song 0 and trigger via MIDI CC action
        shared.update_song_backing_opts(0, -3.0, true).unwrap();
        let silence = vec![0.0_f32; 256];
        let mut out4 = vec![0.0_f32; 256 * 4];
        // Pump one block so DSP loads the track from the lock-free swap ring
        dsp.process_block_rt(&silence, &mut out4, 4, &shared.rt_params_snapshot(), &shared);
        assert!(shared.telemetry.backing_loaded.load(Ordering::Relaxed));

        shared.trigger_backing_play_toggle();
        assert!(shared.params.read().unwrap().click_enabled);

        dsp.process_block_rt(&silence, &mut out4, 4, &shared.rt_params_snapshot(), &shared);
        assert!(shared.telemetry.backing_playing.load(Ordering::Relaxed));
        // Both FOH (ch 0-1) and IEM (ch 2-3) must receive non-silent stereo backing audio
        let foh_pk = out4.chunks(4).map(|f| f[0].abs().max(f[1].abs())).fold(0.0_f32, f32::max);
        let iem_pk = out4.chunks(4).map(|f| f[2].abs().max(f[3].abs())).fold(0.0_f32, f32::max);
        assert!(foh_pk > 0.1 && iem_pk > 0.1, "foh={foh_pk}, iem={iem_pk}");

        // Switching scenes WITHIN Song 0 must NOT interrupt playback!
        shared.recall_song_scene(0, 1, true).unwrap();
        dsp.process_block_rt(&silence, &mut out4, 4, &shared.rt_params_snapshot(), &shared);
        assert!(shared.telemetry.backing_playing.load(Ordering::Relaxed));

        // Add a second song so we can verify switching songs stops & unloads Song 0's backing track!
        shared
            .add_song("Song 2".to_string(), 132.0, 9, "nat_min".to_string())
            .unwrap();
        // Switching to Song 1 must stop & unload Song 0's backing track cleanly!
        shared.recall_song_scene(1, 0, false).unwrap();
        dsp.process_block_rt(&silence, &mut out4, 4, &shared.rt_params_snapshot(), &shared);
        assert!(!shared.telemetry.backing_playing.load(Ordering::Relaxed));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
