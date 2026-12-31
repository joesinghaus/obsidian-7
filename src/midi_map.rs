//! Independent, JSON-configurable MIDI control map (`midi_map.json`) shared across
//! both the VST3/CLAP plugin (`Obsidian7`) and the standalone `obsidian-rack` server.
//!
//! Deliberately decoupled from presets and setlists so changing a song or importing
//! a tone never alters your foot controller layout. Precompiled into a fixed-size,
//! `Copy` [`CompiledMidiMap`] table for O(1), zero-allocation real-time lookups on
//! the audio and MIDI callback threads.

use crate::dsp::amp::AmpChannel;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static ATOMIC_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Build a unique sibling temp path in the same directory as `path` (safe across concurrent writers).
pub(crate) fn sibling_tmp_path(path: &Path) -> PathBuf {
    let seq = ATOMIC_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let base = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file");
    let tmp_name = format!(".{base}.{pid}.{seq}.tmp");
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(tmp_name),
        _ => PathBuf::from(tmp_name),
    }
}

/// Power-loss-safe atomic file write: unique sibling temp file + `sync_all()` + atomic `rename()`.
pub(crate) fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Failed creating dir '{}': {e}", parent.display()))?;
    }
    let tmp = sibling_tmp_path(path);
    let write_res = (|| -> std::io::Result<()> {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("Failed writing temp file '{}': {e}", tmp.display()));
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("Failed atomic rename to '{}': {e}", path.display()));
    }
    Ok(())
}

/// Preserve an unparseable JSON file as `<file>.corrupt.bak` before falling back to defaults.
pub(crate) fn backup_corrupt_json(path: &Path, label: &str, err: &dyn std::fmt::Display) {
    let mut bak_os = path.as_os_str().to_os_string();
    bak_os.push(".corrupt.bak");
    let bak = PathBuf::from(bak_os);
    eprintln!(
        "Warning: corrupt {label} JSON at '{}': {err} — backing up to '{}' and falling back to defaults",
        path.display(),
        bak.display()
    );
    let _ = std::fs::copy(path, &bak);
}

/// Actions assignable to MIDI Control Change (`0..=127`) messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MidiCcAction {
    // Continuous expression pedals
    Wah,
    VolumeSwell,
    // Stompbox toggles (plugin FX override slots 0..11)
    Boost,
    MarkEq,
    Doubler,
    Chorus,
    Delay,
    Reverb,
    RoomThump,
    Harmonizer,
    Phaser,
    Tremolo,
    Compressor,
    // Stage / rack triggers & utilities
    PrevSong,
    NextSong,
    TapTempo,
    Tuner,
    /// Toggle the IEM-only studio click / metronome ON or OFF on pedal press.
    ClickToggle,
    /// 1-switch Ditto-style post-FX wet looper (Rec / Play / Overdub; double-tap Stop).
    LooperRecPlay,
    /// Stop active looper (or Clear to Empty if already stopped).
    LooperStopClear,
    /// Toggle Undo / Redo on the latest looper overdub layer.
    LooperUndo,
    /// Start or stop the active song's stereo intro / backing track (FOH + IEM).
    BackingTrigger,
}

impl MidiCcAction {
    /// Human-readable short label for UI badges and MIDI Learn lists.
    #[inline(always)]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Wah => "Auto-Wah",
            Self::VolumeSwell => "Volume Swell",
            Self::Boost => "Boost",
            Self::MarkEq => "Mark V EQ",
            Self::Doubler => "Doubler",
            Self::Chorus => "Chorus",
            Self::Delay => "Delay",
            Self::Reverb => "Reverb",
            Self::RoomThump => "Room Thump",
            Self::Harmonizer => "Harmonizer",
            Self::Phaser => "Phaser",
            Self::Tremolo => "Tremolo",
            Self::Compressor => "Compressor",
            Self::PrevSong => "Prev Song",
            Self::NextSong => "Next Song",
            Self::TapTempo => "Tap Tempo",
            Self::Tuner => "Stage Tuner",
            Self::ClickToggle => "IEM Click",
            Self::LooperRecPlay => "Looper Rec/Play",
            Self::LooperStopClear => "Looper Stop/Clr",
            Self::LooperUndo => "Looper Undo",
            Self::BackingTrigger => "Backing Track",
        }
    }

    /// Concise human-readable description for MIDI controller mapping docs & tooltips.
    #[inline(always)]
    pub const fn description(self) -> &'static str {
        match self {
            Self::Wah => "Continuous inductor Auto-Wah sweep (expression pedal)",
            Self::VolumeSwell => "Continuous pre-FX volume swell (expression pedal)",
            Self::Boost => "Toggle pre-amp overdrive / boost pedal",
            Self::MarkEq => "Toggle Mark V 5-band graphic EQ",
            Self::Doubler => "Toggle Haas stereo doubler",
            Self::Chorus => "Toggle stereo chorus",
            Self::Delay => "Toggle stereo ducking delay",
            Self::Reverb => "Toggle stereo hall/shimmer reverb",
            Self::RoomThump => "Toggle IEM 4x12 Room Thump resonance",
            Self::Harmonizer => "Toggle intelligent diatonic harmonizer",
            Self::Phaser => "Toggle 4-stage analog phaser",
            Self::Tremolo => "Toggle optical bias tremolo",
            Self::Compressor => "Toggle pre-amp studio compressor",
            Self::PrevSong => "Step to previous song in setlist",
            Self::NextSong => "Step to next song in setlist",
            Self::TapTempo => "Tap live tempo for delay & click track",
            Self::Tuner => "Toggle stage chromatic tuner & mute",
            Self::ClickToggle => "Toggle IEM-only click / metronome ON or OFF",
            Self::LooperRecPlay => "1-switch wet looper: Rec / Play / Overdub (double-tap Stop)",
            Self::LooperStopClear => "Stop wet looper (tap again while stopped to clear)",
            Self::LooperUndo => "Toggle Undo / Redo on last looper overdub layer",
            Self::BackingTrigger => "Start or stop the active song's intro / backing track (FOH + IEM)",
        }
    }

    /// Plugin `pending_midi_fx` / `midi_fx_override` slot index (`0..11`) for stompbox toggles.
    #[inline(always)]
    pub const fn fx_slot_index(self) -> Option<usize> {
        match self {
            Self::Boost => Some(0),
            Self::MarkEq => Some(1),
            Self::Doubler => Some(2),
            Self::Chorus => Some(3),
            Self::Delay => Some(4),
            Self::Reverb => Some(5),
            Self::RoomThump => Some(6),
            Self::Harmonizer => Some(7),
            Self::Phaser => Some(8),
            Self::Tremolo => Some(9),
            Self::Compressor => Some(10),
            Self::Wah
            | Self::VolumeSwell
            | Self::PrevSong
            | Self::NextSong
            | Self::TapTempo
            | Self::Tuner
            | Self::ClickToggle
            | Self::LooperRecPlay
            | Self::LooperStopClear
            | Self::LooperUndo
            | Self::BackingTrigger => None,
        }
    }
}

/// Human-editable, preset-independent MIDI controller map persisted to `midi_map.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MidiMap {
    pub version: u32,
    /// `None` (`null` in JSON) = Omni (all 16 channels); `Some(1..=16)` = listen only to that 1-based MIDI channel.
    pub midi_channel: Option<u8>,
    /// CC values `>= toggle_threshold` turn toggles ON; `< toggle_threshold` turn them OFF (`1..=127`, default `64`).
    pub toggle_threshold: u8,
    /// Invert expression Wah sweep (`0..1` -> `1..0`).
    pub invert_wah: bool,
    /// Invert expression Volume Swell sweep (`0..1` -> `1..0`).
    pub invert_swell: bool,
    /// Program Change (`0..=127`) -> channel name (`"acoustic"`, `"clean"`, `"crunch"`, `"rhythm"`, `"lead"`).
    /// Used in Preset Mode (VST3/CLAP plugin and `obsidian-rack` when Song Mode is OFF).
    pub program_channels: BTreeMap<u8, String>,
    /// Control Change (`0..=127`) -> [`MidiCcAction`] mapping.
    pub cc: BTreeMap<u8, MidiCcAction>,
}

impl Default for MidiMap {
    /// Default Behringer FCB1010 MIDI layout for Obsidian-7.
    fn default() -> Self {
        let mut program_channels = BTreeMap::new();
        program_channels.insert(0, "acoustic".to_string());
        program_channels.insert(1, "clean".to_string());
        program_channels.insert(2, "crunch".to_string());
        program_channels.insert(3, "rhythm".to_string());
        program_channels.insert(4, "lead".to_string());

        let mut cc = BTreeMap::new();
        // Expression Pedal A (CC 4 Foot, CC 11 Expr, FCB1010 factory CC 27) -> Auto-Wah
        cc.insert(4, MidiCcAction::Wah);
        cc.insert(11, MidiCcAction::Wah);
        cc.insert(27, MidiCcAction::Wah);
        // Expression Pedal B -> Pre-FX Volume Swell
        cc.insert(7, MidiCcAction::VolumeSwell);
        // Top-row Stompbox Toggles
        cc.insert(20, MidiCcAction::Boost);
        cc.insert(21, MidiCcAction::MarkEq);
        cc.insert(22, MidiCcAction::Doubler);
        cc.insert(23, MidiCcAction::Chorus);
        cc.insert(24, MidiCcAction::Delay);
        cc.insert(25, MidiCcAction::Reverb);
        cc.insert(26, MidiCcAction::RoomThump);
        cc.insert(28, MidiCcAction::Harmonizer);
        cc.insert(29, MidiCcAction::Phaser);
        cc.insert(30, MidiCcAction::Tremolo);
        cc.insert(33, MidiCcAction::Compressor);
        // Stage / Rack controls
        cc.insert(31, MidiCcAction::PrevSong);
        cc.insert(32, MidiCcAction::NextSong);
        cc.insert(64, MidiCcAction::TapTempo);
        cc.insert(65, MidiCcAction::Tuner);

        Self {
            version: 1,
            midi_channel: None,
            toggle_threshold: 64,
            invert_wah: false,
            invert_swell: false,
            program_channels,
            cc,
        }
    }
}

impl MidiMap {
    /// Strict validation for HTTP API / user imports — rejects out-of-range MIDI numbers
    /// and unknown channel names with actionable error messages.
    pub fn validate(&self) -> Result<(), String> {
        if let Some(ch) = self.midi_channel
            && !(1..=16).contains(&ch)
        {
            return Err(format!(
                "Invalid midi_channel {ch}: must be null (Omni) or 1..=16"
            ));
        }
        if !(1..=127).contains(&self.toggle_threshold) {
            return Err(format!(
                "Invalid toggle_threshold {}: must be 1..=127",
                self.toggle_threshold
            ));
        }
        for &cc_num in self.cc.keys() {
            if cc_num > 127 {
                return Err(format!(
                    "Invalid CC number {cc_num}: MIDI CC numbers must be 0..=127"
                ));
            }
        }
        for (&pc_num, ch_name) in &self.program_channels {
            if pc_num > 127 {
                return Err(format!(
                    "Invalid Program Change number {pc_num}: MIDI PC numbers must be 0..=127"
                ));
            }
            if parse_channel_name(ch_name).is_none() {
                return Err(format!(
                    "Unknown channel '{ch_name}' for PC {pc_num}: expected acoustic, clean, crunch, rhythm, or lead"
                ));
            }
        }
        Ok(())
    }

    /// Tolerant normalization for disk loading: drops out-of-range keys and clamps scalars.
    pub fn sanitize(&mut self) {
        if self.version == 0 {
            self.version = 1;
        }
        if let Some(ch) = self.midi_channel
            && !(1..=16).contains(&ch)
        {
            self.midi_channel = None;
        }
        self.toggle_threshold = self.toggle_threshold.clamp(1, 127);
        self.cc.retain(|&cc, _| cc <= 127);
        self.program_channels.retain(|&pc, name| {
            if pc > 127 {
                return false;
            }
            if let Some(ch) = parse_channel_name(name) {
                *name = channel_name(ch).to_string();
                true
            } else {
                false
            }
        });
    }

    /// Compile into a fixed-size, zero-allocation real-time lookup table.
    pub fn compile(&self) -> CompiledMidiMap {
        let mut cc = [None; 128];
        for (&num, &action) in &self.cc {
            if num <= 127 {
                cc[num as usize] = Some(action);
            }
        }

        let mut pc_channel = [None; 128];
        for (&num, name) in &self.program_channels {
            if num <= 127
                && let Some(ch) = parse_channel_name(name)
            {
                pc_channel[num as usize] = Some(ch);
            }
        }

        let midi_channel_zero_based = self
            .midi_channel
            .filter(|ch| (1..=16).contains(ch))
            .map(|ch| ch - 1);

        CompiledMidiMap {
            cc,
            pc_channel,
            midi_channel_zero_based,
            toggle_threshold: self.toggle_threshold.clamp(1, 127),
            invert_wah: self.invert_wah,
            invert_swell: self.invert_swell,
        }
    }

    /// Load and sanitize `midi_map.json` from `path`, falling back cleanly to [`MidiMap::default()`]
    /// if the file does not exist or cannot be parsed (preserving a `.corrupt.bak` copy on parse error).
    pub fn load_or_default(path: &Path) -> Self {
        if let Ok(txt) = std::fs::read_to_string(path) {
            match serde_json::from_str::<Self>(&txt) {
                Ok(mut parsed) => {
                    parsed.sanitize();
                    return parsed;
                }
                Err(err) => {
                    backup_corrupt_json(path, "MIDI map", &err);
                }
            }
        }
        Self::default()
    }

    /// Atomically persist `midi_map.json` to disk (power-loss safe unique temp + fsync + rename).
    pub fn save_atomic(&self, path: &Path) -> Result<(), String> {
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("Failed serializing MIDI map: {e}"))?;
        atomic_write_bytes(path, json.as_bytes())
    }
}

/// Real-time-safe, fixed-size O(1) lookup table compiled from [`MidiMap`].
///
/// Implements `Copy` with zero heap pointers so both the VST3/CLAP audio thread
/// and the `obsidian-rack` MIDI callback can dispatch events with zero allocations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompiledMidiMap {
    pub cc: [Option<MidiCcAction>; 128],
    pub pc_channel: [Option<AmpChannel>; 128],
    /// `None` = Omni (accept all 16 channels); `Some(0..=15)` = 0-based MIDI channel filter.
    pub midi_channel_zero_based: Option<u8>,
    pub toggle_threshold: u8,
    pub invert_wah: bool,
    pub invert_swell: bool,
}

impl Default for CompiledMidiMap {
    fn default() -> Self {
        MidiMap::default().compile()
    }
}

impl CompiledMidiMap {
    /// Returns `true` if a message on 0-based MIDI `channel` (`0..=15`) should be processed.
    #[inline(always)]
    pub const fn accepts_channel(&self, channel_zero_based: u8) -> bool {
        match self.midi_channel_zero_based {
            None => true,
            Some(ch) => ch == (channel_zero_based & 0x0F),
        }
    }

    /// O(1) lookup of the action bound to MIDI CC `cc` (`0..=127`).
    #[inline(always)]
    pub const fn cc_action(&self, cc: u8) -> Option<MidiCcAction> {
        if cc < 128 {
            self.cc[cc as usize]
        } else {
            None
        }
    }

    /// O(1) lookup of the amp channel bound to Program Change `program` (`0..=127`) in Preset Mode.
    #[inline(always)]
    pub const fn program_channel(&self, program: u8) -> Option<AmpChannel> {
        if program < 128 {
            self.pc_channel[program as usize]
        } else {
            None
        }
    }

    /// Evaluate a toggle threshold against a raw 7-bit MIDI CC value (`0..=127`).
    #[inline(always)]
    pub const fn is_toggle_on_u7(&self, value_u7: u8) -> bool {
        (value_u7 & 0x7F) >= self.toggle_threshold
    }

    /// Evaluate a toggle threshold against a normalized `0.0..=1.0` CC value (VST3/CLAP).
    #[inline(always)]
    pub fn is_toggle_on_norm(&self, value_norm: f32) -> bool {
        let v7 = (value_norm.clamp(0.0, 1.0) * 127.0).round() as u8;
        v7 >= self.toggle_threshold
    }

    /// Apply optional polarity inversion to a normalized `0.0..=1.0` Wah expression value.
    #[inline(always)]
    pub fn map_wah_norm(&self, value_norm: f32) -> f32 {
        let v = if value_norm.is_finite() {
            value_norm.clamp(0.0, 1.0)
        } else {
            0.0
        };
        if self.invert_wah { 1.0 - v } else { v }
    }

    /// Apply optional polarity inversion to a normalized `0.0..=1.0` Volume Swell expression value.
    #[inline(always)]
    pub fn map_swell_norm(&self, value_norm: f32) -> f32 {
        let v = if value_norm.is_finite() {
            value_norm.clamp(0.0, 1.0)
        } else {
            0.0
        };
        if self.invert_swell { 1.0 - v } else { v }
    }
}

/// Parse a human-readable amp channel string (case-insensitive) into [`AmpChannel`].
pub fn parse_channel_name(name: &str) -> Option<AmpChannel> {
    match name.trim().to_ascii_lowercase().as_str() {
        "acoustic" => Some(AmpChannel::Acoustic),
        "clean" => Some(AmpChannel::Clean),
        "crunch" => Some(AmpChannel::Crunch),
        "rhythm" => Some(AmpChannel::Rhythm),
        "lead" => Some(AmpChannel::Lead),
        _ => None,
    }
}

/// Canonical lowercase JSON name for an [`AmpChannel`].
pub const fn channel_name(ch: AmpChannel) -> &'static str {
    match ch {
        AmpChannel::Acoustic => "acoustic",
        AmpChannel::Clean => "clean",
        AmpChannel::Crunch => "crunch",
        AmpChannel::Rhythm => "rhythm",
        AmpChannel::Lead => "lead",
    }
}

/// Scene index expected by the plugin GUI's `SharedTelemetry::pending_midi_scene`
/// (`0` = Acoustic, `1` = Clean, `2` = Crunch, `3` = Rhythm, `4` = Lead).
pub const fn channel_plugin_scene_index(ch: AmpChannel) -> i32 {
    match ch {
        AmpChannel::Acoustic => 0,
        AmpChannel::Clean => 1,
        AmpChannel::Crunch => 2,
        AmpChannel::Rhythm => 3,
        AmpChannel::Lead => 4,
    }
}

/// Default Obsidian-7 config directory:
/// 1. `$OBSIDIAN7_CONFIG_DIR` (if non-empty)
/// 2. Windows: `%APPDATA%\obsidian-7`, then `%USERPROFILE%\.config\obsidian-7`
/// 3. Unix: `$XDG_CONFIG_HOME/obsidian-7`, then `$HOME/.config/obsidian-7`
pub fn default_config_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("OBSIDIAN7_CONFIG_DIR")
        && !dir.trim().is_empty()
    {
        return PathBuf::from(dir);
    }
    #[cfg(target_os = "windows")]
    {
        if let Ok(appdata) = std::env::var("APPDATA")
            && !appdata.trim().is_empty()
        {
            return PathBuf::from(appdata).join("obsidian-7");
        }
        if let Ok(profile) = std::env::var("USERPROFILE")
            && !profile.trim().is_empty()
        {
            return PathBuf::from(profile).join(".config").join("obsidian-7");
        }
    }
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
        && !xdg.trim().is_empty()
    {
        return PathBuf::from(xdg).join("obsidian-7");
    }
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home).join(".config").join("obsidian-7")
}

/// Default `midi_map.json` path (honoring `$OBSIDIAN_MIDI_MAP` override if set).
pub fn default_midi_map_path() -> PathBuf {
    if let Ok(path) = std::env::var("OBSIDIAN_MIDI_MAP")
        && !path.trim().is_empty()
    {
        return PathBuf::from(path);
    }
    default_config_dir().join("midi_map.json")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preset::ObsidianPreset;

    #[test]
    fn default_fcb1010_roundtrip_and_compilation() {
        let map = MidiMap::default();
        assert!(map.validate().is_ok());

        let json = serde_json::to_string_pretty(&map).expect("serialize default MidiMap");
        let parsed: MidiMap = serde_json::from_str(&json).expect("deserialize default MidiMap");
        assert_eq!(map, parsed);

        let compiled = parsed.compile();
        assert_eq!(compiled.midi_channel_zero_based, None);
        assert!(compiled.accepts_channel(0));
        assert!(compiled.accepts_channel(15));
        assert_eq!(compiled.toggle_threshold, 64);
        assert!(!compiled.invert_wah);
        assert!(!compiled.invert_swell);

        // Default FCB1010 CC table
        assert_eq!(compiled.cc_action(4), Some(MidiCcAction::Wah));
        assert_eq!(compiled.cc_action(11), Some(MidiCcAction::Wah));
        assert_eq!(compiled.cc_action(27), Some(MidiCcAction::Wah));
        assert_eq!(compiled.cc_action(7), Some(MidiCcAction::VolumeSwell));
        assert_eq!(compiled.cc_action(20), Some(MidiCcAction::Boost));
        assert_eq!(compiled.cc_action(21), Some(MidiCcAction::MarkEq));
        assert_eq!(compiled.cc_action(22), Some(MidiCcAction::Doubler));
        assert_eq!(compiled.cc_action(23), Some(MidiCcAction::Chorus));
        assert_eq!(compiled.cc_action(24), Some(MidiCcAction::Delay));
        assert_eq!(compiled.cc_action(25), Some(MidiCcAction::Reverb));
        assert_eq!(compiled.cc_action(26), Some(MidiCcAction::RoomThump));
        assert_eq!(compiled.cc_action(28), Some(MidiCcAction::Harmonizer));
        assert_eq!(compiled.cc_action(29), Some(MidiCcAction::Phaser));
        assert_eq!(compiled.cc_action(30), Some(MidiCcAction::Tremolo));
        assert_eq!(compiled.cc_action(31), Some(MidiCcAction::PrevSong));
        assert_eq!(compiled.cc_action(32), Some(MidiCcAction::NextSong));
        assert_eq!(compiled.cc_action(33), Some(MidiCcAction::Compressor));
        assert_eq!(compiled.cc_action(64), Some(MidiCcAction::TapTempo));
        assert_eq!(compiled.cc_action(65), Some(MidiCcAction::Tuner));
        assert_eq!(compiled.cc_action(99), None);

        // Default PC 0..4 channel mapping
        assert_eq!(compiled.program_channel(0), Some(AmpChannel::Acoustic));
        assert_eq!(compiled.program_channel(1), Some(AmpChannel::Clean));
        assert_eq!(compiled.program_channel(2), Some(AmpChannel::Crunch));
        assert_eq!(compiled.program_channel(3), Some(AmpChannel::Rhythm));
        assert_eq!(compiled.program_channel(4), Some(AmpChannel::Lead));
        assert_eq!(compiled.program_channel(5), None);

        // Plugin scene index mapping matches editor.rs (`0..=4`)
        assert_eq!(channel_plugin_scene_index(AmpChannel::Acoustic), 0);
        assert_eq!(channel_plugin_scene_index(AmpChannel::Clean), 1);
        assert_eq!(channel_plugin_scene_index(AmpChannel::Crunch), 2);
        assert_eq!(channel_plugin_scene_index(AmpChannel::Rhythm), 3);
        assert_eq!(channel_plugin_scene_index(AmpChannel::Lead), 4);
    }

    #[test]
    fn custom_json_map_channel_filter_threshold_and_inversion() {
        let json = r#"{
            "version": 1,
            "midi_channel": 3,
            "toggle_threshold": 100,
            "invert_wah": true,
            "invert_swell": true,
            "program_channels": {
                "10": "rhythm",
                "11": "Lead"
            },
            "cc": {
                "1": "wah",
                "2": "volume_swell",
                "50": "boost",
                "51": "tuner",
                "52": "tap_tempo"
            }
        }"#;

        let mut map: MidiMap = serde_json::from_str(json).expect("parse custom midi map");
        assert!(map.validate().is_ok());
        map.sanitize();
        assert_eq!(map.program_channels.get(&11).map(String::as_str), Some("lead"));

        let compiled = map.compile();
        // 1-based channel 3 => 0-based channel 2
        assert_eq!(compiled.midi_channel_zero_based, Some(2));
        assert!(!compiled.accepts_channel(0));
        assert!(compiled.accepts_channel(2));
        assert!(!compiled.accepts_channel(3));

        // Custom toggle threshold
        assert!(!compiled.is_toggle_on_u7(99));
        assert!(compiled.is_toggle_on_u7(100));
        assert!(!compiled.is_toggle_on_norm(99.0 / 127.0));
        assert!(compiled.is_toggle_on_norm(100.0 / 127.0));

        // Polarity inversion
        assert!((compiled.map_wah_norm(0.25) - 0.75).abs() < 1e-6);
        assert!((compiled.map_swell_norm(0.0) - 1.0).abs() < 1e-6);

        // Remapped CCs & PCs (old defaults are gone)
        assert_eq!(compiled.cc_action(1), Some(MidiCcAction::Wah));
        assert_eq!(compiled.cc_action(2), Some(MidiCcAction::VolumeSwell));
        assert_eq!(compiled.cc_action(50), Some(MidiCcAction::Boost));
        assert_eq!(compiled.cc_action(51), Some(MidiCcAction::Tuner));
        assert_eq!(compiled.cc_action(52), Some(MidiCcAction::TapTempo));
        assert_eq!(compiled.cc_action(20), None);
        assert_eq!(compiled.program_channel(10), Some(AmpChannel::Rhythm));
        assert_eq!(compiled.program_channel(11), Some(AmpChannel::Lead));
        assert_eq!(compiled.program_channel(0), None);
    }

    #[test]
    fn validation_and_sanitization_handle_invalid_values_and_stay_independent_of_presets() {
        let mut bad = MidiMap {
            midi_channel: Some(0),
            ..Default::default()
        };
        assert!(bad.validate().is_err());

        bad.midi_channel = Some(17);
        assert!(bad.validate().is_err());

        bad.midi_channel = Some(1);
        bad.toggle_threshold = 0;
        assert!(bad.validate().is_err());

        bad.toggle_threshold = 128;
        assert!(bad.validate().is_err());

        bad.toggle_threshold = 64;
        bad.cc.insert(200, MidiCcAction::Boost);
        assert!(bad.validate().is_err());

        bad.cc.remove(&200);
        bad.program_channels.insert(128, "lead".to_string());
        assert!(bad.validate().is_err());

        bad.program_channels.remove(&128);
        bad.program_channels.insert(9, "djent_ultra".to_string());
        assert!(bad.validate().is_err());

        // Sanitize recovers invalid disk files gracefully without panicking
        let mut dirty = MidiMap {
            version: 0,
            midi_channel: Some(99),
            toggle_threshold: 250,
            invert_wah: false,
            invert_swell: false,
            program_channels: BTreeMap::from([
                (0, "RHYTHM".to_string()),
                (128, "lead".to_string()),
                (5, "invalid".to_string()),
            ]),
            cc: BTreeMap::from([(20, MidiCcAction::Boost), (140, MidiCcAction::Delay)]),
        };
        dirty.sanitize();
        assert_eq!(dirty.version, 1);
        assert_eq!(dirty.midi_channel, None);
        assert_eq!(dirty.toggle_threshold, 127);
        assert_eq!(dirty.cc.len(), 1);
        assert_eq!(dirty.program_channels.len(), 1);
        assert_eq!(dirty.program_channels.get(&0).map(String::as_str), Some("rhythm"));
        assert!(dirty.validate().is_ok());

        // Confirm ObsidianPreset JSON contains no MIDI map fields (strict independence)
        let preset_json = serde_json::to_value(ObsidianPreset::default()).unwrap();
        let obj = preset_json.as_object().unwrap();
        assert!(!obj.contains_key("midi_map"));
        assert!(!obj.contains_key("midi_channel"));
        assert!(!obj.contains_key("program_channels"));
        assert!(!obj.contains_key("toggle_threshold"));
    }

    #[test]
    fn disk_load_or_default_and_save_atomic() {
        let dir = std::env::temp_dir().join("obsidian7_midi_map_io_test");
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("midi_map.json");

        // Missing file returns default
        assert_eq!(MidiMap::load_or_default(&path), MidiMap::default());

        // Save custom map & reload
        let mut custom = MidiMap {
            midi_channel: Some(7),
            invert_wah: true,
            ..Default::default()
        };
        custom.cc.insert(80, MidiCcAction::Tuner);
        custom.save_atomic(&path).expect("save midi_map.json");

        let loaded = MidiMap::load_or_default(&path);
        assert_eq!(loaded, custom);

        // Corrupt JSON falls back cleanly to default and preserves a .corrupt.bak copy
        std::fs::write(&path, b"{ not valid json").unwrap();
        assert_eq!(MidiMap::load_or_default(&path), MidiMap::default());
        let mut bak_os = path.as_os_str().to_os_string();
        bak_os.push(".corrupt.bak");
        let bak_path = PathBuf::from(bak_os);
        assert!(bak_path.is_file(), "expected .corrupt.bak backup on corrupt MIDI map");
        assert_eq!(std::fs::read(&bak_path).unwrap(), b"{ not valid json");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
