//! Live Song Mode, Setlist -> Song -> 1..10 Scenes data model, atomic disk persistence,
//! and real-time Tap Tempo tracker for **Obsidian-7 Rack**.
//!
//! Designed around live touring workflows:
//! - Each **Song** stores song-wide globals (`bpm`, `harm_key`, `harm_scale`)
//!   plus **1 to 10 Scenes** (`PC 0..N-1` per song) for 0 ms glitch-free switching with full
//!   Delay/Reverb Trails, and Prev/Next Song navigation (MIDI CCs or PWA `◀ / ▶`).
//! - Switching scenes inside the same song preserves any live **Tap Tempo** BPM override
//!   and always preserves soundcheck FOH/IEM trims, mutes, and Mix Cut / Room Thump routing.

use crate::midi_map::backup_corrupt_json;
use crate::rack::state::{RackParams, atomic_write_file};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::{Duration, Instant};

pub const MAX_SCENES_PER_SONG: usize = 10;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SceneSlot {
    pub name: String,
    pub params: RackParams,
}

fn default_backing_level_db() -> f32 {
    -6.0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SongEntry {
    pub id: String,
    pub name: String,
    pub bpm: f32,
    pub harm_key: i32,
    pub harm_scale: String,
    pub scenes: Vec<SceneSlot>,
    #[serde(default)]
    pub backing_track: Option<String>,
    #[serde(default = "default_backing_level_db")]
    pub backing_level_db: f32,
    #[serde(default)]
    pub backing_sync_click: bool,
}

impl SongEntry {
    pub fn clamp_globals(&mut self) {
        self.bpm = if self.bpm.is_finite() {
            self.bpm.clamp(40.0, 260.0)
        } else {
            120.0
        };
        self.harm_key = self.harm_key.clamp(0, 11);
        if self.scenes.is_empty() {
            let mut p = RackParams::default();
            p.apply_channel_defaults("rhythm");
            p.bpm = self.bpm;
            p.harm_key = self.harm_key;
            p.harm_scale = self.harm_scale.clone();
            self.scenes.push(SceneSlot {
                name: "RHYTHM".to_string(),
                params: p,
            });
        } else if self.scenes.len() > MAX_SCENES_PER_SONG {
            self.scenes.truncate(MAX_SCENES_PER_SONG);
        }
        for sc in &mut self.scenes {
            sc.params.clamp_all();
        }
        self.backing_level_db = if self.backing_level_db.is_finite() {
            self.backing_level_db.clamp(-24.0, 6.0)
        } else {
            default_backing_level_db()
        };
    }

    /// Build a new song with 4 practical starter scenes (Rhythm, Lead, Clean, Acoustic)
    /// locked to the song's BPM and Harmonizer key/scale.
    pub fn new_template(
        id: String,
        name: String,
        bpm: f32,
        harm_key: i32,
        harm_scale: &str,
    ) -> Self {
        let mut s1 = RackParams::default();
        s1.apply_channel_defaults("rhythm");
        s1.bpm = bpm;
        s1.harm_key = harm_key;
        s1.harm_scale = harm_scale.to_string();
        s1.delay_sync = "1/8d".to_string();

        let mut s2 = RackParams::default();
        s2.apply_channel_defaults("lead");
        s2.bpm = bpm;
        s2.harm_key = harm_key;
        s2.harm_scale = harm_scale.to_string();
        s2.delay_enabled = true;
        s2.delay_sync = "1/4".to_string();

        let mut s3 = RackParams::default();
        s3.apply_channel_defaults("clean");
        s3.bpm = bpm;
        s3.harm_key = harm_key;
        s3.harm_scale = harm_scale.to_string();
        s3.delay_enabled = true;
        s3.delay_sync = "1/8d".to_string();
        s3.reverb_shimmer = 0.22;

        let mut s4 = RackParams::default();
        s4.apply_channel_defaults("acoustic");
        s4.bpm = bpm;
        s4.harm_key = harm_key;
        s4.harm_scale = harm_scale.to_string();
        s4.delay_sync = "1/4".to_string();

        let mut song = Self {
            id,
            name,
            bpm,
            harm_key,
            harm_scale: harm_scale.to_string(),
            scenes: vec![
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
            backing_track: None,
            backing_level_db: default_backing_level_db(),
            backing_sync_click: false,
        };
        song.clamp_globals();
        song
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SetlistState {
    pub song_mode_enabled: bool,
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
        // Song 01: Song 1 (142 BPM, D Natural Minor)
        let mut song1 = SongEntry::new_template(
            "song_01".to_string(),
            "Song 1".to_string(),
            142.0,
            2, // D
            "nat_min",
        );
        song1.scenes[1].name = "LEAD +3rd".to_string();
        song1.scenes[1].params.harm_interval = "third_up".to_string();
        song1.scenes[1].params.delay_sync = "1/8d".to_string();
        song1.scenes[2].name = "CLEAN SHIM".to_string();
        song1.scenes[2].params.reverb_shimmer = 0.28;

        // Song 02: Drop-A Crusher (118 BPM, A Natural Minor)
        let mut song2 = SongEntry::new_template(
            "song_02".to_string(),
            "Drop-A Crusher".to_string(),
            118.0,
            9, // A
            "nat_min",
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
        song2.scenes[3].params.bpm = 118.0;
        song2.scenes[3].params.harm_key = 9;
        song2.scenes[3].params.chorus_enabled = false;
        song2.scenes[3].params.phaser_enabled = true;

        // Song 03: Atmospheric Ballad (86 BPM, E Natural Minor)
        let mut song3 = SongEntry::new_template(
            "song_03".to_string(),
            "Atmospheric Ballad".to_string(),
            86.0,
            4, // E
            "nat_min",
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
            active_song_idx: 0,
            active_scene_idx: 0,
            songs: vec![song1, song2, song3],
        }
    }

    pub fn sanitize(&mut self) {
        if self.songs.is_empty() {
            *self = Self::factory_default();
        }
        for s in &mut self.songs {
            s.clamp_globals();
        }
        if self.active_song_idx >= self.songs.len() {
            self.active_song_idx = self.songs.len().saturating_sub(1);
        }
        let max_sc = self.songs[self.active_song_idx].scenes.len();
        if self.active_scene_idx >= max_sc {
            self.active_scene_idx = max_sc.saturating_sub(1);
        }
    }

    /// Resolve an incoming MIDI Program Change (`0..=127`) into `(active_song_idx, scene_idx)`
    /// using per-song indexing (`PC 0..N-1` -> Scenes `1..N`). Out-of-range PCs are ignored.
    pub fn resolve_midi_pc(&self, program: u8) -> Option<(usize, usize)> {
        if self.songs.is_empty() {
            return None;
        }
        let song_idx = self.active_song_idx.min(self.songs.len() - 1);
        let scene_idx = program as usize;
        if scene_idx < self.songs[song_idx].scenes.len() {
            Some((song_idx, scene_idx))
        } else {
            None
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
        match serde_json::from_str::<SetlistState>(&txt) {
            Ok(mut sl) => {
                sl.sanitize();
                return sl;
            }
            Err(err) => {
                backup_corrupt_json(path, "setlist", &err);
            }
        }
    }
    SetlistState::factory_default()
}

pub fn save_setlist_disk(path: &Path, sl: &SetlistState) -> Result<(), String> {
    let json = serde_json::to_string_pretty(sl).map_err(|e| e.to_string())?;
    atomic_write_file(path, json.as_bytes())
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
    fn setlist_midi_pc_per_song_dynamic_scene_mapping() {
        let mut sl = SetlistState::factory_default(); // 3 songs, 4 scenes each
        sl.active_song_idx = 1;
        assert_eq!(sl.resolve_midi_pc(0), Some((1, 0)));
        assert_eq!(sl.resolve_midi_pc(3), Some((1, 3)));
        // Out-of-range PC is safely ignored instead of wrapping onto another scene
        assert_eq!(sl.resolve_midi_pc(4), None);

        // Expand song 1 to 6 scenes -> PC 0..5 resolve directly
        let extra = sl.songs[1].scenes[0].clone();
        sl.songs[1].scenes.push(extra.clone());
        sl.songs[1].scenes.push(extra);
        assert_eq!(sl.resolve_midi_pc(5), Some((1, 5)));
        assert_eq!(sl.resolve_midi_pc(6), None);

        // Truncate song 1 to 2 scenes -> sanitize clamps active_scene_idx
        sl.active_scene_idx = 5;
        sl.songs[1].scenes.truncate(2);
        sl.sanitize();
        assert_eq!(sl.active_scene_idx, 1);
        assert_eq!(sl.resolve_midi_pc(1), Some((1, 1)));
        assert_eq!(sl.resolve_midi_pc(2), None);
    }

    #[test]
    fn corrupt_setlist_json_backs_up_before_falling_back() {
        let dir = std::env::temp_dir().join(format!(
            "obsidian7_setlist_corrupt_test_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("setlist.json");
        std::fs::write(&path, b"{ broken setlist json").unwrap();

        let sl = load_setlist_disk(&path);
        assert_eq!(sl.songs.len(), 3);
        let mut bak_os = path.as_os_str().to_os_string();
        bak_os.push(".corrupt.bak");
        let bak = std::path::PathBuf::from(bak_os);
        assert!(bak.is_file(), "expected setlist.json.corrupt.bak");
        assert_eq!(std::fs::read(&bak).unwrap(), b"{ broken setlist json");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
