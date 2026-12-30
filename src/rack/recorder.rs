//! Always-on, silence-gated, power-cut-resilient 24-bit PCM WAV audio recorder for `obsidian-rack`.
//!
//! Architecture:
//! - **Virtually zero cost when OFF:** the audio thread checks a single
//!   `AtomicBool::load(Ordering::Relaxed)` per callback before pushing frames.
//! - **Wait-free RT audio interface:** pushes fixed-size `Copy` `RecorderFrame` packets into a
//!   6-second lock-free `rtrb` ring buffer so microSD/USB write hiccups never cause XRUNs.
//! - **VOX + 1.5 s pre-roll in background thread:** detects signal above `silence_thresh_db`
//!   for >= 20 ms continuously, writes a canonical 44-byte RIFF/WAVE 24-bit PCM header, flushes
//!   the pre-roll buffer, and streams wet stereo (plus optional dry mono DI) to disk.
//! - **Power-cut resilience:** every ~2.0 s of written audio, patches RIFF & `data` chunk sizes
//!   in-place and flushes so abrupt power loss still leaves a valid, playable 24-bit WAV file.
//! - **Auto-split, tail trim & quota prune:** splits takes after `silence_stop_secs` of silence,
//!   trims excess dead silence down to a ~0.75 s natural tail, and prunes the oldest takes when
//!   total disk usage exceeds `max_gb`.

use atomic_float::AtomicF32;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Lock-free RT audio->disk ring buffer capacity (6 seconds @ 48 kHz).
pub const RECORDER_RING_CAPACITY: usize = 48_000 * 6;

const DEFAULT_SAMPLE_RATE: u32 = 48_000;
const DEFAULT_MAX_GB: f32 = 5.0;
const MIN_MAX_GB: f32 = 0.1;
const MAX_MAX_GB: f32 = 500.0;
const DEFAULT_SILENCE_THRESH_DB: f32 = -55.0;
const MIN_SILENCE_THRESH_DB: f32 = -90.0;
const MAX_SILENCE_THRESH_DB: f32 = -10.0;
const DEFAULT_SILENCE_STOP_SECS: f32 = 6.0;
const MIN_SILENCE_STOP_SECS: f32 = 2.0;
const MAX_SILENCE_STOP_SECS: f32 = 30.0;

const PRE_ROLL_SECS: f32 = 1.5;
const VOX_WINDOW_SECS: f32 = 0.010;
const TRIGGER_HOLD_SECS: f32 = 0.020;
const TRAILING_TAIL_SECS: f32 = 0.75;
const PERIODIC_FLUSH_SECS: f32 = 2.0;
const MIN_TAKE_SECS: f32 = 0.5;
const DRAIN_SLEEP_MS: u64 = 40;
const WAV_HEADER_BYTES: u64 = 44;
/// Roll over a single continuous take before hitting the 4 GiB RIFF `u32` size limit.
const MAX_WAV_DATA_BYTES: u64 = (u32::MAX as u64) - 4096;
const BYTES_PER_GB: f64 = 1_000_000_000.0;

/// Wait-free, `Copy` audio frame pushed from the RT callback into the recorder ring buffer.
#[derive(Debug, Clone, Copy, Default)]
pub struct RecorderFrame {
    pub wet_l: f32,
    pub wet_r: f32,
    pub dry: f32,
}

/// Partial configuration update accepted from the PWA/HTTP API or CLI.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RecorderConfigUpdate {
    pub enabled: Option<bool>,
    pub record_dry_di: Option<bool>,
    pub dir: Option<String>,
    pub max_gb: Option<f32>,
    pub silence_thresh_db: Option<f32>,
    pub silence_stop_secs: Option<f32>,
}

/// Serializable runtime status snapshot returned by `AudioRecorderController::status`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecorderStatus {
    pub enabled: bool,
    pub record_dry_di: bool,
    pub recording_now: bool,
    pub active_take_secs: f32,
    pub dir: String,
    pub max_gb: f32,
    pub used_bytes: u64,
    pub take_count: usize,
    pub dropped_frames: u64,
    pub silence_thresh_db: f32,
    pub silence_stop_secs: f32,
    pub last_error: Option<String>,
}

/// Metadata for one recorded stereo take (plus optional paired mono dry DI WAV).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordingTake {
    pub filename: String,
    pub di_filename: Option<String>,
    pub size_bytes: u64,
    pub di_size_bytes: u64,
    pub duration_secs: f32,
    pub modified_unix: u64,
    pub channel: String,
}

#[derive(Debug, Clone)]
struct RecorderConfig {
    record_dry_di: bool,
    dir: PathBuf,
    max_gb: f32,
    silence_thresh_db: f32,
    silence_stop_secs: f32,
    #[cfg(test)]
    max_bytes_override: Option<u64>,
}

impl RecorderConfig {
    fn max_bytes(&self) -> u64 {
        #[cfg(test)]
        if let Some(override_bytes) = self.max_bytes_override {
            return override_bytes;
        }
        ((self.max_gb as f64) * BYTES_PER_GB).round().max(1.0) as u64
    }
}

/// Arc-friendly controller stored in `RackShared` bridging the RT audio thread, HTTP API,
/// and the background WAV writer thread.
pub struct AudioRecorderController {
    enabled: AtomicBool,
    recording_now: AtomicBool,
    active_take_secs: AtomicF32,
    sample_rate: AtomicU32,
    used_bytes: AtomicU64,
    take_count: AtomicUsize,
    takes_recorded: AtomicU64,
    dropped_frames: AtomicU64,
    dir_generation: AtomicU64,
    shutdown_requested: AtomicBool,
    config: Mutex<RecorderConfig>,
    channel_tag: Mutex<String>,
    last_error: Mutex<Option<String>>,
    active_files: Mutex<Option<(String, Option<String>)>>,
    consumer_slot: Mutex<Option<(rtrb::Consumer<RecorderFrame>, u32)>>,
}

impl AudioRecorderController {
    pub fn new(default_dir: PathBuf) -> Self {
        let (used_bytes, take_count) = if default_dir.is_dir() {
            scan_dir_usage(&default_dir)
        } else {
            (0, 0)
        };
        Self {
            enabled: AtomicBool::new(false),
            recording_now: AtomicBool::new(false),
            active_take_secs: AtomicF32::new(0.0),
            sample_rate: AtomicU32::new(DEFAULT_SAMPLE_RATE),
            used_bytes: AtomicU64::new(used_bytes),
            take_count: AtomicUsize::new(take_count),
            takes_recorded: AtomicU64::new(0),
            dropped_frames: AtomicU64::new(0),
            dir_generation: AtomicU64::new(0),
            shutdown_requested: AtomicBool::new(false),
            config: Mutex::new(RecorderConfig {
                record_dry_di: true,
                dir: default_dir,
                max_gb: DEFAULT_MAX_GB,
                silence_thresh_db: DEFAULT_SILENCE_THRESH_DB,
                silence_stop_secs: DEFAULT_SILENCE_STOP_SECS,
                #[cfg(test)]
                max_bytes_override: None,
            }),
            channel_tag: Mutex::new("rhythm".to_string()),
            last_error: Mutex::new(None),
            active_files: Mutex::new(None),
            consumer_slot: Mutex::new(None),
        }
    }

    /// Ultra-fast lock-free check called once per audio callback.
    #[inline(always)]
    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    /// Enable or disable recording. Enabling validates and creates the recording directory
    /// immediately so unwritable/unmounted USB paths surface clear errors right away.
    pub fn set_enabled(&self, enabled: bool) -> Result<RecorderStatus, String> {
        if enabled {
            if self.is_shutdown_requested() {
                let err = "Audio recorder has already been shut down".to_string();
                self.set_last_error(Some(err.clone()));
                return Err(err);
            }
            let dir = self.config_snapshot().dir;
            if let Err(err) = ensure_dir_writable(&dir) {
                self.set_last_error(Some(err.clone()));
                return Err(err);
            }
            self.set_last_error(None);
            self.refresh_dir_stats(&dir);
            self.enabled.store(true, Ordering::Release);
        } else {
            self.enabled.store(false, Ordering::Release);
        }
        Ok(self.status())
    }

    /// Atomically validate and apply one or more configuration updates.
    pub fn set_config(&self, update: RecorderConfigUpdate) -> Result<RecorderStatus, String> {
        let cur_enabled = self.is_enabled();
        let target_enabled = update.enabled.unwrap_or(cur_enabled);
        if target_enabled && self.is_shutdown_requested() {
            let err = "Audio recorder has already been shut down".to_string();
            self.set_last_error(Some(err.clone()));
            return Err(err);
        }

        let new_dir = if let Some(ref raw) = update.dir {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                let err = "Recording directory path cannot be empty".to_string();
                self.set_last_error(Some(err.clone()));
                return Err(err);
            }
            Some(PathBuf::from(trimmed))
        } else {
            None
        };

        // Validate target directory before committing if recorder is or will be enabled.
        let effective_dir = new_dir
            .clone()
            .unwrap_or_else(|| self.config_snapshot().dir);
        if target_enabled
            && let Err(err) = ensure_dir_writable(&effective_dir)
        {
            self.set_last_error(Some(err.clone()));
            return Err(err);
        }

        let mut dir_changed = false;
        let max_bytes = {
            let mut cfg = self
                .config
                .lock()
                .map_err(|_| "recorder config lock poisoned".to_string())?;
            if let Some(record_dry_di) = update.record_dry_di {
                cfg.record_dry_di = record_dry_di;
            }
            if let Some(dir) = new_dir
                && cfg.dir != dir
            {
                cfg.dir = dir;
                dir_changed = true;
            }
            if let Some(max_gb) = update.max_gb
                && max_gb.is_finite()
            {
                cfg.max_gb = max_gb.clamp(MIN_MAX_GB, MAX_MAX_GB);
            }
            if let Some(thresh) = update.silence_thresh_db
                && thresh.is_finite()
            {
                cfg.silence_thresh_db =
                    thresh.clamp(MIN_SILENCE_THRESH_DB, MAX_SILENCE_THRESH_DB);
            }
            if let Some(stop_secs) = update.silence_stop_secs
                && stop_secs.is_finite()
            {
                cfg.silence_stop_secs =
                    stop_secs.clamp(MIN_SILENCE_STOP_SECS, MAX_SILENCE_STOP_SECS);
            }
            cfg.max_bytes()
        };

        if dir_changed {
            self.dir_generation.fetch_add(1, Ordering::AcqRel);
        }

        if target_enabled {
            self.set_last_error(None);
        }
        if let Some(en) = update.enabled {
            self.enabled.store(en, Ordering::Release);
        }

        if update.max_gb.is_some() && effective_dir.is_dir() {
            let active = self.active_filenames();
            let _ = prune_dir_to_quota(
                &effective_dir,
                max_bytes,
                active.as_ref().map(|(w, _)| w.as_str()),
                active.as_ref().and_then(|(_, d)| d.as_deref()),
            );
        }
        self.refresh_dir_stats(&effective_dir);

        Ok(self.status())
    }

    /// Update the audio engine sample rate used for newly opened takes.
    pub fn set_sample_rate(&self, sr: u32) {
        self.sample_rate
            .store(sr.clamp(8_000, 384_000), Ordering::Release);
    }

    /// Update the sanitized channel label embedded in new take filenames.
    pub fn set_channel_tag(&self, ch: &str) {
        let sanitized = sanitize_channel_tag(ch);
        if let Ok(mut guard) = self.channel_tag.lock() {
            *guard = sanitized;
        }
    }

    /// Create a fresh lock-free `rtrb` ring buffer, install its `Consumer` for the background
    /// drain thread (supporting audio hot-plug reconnects), and return the RT `Producer`.
    pub fn attach_producer(&self) -> rtrb::Producer<RecorderFrame> {
        let (tx, rx) = rtrb::RingBuffer::<RecorderFrame>::new(RECORDER_RING_CAPACITY);
        let sr = self.sample_rate.load(Ordering::Acquire).max(8_000);
        if let Ok(mut slot) = self.consumer_slot.lock() {
            *slot = Some((rx, sr));
        }
        tx
    }

    /// Record dropped RT frames when the ring buffer was full.
    #[inline(always)]
    pub fn note_dropped(&self, count: u64) {
        if count > 0 {
            self.dropped_frames.fetch_add(count, Ordering::Relaxed);
        }
    }

    /// Snapshot current recorder status for JSON APIs and WebSocket telemetry.
    pub fn status(&self) -> RecorderStatus {
        let cfg = self.config_snapshot();
        let last_error = self.last_error.lock().ok().and_then(|g| g.clone());
        RecorderStatus {
            enabled: self.is_enabled(),
            record_dry_di: cfg.record_dry_di,
            recording_now: self.recording_now.load(Ordering::Acquire),
            active_take_secs: self.active_take_secs.load(Ordering::Relaxed),
            dir: cfg.dir.to_string_lossy().to_string(),
            max_gb: cfg.max_gb,
            used_bytes: self.used_bytes.load(Ordering::Relaxed),
            take_count: self.take_count.load(Ordering::Relaxed),
            dropped_frames: self.dropped_frames.load(Ordering::Relaxed),
            silence_thresh_db: cfg.silence_thresh_db,
            silence_stop_secs: cfg.silence_stop_secs,
            last_error,
        }
    }

    /// List all recorded takes in the configured directory, newest first, pairing each
    /// `rec_*_di.wav` with its main stereo `rec_*.wav`.
    pub fn list_takes(&self) -> Vec<RecordingTake> {
        let dir = self.config_snapshot().dir;
        list_takes_in_dir(&dir)
    }

    /// Resolve a user-supplied filename inside the configured recording directory with strict
    /// path-traversal and naming validation.
    pub fn resolve_take_path(&self, filename: &str) -> Option<PathBuf> {
        if !is_valid_take_filename(filename) {
            return None;
        }
        let dir = self.config_snapshot().dir;
        let candidate = dir.join(filename);
        let meta = fs::symlink_metadata(&candidate).ok()?;
        if !meta.file_type().is_file() {
            return None;
        }
        let canon_dir = fs::canonicalize(&dir).ok()?;
        let canon_candidate = fs::canonicalize(&candidate).ok()?;
        if !canon_candidate.starts_with(&canon_dir) {
            return None;
        }
        Some(candidate)
    }

    /// Delete a recorded take (and its paired `_di.wav` file if present) and refresh usage stats.
    pub fn delete_take(&self, filename: &str) -> Result<(), String> {
        let path = self
            .resolve_take_path(filename)
            .ok_or_else(|| format!("Invalid or missing recording take '{filename}'"))?;

        if let Some((active_wet, active_di)) = self.active_filenames()
            && (active_wet == filename || active_di.as_deref() == Some(filename))
        {
            return Err("Cannot delete a take that is currently recording".to_string());
        }

        fs::remove_file(&path)
            .map_err(|e| format!("Failed deleting '{}': {e}", path.display()))?;

        if !filename.ends_with("_di.wav") {
            let di_name = format!("{}_di.wav", &filename[..filename.len() - 4]);
            if let Some(di_path) = self.resolve_take_path(&di_name) {
                let _ = fs::remove_file(&di_path);
            }
        }

        let dir = self.config_snapshot().dir;
        self.refresh_dir_stats(&dir);
        Ok(())
    }

    /// Signal the background drain thread to flush, finalize any active take, and exit cleanly.
    pub fn shutdown(&self) {
        self.shutdown_requested.store(true, Ordering::Release);
        self.enabled.store(false, Ordering::Release);
    }

    fn is_shutdown_requested(&self) -> bool {
        self.shutdown_requested.load(Ordering::Acquire)
    }

    fn config_snapshot(&self) -> RecorderConfig {
        self.config
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| RecorderConfig {
                record_dry_di: true,
                dir: PathBuf::new(),
                max_gb: DEFAULT_MAX_GB,
                silence_thresh_db: DEFAULT_SILENCE_THRESH_DB,
                silence_stop_secs: DEFAULT_SILENCE_STOP_SECS,
                #[cfg(test)]
                max_bytes_override: None,
            })
    }

    fn channel_tag_snapshot(&self) -> String {
        self.channel_tag
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| "rhythm".to_string())
    }

    fn set_last_error(&self, err: Option<String>) {
        if let Ok(mut guard) = self.last_error.lock() {
            *guard = err;
        }
    }

    fn set_active_files(&self, files: Option<(String, Option<String>)>) {
        if let Ok(mut guard) = self.active_files.lock() {
            *guard = files;
        }
    }

    fn active_filenames(&self) -> Option<(String, Option<String>)> {
        self.active_files.lock().ok().and_then(|g| g.clone())
    }

    fn refresh_dir_stats(&self, dir: &Path) {
        let (used, count) = if dir.is_dir() {
            scan_dir_usage(dir)
        } else {
            (0, 0)
        };
        self.used_bytes.store(used, Ordering::Relaxed);
        self.take_count.store(count, Ordering::Relaxed);
    }

    fn take_pending_consumer(&self) -> Option<(rtrb::Consumer<RecorderFrame>, u32)> {
        self.consumer_slot.lock().ok().and_then(|mut g| g.take())
    }

    #[cfg(test)]
    fn set_max_bytes_override(&self, max_bytes: Option<u64>) {
        if let Ok(mut cfg) = self.config.lock() {
            cfg.max_bytes_override = max_bytes;
        }
    }
}

/// Spawn the background drain thread that consumes `RecorderFrame`s from the lock-free `rtrb`
/// ring buffer, runs the VOX + pre-roll state machine, periodically patches WAV headers for
/// power-cut safety, and prunes old takes when over quota.
pub fn spawn_recorder_drain(
    ctrl: Arc<AudioRecorderController>,
    stop: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("obsidian-rec".to_string())
        .spawn(move || {
            let mut consumer: Option<(rtrb::Consumer<RecorderFrame>, u32)> = None;
            let mut engine = RecorderEngine::new();

            loop {
                let stopping = stop.load(Ordering::Acquire) || ctrl.is_shutdown_requested();

                // Check for a newly attached producer (initial attach or audio reconnect).
                if let Some((new_rx, new_sr)) = ctrl.take_pending_consumer() {
                    if let Some((old_rx, old_sr)) = consumer.as_mut() {
                        engine.drain_consumer(&ctrl, old_rx, *old_sr);
                    }
                    consumer = Some((new_rx, new_sr));
                }

                if let Some((rx, sr)) = consumer.as_mut() {
                    engine.drain_consumer(&ctrl, rx, *sr);
                }

                // Finalize any active take immediately when disabled.
                if !ctrl.is_enabled() && engine.has_active() {
                    engine.finalize_active(&ctrl);
                }

                if stopping {
                    if let Some((rx, sr)) = consumer.as_mut() {
                        engine.drain_consumer(&ctrl, rx, *sr);
                    }
                    if engine.has_active() {
                        engine.finalize_active(&ctrl);
                    }
                    break;
                }

                std::thread::sleep(Duration::from_millis(DRAIN_SLEEP_MS));
            }
        })
        .expect("failed spawning obsidian-rec background thread")
}

/// Streaming 24-bit signed little-endian PCM WAV writer with periodic in-place header patching.
struct Wav24Writer {
    path: PathBuf,
    filename: String,
    writer: BufWriter<File>,
    channels: u16,
    frames_written: u64,
    frames_since_patch: u64,
}

impl Wav24Writer {
    fn create(path: PathBuf, filename: String, channels: u16, sample_rate: u32) -> std::io::Result<Self> {
        let file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .read(true)
            .open(&path)?;
        let mut writer = BufWriter::with_capacity(64 * 1024, file);
        let header = build_wav24_header(channels, sample_rate, 0);
        if let Err(e) = writer.write_all(&header).and_then(|()| writer.flush()) {
            drop(writer);
            let _ = fs::remove_file(&path);
            return Err(e);
        }
        Ok(Self {
            path,
            filename,
            writer,
            channels,
            frames_written: 0,
            frames_since_patch: 0,
        })
    }

    #[inline]
    fn bytes_per_frame(&self) -> u64 {
        u64::from(self.channels) * 3
    }

    #[inline]
    fn data_bytes(&self) -> u64 {
        self.frames_written.saturating_mul(self.bytes_per_frame())
    }

    #[inline]
    fn write_stereo_frame(&mut self, l: f32, r: f32) -> std::io::Result<()> {
        let bl = f32_to_i24_le(l);
        let br = f32_to_i24_le(r);
        let buf = [bl[0], bl[1], bl[2], br[0], br[1], br[2]];
        self.writer.write_all(&buf)?;
        self.frames_written += 1;
        self.frames_since_patch += 1;
        Ok(())
    }

    #[inline]
    fn write_mono_frame(&mut self, m: f32) -> std::io::Result<()> {
        let bm = f32_to_i24_le(m);
        self.writer.write_all(&bm)?;
        self.frames_written += 1;
        self.frames_since_patch += 1;
        Ok(())
    }

    /// Flush buffered audio, seek to offsets 4 and 40 to patch RIFF & `data` chunk sizes,
    /// seek back to end, and flush so the WAV file is immediately playable even on power loss.
    fn patch_header_and_flush(&mut self) -> std::io::Result<()> {
        self.writer.flush()?;
        let data_bytes = self.data_bytes().min(u32::MAX as u64 - 36) as u32;
        let riff_size = 36u32.saturating_add(data_bytes);
        let file = self.writer.get_mut();
        file.seek(SeekFrom::Start(4))?;
        file.write_all(&riff_size.to_le_bytes())?;
        file.seek(SeekFrom::Start(40))?;
        file.write_all(&data_bytes.to_le_bytes())?;
        file.seek(SeekFrom::End(0))?;
        file.flush()?;
        self.frames_since_patch = 0;
        Ok(())
    }

    /// Truncate trailing silent frames (if any), patch final header, flush, and sync data.
    fn finalize(mut self, target_frames: u64) -> std::io::Result<()> {
        self.writer.flush()?;
        if target_frames < self.frames_written {
            self.frames_written = target_frames;
            let target_len = WAV_HEADER_BYTES + self.data_bytes();
            let file = self.writer.get_mut();
            file.set_len(target_len)?;
        }
        self.patch_header_and_flush()?;
        let file = self.writer.into_inner().map_err(|e| e.into_error())?;
        let _ = file.sync_data();
        Ok(())
    }

    /// Best-effort recovery header patch after a write/flush error (e.g. `ENOSPC`):
    /// aligns the actual on-disk payload to a whole frame boundary and patches the
    /// RIFF/`data` header sizes in-place (requiring zero additional disk blocks).
    fn patch_header_best_effort(&mut self) -> std::io::Result<()> {
        let _ = self.writer.flush();
        let bpf = self.bytes_per_frame().max(1);
        let file = self.writer.get_mut();
        let actual_len = file.metadata()?.len();
        let raw_data = actual_len.saturating_sub(WAV_HEADER_BYTES);
        let aligned_data = (raw_data / bpf) * bpf;
        if aligned_data != raw_data {
            let _ = file.set_len(WAV_HEADER_BYTES + aligned_data);
        }
        let data_bytes = aligned_data.min(u32::MAX as u64 - 36) as u32;
        let riff_size = 36u32.saturating_add(data_bytes);
        file.seek(SeekFrom::Start(4))?;
        file.write_all(&riff_size.to_le_bytes())?;
        file.seek(SeekFrom::Start(40))?;
        file.write_all(&data_bytes.to_le_bytes())?;
        file.seek(SeekFrom::End(0))?;
        let _ = file.flush();
        self.frames_written = aligned_data / bpf;
        self.frames_since_patch = 0;
        Ok(())
    }

    fn discard(self) {
        let path = self.path.clone();
        drop(self);
        let _ = fs::remove_file(&path);
    }
}

struct ActiveTake {
    wet: Wav24Writer,
    di: Option<Wav24Writer>,
    sample_rate: u32,
    dir: PathBuf,
    dir_generation: u64,
    trailing_silent_frames: u64,
    vox_win_frames: usize,
    vox_win_peak: f32,
}

impl ActiveTake {
    fn duration_secs(&self) -> f32 {
        if self.sample_rate == 0 {
            0.0
        } else {
            self.wet.frames_written as f32 / self.sample_rate as f32
        }
    }

    fn write_frame(&mut self, frame: RecorderFrame) -> std::io::Result<()> {
        self.wet.write_stereo_frame(frame.wet_l, frame.wet_r)?;
        if let Some(di) = self.di.as_mut() {
            di.write_mono_frame(frame.dry)?;
        }
        Ok(())
    }

    fn patch_and_flush(&mut self) -> std::io::Result<()> {
        self.wet.patch_header_and_flush()?;
        if let Some(di) = self.di.as_mut() {
            di.patch_header_and_flush()?;
        }
        Ok(())
    }

    fn patch_best_effort(&mut self) {
        let _ = self.wet.patch_header_best_effort();
        if let Some(di) = self.di.as_mut() {
            let _ = di.patch_header_best_effort();
        }
    }

    fn should_rollover(&self) -> bool {
        self.wet.data_bytes() >= MAX_WAV_DATA_BYTES
    }
}

struct RecorderEngine {
    pre_roll: VecDeque<RecorderFrame>,
    pre_roll_sr: u32,
    vox_win_frames: usize,
    vox_win_peak: f32,
    above_thresh_frames: usize,
    active: Option<ActiveTake>,
    last_open_err_at: Option<Instant>,
}

impl RecorderEngine {
    fn new() -> Self {
        Self {
            pre_roll: VecDeque::new(),
            pre_roll_sr: 0,
            vox_win_frames: 0,
            vox_win_peak: 0.0,
            above_thresh_frames: 0,
            active: None,
            last_open_err_at: None,
        }
    }

    fn reset_idle_vox(&mut self) {
        self.vox_win_frames = 0;
        self.vox_win_peak = 0.0;
        self.above_thresh_frames = 0;
    }

    fn has_active(&self) -> bool {
        self.active.is_some()
    }

    fn drain_consumer(
        &mut self,
        ctrl: &AudioRecorderController,
        rx: &mut rtrb::Consumer<RecorderFrame>,
        consumer_sr: u32,
    ) {
        let sr = consumer_sr.max(8_000);
        if !ctrl.is_enabled() {
            // Flush any already-buffered frames into the active take before finalizing
            // (never starting a new take while disabled/shutting down).
            if self.active.is_some() {
                let mut aborted = false;
                while let Ok(frame) = rx.pop() {
                    let Some(active) = self.active.as_mut() else {
                        break;
                    };
                    if active.sample_rate != sr {
                        break;
                    }
                    if let Err(e) = active.write_frame(frame) {
                        ctrl.set_last_error(Some(format!("WAV write failed: {e}")));
                        self.abort_active(ctrl);
                        aborted = true;
                        break;
                    }
                    if active.should_rollover() {
                        self.finalize_active(ctrl);
                        break;
                    }
                }
                if !aborted && self.active.is_some() {
                    self.finalize_active(ctrl);
                }
            }
            // Discard any remaining stale frames once no take is active.
            while rx.pop().is_ok() {}
            self.pre_roll.clear();
            self.reset_idle_vox();
            return;
        }

        let cfg = ctrl.config_snapshot();
        let dir_gen = ctrl.dir_generation.load(Ordering::Acquire);
        let thresh_lin = db_to_lin(cfg.silence_thresh_db);
        let pre_roll_cap = ((sr as f32) * PRE_ROLL_SECS).round().max(1.0) as usize;
        let vox_window_len = ((sr as f32) * VOX_WINDOW_SECS).round().max(1.0) as usize;
        let trigger_frames = ((sr as f32) * TRIGGER_HOLD_SECS).round().max(1.0) as usize;
        let silence_stop_frames =
            ((sr as f32) * cfg.silence_stop_secs).round().max(1.0) as u64;
        let periodic_flush_frames = ((sr as f32) * PERIODIC_FLUSH_SECS).round().max(1.0) as u64;

        if self.pre_roll_sr != sr {
            self.pre_roll.clear();
            self.pre_roll_sr = sr;
            self.reset_idle_vox();
        }

        // If sample rate or recording directory changed mid-take, close current take cleanly.
        if let Some(active) = self.active.as_ref()
            && (active.sample_rate != sr || active.dir_generation != dir_gen)
        {
            self.finalize_active(ctrl);
        }

        while let Ok(frame) = rx.pop() {
            let level = frame_peak_level(frame);

            if let Some(active) = self.active.as_mut() {
                if let Err(e) = active.write_frame(frame) {
                    ctrl.set_last_error(Some(format!("WAV write failed: {e}")));
                    self.abort_active(ctrl);
                    continue;
                }

                // Evaluate silence over 10 ms peak windows so AC zero crossings do not reset/trip VOX.
                active.vox_win_peak = active.vox_win_peak.max(level);
                active.vox_win_frames += 1;
                if active.vox_win_frames >= vox_window_len {
                    if active.vox_win_peak < thresh_lin {
                        active.trailing_silent_frames += active.vox_win_frames as u64;
                    } else {
                        active.trailing_silent_frames = 0;
                    }
                    active.vox_win_frames = 0;
                    active.vox_win_peak = 0.0;
                }

                if active.wet.frames_since_patch >= periodic_flush_frames
                    && let Err(e) = active.patch_and_flush()
                {
                    ctrl.set_last_error(Some(format!("WAV header flush failed: {e}")));
                    self.abort_active(ctrl);
                    continue;
                }

                if active.trailing_silent_frames >= silence_stop_frames || active.should_rollover() {
                    self.finalize_active(ctrl);
                    self.pre_roll.clear();
                    self.reset_idle_vox();
                }
            } else {
                // Idle: accumulate pre-roll frames and watch for continuous above-threshold VOX trigger.
                while self.pre_roll.len() >= pre_roll_cap {
                    self.pre_roll.pop_front();
                }
                self.pre_roll.push_back(frame);

                self.vox_win_peak = self.vox_win_peak.max(level);
                self.vox_win_frames += 1;
                if self.vox_win_frames >= vox_window_len {
                    if self.vox_win_peak >= thresh_lin {
                        self.above_thresh_frames += self.vox_win_frames;
                    } else {
                        self.above_thresh_frames = 0;
                    }
                    self.vox_win_frames = 0;
                    self.vox_win_peak = 0.0;
                }

                if self.above_thresh_frames >= trigger_frames {
                    self.reset_idle_vox();
                    // Back off briefly if disk open recently failed (e.g. unplugged USB drive).
                    if let Some(prev) = self.last_open_err_at
                        && prev.elapsed() < Duration::from_secs(2)
                    {
                        continue;
                    }

                    let channel = ctrl.channel_tag_snapshot();
                    ctrl.recording_now.store(true, Ordering::Release);
                    match open_new_take(&cfg.dir, sr, &channel, cfg.record_dry_di, dir_gen) {
                        Ok(mut take) => {
                            self.last_open_err_at = None;
                            ctrl.set_last_error(None);
                            let active_names = (
                                take.wet.filename.clone(),
                                take.di.as_ref().map(|d| d.filename.clone()),
                            );
                            ctrl.set_active_files(Some(active_names));
                            let mut write_err = None;
                            while let Some(pf) = self.pre_roll.pop_front() {
                                if let Err(e) = take.write_frame(pf) {
                                    write_err = Some(e);
                                    break;
                                }
                            }
                            if let Some(e) = write_err {
                                ctrl.set_last_error(Some(format!("WAV pre-roll write failed: {e}")));
                                self.last_open_err_at = Some(Instant::now());
                                take.wet.discard();
                                if let Some(di) = take.di {
                                    di.discard();
                                }
                                ctrl.set_active_files(None);
                                ctrl.recording_now.store(false, Ordering::Release);
                            } else {
                                ctrl.active_take_secs
                                    .store(take.duration_secs(), Ordering::Relaxed);
                                self.active = Some(take);
                            }
                        }
                        Err(err) => {
                            ctrl.recording_now.store(false, Ordering::Release);
                            self.last_open_err_at = Some(Instant::now());
                            ctrl.set_last_error(Some(err));
                        }
                    }
                }
            }
        }

        if let Some(active) = self.active.as_ref() {
            ctrl.active_take_secs
                .store(active.duration_secs(), Ordering::Relaxed);
        } else {
            ctrl.active_take_secs.store(0.0, Ordering::Relaxed);
        }
    }

    fn finalize_active(&mut self, ctrl: &AudioRecorderController) {
        let Some(take) = self.active.take() else {
            return;
        };

        let sr = take.sample_rate.max(8_000);
        let keep_tail_frames = ((sr as f32) * TRAILING_TAIL_SECS).round() as u64;
        let trim_frames = take.trailing_silent_frames.saturating_sub(keep_tail_frames);
        let target_frames = take.wet.frames_written.saturating_sub(trim_frames);
        let final_secs = target_frames as f32 / sr as f32;
        let dir = take.dir.clone();
        let wet_filename = take.wet.filename.clone();
        let di_filename = take.di.as_ref().map(|d| d.filename.clone());

        let mut saved_take = false;
        if final_secs < MIN_TAKE_SECS {
            take.wet.discard();
            if let Some(di) = take.di {
                di.discard();
            }
        } else {
            if let Err(e) = take.wet.finalize(target_frames) {
                ctrl.set_last_error(Some(format!("Failed finalizing wet WAV: {e}")));
            }
            if let Some(di) = take.di
                && let Err(e) = di.finalize(target_frames)
            {
                ctrl.set_last_error(Some(format!("Failed finalizing DI WAV: {e}")));
            }
            let max_bytes = ctrl.config_snapshot().max_bytes();
            let _ = prune_dir_to_quota(
                &dir,
                max_bytes,
                Some(wet_filename.as_str()),
                di_filename.as_deref(),
            );
            saved_take = true;
        }

        ctrl.set_active_files(None);
        ctrl.active_take_secs.store(0.0, Ordering::Relaxed);
        let current_dir = ctrl.config_snapshot().dir;
        ctrl.refresh_dir_stats(&current_dir);
        if saved_take {
            ctrl.takes_recorded.fetch_add(1, Ordering::Release);
        }
        ctrl.recording_now.store(false, Ordering::Release);
    }

    fn abort_active(&mut self, ctrl: &AudioRecorderController) {
        if let Some(mut take) = self.active.take() {
            take.patch_best_effort();
            drop(take);
            self.last_open_err_at = Some(Instant::now());
            self.pre_roll.clear();
            self.reset_idle_vox();
            ctrl.set_active_files(None);
            ctrl.recording_now.store(false, Ordering::Release);
            ctrl.active_take_secs.store(0.0, Ordering::Relaxed);
            let current_dir = ctrl.config_snapshot().dir;
            ctrl.refresh_dir_stats(&current_dir);
        }
    }
}

fn open_new_take(
    dir: &Path,
    sample_rate: u32,
    channel: &str,
    record_dry_di: bool,
    dir_generation: u64,
) -> Result<ActiveTake, String> {
    fs::create_dir_all(dir)
        .map_err(|e| format!("Failed creating recording dir '{}': {e}", dir.display()))?;

    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (year, month, day, hour, minute, second) = unix_secs_to_ymd_hms(now_secs);
    let ch = sanitize_channel_tag(channel);
    let base_stem = format!("rec_{year:04}-{month:02}-{day:02}_{hour:02}-{minute:02}-{second:02}_{ch}");

    // Avoid filename collision if multiple takes start within the same second.
    let mut chosen_stem = base_stem.clone();
    for suffix in 2u32..=999 {
        let wet_candidate = dir.join(format!("{chosen_stem}.wav"));
        let di_candidate = dir.join(format!("{chosen_stem}_di.wav"));
        if !wet_candidate.exists() && !di_candidate.exists() {
            break;
        }
        chosen_stem = format!("{base_stem}_{suffix:02}");
    }

    let wet_name = format!("{chosen_stem}.wav");
    let wet_path = dir.join(&wet_name);
    let wet = Wav24Writer::create(wet_path, wet_name, 2, sample_rate)
        .map_err(|e| format!("Failed opening wet WAV in '{}': {e}", dir.display()))?;

    let di = if record_dry_di {
        let di_name = format!("{chosen_stem}_di.wav");
        let di_path = dir.join(&di_name);
        match Wav24Writer::create(di_path, di_name, 1, sample_rate) {
            Ok(w) => Some(w),
            Err(e) => {
                wet.discard();
                return Err(format!("Failed opening DI WAV in '{}': {e}", dir.display()));
            }
        }
    } else {
        None
    };

    Ok(ActiveTake {
        wet,
        di,
        sample_rate,
        dir: dir.to_path_buf(),
        dir_generation,
        trailing_silent_frames: 0,
        vox_win_frames: 0,
        vox_win_peak: 0.0,
    })
}

fn ensure_dir_writable(dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dir)
        .map_err(|e| format!("Cannot create recording directory '{}': {e}", dir.display()))?;
    let probe = dir.join(format!(
        ".obsidian_rec_probe_{}_{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    fs::write(&probe, b"ok")
        .map_err(|e| format!("Recording directory '{}' is not writable: {e}", dir.display()))?;
    let _ = fs::remove_file(&probe);
    Ok(())
}

/// Canonical 44-byte RIFF/WAVE header for signed 24-bit little-endian PCM (`wFormatTag = 1`).
fn build_wav24_header(channels: u16, sample_rate: u32, data_bytes: u32) -> [u8; 44] {
    let bits_per_sample: u16 = 24;
    let block_align: u16 = channels * (bits_per_sample / 8);
    let byte_rate: u32 = sample_rate.saturating_mul(u32::from(block_align));
    let riff_chunk_size: u32 = 36u32.saturating_add(data_bytes);

    let mut hdr = [0u8; 44];
    hdr[0..4].copy_from_slice(b"RIFF");
    hdr[4..8].copy_from_slice(&riff_chunk_size.to_le_bytes());
    hdr[8..12].copy_from_slice(b"WAVE");
    hdr[12..16].copy_from_slice(b"fmt ");
    hdr[16..20].copy_from_slice(&16u32.to_le_bytes());
    hdr[20..22].copy_from_slice(&1u16.to_le_bytes()); // WAVE_FORMAT_PCM
    hdr[22..24].copy_from_slice(&channels.to_le_bytes());
    hdr[24..28].copy_from_slice(&sample_rate.to_le_bytes());
    hdr[28..32].copy_from_slice(&byte_rate.to_le_bytes());
    hdr[32..34].copy_from_slice(&block_align.to_le_bytes());
    hdr[34..36].copy_from_slice(&bits_per_sample.to_le_bytes());
    hdr[36..40].copy_from_slice(b"data");
    hdr[40..44].copy_from_slice(&data_bytes.to_le_bytes());
    hdr
}

#[inline]
fn f32_to_i24_le(sample: f32) -> [u8; 3] {
    let s = if sample.is_finite() {
        sample.clamp(-1.0, 1.0)
    } else {
        0.0
    };
    let scaled = (s as f64 * 8_388_607.0).round() as i32;
    let clamped = scaled.clamp(-8_388_608, 8_388_607);
    let b = clamped.to_le_bytes();
    [b[0], b[1], b[2]]
}

#[inline]
fn frame_peak_level(frame: RecorderFrame) -> f32 {
    let d = if frame.dry.is_finite() { frame.dry.abs() } else { 0.0 };
    let l = if frame.wet_l.is_finite() { frame.wet_l.abs() } else { 0.0 };
    let r = if frame.wet_r.is_finite() { frame.wet_r.abs() } else { 0.0 };
    d.max(l).max(r)
}

#[inline]
fn db_to_lin(db: f32) -> f32 {
    10.0_f32.powf(db / 20.0)
}

fn sanitize_channel_tag(ch: &str) -> String {
    let mut out = String::with_capacity(ch.len().min(24));
    for c in ch.chars() {
        if out.len() >= 24 {
            break;
        }
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if (c == '-' || c == '_') && !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "rhythm".to_string()
    } else {
        trimmed
    }
}

fn is_valid_take_filename(filename: &str) -> bool {
    if filename.is_empty()
        || filename.contains('/')
        || filename.contains('\\')
        || filename.contains('\0')
        || filename.contains("..")
    {
        return false;
    }
    if !filename.starts_with("rec_") || !filename.ends_with(".wav") {
        return false;
    }
    if filename.len() <= "rec_.wav".len() {
        return false;
    }
    let mut comps = Path::new(filename).components();
    matches!(comps.next(), Some(Component::Normal(_))) && comps.next().is_none()
}

/// Convert UNIX timestamp seconds (UTC) to `(year, month, day, hour, minute, second)`
/// using Howard Hinnant's Gregorian civil-from-days algorithm (zero external crates).
fn unix_secs_to_ymd_hms(unix_secs: u64) -> (i32, u32, u32, u32, u32, u32) {
    let days = (unix_secs / 86_400) as i64;
    let rem = (unix_secs % 86_400) as u32;
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = (y + if m <= 2 { 1 } else { 0 }) as i32;
    (year, m as u32, d as u32, hour, minute, second)
}

fn parse_channel_from_filename(filename: &str) -> String {
    let Some(stem) = filename
        .strip_prefix("rec_")
        .and_then(|s| s.strip_suffix(".wav"))
    else {
        return "rhythm".to_string();
    };
    let stem = stem.strip_suffix("_di").unwrap_or(stem);
    // Expected prefix: "YYYY-MM-DD_HH-MM-SS_" (20 ASCII bytes).
    let rest = if stem.len() > 20 && stem.as_bytes()[19] == b'_' {
        &stem[20..]
    } else {
        stem
    };
    // Strip optional numeric collision suffix (e.g. "rhythm_02" -> "rhythm").
    let ch = if let Some((prefix, suffix)) = rest.rsplit_once('_') {
        if !prefix.is_empty() && !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()) {
            prefix
        } else {
            rest
        }
    } else {
        rest
    };
    if ch.is_empty() {
        "rhythm".to_string()
    } else {
        ch.to_string()
    }
}

fn wav_duration_secs(path: &Path, file_size: u64) -> f32 {
    if let Ok(mut f) = File::open(path) {
        let mut hdr = [0u8; 44];
        if f.read_exact(&mut hdr).is_ok()
            && &hdr[0..4] == b"RIFF"
            && &hdr[8..12] == b"WAVE"
            && &hdr[12..16] == b"fmt "
        {
            let channels = u16::from_le_bytes([hdr[22], hdr[23]]) as u64;
            let sample_rate = u32::from_le_bytes([hdr[24], hdr[25], hdr[26], hdr[27]]) as u64;
            let bits = u16::from_le_bytes([hdr[34], hdr[35]]) as u64;
            let bytes_per_sec = sample_rate * channels * (bits / 8);
            if bytes_per_sec > 0 {
                let data_bytes = if &hdr[36..40] == b"data" {
                    let hdr_data = u32::from_le_bytes([hdr[40], hdr[41], hdr[42], hdr[43]]) as u64;
                    if hdr_data > 0 {
                        hdr_data
                    } else {
                        file_size.saturating_sub(WAV_HEADER_BYTES)
                    }
                } else {
                    file_size.saturating_sub(WAV_HEADER_BYTES)
                };
                return (data_bytes as f64 / bytes_per_sec as f64) as f32;
            }
        }
    }
    let fallback_bps = (DEFAULT_SAMPLE_RATE as f64) * 6.0;
    (file_size.saturating_sub(WAV_HEADER_BYTES) as f64 / fallback_bps) as f32
}

struct ScannedFile {
    filename: String,
    path: PathBuf,
    size_bytes: u64,
    modified_time: SystemTime,
    modified_unix: u64,
}

fn scan_rec_wav_files(dir: &Path) -> Vec<ScannedFile> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in rd.filter_map(Result::ok) {
        let name = entry.file_name().to_string_lossy().to_string();
        if !is_valid_take_filename(&name) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.file_type().is_file() {
            continue;
        }
        let modified_time = meta.modified().unwrap_or(UNIX_EPOCH);
        let modified_unix = modified_time
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        out.push(ScannedFile {
            filename: name,
            path,
            size_bytes: meta.len(),
            modified_time,
            modified_unix,
        });
    }
    out
}

fn scan_dir_usage(dir: &Path) -> (u64, usize) {
    let files = scan_rec_wav_files(dir);
    let mut used = 0u64;
    let mut main_takes = 0usize;
    for f in &files {
        used = used.saturating_add(f.size_bytes);
        if !f.filename.ends_with("_di.wav") {
            main_takes += 1;
        }
    }
    (used, main_takes)
}

fn list_takes_in_dir(dir: &Path) -> Vec<RecordingTake> {
    let files = scan_rec_wav_files(dir);
    let mut di_map: BTreeMap<String, &ScannedFile> = BTreeMap::new();
    for f in &files {
        if let Some(prefix) = f.filename.strip_suffix("_di.wav") {
            di_map.insert(prefix.to_string(), f);
        }
    }

    let mut takes: Vec<(SystemTime, RecordingTake)> = Vec::new();
    for f in &files {
        if f.filename.ends_with("_di.wav") {
            continue;
        }
        let stem = &f.filename[..f.filename.len() - 4];
        let (di_filename, di_size_bytes) = match di_map.get(stem) {
            Some(di) => (Some(di.filename.clone()), di.size_bytes),
            None => (None, 0),
        };
        let duration_secs = wav_duration_secs(&f.path, f.size_bytes);
        let channel = parse_channel_from_filename(&f.filename);
        takes.push((
            f.modified_time,
            RecordingTake {
                filename: f.filename.clone(),
                di_filename,
                size_bytes: f.size_bytes,
                di_size_bytes,
                duration_secs,
                modified_unix: f.modified_unix,
                channel,
            },
        ));
    }

    // Newest first (sub-second mtime, then filename descending as deterministic tiebreaker).
    takes.sort_by(|(ta, a), (tb, b)| tb.cmp(ta).then_with(|| b.filename.cmp(&a.filename)));
    takes.into_iter().map(|(_, t)| t).collect()
}

/// Delete the oldest `rec_*.wav` takes (and paired `_di.wav` files) until total size is `<= max_bytes`.
fn prune_dir_to_quota(
    dir: &Path,
    max_bytes: u64,
    active_wet: Option<&str>,
    active_di: Option<&str>,
) -> u64 {
    let files = scan_rec_wav_files(dir);
    let mut total_bytes: u64 = files.iter().map(|f| f.size_bytes).sum();
    if total_bytes <= max_bytes {
        return 0;
    }

    let mut di_by_stem: BTreeMap<String, &ScannedFile> = BTreeMap::new();
    let mut wet_stems: BTreeMap<String, ()> = BTreeMap::new();
    for f in &files {
        if let Some(prefix) = f.filename.strip_suffix("_di.wav") {
            di_by_stem.insert(prefix.to_string(), f);
        } else {
            wet_stems.insert(f.filename[..f.filename.len() - 4].to_string(), ());
        }
    }

    struct PruneCandidate {
        modified_time: SystemTime,
        sort_name: String,
        paths: Vec<(PathBuf, u64)>,
    }

    let mut candidates: Vec<PruneCandidate> = Vec::new();
    for f in &files {
        if f.filename.ends_with("_di.wav") {
            // Also prune orphan DI files if their paired wet file is gone.
            let stem = &f.filename[..f.filename.len() - "_di.wav".len()];
            if !wet_stems.contains_key(stem) && active_di != Some(f.filename.as_str()) {
                candidates.push(PruneCandidate {
                    modified_time: f.modified_time,
                    sort_name: f.filename.clone(),
                    paths: vec![(f.path.clone(), f.size_bytes)],
                });
            }
            continue;
        }
        if active_wet == Some(f.filename.as_str()) {
            continue;
        }
        let stem = &f.filename[..f.filename.len() - 4];
        let mut paths = vec![(f.path.clone(), f.size_bytes)];
        if let Some(di) = di_by_stem.get(stem)
            && active_di != Some(di.filename.as_str())
        {
            paths.push((di.path.clone(), di.size_bytes));
        }
        candidates.push(PruneCandidate {
            modified_time: f.modified_time,
            sort_name: f.filename.clone(),
            paths,
        });
    }

    // Oldest first.
    candidates.sort_by(|a, b| {
        a.modified_time
            .cmp(&b.modified_time)
            .then_with(|| a.sort_name.cmp(&b.sort_name))
    });

    let mut pruned_bytes = 0u64;
    for cand in candidates {
        if total_bytes <= max_bytes {
            break;
        }
        for (p, file_bytes) in &cand.paths {
            if fs::remove_file(p).is_ok() {
                total_bytes = total_bytes.saturating_sub(*file_bytes);
                pruned_bytes = pruned_bytes.saturating_add(*file_bytes);
            }
        }
    }
    pruned_bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!("o7_rec_{tag}_{}_{nanos}", std::process::id()))
    }

    fn push_all(tx: &mut rtrb::Producer<RecorderFrame>, frames: &[RecorderFrame]) {
        let mut idx = 0;
        let deadline = Instant::now() + Duration::from_secs(5);
        while idx < frames.len() {
            match tx.push(frames[idx]) {
                Ok(()) => idx += 1,
                Err(_) => {
                    assert!(Instant::now() < deadline, "timed out pushing recorder frames");
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
    }

    fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if pred() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        pred()
    }

    #[test]
    fn disabled_recorder_writes_nothing() {
        let dir = unique_temp_dir("disabled");
        let _ = fs::remove_dir_all(&dir);

        let ctrl = Arc::new(AudioRecorderController::new(dir.clone()));
        assert!(!ctrl.is_enabled());

        let mut tx = ctrl.attach_producer();
        let stop = Arc::new(AtomicBool::new(false));
        let handle = spawn_recorder_drain(Arc::clone(&ctrl), Arc::clone(&stop));

        let loud = vec![
            RecorderFrame {
                wet_l: 0.5,
                wet_r: -0.5,
                dry: 0.25,
            };
            48_000
        ];
        push_all(&mut tx, &loud);
        std::thread::sleep(Duration::from_millis(120));

        stop.store(true, Ordering::Release);
        handle.join().expect("join recorder thread");

        assert!(
            !dir.exists(),
            "disabled recorder must not create recording directory"
        );
        assert!(ctrl.list_takes().is_empty());
        let st = ctrl.status();
        assert!(!st.enabled);
        assert!(!st.recording_now);
        assert_eq!(st.take_count, 0);
        assert_eq!(st.used_bytes, 0);
    }

    #[test]
    fn vox_records_24bit_wet_and_dry_with_preroll_and_splits_on_silence() {
        let dir = unique_temp_dir("vox_split");
        let _ = fs::remove_dir_all(&dir);

        let ctrl = Arc::new(AudioRecorderController::new(dir.clone()));
        ctrl.set_sample_rate(48_000);
        ctrl.set_channel_tag("lead");
        ctrl.set_config(RecorderConfigUpdate {
            enabled: Some(true),
            record_dry_di: Some(true),
            silence_thresh_db: Some(-55.0),
            silence_stop_secs: Some(2.0),
            ..Default::default()
        })
        .expect("enable recorder");

        let mut tx = ctrl.attach_producer();
        let stop = Arc::new(AtomicBool::new(false));
        let handle = spawn_recorder_drain(Arc::clone(&ctrl), Arc::clone(&stop));

        // 0.5 s of subtle sub-threshold audio (~ -66 dBFS, well below -55 dBFS threshold)
        // that should be captured in the 1.5 s pre-roll buffer!
        let preroll_frames = vec![
            RecorderFrame {
                wet_l: 0.0005,
                wet_r: -0.0005,
                dry: 0.00025,
            };
            24_000
        ];
        // 0.6 s of active guitar signal above -55 dBFS.
        let active_frames = vec![
            RecorderFrame {
                wet_l: 0.5,
                wet_r: -0.25,
                dry: 0.125,
            };
            28_800
        ];
        // 2.2 s of dead silence -> triggers auto-split after 2.0 s and trims excess tail to ~0.75 s.
        let silence_frames = vec![RecorderFrame::default(); 105_600];

        push_all(&mut tx, &preroll_frames);
        push_all(&mut tx, &active_frames);
        push_all(&mut tx, &silence_frames);

        let finished = wait_until(Duration::from_secs(5), || {
            !ctrl.status().recording_now && ctrl.takes_recorded.load(Ordering::Acquire) >= 1
        });
        assert!(finished, "expected VOX take to auto-split and finalize on silence");

        let takes = ctrl.list_takes();
        assert_eq!(takes.len(), 1);
        let take = &takes[0];
        assert_eq!(take.channel, "lead");
        assert!(take.filename.starts_with("rec_") && take.filename.ends_with(".wav"));
        let di_name = take
            .di_filename
            .as_ref()
            .expect("paired dry DI file should exist");
        assert!(di_name.ends_with("_di.wav"));
        assert!(take.di_size_bytes > WAV_HEADER_BYTES);

        // Verify wet stereo 24-bit WAV via hound::WavReader.
        let wet_path = ctrl.resolve_take_path(&take.filename).expect("resolve wet path");
        let mut wet_reader = hound::WavReader::open(&wet_path).expect("open wet WAV");
        let wet_spec = wet_reader.spec();
        assert_eq!(wet_spec.channels, 2);
        assert_eq!(wet_spec.sample_rate, 48_000);
        assert_eq!(wet_spec.bits_per_sample, 24);
        assert_eq!(wet_spec.sample_format, hound::SampleFormat::Int);

        let wet_samples: Vec<i32> = wet_reader
            .samples::<i32>()
            .collect::<Result<Vec<_>, _>>()
            .expect("decode 24-bit wet samples");
        let wet_frame_count = wet_samples.len() / 2;
        // Expected: 24,000 (pre-roll) + 28,800 (active) + 36,000 (0.75 s tail) = 88,800 frames.
        assert!(
            (88_000..=89_600).contains(&wet_frame_count),
            "unexpected trimmed wet frame count: {wet_frame_count}"
        );
        // Verify pre-roll frame #100 is preserved accurately!
        let exp_pre_l = (0.0005_f64 * 8_388_607.0).round() as i32;
        assert!(
            (wet_samples[200] - exp_pre_l).abs() <= 2,
            "pre-roll wet_l mismatch: got {}, expected {exp_pre_l}",
            wet_samples[200]
        );
        assert!(
            (wet_samples[201] + exp_pre_l).abs() <= 2,
            "pre-roll wet_r mismatch: got {}, expected {}",
            wet_samples[201],
            -exp_pre_l
        );
        // Verify active frame inside tone section (frame 30,000 -> sample index 60,000).
        let exp_act_l = (0.5_f64 * 8_388_607.0).round() as i32;
        let exp_act_r = (-0.25_f64 * 8_388_607.0).round() as i32;
        assert!(
            (wet_samples[60_000] - exp_act_l).abs() <= 2,
            "active wet_l mismatch: got {}, expected {exp_act_l}",
            wet_samples[60_000]
        );
        assert!(
            (wet_samples[60_001] - exp_act_r).abs() <= 2,
            "active wet_r mismatch: got {}, expected {exp_act_r}",
            wet_samples[60_001]
        );

        // Verify paired dry mono 24-bit DI WAV via hound::WavReader.
        let di_path = ctrl.resolve_take_path(di_name).expect("resolve DI path");
        let mut di_reader = hound::WavReader::open(&di_path).expect("open DI WAV");
        let di_spec = di_reader.spec();
        assert_eq!(di_spec.channels, 1);
        assert_eq!(di_spec.sample_rate, 48_000);
        assert_eq!(di_spec.bits_per_sample, 24);
        assert_eq!(di_spec.sample_format, hound::SampleFormat::Int);

        let di_samples: Vec<i32> = di_reader
            .samples::<i32>()
            .collect::<Result<Vec<_>, _>>()
            .expect("decode 24-bit DI samples");
        assert_eq!(di_samples.len(), wet_frame_count);
        let exp_pre_di = (0.00025_f64 * 8_388_607.0).round() as i32;
        let exp_act_di = (0.125_f64 * 8_388_607.0).round() as i32;
        assert!((di_samples[100] - exp_pre_di).abs() <= 2);
        assert!((di_samples[30_000] - exp_act_di).abs() <= 2);

        stop.store(true, Ordering::Release);
        handle.join().expect("join recorder thread");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn periodic_header_flush_keeps_active_wav_playable_before_close() {
        let dir = unique_temp_dir("periodic_flush");
        let _ = fs::remove_dir_all(&dir);

        let ctrl = Arc::new(AudioRecorderController::new(dir.clone()));
        ctrl.set_sample_rate(48_000);
        ctrl.set_channel_tag("rhythm");
        ctrl.set_config(RecorderConfigUpdate {
            enabled: Some(true),
            record_dry_di: Some(true),
            silence_thresh_db: Some(-55.0),
            silence_stop_secs: Some(10.0),
            ..Default::default()
        })
        .expect("enable recorder");

        let mut tx = ctrl.attach_producer();
        let stop = Arc::new(AtomicBool::new(false));
        let handle = spawn_recorder_drain(Arc::clone(&ctrl), Arc::clone(&stop));

        // Push 2.2 s of continuous loud audio (exceeds the 2.0 s periodic header patch interval)
        // with NO trailing silence so the take stays actively open!
        let frames: Vec<RecorderFrame> = (0..105_600)
            .map(|i| {
                let phase = (i as f32) * 2.0 * std::f32::consts::PI * 440.0 / 48_000.0;
                let s = 0.35 * phase.sin();
                RecorderFrame {
                    wet_l: s,
                    wet_r: -s * 0.5,
                    dry: s * 0.25,
                }
            })
            .collect();
        push_all(&mut tx, &frames);

        let ready = wait_until(Duration::from_secs(5), || {
            let st = ctrl.status();
            st.recording_now && st.active_take_secs >= 2.15
        });
        assert!(ready, "active take did not reach >= 2.15 s");
        assert!(
            ctrl.status().recording_now,
            "take should still be actively recording before close"
        );

        // Read the still-open WAV files directly from disk via hound::WavReader!
        let takes = ctrl.list_takes();
        assert_eq!(takes.len(), 1);
        let wet_path = ctrl.resolve_take_path(&takes[0].filename).expect("wet path");
        let mut wet_reader =
            hound::WavReader::open(&wet_path).expect("active wet WAV must be readable before close");
        assert_eq!(wet_reader.spec().channels, 2);
        assert_eq!(wet_reader.spec().bits_per_sample, 24);
        assert_eq!(wet_reader.spec().sample_rate, 48_000);
        let wet_samples: Vec<i32> = wet_reader
            .samples::<i32>()
            .collect::<Result<Vec<_>, _>>()
            .expect("decode active wet samples");
        assert!(
            wet_samples.len() >= 96_000 * 2,
            "expected >= 2.0 s of patched wet samples on disk before close, got {}",
            wet_samples.len() / 2
        );

        let di_name = takes[0].di_filename.as_ref().expect("active DI filename");
        let di_path = ctrl.resolve_take_path(di_name).expect("DI path");
        let mut di_reader =
            hound::WavReader::open(&di_path).expect("active DI WAV must be readable before close");
        assert_eq!(di_reader.spec().channels, 1);
        assert_eq!(di_reader.spec().bits_per_sample, 24);
        let di_samples: Vec<i32> = di_reader
            .samples::<i32>()
            .collect::<Result<Vec<_>, _>>()
            .expect("decode active DI samples");
        assert!(
            di_samples.len() >= 96_000,
            "expected >= 2.0 s of patched DI samples on disk before close, got {}",
            di_samples.len()
        );

        ctrl.shutdown();
        handle.join().expect("join recorder thread");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn quota_prune_deletes_oldest_takes_when_over_limit() {
        let dir = unique_temp_dir("quota_prune");
        let _ = fs::remove_dir_all(&dir);

        let ctrl = Arc::new(AudioRecorderController::new(dir.clone()));
        ctrl.set_sample_rate(48_000);
        ctrl.set_channel_tag("crunch");
        ctrl.set_config(RecorderConfigUpdate {
            enabled: Some(true),
            record_dry_di: Some(true),
            silence_thresh_db: Some(-55.0),
            silence_stop_secs: Some(2.0),
            ..Default::default()
        })
        .expect("enable recorder");

        // Each take is ~0.5 s tone + 0.75 s tail (+ up to 0.2 s silence pre-roll on later takes)
        // = ~1.25..1.45 s -> ~540..630 KB (wet stereo + dry mono).
        // A 1.4 MB quota fits 2 takes (~1.25 MB) and forces the 3rd take to prune the oldest take.
        let quota_bytes = 1_400_000u64;
        ctrl.set_max_bytes_override(Some(quota_bytes));

        let mut tx = ctrl.attach_producer();
        let stop = Arc::new(AtomicBool::new(false));
        let handle = spawn_recorder_drain(Arc::clone(&ctrl), Arc::clone(&stop));

        let tone = vec![
            RecorderFrame {
                wet_l: 0.4,
                wet_r: 0.4,
                dry: 0.2,
            };
            24_000
        ];
        let silence = vec![RecorderFrame::default(); 105_600];

        // Record Take #1
        push_all(&mut tx, &tone);
        push_all(&mut tx, &silence);
        assert!(wait_until(Duration::from_secs(5), || {
            !ctrl.status().recording_now && ctrl.takes_recorded.load(Ordering::Acquire) >= 1
        }));
        let take1 = ctrl.list_takes()[0].clone();
        std::thread::sleep(Duration::from_millis(50));

        // Record Take #2
        push_all(&mut tx, &tone);
        push_all(&mut tx, &silence);
        assert!(wait_until(Duration::from_secs(5), || {
            !ctrl.status().recording_now && ctrl.takes_recorded.load(Ordering::Acquire) >= 2
        }));
        std::thread::sleep(Duration::from_millis(50));

        // Record Take #3 -> triggers quota auto-prune of Take #1
        push_all(&mut tx, &tone);
        push_all(&mut tx, &silence);
        assert!(wait_until(Duration::from_secs(5), || {
            !ctrl.status().recording_now && ctrl.takes_recorded.load(Ordering::Acquire) >= 3
        }));

        let remaining = ctrl.list_takes();
        assert_eq!(
            remaining.len(),
            2,
            "expected oldest take to be pruned leaving 2 newest takes, got {remaining:?}"
        );
        assert!(
            remaining.iter().all(|t| t.filename != take1.filename),
            "oldest take {} should have been pruned",
            take1.filename
        );
        assert!(
            !dir.join(&take1.filename).exists(),
            "pruned wet WAV should be deleted from disk"
        );
        if let Some(di1) = take1.di_filename {
            assert!(
                !dir.join(&di1).exists(),
                "pruned paired DI WAV should also be deleted from disk"
            );
        }
        assert!(
            ctrl.status().used_bytes <= quota_bytes,
            "used_bytes {} exceeded quota {}",
            ctrl.status().used_bytes,
            quota_bytes
        );

        stop.store(true, Ordering::Release);
        handle.join().expect("join recorder thread");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_take_path_blocks_path_traversal() {
        let base = unique_temp_dir("path_security");
        let rec_dir = base.join("recordings");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&rec_dir).expect("create rec dir");

        let valid_name = "rec_2026-12-29_12-00-00_rhythm.wav";
        let valid_path = rec_dir.join(valid_name);
        fs::write(&valid_path, build_wav24_header(2, 48_000, 0)).expect("write valid wav");

        // Decoy files outside and inside the directory.
        let outside_secret = base.join("rec_2026-12-29_12-00-00_secret.wav");
        fs::write(&outside_secret, b"secret").expect("write decoy");
        fs::write(rec_dir.join("notes.txt"), b"not a wav").expect("write txt");
        fs::create_dir_all(rec_dir.join("sub")).expect("create sub");
        fs::write(rec_dir.join("sub").join(valid_name), b"nested").expect("write nested");

        let ctrl = AudioRecorderController::new(rec_dir.clone());

        assert_eq!(ctrl.resolve_take_path(valid_name), Some(valid_path));

        for bad in [
            "",
            "../rec_2026-12-29_12-00-00_secret.wav",
            "../../etc/passwd",
            "sub/rec_2026-12-29_12-00-00_rhythm.wav",
            "rec_2026-12-29_12-00-00_rhythm.wav/..",
            "rec_..\\secret.wav",
            "/etc/passwd",
            "notes.txt",
            "rec_.wav",
            "rec_missing.wav",
            "rec_2026-12-29_12-00-00_rhythm\0.wav",
            "foo_rec_2026-12-29_12-00-00_rhythm.wav",
        ] {
            assert!(
                ctrl.resolve_take_path(bad).is_none(),
                "resolve_take_path must reject '{bad}'"
            );
        }

        #[cfg(unix)]
        {
            let link_name = "rec_2026-12-29_12-00-01_escape.wav";
            std::os::unix::fs::symlink(&outside_secret, rec_dir.join(link_name))
                .expect("create symlink");
            assert!(
                ctrl.resolve_take_path(link_name).is_none(),
                "resolve_take_path must reject symlinks"
            );
        }

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn finalize_protects_newly_finished_take_even_when_larger_than_quota() {
        let dir = unique_temp_dir("protect_newest");
        let _ = fs::remove_dir_all(&dir);

        let ctrl = Arc::new(AudioRecorderController::new(dir.clone()));
        ctrl.set_sample_rate(48_000);
        ctrl.set_channel_tag("rhythm");
        ctrl.set_config(RecorderConfigUpdate {
            enabled: Some(true),
            record_dry_di: Some(true),
            silence_thresh_db: Some(-55.0),
            silence_stop_secs: Some(2.0),
            ..Default::default()
        })
        .expect("enable recorder");

        // Tiny 100 KB quota: a single ~1.25 s take (~540 KB) exceeds the entire quota!
        ctrl.set_max_bytes_override(Some(100_000));

        let mut tx = ctrl.attach_producer();
        let stop = Arc::new(AtomicBool::new(false));
        let handle = spawn_recorder_drain(Arc::clone(&ctrl), Arc::clone(&stop));

        let tone = vec![
            RecorderFrame {
                wet_l: 0.35,
                wet_r: -0.35,
                dry: 0.2,
            };
            24_000
        ];
        let silence = vec![RecorderFrame::default(); 105_600];

        push_all(&mut tx, &tone);
        push_all(&mut tx, &silence);
        assert!(wait_until(Duration::from_secs(5), || {
            !ctrl.status().recording_now && ctrl.takes_recorded.load(Ordering::Acquire) >= 1
        }));

        let takes = ctrl.list_takes();
        assert_eq!(
            takes.len(),
            1,
            "newly finalized take must never be immediately self-pruned by quota"
        );
        assert!(takes[0].di_filename.is_some());

        stop.store(true, Ordering::Release);
        handle.join().expect("join recorder thread");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn shutdown_flushes_buffered_frames_and_rejects_reenable() {
        let dir = unique_temp_dir("shutdown_flush");
        let _ = fs::remove_dir_all(&dir);

        let ctrl = Arc::new(AudioRecorderController::new(dir.clone()));
        ctrl.set_sample_rate(48_000);
        ctrl.set_channel_tag("lead");
        ctrl.set_config(RecorderConfigUpdate {
            enabled: Some(true),
            record_dry_di: Some(false),
            silence_thresh_db: Some(-55.0),
            silence_stop_secs: Some(10.0),
            ..Default::default()
        })
        .expect("enable recorder");

        let mut tx = ctrl.attach_producer();
        let stop = Arc::new(AtomicBool::new(false));
        let handle = spawn_recorder_drain(Arc::clone(&ctrl), Arc::clone(&stop));

        // Start a take (0.6 s loud), wait until active, then push another 0.5 s and immediately shut down.
        let part1 = vec![
            RecorderFrame {
                wet_l: 0.4,
                wet_r: 0.4,
                dry: 0.2,
            };
            28_800
        ];
        push_all(&mut tx, &part1);
        assert!(wait_until(Duration::from_secs(5), || ctrl.status().recording_now));

        let part2 = vec![
            RecorderFrame {
                wet_l: 0.4,
                wet_r: 0.4,
                dry: 0.2,
            };
            24_000
        ];
        push_all(&mut tx, &part2);
        ctrl.shutdown();
        handle.join().expect("join recorder thread");

        // Re-enabling after shutdown must return an error.
        assert!(ctrl.set_enabled(true).is_err());

        let takes = ctrl.list_takes();
        assert_eq!(takes.len(), 1);
        let path = ctrl.resolve_take_path(&takes[0].filename).unwrap();
        let reader = hound::WavReader::open(&path).unwrap();
        let frames = reader.duration() as usize;
        assert_eq!(
            frames,
            28_800 + 24_000,
            "shutdown must flush all buffered frames before finalizing (got {frames})"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sample_rate_reconnect_drains_old_stream_at_old_rate_before_switching() {
        let dir = unique_temp_dir("sr_reconnect");
        let _ = fs::remove_dir_all(&dir);

        let ctrl = Arc::new(AudioRecorderController::new(dir.clone()));
        ctrl.set_sample_rate(48_000);
        ctrl.set_channel_tag("rhythm");
        ctrl.set_config(RecorderConfigUpdate {
            enabled: Some(true),
            record_dry_di: Some(false),
            silence_thresh_db: Some(-55.0),
            silence_stop_secs: Some(10.0),
            ..Default::default()
        })
        .expect("enable recorder");

        let mut tx48 = ctrl.attach_producer();
        let stop = Arc::new(AtomicBool::new(false));
        let handle = spawn_recorder_drain(Arc::clone(&ctrl), Arc::clone(&stop));

        // 0.6 s @ 48 kHz -> active take opens at 48 kHz
        let tone = RecorderFrame {
            wet_l: 0.35,
            wet_r: 0.35,
            dry: 0.2,
        };
        push_all(&mut tx48, &vec![tone; 28_800]);
        assert!(wait_until(Duration::from_secs(5), || ctrl.status().recording_now));

        // Push extra 0.2 s tail on old 48 kHz producer, then immediately reconnect at 96 kHz!
        push_all(&mut tx48, &vec![tone; 9_600]);
        ctrl.set_sample_rate(96_000);
        let mut tx96 = ctrl.attach_producer();
        push_all(&mut tx96, &vec![tone; 57_600]); // 0.6 s @ 96 kHz

        assert!(wait_until(Duration::from_secs(5), || {
            ctrl.takes_recorded.load(Ordering::Acquire) >= 1 && ctrl.status().recording_now
        }));

        ctrl.shutdown();
        handle.join().expect("join recorder thread");

        let takes = ctrl.list_takes();
        assert_eq!(takes.len(), 2, "expected separate 48 kHz and 96 kHz takes, got {takes:?}");
        let mut specs: Vec<(u32, u32)> = takes
            .iter()
            .map(|t| {
                let p = ctrl.resolve_take_path(&t.filename).unwrap();
                let r = hound::WavReader::open(&p).unwrap();
                (r.spec().sample_rate, r.duration())
            })
            .collect();
        specs.sort_by_key(|(sr, _)| *sr);
        assert_eq!(specs[0], (48_000, 28_800 + 9_600), "old 48 kHz take lost tail frames: {specs:?}");
        assert_eq!(specs[1], (96_000, 57_600), "new 96 kHz take frame count mismatch: {specs:?}");

        let _ = fs::remove_dir_all(&dir);
    }
}
