//! Live Song Mode, Setlist -> Song -> 4 Scenes data model, atomic disk persistence,
//! and real-time Tap Tempo tracker for **Obsidian-7 Rack**.
//!
//! Designed around touring workflows (FCB1010 Bank×4 + paper floor cheat sheet, or
//! compact 4-button MIDI controllers):
//! - Each **Song** stores song-wide globals (`bpm`, `harm_key`, `harm_scale`, `drop_semitones`)
//!   plus **4 Scenes** (`1..4`) for 0 ms glitch-free switching with full Delay/Reverb Trails.
//! - Switching scenes inside the same song preserves any live **Tap Tempo** BPM override
//!   and always preserves soundcheck FOH/IEM trims, mutes, and Mix Cut / Room Thump routing.

use crate::rack::state::RackParams;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SceneSlot {
    pub name: String,
    pub params: RackParams,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SongEntry {
    pub id: String,
    pub name: String,
    pub bpm: f32,
    pub harm_key: i32,
    pub harm_scale: String,
    pub drop_semitones: i32,
    pub scenes: [SceneSlot; 4],
}

impl SongEntry {
    pub fn clamp_globals(&mut self) {
        self.bpm = self.bpm.clamp(40.0, 260.0);
        self.harm_key = self.harm_key.clamp(0, 11);
        self.drop_semitones = self.drop_semitones.clamp(-12, 12);
        for sc in &mut self.scenes {
            sc.params.clamp_all();
        }
    }

    /// Build a new song with 4 practical starter scenes (Rhythm, Lead, Clean, Acoustic)
    /// locked to the song's BPM, Harmonizer key/scale, and Drop-Tune offset.
    pub fn new_template(
        id: String,
        name: String,
        bpm: f32,
        harm_key: i32,
        harm_scale: &str,
        drop_semitones: i32,
    ) -> Self {
        let mut s1 = RackParams::default();
        s1.apply_channel_defaults("rhythm");
        s1.bpm = bpm;
        s1.harm_key = harm_key;
        s1.harm_scale = harm_scale.to_string();
        s1.drop_semitones = drop_semitones;
        s1.delay_sync = "1/8d".to_string();

        let mut s2 = RackParams::default();
        s2.apply_channel_defaults("lead");
        s2.bpm = bpm;
        s2.harm_key = harm_key;
        s2.harm_scale = harm_scale.to_string();
        s2.drop_semitones = drop_semitones;
        s2.delay_enabled = true;
        s2.delay_sync = "1/4".to_string();

        let mut s3 = RackParams::default();
        s3.apply_channel_defaults("clean");
        s3.bpm = bpm;
        s3.harm_key = harm_key;
        s3.harm_scale = harm_scale.to_string();
        s3.drop_semitones = drop_semitones;
        s3.delay_enabled = true;
        s3.delay_sync = "1/8d".to_string();
        s3.reverb_shimmer = 0.22;

        let mut s4 = RackParams::default();
        s4.apply_channel_defaults("acoustic");
        s4.bpm = bpm;
        s4.harm_key = harm_key;
        s4.harm_scale = harm_scale.to_string();
        s4.drop_semitones = drop_semitones;
        s4.delay_sync = "1/4".to_string();

        let mut song = Self {
            id,
            name,
            bpm,
            harm_key,
            harm_scale: harm_scale.to_string(),
            drop_semitones,
            scenes: [
                SceneSlot {
                    name: "RHYTHM".to_string(),
                    params: s1,
                },
                SceneSlot {
                    name: "LEAD".to_string(),
                    params: s2,
                },
                SceneSlot {
                    name: "CLEAN".to_string(),
                    params: s3,
                },
                SceneSlot {
                    name: "ACOUSTIC".to_string(),
                    params: s4,
                },
            ],
        };
        song.clamp_globals();
        song
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SetlistState {
    pub song_mode_enabled: bool,
    /// `"bank4"` (FCB1010 Bank×4: PC 0..3 = Song 01, PC 4..7 = Song 02, ..., up to 32 songs)
    /// or `"scenes4"` (Compact 4-button controller: PC 0..3 = Scenes 1..4 of current song, CC 31/32 = Prev/Next Song).
    pub midi_pc_mode: String,
    pub active_song_idx: usize,
    pub active_scene_idx: usize,
    pub songs: Vec<SongEntry>,
}

impl Default for SetlistState {
    fn default() -> Self {
        Self::factory_default()
    }
}

impl SetlistState {
    pub fn factory_default() -> Self {
        // Song 01: Destruction (142 BPM, D Natural Minor, Standard 7-string)
        let mut song1 = SongEntry::new_template(
            "song_01".to_string(),
            "Destruction".to_string(),
            142.0,
            2, // D
            "nat_min",
            0,
        );
        song1.scenes[1].name = "LEAD +3rd".to_string();
        song1.scenes[1].params.harm_interval = "third_up".to_string();
        song1.scenes[1].params.delay_sync = "1/8d".to_string();
        song1.scenes[2].name = "CLEAN SHIM".to_string();
        song1.scenes[2].params.reverb_shimmer = 0.28;

        // Song 02: Drop-A Crusher (118 BPM, A Natural Minor, Drop -2 st)
        let mut song2 = SongEntry::new_template(
            "song_02".to_string(),
            "Drop-A Crusher".to_string(),
            118.0,
            9, // A
            "nat_min",
            -2,
        );
        song2.scenes[0].name = "DROP-A WALL".to_string();
        song2.scenes[0].params.boost_mode = "grind33".to_string();
        song2.scenes[0].params.dual_amp_enabled = true;
        song2.scenes[0].params.apply_mark_eq_preset("v_scoop");
        song2.scenes[1].name = "SOLO".to_string();
        song2.scenes[2].name = "CLEAN PAN".to_string();
        song2.scenes[2].params.chorus_enabled = false;
        song2.scenes[2].params.trem_enabled = true;
        song2.scenes[2].params.trem_rate_hz = 2.2;
        song2.scenes[2].params.trem_depth = 0.72;
        song2.scenes[2].params.trem_stereo = 1.0;
        song2.scenes[3].name = "PHASER CLN".to_string();
        song2.scenes[3].params.apply_channel_defaults("clean");
        song2.scenes[3].params.drop_semitones = -2;
        song2.scenes[3].params.bpm = 118.0;
        song2.scenes[3].params.harm_key = 9;
        song2.scenes[3].params.chorus_enabled = false;
        song2.scenes[3].params.phaser_enabled = true;

        // Song 03: Atmospheric Ballad (86 BPM, E Natural Minor, Standard)
        let mut song3 = SongEntry::new_template(
            "song_03".to_string(),
            "Atmospheric Ballad".to_string(),
            86.0,
            4, // E
            "nat_min",
            0,
        );
        // Put Acoustic as Scene 1, Clean Shimmer as Scene 2, Big Rhythm as Scene 3, Singing Lead as Scene 4
        let ac = song3.scenes[3].params.clone();
        let cl = song3.scenes[2].params.clone();
        let rh = song3.scenes[0].params.clone();
        let ld = song3.scenes[1].params.clone();
        song3.scenes[0] = SceneSlot {
            name: "ACOUSTIC".to_string(),
            params: ac,
        };
        song3.scenes[1] = SceneSlot {
            name: "CLEAN SHIM".to_string(),
            params: cl,
        };
        song3.scenes[2] = SceneSlot {
            name: "BIG RHYTHM".to_string(),
            params: rh,
        };
        song3.scenes[3] = SceneSlot {
            name: "SINGING LD".to_string(),
            params: ld,
        };

        Self {
            song_mode_enabled: true,
            midi_pc_mode: "bank4".to_string(),
            active_song_idx: 0,
            active_scene_idx: 0,
            songs: vec![song1, song2, song3],
        }
    }

    pub fn sanitize(&mut self) {
        if self.songs.is_empty() {
            *self = Self::factory_default();
        }
        if self.midi_pc_mode != "scenes4" {
            self.midi_pc_mode = "bank4".to_string();
        }
        if self.active_song_idx >= self.songs.len() {
            self.active_song_idx = self.songs.len().saturating_sub(1);
        }
        if self.active_scene_idx >= 4 {
            self.active_scene_idx = 0;
        }
        for s in &mut self.songs {
            s.clamp_globals();
        }
    }

    /// Resolve an incoming MIDI Program Change (`0..=127`) into `(song_idx, scene_idx)`.
    pub fn resolve_midi_pc(&self, program: u8) -> Option<(usize, usize)> {
        if self.songs.is_empty() {
            return None;
        }
        if self.midi_pc_mode == "scenes4" {
            let scene_idx = (program % 4) as usize;
            Some((self.active_song_idx.min(self.songs.len() - 1), scene_idx))
        } else {
            let song_idx = (program / 4) as usize;
            let scene_idx = (program % 4) as usize;
            if song_idx < self.songs.len() {
                Some((song_idx, scene_idx))
            } else {
                // Out-of-range bank clamps cleanly to the last song's matching scene
                Some((self.songs.len() - 1, scene_idx))
            }
        }
    }
}

/// Real-time Tap Tempo tracker (averages the last 2–4 taps; resets if idle > 2.2 s).
#[derive(Debug, Default)]
pub struct TapTempoTracker {
    taps: Vec<Instant>,
}

impl TapTempoTracker {
    pub fn new() -> Self {
        Self {
            taps: Vec::with_capacity(6),
        }
    }

    pub fn tap_now(&mut self) -> Option<f32> {
        self.tap_at(Instant::now())
    }

    pub fn tap_at(&mut self, now: Instant) -> Option<f32> {
        if let Some(&last) = self.taps.last() {
            let gap = now.saturating_duration_since(last);
            if gap > Duration::from_millis(2200) {
                self.taps.clear();
            } else if gap < Duration::from_millis(180) {
                // Debounce accidental double-bounce (< 180 ms -> > 333 BPM)
                return None;
            }
        }
        self.taps.push(now);
        if self.taps.len() > 5 {
            self.taps.remove(0);
        }
        if self.taps.len() < 2 {
            return None;
        }
        let mut sum_s = 0.0_f64;
        for pair in self.taps.windows(2) {
            sum_s += pair[1].saturating_duration_since(pair[0]).as_secs_f64();
        }
        let avg_s = sum_s / (self.taps.len() - 1) as f64;
        if avg_s <= 1e-4 {
            return None;
        }
        let raw_bpm = (60.0 / avg_s) as f32;
        // Round to nearest 0.5 BPM for clean display while staying rock-solid
        let rounded = (raw_bpm.clamp(40.0, 260.0) * 2.0).round() * 0.5;
        Some(rounded)
    }

    pub fn reset(&mut self) {
        self.taps.clear();
    }
}

pub fn load_setlist_disk(path: &Path) -> SetlistState {
    if let Ok(txt) = std::fs::read_to_string(path) {
        if let Ok(mut sl) = serde_json::from_str::<SetlistState>(&txt) {
            sl.sanitize();
            return sl;
        }
    }
    SetlistState::factory_default()
}

pub fn save_setlist_disk(path: &Path, sl: &SetlistState) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("Failed creating dir: {e}"))?;
    }
    let json = serde_json::to_string_pretty(sl).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, json.as_bytes()).map_err(|e| format!("Failed writing setlist tmp: {e}"))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("Failed atomic rename: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::delay::DelaySubdivision;

    #[test]
    fn delay_subdivisions_match_bpm_math() {
        assert!((DelaySubdivision::Quarter.delay_ms(120.0, 380.0) - 500.0).abs() < 1e-3);
        assert!((DelaySubdivision::DottedEighth.delay_ms(120.0, 380.0) - 375.0).abs() < 1e-3);
        assert!((DelaySubdivision::Eighth.delay_ms(120.0, 380.0) - 250.0).abs() < 1e-3);
        assert!((DelaySubdivision::QuarterTriplet.delay_ms(120.0, 380.0) - 333.333).abs() < 0.1);
        assert!((DelaySubdivision::Free.delay_ms(142.0, 412.0) - 412.0).abs() < 1e-3);
    }

    #[test]
    fn tap_tempo_averages_and_resets_after_pause() {
        let mut tracker = TapTempoTracker::new();
        let t0 = Instant::now();
        assert!(tracker.tap_at(t0).is_none());
        let b1 = tracker.tap_at(t0 + Duration::from_millis(500)).unwrap();
        assert!((b1 - 120.0).abs() < 0.6);
        let b2 = tracker.tap_at(t0 + Duration::from_millis(1000)).unwrap();
        assert!((b2 - 120.0).abs() < 0.6);
        // After a 3 second gap, tracker resets cleanly
        assert!(tracker.tap_at(t0 + Duration::from_millis(4000)).is_none());
        let b3 = tracker.tap_at(t0 + Duration::from_millis(4400)).unwrap();
        assert!((b3 - 150.0).abs() < 0.6);
    }

    #[test]
    fn setlist_midi_pc_bank4_and_scenes4_mapping() {
        let mut sl = SetlistState::factory_default(); // 3 songs
        sl.midi_pc_mode = "bank4".to_string();
        assert_eq!(sl.resolve_midi_pc(0), Some((0, 0)));
        assert_eq!(sl.resolve_midi_pc(3), Some((0, 3)));
        assert_eq!(sl.resolve_midi_pc(4), Some((1, 0)));
        assert_eq!(sl.resolve_midi_pc(10), Some((2, 2)));
        // Out of range clamps safely to last song
        assert_eq!(sl.resolve_midi_pc(17), Some((2, 1)));

        sl.midi_pc_mode = "scenes4".to_string();
        sl.active_song_idx = 1;
        assert_eq!(sl.resolve_midi_pc(0), Some((1, 0)));
        assert_eq!(sl.resolve_midi_pc(2), Some((1, 2)));
        assert_eq!(sl.resolve_midi_pc(5), Some((1, 1)));
    }
}
