//! Zero-allocation real-time per-song stereo intro / backing-track player.
//!
//! - Loads mono or stereo `.wav` files (16/24/32-bit int or 32-bit float) on a background
//!   non-RT thread, resamples to the active audio engine sample rate, and delivers an
//!   `Arc<BackingTrackBuffer>` over a lock-free `rtrb` ring channel.
//! - Old buffers are sent back through a recycle ring so the real-time audio thread never
//!   allocates or drops heap memory.
//! - Routes stereo output into both FOH (1–2) and IEM (3–4) before the safety limiters,
//!   with smooth 6 ms raised-cosine fade-in / fade-out and optional sample-accurate Beat-1
//!   IEM Click synchronization.

use std::f32::consts::PI;
use std::io::Cursor;
use std::path::Path;
use std::sync::Arc;

pub const MAX_BACKING_WAV_BYTES: usize = 32 * 1024 * 1024;
const MAX_BACKING_DURATION_SECS: f32 = 600.0; // 10 minutes max

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum BackingCmd {
    PlayToggle = 1,
    Stop = 2,
    StartFromTop = 3,
}

impl BackingCmd {
    #[inline(always)]
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::PlayToggle),
            2 => Some(Self::Stop),
            3 => Some(Self::StartFromTop),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct BackingTrackBuffer {
    pub name: String,
    pub sample_rate: f32,
    pub frames: Vec<[f32; 2]>,
}

impl BackingTrackBuffer {
    pub fn duration_secs(&self) -> f32 {
        if self.sample_rate > 1.0 {
            self.frames.len() as f32 / self.sample_rate
        } else {
            0.0
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct BackingStatus {
    pub loaded: bool,
    pub playing: bool,
    pub pos_secs: f32,
    pub len_secs: f32,
}

/// Sanitize a user-uploaded backing track filename into a safe single-segment `.wav` name.
pub fn sanitize_track_filename(raw: &str) -> String {
    let base = Path::new(raw)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("intro.wav");
    let stem = base
        .strip_suffix(".wav")
        .or_else(|| base.strip_suffix(".WAV"))
        .unwrap_or(base);
    let mut clean: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(80)
        .collect();
    clean = clean.trim_matches('_').to_string();
    if clean.is_empty() {
        clean = "intro".to_string();
    }
    format!("{clean}.wav")
}

/// Validate raw uploaded `.wav` bytes before writing to `config_dir/tracks/`.
/// Returns `(sample_rate, channels, duration_secs)`.
pub fn validate_backing_wav_bytes(bytes: &[u8]) -> Result<(u32, u16, f32), String> {
    if bytes.is_empty() {
        return Err("Uploaded WAV file is empty".to_string());
    }
    if bytes.len() > MAX_BACKING_WAV_BYTES {
        return Err("Backing track exceeds 32 MB limit".to_string());
    }
    let reader = hound::WavReader::new(Cursor::new(bytes))
        .map_err(|e| format!("Invalid WAV file: {e}"))?;
    let spec = reader.spec();
    let ch = spec.channels;
    if ch == 0 || ch > 2 {
        return Err(format!("Unsupported channel count ({ch}) — use mono or stereo WAV"));
    }
    if spec.sample_rate < 8_000 || spec.sample_rate > 192_000 {
        return Err(format!("Unsupported sample rate ({} Hz)", spec.sample_rate));
    }
    let total_samples = reader.len();
    let frames = total_samples / (ch as u32);
    if frames == 0 {
        return Err("WAV file contains zero audio frames".to_string());
    }
    let dur = frames as f32 / spec.sample_rate as f32;
    if dur > MAX_BACKING_DURATION_SECS {
        return Err(format!(
            "Backing track is too long ({dur:.1}s > {MAX_BACKING_DURATION_SECS:.0}s limit)"
        ));
    }
    Ok((spec.sample_rate, ch, dur))
}

/// Load a `.wav` file from disk into stereo `f32` frames resampled cleanly to `target_sr`.
pub fn load_backing_wav(path: &Path, target_sr: f64) -> Result<BackingTrackBuffer, String> {
    let bytes = std::fs::read(path)
        .map_err(|e| format!("Failed reading backing track '{}': {e}", path.display()))?;
    let (src_sr, ch, _dur) = validate_backing_wav_bytes(&bytes)?;
    let mut reader = hound::WavReader::new(Cursor::new(&bytes))
        .map_err(|e| format!("Invalid WAV file: {e}"))?;
    let spec = reader.spec();
    let raw: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => reader
            .samples::<f32>()
            .filter_map(Result::ok)
            .map(|s| if s.is_finite() { s.clamp(-1.5, 1.5) } else { 0.0 })
            .collect(),
        hound::SampleFormat::Int => {
            let shift = spec.bits_per_sample.saturating_sub(1).min(31);
            let scale = 1.0 / ((1_u64 << shift) as f32).max(1.0);
            reader
                .samples::<i32>()
                .filter_map(Result::ok)
                .map(|s| (s as f32 * scale).clamp(-1.5, 1.5))
                .collect()
        }
    };
    let ch_u = ch as usize;
    let src_frames = raw.len() / ch_u;
    if src_frames == 0 {
        return Err("Backing WAV decoded zero frames".to_string());
    }
    let mut stereo: Vec<[f32; 2]> = Vec::with_capacity(src_frames);
    if ch_u == 1 {
        for &s in &raw[..src_frames] {
            stereo.push([s, s]);
        }
    } else {
        for i in 0..src_frames {
            stereo.push([raw[i * ch_u], raw[i * ch_u + 1]]);
        }
    }

    let dst_sr = target_sr.clamp(8_000.0, 384_000.0);
    let frames = if ((src_sr as f64) - dst_sr).abs() > 1.0 {
        let ratio = (src_sr as f64) / dst_sr;
        let out_len = ((stereo.len() as f64) / ratio).ceil().max(1.0) as usize;
        let mut resampled = Vec::with_capacity(out_len);
        for i in 0..out_len {
            let pos = i as f64 * ratio;
            let idx = pos.floor() as usize;
            let frac = (pos - idx as f64) as f32;
            let a = stereo.get(idx).copied().unwrap_or([0.0, 0.0]);
            let b = stereo.get(idx + 1).copied().unwrap_or(a);
            resampled.push([
                a[0] + (b[0] - a[0]) * frac,
                a[1] + (b[1] - a[1]) * frac,
            ]);
        }
        resampled
    } else {
        stereo
    };

    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("intro.wav")
        .to_string();

    Ok(BackingTrackBuffer {
        name,
        sample_rate: dst_sr as f32,
        frames,
    })
}

/// Real-time stereo backing-track player owned by `RackDspProcessor` (zero RT heap allocations).
pub struct BackingPlayer {
    sr: f32,
    active: Option<Arc<BackingTrackBuffer>>,
    pos: usize,
    playing: bool,
    fading_out: bool,
    fade_pos: u32,
    fade_len: u32,
    last_frame: [f32; 2],
    level_smooth: f32,
    level_alpha: f32,
}

impl BackingPlayer {
    pub fn new(sample_rate: f32) -> Self {
        let sr = sample_rate.max(8_000.0);
        let fade_len = (sr * 0.006).round().max(1.0) as u32;
        Self {
            sr,
            active: None,
            pos: 0,
            playing: false,
            fading_out: false,
            fade_pos: fade_len,
            fade_len,
            last_frame: [0.0, 0.0],
            level_smooth: 0.5,
            level_alpha: 1.0 / (0.010 * sr).max(1.0),
        }
    }

    /// Swap in a preloaded backing track (or `None` to unload), returning the previous buffer
    /// so the caller can push it into a non-RT recycle queue without dropping on the audio thread.
    pub fn swap_track(
        &mut self,
        next: Option<Arc<BackingTrackBuffer>>,
    ) -> Option<Arc<BackingTrackBuffer>> {
        if self.playing {
            self.playing = false;
            self.fading_out = true;
            self.fade_pos = 0;
        }
        self.pos = 0;
        std::mem::replace(&mut self.active, next)
    }

    /// Handle a transport command. Returns `true` if playback just started from sample 0
    /// (used to sync Beat 1 of the IEM metronome on the exact same sample!).
    pub fn handle_command(&mut self, cmd: BackingCmd) -> bool {
        match cmd {
            BackingCmd::PlayToggle => {
                if self.playing {
                    self.playing = false;
                    self.fading_out = true;
                    self.fade_pos = 0;
                    false
                } else if self.active.as_ref().is_some_and(|b| !b.frames.is_empty()) {
                    self.pos = 0;
                    self.playing = true;
                    self.fading_out = false;
                    self.fade_pos = 0;
                    true
                } else {
                    false
                }
            }
            BackingCmd::StartFromTop => {
                if self.active.as_ref().is_some_and(|b| !b.frames.is_empty()) {
                    self.pos = 0;
                    self.playing = true;
                    self.fading_out = false;
                    self.fade_pos = 0;
                    true
                } else {
                    false
                }
            }
            BackingCmd::Stop => {
                if self.playing {
                    self.playing = false;
                    self.fading_out = true;
                    self.fade_pos = 0;
                }
                false
            }
        }
    }

    #[inline(always)]
    pub fn process_sample(&mut self, level_db: f32) -> (f32, f32) {
        let target_gain = 10.0_f32.powf(level_db.clamp(-24.0, 6.0) / 20.0);
        self.level_smooth += (target_gain - self.level_smooth) * self.level_alpha;

        if self.playing {
            if let Some(ref buf) = self.active
                && self.pos < buf.frames.len()
            {
                let frame = buf.frames[self.pos];
                self.pos += 1;
                let fade_in = if self.fade_pos < self.fade_len {
                    self.fade_pos += 1;
                    let frac = self.fade_pos as f32 / self.fade_len as f32;
                    0.5 * (1.0 - (PI * frac).cos())
                } else {
                    1.0
                };
                let l = frame[0] * self.level_smooth * fade_in;
                let r = frame[1] * self.level_smooth * fade_in;
                self.last_frame = [l, r];
                if self.pos >= buf.frames.len() {
                    self.playing = false;
                    self.fading_out = true;
                    self.fade_pos = 0;
                }
                return (l, r);
            }
            self.playing = false;
        }

        if self.fading_out {
            if self.fade_pos < self.fade_len {
                self.fade_pos += 1;
                let frac = self.fade_pos as f32 / self.fade_len as f32;
                let env = 0.5 * (1.0 + (PI * frac).cos());
                return (self.last_frame[0] * env, self.last_frame[1] * env);
            }
            self.fading_out = false;
            self.last_frame = [0.0, 0.0];
        }

        (0.0, 0.0)
    }

    pub fn status(&self) -> BackingStatus {
        match self.active {
            Some(ref buf) => BackingStatus {
                loaded: true,
                playing: self.playing,
                pos_secs: self.pos as f32 / self.sr,
                len_secs: buf.duration_secs(),
            },
            None => BackingStatus::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_stereo_wav(sr: u32, frames: usize) -> Vec<u8> {
        let mut cursor = Cursor::new(Vec::new());
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: sr,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        {
            let mut w = hound::WavWriter::new(&mut cursor, spec).unwrap();
            for i in 0..frames {
                let t = i as f32 / sr as f32;
                let l = ((2.0 * PI * 220.0 * t).sin() * 0.5 * 32_767.0) as i16;
                let r = ((2.0 * PI * 330.0 * t).sin() * 0.5 * 32_767.0) as i16;
                w.write_sample(l).unwrap();
                w.write_sample(r).unwrap();
            }
            w.finalize().unwrap();
        }
        cursor.into_inner()
    }

    #[test]
    fn backing_wav_resamples_and_plays_cleanly_to_eof() {
        let dir = std::env::temp_dir().join("obsidian7_backing_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("intro_pad.wav");
        let wav = make_stereo_wav(44_100, 4_410); // 100 ms @ 44.1 kHz
        std::fs::write(&path, &wav).unwrap();

        let (sr, ch, dur) = validate_backing_wav_bytes(&wav).unwrap();
        assert_eq!(sr, 44_100);
        assert_eq!(ch, 2);
        assert!((dur - 0.1).abs() < 0.005);

        let buf = load_backing_wav(&path, 48_000.0).unwrap();
        assert!((buf.frames.len() as f32 - 4800.0).abs() <= 4.0);

        let mut player = BackingPlayer::new(48_000.0);
        assert!(player.swap_track(Some(Arc::new(buf))).is_none());
        assert!(player.handle_command(BackingCmd::PlayToggle));
        assert!(player.status().playing);

        let mut peak_l = 0.0_f32;
        let mut peak_r = 0.0_f32;
        for _ in 0..5200 {
            let (l, r) = player.process_sample(0.0);
            assert!(l.is_finite() && r.is_finite());
            peak_l = peak_l.max(l.abs());
            peak_r = peak_r.max(r.abs());
        }
        assert!(peak_l > 0.3 && peak_r > 0.3);
        assert!(!player.status().playing, "player must auto-stop at EOF");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sanitize_track_filename_strips_traversal() {
        assert_eq!(sanitize_track_filename("../../evil intro!.WAV"), "evil_intro.wav");
        assert_eq!(sanitize_track_filename("..."), "intro.wav");
    }
}
