//! **Obsidian-7 Tone Match** — Offline Multi-Core Preset & Residual Cab IR Creator.
//!
//! Matches any reference guitar clip WAV (e.g., an isolated album guitar stem) using
//! real Obsidian-7 amp/boost/tone-stack/Mark-V-EQ/cab controls across all CPU cores,
//! optionally synthesizes a gentle minimum-phase residual cab IR (`--match-ir`),
//! exports a native `.json` preset compatible with both VST3/CLAP and the Pi 5 PWA,
//! and writes loudness-matched A/B audition WAVs plus a band-by-band spectral report.

use obsidian_7::dsp::amp::{AmpChannel, AmpControl, BoostMode, DualAmpVoice, MetalAmp};
use obsidian_7::dsp::cab::{
    BuiltinCab, CabConvolver, MAX_IR_SAMPLES, align_ir_to_reference, load_wav_ir, normalize_ir,
    synthesize_builtin_ir,
};
use obsidian_7::dsp::gate::NoiseGate;
use obsidian_7::dsp::mark_eq::MarkGraphicEq;
use obsidian_7::dsp::sneap_eq::PostCabPolish;
use obsidian_7::preset::{ChannelStrip, ObsidianPreset};
use obsidian_7::rack::engine::{RackDspProcessor, builtin_demo_riff};
use obsidian_7::rack::state::{RackParams, RackShared};
use serde::{Deserialize, Serialize};
use std::f64::consts::{LN_10, PI};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const TARGET_SR: u32 = 48_000;
const TARGET_SR_F32: f32 = 48_000.0;
const TARGET_SR_F64: f64 = 48_000.0;
const FFT_SIZE: usize = 4096;
const FFT_HOP: usize = 2048;
const N_BANDS: usize = 30;
const N_CONT: usize = 15;
const OPT_SLICE_SEC: f32 = 4.0;
const DEFAULT_REF_DUR_SEC: f32 = 10.0;
const MAX_DI_RENDER_SEC: f32 = 10.0;
const TARGET_ACTIVE_RMS_DBFS: f32 = -14.0;

static MATCH_SCRATCH_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// ============================================================================
// CLI Configuration
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChannelMode {
    Auto,
    Fixed(AmpChannel),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Budget {
    Fast,
    Normal,
    Thorough,
}

impl Budget {
    fn as_str(self) -> &'static str {
        match self {
            Budget::Fast => "fast",
            Budget::Normal => "normal",
            Budget::Thorough => "thorough",
        }
    }

    /// `(phase_1a_screen, de_pop, de_gens, polish_rounds)`
    fn schedule(self) -> (usize, usize, usize, usize) {
        match self {
            Budget::Fast => (88, 22, 8, 2),
            Budget::Normal => (180, 34, 17, 3),
            Budget::Thorough => (320, 48, 30, 4),
        }
    }
}

#[derive(Debug, Clone)]
struct CliConfig {
    ref_path: PathBuf,
    ref_start: f32,
    ref_dur: f32,
    di_path: Option<PathBuf>,
    no_di_norm: bool,
    name: Option<String>,
    channel_mode: ChannelMode,
    ir_dir: Option<PathBuf>,
    match_ir: bool,
    max_ir_db: f32,
    out_dir: Option<PathBuf>,
    out_preset: Option<PathBuf>,
    out_ir: Option<PathBuf>,
    budget: Budget,
    seed: u64,
    threads: usize,
}

fn print_usage() {
    println!(
        "\
Obsidian-7 Tone Match — Offline Multi-Core Preset & Residual Cab IR Creator

USAGE:
  tone-match --ref <PATH> [OPTIONS]

REQUIRED:
  --ref <PATH>          Reference guitar WAV (mono/stereo, 16/24/32-bit int or float)

OPTIONS:
  --ref-start <SEC>     Start offset in seconds for slicing --ref (default: 0.0)
  --ref-dur <SEC>       Max duration in seconds to analyze from --ref (default: 10.0)
  --di <PATH>           Your guitar DI WAV (default: built-in 8s real metal DI)
  --no-di-norm          Preserve original DI level instead of normalizing to -9.0 dBFS
  --name <STRING>       Preset name (default: derived from --ref filename)
  --channel <MODE>      auto | rhythm | crunch | lead | clean | acoustic (default: auto)
  --ir-dir <DIR>        Additional directory of custom .wav cab IRs to search
  --match-ir            Enable Stage 2 minimum-phase residual cab IR synthesis
  --max-ir-db <FLOAT>   Max residual cab IR correction in dB, 0.5..=6.0 (default: 4.0)
  --out-dir <DIR>       Output directory (default: eval/tone_match/<slug>)
  --out-preset <PATH>   Explicit path for exported .json preset
  --out-ir <PATH>       Explicit path for Stage 2 residual .wav cab IR
  --budget <LEVEL>      fast | normal | thorough (default: normal)
  --seed <U64>          Deterministic PRNG seed (default: 42)
  --threads <N>         Worker thread count (default: all available CPU cores)
  -h, --help            Print this help message"
    );
}

fn parse_cli(args: &[String]) -> Result<Option<CliConfig>, String> {
    let default_threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);

    let mut ref_path: Option<PathBuf> = None;
    let mut ref_start: f32 = 0.0;
    let mut ref_dur: f32 = DEFAULT_REF_DUR_SEC;
    let mut di_path: Option<PathBuf> = None;
    let mut no_di_norm = false;
    let mut name: Option<String> = None;
    let mut channel_mode = ChannelMode::Auto;
    let mut ir_dir: Option<PathBuf> = None;
    let mut match_ir = false;
    let mut max_ir_db: f32 = 4.0;
    let mut out_dir: Option<PathBuf> = None;
    let mut out_preset: Option<PathBuf> = None;
    let mut out_ir: Option<PathBuf> = None;
    let mut budget = Budget::Normal;
    let mut seed: u64 = 42;
    let mut threads: usize = default_threads;

    let mut i = 1usize;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "-h" || arg == "--help" {
            print_usage();
            return Ok(None);
        }

        let (flag, inline_val) = match arg.split_once('=') {
            Some((f, v)) => (f, Some(v)),
            None => (arg, None),
        };

        let next_val = |idx: &mut usize, inline: Option<&str>, flag_name: &str| -> Result<String, String> {
            if let Some(v) = inline {
                Ok(v.to_string())
            } else {
                *idx += 1;
                args.get(*idx)
                    .cloned()
                    .ok_or_else(|| format!("Missing value for {flag_name}"))
            }
        };

        match flag {
            "--ref" => {
                ref_path = Some(PathBuf::from(next_val(&mut i, inline_val, "--ref")?));
            }
            "--ref-start" => {
                let s = next_val(&mut i, inline_val, "--ref-start")?;
                ref_start = s
                    .parse::<f32>()
                    .map_err(|_| format!("Invalid --ref-start '{s}'"))?;
                if !ref_start.is_finite() || ref_start < 0.0 {
                    return Err("--ref-start must be >= 0.0".to_string());
                }
            }
            "--ref-dur" => {
                let s = next_val(&mut i, inline_val, "--ref-dur")?;
                ref_dur = s
                    .parse::<f32>()
                    .map_err(|_| format!("Invalid --ref-dur '{s}'"))?;
                if !ref_dur.is_finite() || ref_dur < 0.25 {
                    return Err("--ref-dur must be >= 0.25".to_string());
                }
            }
            "--di" => {
                di_path = Some(PathBuf::from(next_val(&mut i, inline_val, "--di")?));
            }
            "--no-di-norm" => {
                no_di_norm = true;
            }
            "--name" => {
                let s = next_val(&mut i, inline_val, "--name")?;
                if !s.trim().is_empty() {
                    name = Some(s.trim().to_string());
                }
            }
            "--channel" => {
                let s = next_val(&mut i, inline_val, "--channel")?.to_ascii_lowercase();
                channel_mode = match s.as_str() {
                    "auto" => ChannelMode::Auto,
                    "rhythm" => ChannelMode::Fixed(AmpChannel::Rhythm),
                    "crunch" => ChannelMode::Fixed(AmpChannel::Crunch),
                    "lead" => ChannelMode::Fixed(AmpChannel::Lead),
                    "clean" => ChannelMode::Fixed(AmpChannel::Clean),
                    "acoustic" => ChannelMode::Fixed(AmpChannel::Acoustic),
                    _ => {
                        return Err(format!(
                            "Invalid --channel '{s}' (expected auto|rhythm|crunch|lead|clean|acoustic)"
                        ));
                    }
                };
            }
            "--ir-dir" => {
                ir_dir = Some(PathBuf::from(next_val(&mut i, inline_val, "--ir-dir")?));
            }
            "--match-ir" => {
                match_ir = true;
            }
            "--max-ir-db" => {
                let s = next_val(&mut i, inline_val, "--max-ir-db")?;
                let v = s
                    .parse::<f32>()
                    .map_err(|_| format!("Invalid --max-ir-db '{s}'"))?;
                if !v.is_finite() {
                    return Err("--max-ir-db must be finite".to_string());
                }
                max_ir_db = v.clamp(0.5, 6.0);
            }
            "--out-dir" => {
                out_dir = Some(PathBuf::from(next_val(&mut i, inline_val, "--out-dir")?));
            }
            "--out-preset" => {
                out_preset = Some(PathBuf::from(next_val(&mut i, inline_val, "--out-preset")?));
            }
            "--out-ir" => {
                out_ir = Some(PathBuf::from(next_val(&mut i, inline_val, "--out-ir")?));
            }
            "--budget" => {
                let s = next_val(&mut i, inline_val, "--budget")?.to_ascii_lowercase();
                budget = match s.as_str() {
                    "fast" => Budget::Fast,
                    "normal" => Budget::Normal,
                    "thorough" => Budget::Thorough,
                    _ => {
                        return Err(format!(
                            "Invalid --budget '{s}' (expected fast|normal|thorough)"
                        ));
                    }
                };
            }
            "--seed" => {
                let s = next_val(&mut i, inline_val, "--seed")?;
                seed = s
                    .parse::<u64>()
                    .map_err(|_| format!("Invalid --seed '{s}'"))?;
            }
            "--threads" => {
                let s = next_val(&mut i, inline_val, "--threads")?;
                threads = s
                    .parse::<usize>()
                    .map_err(|_| format!("Invalid --threads '{s}'"))?;
                if threads == 0 {
                    return Err("--threads must be >= 1".to_string());
                }
            }
            other => {
                return Err(format!("Unknown argument '{other}' (use --help for usage)"));
            }
        }
        i += 1;
    }

    let ref_path =
        ref_path.ok_or_else(|| "Missing required --ref <PATH> argument (use --help)".to_string())?;

    Ok(Some(CliConfig {
        ref_path,
        ref_start,
        ref_dur,
        di_path,
        no_di_norm,
        name,
        channel_mode,
        ir_dir,
        match_ir,
        max_ir_db,
        out_dir,
        out_preset,
        out_ir,
        budget,
        seed,
        threads,
    }))
}

fn slugify(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_us = false;
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_us = false;
        } else if !prev_us && !out.is_empty() {
            out.push('_');
            prev_us = true;
        }
    }
    let trimmed = out.trim_matches('_').to_string();
    if trimmed.is_empty() {
        "tone_match".to_string()
    } else {
        trimmed
    }
}

// ============================================================================
// Deterministic PRNG (SplitMix64)
// ============================================================================

#[derive(Debug, Clone)]
struct Rng {
    state: u64,
}

impl Rng {
    fn new(seed: u64) -> Self {
        Self {
            state: seed ^ 0x9E37_79B9_7F4A_7C15,
        }
    }

    #[inline]
    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    #[inline]
    fn next_f32(&mut self) -> f32 {
        // Uniform in [0.0, 1.0)
        ((self.next_u64() >> 40) as f32) * (1.0 / 16_777_216.0)
    }

    #[inline]
    fn range_f32(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.next_f32()
    }

    #[inline]
    fn usize(&mut self, bound: usize) -> usize {
        if bound <= 1 {
            0
        } else {
            (self.next_u64() as usize) % bound
        }
    }

    #[inline]
    fn chance(&mut self, p: f32) -> bool {
        self.next_f32() < p
    }
}

// ============================================================================
// Audio I/O & Resampling (48 kHz Mono)
// ============================================================================

fn resample_cubic(input: &[f32], src_sr: u32, dst_sr: u32) -> Vec<f32> {
    if input.is_empty() || src_sr == dst_sr {
        return input.to_vec();
    }
    let ratio = src_sr as f64 / dst_sr as f64;
    let out_len = ((input.len() as f64) / ratio).round().max(1.0) as usize;
    let n = input.len();
    let sample_at = |idx: isize| -> f32 {
        let clamped = idx.clamp(0, (n - 1) as isize) as usize;
        input[clamped]
    };
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let pos = i as f64 * ratio;
        let idx = pos.floor() as isize;
        let t = (pos - idx as f64) as f32;
        let y0 = sample_at(idx - 1);
        let y1 = sample_at(idx);
        let y2 = sample_at(idx + 1);
        let y3 = sample_at(idx + 2);
        let a0 = -0.5 * y0 + 1.5 * y1 - 1.5 * y2 + 0.5 * y3;
        let a1 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
        let a2 = -0.5 * y0 + 0.5 * y2;
        let a3 = y1;
        out.push(((a0 * t + a1) * t + a2) * t + a3);
    }
    out
}

fn load_wav_mono_48k(
    path: &Path,
    start_sec: f32,
    max_dur_sec: f32,
) -> Result<(Vec<f32>, u32, u16), String> {
    let mut reader = hound::WavReader::open(path)
        .map_err(|e| format!("Failed to open WAV '{}': {e}", path.display()))?;
    let spec = reader.spec();
    if spec.sample_rate < 8_000 || spec.sample_rate > 384_000 {
        return Err(format!(
            "Unsupported sample rate {} Hz in '{}'",
            spec.sample_rate,
            path.display()
        ));
    }
    let channels = spec.channels.max(1) as usize;
    let src_sr = spec.sample_rate;
    let start_frame = (start_sec as f64 * src_sr as f64).round() as usize;
    let max_frames = (max_dur_sec as f64 * src_sr as f64).round().max(1.0) as usize;

    let interleaved: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => reader
            .samples::<f32>()
            .map(|r| r.map(|v| if v.is_finite() { v } else { 0.0 }))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("Failed reading float WAV '{}': {e}", path.display()))?,
        hound::SampleFormat::Int => {
            if spec.bits_per_sample == 0 || spec.bits_per_sample > 32 {
                return Err(format!(
                    "Unsupported PCM bit depth {} in '{}'",
                    spec.bits_per_sample,
                    path.display()
                ));
            }
            let max_val =
                ((1_i64 << (spec.bits_per_sample.saturating_sub(1).min(31))) as f32).max(1.0);
            reader
                .samples::<i32>()
                .map(|r| r.map(|v| v as f32 / max_val))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("Failed reading PCM WAV '{}': {e}", path.display()))?
        }
    };

    let total_frames = interleaved.len() / channels;
    if total_frames == 0 {
        return Err(format!("WAV '{}' has no audio frames", path.display()));
    }
    if start_frame >= total_frames {
        return Err(format!(
            "--ref-start ({start_sec:.2}s) exceeds clip duration ({:.2}s) for '{}'",
            total_frames as f64 / src_sr as f64,
            path.display()
        ));
    }

    let end_frame = (start_frame + max_frames).min(total_frames);
    let mut mono = Vec::with_capacity(end_frame - start_frame);
    for frame in start_frame..end_frame {
        let mut sum = 0.0_f32;
        for c in 0..channels {
            sum += interleaved[frame * channels + c];
        }
        mono.push(sum / channels as f32);
    }

    let resampled = resample_cubic(&mono, src_sr, TARGET_SR);
    if resampled.len() < FFT_SIZE {
        return Err(format!(
            "Audio slice from '{}' is too short ({:.3}s < {:.3}s minimum)",
            path.display(),
            resampled.len() as f64 / TARGET_SR_F64,
            FFT_SIZE as f64 / TARGET_SR_F64
        ));
    }
    Ok((resampled, src_sr, spec.channels))
}

fn peak_normalize_di(samples: &mut [f32], target_dbfs: f32) {
    let peak = samples.iter().map(|s| s.abs()).fold(0.0_f32, f32::max);
    if peak > 1e-6 {
        let target_lin = 10.0_f32.powf(target_dbfs / 20.0);
        let scale = target_lin / peak;
        for s in samples.iter_mut() {
            *s *= scale;
        }
    }
}

/// Select the most active contiguous window of length `<= max_sec` from a 48 kHz DI clip
/// so optimization spends every millisecond on real playing rather than silent tails.
fn select_active_opt_slice(di: &[f32], max_sec: f32) -> Vec<f32> {
    let win_len = ((max_sec * TARGET_SR_F32).round() as usize).max(FFT_SIZE * 2);
    if di.len() <= win_len {
        return di.to_vec();
    }

    let step = (0.25 * TARGET_SR_F32) as usize;
    let frame = 1024usize;
    let n_frames = di.len() / frame;
    let mut rms = vec![0.0_f32; n_frames];
    let mut peak_rms = 0.0_f32;
    for (i, slot) in rms.iter_mut().enumerate() {
        let start = i * frame;
        let sq: f64 = di[start..start + frame]
            .iter()
            .map(|&s| (s as f64) * (s as f64))
            .sum();
        let r = (sq / frame as f64).sqrt() as f32;
        peak_rms = peak_rms.max(r);
        *slot = r;
    }
    let thresh = (peak_rms * 0.0316228).max(1e-5);

    let mut best_start = 0usize;
    let mut best_score = -1.0_f64;
    let mut start = 0usize;
    while start + win_len <= di.len() {
        let f0 = start / frame;
        let f1 = ((start + win_len) / frame).min(n_frames);
        let mut active_cnt = 0usize;
        let mut energy = 0.0_f64;
        for &r in &rms[f0..f1] {
            if r >= thresh {
                active_cnt += 1;
                energy += r as f64;
            }
        }
        let score = active_cnt as f64 + 0.25 * energy;
        if score > best_score {
            best_score = score;
            best_start = start;
        }
        start += step;
    }

    let mut slice = di[best_start..best_start + win_len].to_vec();
    // Apply 15 ms cosine fade-in/out to prevent boundary click
    let fade = ((0.015 * TARGET_SR_F32) as usize).min(slice.len() / 4);
    for i in 0..fade {
        let g = 0.5 * (1.0 - (PI as f32 * i as f32 / fade as f32).cos());
        slice[i] *= g;
        let tail_idx = slice.len() - 1 - i;
        slice[tail_idx] *= g;
    }
    slice
}

fn active_rms_48k(samples: &[f32]) -> f32 {
    let win = (0.040 * TARGET_SR_F32) as usize; // 40 ms
    let mut frame_rms = Vec::new();
    let mut peak_rms = 0.0_f64;
    for chunk in samples.chunks(win) {
        if chunk.len() < win / 2 {
            continue;
        }
        let sq: f64 = chunk.iter().map(|&s| (s as f64) * (s as f64)).sum();
        let r = (sq / chunk.len() as f64).sqrt();
        if r > peak_rms {
            peak_rms = r;
        }
        frame_rms.push((sq, chunk.len(), r));
    }
    let thresh = (peak_rms * 0.0316228).max(1e-5);
    let mut sum_sq = 0.0_f64;
    let mut count = 0usize;
    for (sq, len, r) in frame_rms {
        if r >= thresh {
            sum_sq += sq;
            count += len;
        }
    }
    if count == 0 {
        return 1e-6;
    }
    (sum_sq / count as f64).sqrt() as f32
}

/// Loudness-match mono audio to `TARGET_ACTIVE_RMS_DBFS` (-14.0 dBFS) with peak protection (-0.5 dBFS).
fn loudness_match_mono(samples: &[f32]) -> (Vec<f32>, f32) {
    let rms = active_rms_48k(samples).max(1e-6);
    let target_rms = 10.0_f32.powf(TARGET_ACTIVE_RMS_DBFS / 20.0);
    let raw_gain = target_rms / rms;
    let peak = samples.iter().map(|s| s.abs()).fold(0.0_f32, f32::max).max(1e-6);
    let safe_gain = raw_gain.min(0.944 / peak);
    let out: Vec<f32> = samples
        .iter()
        .map(|&s| (s * safe_gain).clamp(-0.999, 0.999))
        .collect();
    let applied_db = 20.0 * safe_gain.max(1e-6).log10();
    (out, applied_db)
}

fn write_mono_wav_24(path: &Path, samples: &[f32], sr: u32) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Failed creating dir '{}': {e}", parent.display()))?;
    }
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: sr,
        bits_per_sample: 24,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(path, spec)
        .map_err(|e| format!("Failed creating WAV '{}': {e}", path.display()))?;
    let scale = 8_388_607.0_f32;
    for &s in samples {
        let clamped = if s.is_finite() {
            s.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        writer
            .write_sample((clamped * scale).round() as i32)
            .map_err(|e| format!("Failed writing WAV '{}': {e}", path.display()))?;
    }
    writer
        .finalize()
        .map_err(|e| format!("Failed finalizing WAV '{}': {e}", path.display()))
}

// ============================================================================
// Self-Contained f64 Radix-2 FFT & Psychoacoustic Feature Extractor
// ============================================================================

/// In-place iterative Cooley-Tukey radix-2 FFT (`n` must be a power of 2).
fn fft_radix2_f64(re: &mut [f64], im: &mut [f64], inverse: bool) {
    let n = re.len();
    debug_assert!(n.is_power_of_two() && im.len() == n);

    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }

    let sign = if inverse { 1.0 } else { -1.0 };
    let mut len = 2usize;
    while len <= n {
        let half = len >> 1;
        let ang = sign * 2.0 * PI / len as f64;
        let wlen_re = ang.cos();
        let wlen_im = ang.sin();
        let mut i = 0usize;
        while i < n {
            let mut w_re = 1.0_f64;
            let mut w_im = 0.0_f64;
            for k in 0..half {
                let u_re = re[i + k];
                let u_im = im[i + k];
                let v_re = re[i + k + half] * w_re - im[i + k + half] * w_im;
                let v_im = re[i + k + half] * w_im + im[i + k + half] * w_re;
                re[i + k] = u_re + v_re;
                im[i + k] = u_im + v_im;
                re[i + k + half] = u_re - v_re;
                im[i + k + half] = u_im - v_im;
                let next_re = w_re * wlen_re - w_im * wlen_im;
                let next_im = w_re * wlen_im + w_im * wlen_re;
                w_re = next_re;
                w_im = next_im;
            }
            i += len;
        }
        len <<= 1;
    }

    if inverse {
        let inv_n = 1.0 / n as f64;
        for k in 0..n {
            re[k] *= inv_n;
            im[k] *= inv_n;
        }
    }
}

/// 30 log-spaced 1/3-octave band centers spanning `63 Hz .. 10 kHz`.
fn band_centers_hz() -> [f64; N_BANDS] {
    let mut out = [0.0_f64; N_BANDS];
    let ratio = 10_000.0_f64 / 63.0_f64;
    for (k, slot) in out.iter_mut().enumerate() {
        *slot = 63.0 * ratio.powf(k as f64 / (N_BANDS - 1) as f64);
    }
    out
}

/// Perceptual frequency importance weights across the 30 bands.
fn band_weights(centers: &[f64; N_BANDS]) -> [f64; N_BANDS] {
    let mut w = [1.0_f64; N_BANDS];
    for (i, &f) in centers.iter().enumerate() {
        w[i] = if f < 100.0 {
            0.70
        } else if f < 220.0 {
            1.00
        } else if f < 700.0 {
            1.15
        } else if f <= 4200.0 {
            1.35
        } else if f <= 7600.0 {
            1.05
        } else {
            0.70
        };
    }
    w
}

/// Precomputed bin ranges & Hann window for fast 4096-point feature extraction.
struct AnalysisPlan {
    hann: Vec<f64>,
    centers: [f64; N_BANDS],
    weights: [f64; N_BANDS],
    band_bins: [(usize, usize); N_BANDS],
    norm_mask: [bool; N_BANDS],
    sub_bins: (usize, usize),
    fizz_bins: (usize, usize),
}

impl AnalysisPlan {
    fn new(sr: f64) -> Self {
        let hann: Vec<f64> = (0..FFT_SIZE)
            .map(|i| 0.5 * (1.0 - (2.0 * PI * i as f64 / FFT_SIZE as f64).cos()))
            .collect();
        let centers = band_centers_hz();
        let weights = band_weights(&centers);
        let bin_hz = sr / FFT_SIZE as f64;
        let half_bw = 2.0_f64.powf(1.0 / 6.0); // ±1/6 octave (full 1/3-octave bandwidth)

        let mut band_bins = [(1usize, 1usize); N_BANDS];
        let mut norm_mask = [false; N_BANDS];
        for i in 0..N_BANDS {
            let fc = centers[i];
            let lo = ((fc / half_bw) / bin_hz).floor() as usize;
            let hi = ((fc * half_bw) / bin_hz).ceil() as usize;
            let b0 = lo.clamp(1, FFT_SIZE / 2);
            let b1 = hi.clamp(b0, FFT_SIZE / 2);
            band_bins[i] = (b0, b1);
            norm_mask[i] = (200.0..=4000.0).contains(&fc);
        }

        let sub_b0 = ((30.0 / bin_hz).floor() as usize).clamp(1, FFT_SIZE / 2);
        let sub_b1 = ((75.0 / bin_hz).ceil() as usize).clamp(sub_b0, FFT_SIZE / 2);
        let fizz_b0 = ((8500.0 / bin_hz).floor() as usize).clamp(1, FFT_SIZE / 2);
        let fizz_b1 = ((16_000.0 / bin_hz).ceil() as usize).clamp(fizz_b0, FFT_SIZE / 2);

        Self {
            hann,
            centers,
            weights,
            band_bins,
            norm_mask,
            sub_bins: (sub_b0, sub_b1),
            fizz_bins: (fizz_b0, fizz_b1),
        }
    }
}

/// Lightweight 2nd-order Direct Form II Transposed biquad for fast 4-band crest analysis.
#[derive(Debug, Clone, Copy)]
struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}

impl Biquad {
    fn highpass(sr: f32, freq: f32) -> Self {
        let w0 = 2.0 * std::f32::consts::PI * (freq / sr).clamp(0.0005, 0.45);
        let cosw = w0.cos();
        let alpha = w0.sin() * std::f32::consts::FRAC_1_SQRT_2;
        let a0 = 1.0 + alpha;
        Self {
            b0: ((1.0 + cosw) * 0.5) / a0,
            b1: -(1.0 + cosw) / a0,
            b2: ((1.0 + cosw) * 0.5) / a0,
            a1: (-2.0 * cosw) / a0,
            a2: (1.0 - alpha) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    fn lowpass(sr: f32, freq: f32) -> Self {
        let w0 = 2.0 * std::f32::consts::PI * (freq / sr).clamp(0.0005, 0.45);
        let cosw = w0.cos();
        let alpha = w0.sin() * std::f32::consts::FRAC_1_SQRT_2;
        let a0 = 1.0 + alpha;
        Self {
            b0: ((1.0 - cosw) * 0.5) / a0,
            b1: (1.0 - cosw) / a0,
            b2: ((1.0 - cosw) * 0.5) / a0,
            a1: (-2.0 * cosw) / a0,
            a2: (1.0 - alpha) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    #[inline(always)]
    fn process(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }
}

fn percentile_sorted(sorted: &[f64], frac: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let pos = (frac.clamp(0.0, 1.0) * (sorted.len() - 1) as f64).clamp(0.0, (sorted.len() - 1) as f64);
    let lo = pos.floor() as usize;
    let hi = pos.ceil() as usize;
    let t = pos - lo as f64;
    sorted[lo] * (1.0 - t) + sorted[hi] * t
}

/// Riff-independent psychoacoustic descriptor for a guitar clip.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ToneFeatures {
    active_frames: usize,
    /// Median (p50) active log-magnitude across 30 1/3-octave bands (zero-mean over 200 Hz..4 kHz).
    p50_db: [f64; N_BANDS],
    /// Bright/transient (p90) active log-magnitude relative to the same p50 200 Hz..4 kHz mean.
    p90_db: [f64; N_BANDS],
    /// Median active crest factor (peak/RMS in dB) across 4 broad bands:
    /// `[80-250 Hz, 250-1000 Hz, 1-3.5 kHz, 3.5-8 kHz]`.
    crest_bands_db: [f64; 4],
    /// Sub-bass energy (<75 Hz) relative to 200 Hz..4 kHz mean.
    sub_below_75_db: f64,
    /// High-frequency fizz energy (>8.5 kHz) relative to 200 Hz..4 kHz mean.
    fizz_above_8500_db: f64,
}

fn extract_features(samples: &[f32], plan: &AnalysisPlan) -> ToneFeatures {
    if samples.len() < FFT_SIZE {
        return ToneFeatures {
            active_frames: 0,
            p50_db: [0.0; N_BANDS],
            p90_db: [0.0; N_BANDS],
            crest_bands_db: [10.0; 4],
            sub_below_75_db: -40.0,
            fizz_above_8500_db: -40.0,
        };
    }

    // Pass 1: compute frame RMS values to establish the -30 dB active-frame threshold
    let mut frame_starts = Vec::new();
    let mut frame_rms = Vec::new();
    let mut pos = 0usize;
    while pos + FFT_SIZE <= samples.len() {
        let fr = &samples[pos..pos + FFT_SIZE];
        let sq: f64 = fr.iter().map(|&s| (s as f64) * (s as f64)).sum();
        let r = (sq / FFT_SIZE as f64).sqrt();
        frame_starts.push(pos);
        frame_rms.push(r);
        pos += FFT_HOP;
    }

    let mut rms_sorted = frame_rms.clone();
    rms_sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let peak_rms = percentile_sorted(&rms_sorted, 0.98);
    let active_thresh = (peak_rms * 0.031_622_776_6).max(1e-5); // -30 dB relative to peak RMS

    let mut per_band: Vec<Vec<f64>> = (0..N_BANDS).map(|_| Vec::new()).collect();
    let mut sub_vals = Vec::new();
    let mut fizz_vals = Vec::new();

    let mut re = vec![0.0_f64; FFT_SIZE];
    let mut im = vec![0.0_f64; FFT_SIZE];
    let mut psd = vec![0.0_f64; FFT_SIZE / 2 + 1];
    let mut active_frames = 0usize;

    for (&start, &r) in frame_starts.iter().zip(frame_rms.iter()) {
        if r < active_thresh {
            continue;
        }
        let fr = &samples[start..start + FFT_SIZE];
        for i in 0..FFT_SIZE {
            re[i] = fr[i] as f64 * plan.hann[i];
            im[i] = 0.0;
        }
        fft_radix2_f64(&mut re, &mut im, false);
        for k in 0..=FFT_SIZE / 2 {
            psd[k] = re[k] * re[k] + im[k] * im[k];
        }

        for b in 0..N_BANDS {
            let (b0, b1) = plan.band_bins[b];
            let sum: f64 = psd[b0..=b1].iter().sum();
            let mean_p = sum / (b1 - b0 + 1) as f64;
            per_band[b].push(10.0 * (mean_p + 1e-22).log10());
        }

        let (sb0, sb1) = plan.sub_bins;
        let sub_mean = psd[sb0..=sb1].iter().sum::<f64>() / (sb1 - sb0 + 1) as f64;
        sub_vals.push(10.0 * (sub_mean + 1e-22).log10());

        let (fb0, fb1) = plan.fizz_bins;
        let fizz_mean = psd[fb0..=fb1].iter().sum::<f64>() / (fb1 - fb0 + 1) as f64;
        fizz_vals.push(10.0 * (fizz_mean + 1e-22).log10());

        active_frames += 1;
    }

    if active_frames == 0 {
        return ToneFeatures {
            active_frames: 0,
            p50_db: [0.0; N_BANDS],
            p90_db: [0.0; N_BANDS],
            crest_bands_db: [10.0; 4],
            sub_below_75_db: -40.0,
            fizz_above_8500_db: -40.0,
        };
    }

    let mut raw_p50 = [0.0_f64; N_BANDS];
    let mut raw_p90 = [0.0_f64; N_BANDS];
    for b in 0..N_BANDS {
        per_band[b].sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        raw_p50[b] = percentile_sorted(&per_band[b], 0.50);
        raw_p90[b] = percentile_sorted(&per_band[b], 0.90);
    }

    // Normalize both p50 and p90 to zero mean of p50 across 200 Hz..4 kHz
    let mut ref_sum = 0.0_f64;
    let mut ref_cnt = 0usize;
    for b in 0..N_BANDS {
        if plan.norm_mask[b] {
            ref_sum += raw_p50[b];
            ref_cnt += 1;
        }
    }
    let ref_level = if ref_cnt > 0 {
        ref_sum / ref_cnt as f64
    } else {
        0.0
    };

    let mut p50_db = [0.0_f64; N_BANDS];
    let mut p90_db = [0.0_f64; N_BANDS];
    for b in 0..N_BANDS {
        p50_db[b] = raw_p50[b] - ref_level;
        p90_db[b] = raw_p90[b] - ref_level;
    }

    sub_vals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    fizz_vals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let sub_below_75_db = percentile_sorted(&sub_vals, 0.50) - ref_level;
    let fizz_above_8500_db = percentile_sorted(&fizz_vals, 0.50) - ref_level;

    // Pass 2: 4-band dynamic crest factor on active 40 ms windows
    let crest_bands_db = extract_multiband_crest(samples, active_thresh as f32);

    ToneFeatures {
        active_frames,
        p50_db,
        p90_db,
        crest_bands_db,
        sub_below_75_db,
        fizz_above_8500_db,
    }
}

fn extract_multiband_crest(samples: &[f32], active_thresh: f32) -> [f64; 4] {
    const BANDS: [(f32, f32); 4] = [
        (80.0, 250.0),
        (250.0, 1000.0),
        (1000.0, 3500.0),
        (3500.0, 8000.0),
    ];
    let win = (0.040 * TARGET_SR_F32) as usize; // 1920 samples (40 ms)
    let hop = win / 2; // 960 samples (20 ms)

    // Pre-mark active 40 ms windows from broadband RMS
    let mut active_windows = Vec::new();
    let mut pos = 0usize;
    while pos + win <= samples.len() {
        let sq: f64 = samples[pos..pos + win]
            .iter()
            .map(|&s| (s as f64) * (s as f64))
            .sum();
        let r = (sq / win as f64).sqrt() as f32;
        if r >= active_thresh {
            active_windows.push(pos);
        }
        pos += hop;
    }
    if active_windows.is_empty() {
        return [10.0; 4];
    }

    let mut out = [10.0_f64; 4];
    let mut filtered = vec![0.0_f32; samples.len()];
    let mut crests = Vec::with_capacity(active_windows.len());

    for (bi, &(lo, hi)) in BANDS.iter().enumerate() {
        let mut hp = Biquad::highpass(TARGET_SR_F32, lo);
        let mut lp = Biquad::lowpass(TARGET_SR_F32, hi);
        for (dst, &src) in filtered.iter_mut().zip(samples.iter()) {
            *dst = lp.process(hp.process(src));
        }

        crests.clear();
        for &w0 in &active_windows {
            let mut pk = 0.0_f32;
            let mut sq = 0.0_f64;
            for &s in &filtered[w0..w0 + win] {
                let a = s.abs();
                if a > pk {
                    pk = a;
                }
                sq += (s as f64) * (s as f64);
            }
            let rms = (sq / win as f64).sqrt() as f32;
            if rms > 1e-6 && pk > rms {
                let crest_db = 20.0 * (pk as f64 / rms as f64).log10();
                crests.push(crest_db.clamp(1.0, 26.0));
            }
        }
        if !crests.is_empty() {
            crests.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            out[bi] = percentile_sorted(&crests, 0.50);
        }
    }
    out
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct MatchMetrics {
    total_loss: f64,
    mean_abs_err_db: f64,
    core_mean_abs_err_db: f64,
    max_abs_err_db: f64,
    p50_wrms_db: f64,
    p90_wrms_db: f64,
    crest_rms_db: f64,
    reg_penalty: f64,
    band_err_db: [f64; N_BANDS],
}

fn evaluate_feature_loss(
    cand: &ToneFeatures,
    target: &ToneFeatures,
    plan: &AnalysisPlan,
    reg_penalty: f64,
) -> MatchMetrics {
    if cand.active_frames == 0 {
        return MatchMetrics {
            total_loss: 1_000.0 + reg_penalty,
            mean_abs_err_db: 60.0,
            core_mean_abs_err_db: 60.0,
            max_abs_err_db: 60.0,
            p50_wrms_db: 60.0,
            p90_wrms_db: 60.0,
            crest_rms_db: 20.0,
            reg_penalty,
            band_err_db: [60.0; N_BANDS],
        };
    }

    let mut band_err_db = [0.0_f64; N_BANDS];
    let mut w_sum = 0.0_f64;
    let mut p50_wsq = 0.0_f64;
    let mut p90_wsq = 0.0_f64;
    let mut abs_sum = 0.0_f64;
    let mut core_abs_sum = 0.0_f64;
    let mut core_cnt = 0usize;
    let mut max_abs = 0.0_f64;

    for b in 0..N_BANDS {
        let d50 = cand.p50_db[b] - target.p50_db[b];
        let d90 = cand.p90_db[b] - target.p90_db[b];
        band_err_db[b] = d50;
        let w = plan.weights[b];
        w_sum += w;
        p50_wsq += w * d50 * d50;
        p90_wsq += w * d90 * d90;

        let ad = d50.abs();
        abs_sum += ad;
        if ad > max_abs {
            max_abs = ad;
        }
        if (100.0..=8000.0).contains(&plan.centers[b]) {
            core_abs_sum += ad;
            core_cnt += 1;
        }
    }

    // Spectral tilt / local slope match (captures cab resonances & mid scoop shape independently of riff notes)
    let mut slope_sq = 0.0_f64;
    for b in 0..(N_BANDS - 1) {
        let cs = cand.p50_db[b + 1] - cand.p50_db[b];
        let ts = target.p50_db[b + 1] - target.p50_db[b];
        let ds = cs - ts;
        slope_sq += ds * ds;
    }
    let slope_rms = (slope_sq / (N_BANDS - 1) as f64).sqrt();

    let p50_wrms = (p50_wsq / w_sum).sqrt();
    let p90_wrms = (p90_wsq / w_sum).sqrt();

    let mut crest_sq = 0.0_f64;
    for i in 0..4 {
        let dc = cand.crest_bands_db[i] - target.crest_bands_db[i];
        crest_sq += dc * dc;
    }
    let crest_rms = (crest_sq / 4.0).sqrt();

    // Fizz (>8.5 kHz) and sub-mud (<75 Hz) asymmetric guards (heavier penalty for excess fizz/sub)
    let fizz_excess = (cand.fizz_above_8500_db - target.fizz_above_8500_db).max(0.0);
    let sub_excess = (cand.sub_below_75_db - target.sub_below_75_db).max(0.0);
    let guard_loss = 0.08 * fizz_excess * fizz_excess
        + 0.06 * (cand.fizz_above_8500_db - target.fizz_above_8500_db).abs()
        + 0.08 * sub_excess * sub_excess
        + 0.05 * (cand.sub_below_75_db - target.sub_below_75_db).abs();

    let total_loss =
        1.00 * p50_wrms + 0.34 * p90_wrms + 0.32 * slope_rms + 0.42 * crest_rms + guard_loss + reg_penalty;

    MatchMetrics {
        total_loss,
        mean_abs_err_db: abs_sum / N_BANDS as f64,
        core_mean_abs_err_db: if core_cnt > 0 {
            core_abs_sum / core_cnt as f64
        } else {
            abs_sum / N_BANDS as f64
        },
        max_abs_err_db: max_abs,
        p50_wrms_db: p50_wrms,
        p90_wrms_db: p90_wrms,
        crest_rms_db: crest_rms,
        reg_penalty,
        band_err_db,
    }
}

// ============================================================================
// Cabinet Pool & Pre-Aligned IR Cache
// ============================================================================

#[derive(Debug, Clone)]
enum CabSource {
    Builtin(BuiltinCab),
    Custom { name: String, path: PathBuf },
}

#[derive(Debug, Clone)]
struct CabEntry {
    source: CabSource,
    label: String,
    ir: Vec<f32>,
}

struct CabPool {
    entries: Vec<CabEntry>,
    /// Pre-aligned `ir_b` relative to `ir_a` for every `(a, b)` pair (`aligned[a * n + b]`).
    aligned_pairs: Vec<Vec<f32>>,
}

impl CabPool {
    fn build(ir_dir: Option<&Path>) -> Result<Self, String> {
        let builtins = [
            BuiltinCab::ObsidianV30,
            BuiltinCab::ShadowDark,
            BuiltinCab::GreenbackVintage,
            BuiltinCab::GlassOpen,
            BuiltinCab::AlnicoBlue,
            BuiltinCab::AcousticDread,
            BuiltinCab::AcousticConcert,
        ];
        let mut entries = Vec::new();
        for cab in builtins {
            entries.push(CabEntry {
                source: CabSource::Builtin(cab),
                label: cab.name().to_string(),
                ir: synthesize_builtin_ir(cab, TARGET_SR_F64),
            });
        }

        if let Some(dir) = ir_dir {
            if !dir.is_dir() {
                return Err(format!("--ir-dir '{}' is not a directory", dir.display()));
            }
            let mut wav_paths: Vec<PathBuf> = std::fs::read_dir(dir)
                .map_err(|e| format!("Failed reading --ir-dir '{}': {e}", dir.display()))?
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| {
                    p.is_file()
                        && p.extension()
                            .and_then(|e| e.to_str())
                            .is_some_and(|e| e.eq_ignore_ascii_case("wav"))
                })
                .collect();
            wav_paths.sort();

            for path in wav_paths {
                match load_wav_ir(&path, TARGET_SR_F64) {
                    Ok(loaded) => {
                        entries.push(CabEntry {
                            source: CabSource::Custom {
                                name: loaded.name.clone(),
                                path,
                            },
                            label: loaded.name,
                            ir: loaded.samples,
                        });
                    }
                    Err(err) => {
                        eprintln!("Warning: skipping custom IR '{}': {err}", path.display());
                    }
                }
            }
        }

        let n = entries.len();
        let mut aligned_pairs = Vec::with_capacity(n * n);
        for a in 0..n {
            for b in 0..n {
                if a == b {
                    aligned_pairs.push(entries[a].ir.clone());
                } else {
                    aligned_pairs.push(align_ir_to_reference(&entries[a].ir, &entries[b].ir));
                }
            }
        }

        Ok(Self {
            entries,
            aligned_pairs,
        })
    }

    fn len(&self) -> usize {
        self.entries.len()
    }

    /// Build the exact linear-blended mono IR matching `Obsidian-7`'s dual-cab mixer.
    fn blended_ir(&self, cab_a: usize, cab_b: usize, blend: f32, dual_enabled: bool) -> Vec<f32> {
        let ir_a = &self.entries[cab_a].ir;
        if !dual_enabled || cab_a == cab_b {
            return ir_a.clone();
        }
        let bl = blend.clamp(0.0, 1.0);
        if bl <= 0.04 {
            return ir_a.clone();
        }
        let n = self.entries.len();
        let ir_b = &self.aligned_pairs[cab_a * n + cab_b];
        if bl >= 0.96 {
            return ir_b.clone();
        }
        let len = ir_a.len().max(ir_b.len());
        let mut out = vec![0.0_f32; len];
        for (i, slot) in out.iter_mut().enumerate() {
            let a = ir_a.get(i).copied().unwrap_or(0.0);
            let b = ir_b.get(i).copied().unwrap_or(0.0);
            *slot = a * (1.0 - bl) + b * bl;
        }
        out
    }

    /// Candidate cab indices suited to the channel mode (avoids wasting early screening
    /// evaluations on Acoustic cabs when matching heavy electric channels, while still
    /// including all custom IRs).
    fn preferred_indices(&self, channel_mode: ChannelMode) -> Vec<usize> {
        const NUM_BUILTINS: usize = 7;
        match channel_mode {
            ChannelMode::Fixed(AmpChannel::Acoustic) => {
                let mut v = vec![5, 6, 3]; // AcousticDread, AcousticConcert, GlassOpen
                for i in NUM_BUILTINS..self.entries.len() {
                    v.push(i);
                }
                v
            }
            ChannelMode::Fixed(AmpChannel::Clean) => {
                let mut v = vec![3, 4, 2, 0, 1, 5, 6];
                for i in NUM_BUILTINS..self.entries.len() {
                    v.push(i);
                }
                v
            }
            _ => {
                // Electric heavy/crunch/lead: V30, ShadowDark, Greenback, GlassOpen, AlnicoBlue + custom IRs
                let mut v = vec![0, 1, 2, 3, 4];
                for i in NUM_BUILTINS..self.entries.len() {
                    v.push(i);
                }
                v
            }
        }
    }
}

fn builtin_cab_id(cab: BuiltinCab) -> &'static str {
    match cab {
        BuiltinCab::ObsidianV30 => "obsidian_v30",
        BuiltinCab::ShadowDark => "shadow_dark",
        BuiltinCab::GlassOpen => "glass_open",
        BuiltinCab::AlnicoBlue => "alnico_blue",
        BuiltinCab::GreenbackVintage => "greenback_4x12",
        BuiltinCab::AcousticDread => "acoustic_dread",
        BuiltinCab::AcousticConcert => "acoustic_concert",
    }
}

fn channel_id(ch: AmpChannel) -> &'static str {
    match ch {
        AmpChannel::Acoustic => "acoustic",
        AmpChannel::Clean => "clean",
        AmpChannel::Crunch => "crunch",
        AmpChannel::Rhythm => "rhythm",
        AmpChannel::Lead => "lead",
    }
}

fn boost_mode_id(mode: BoostMode) -> &'static str {
    match mode {
        BoostMode::Od808 => "od808",
        BoostMode::Grind33 => "grind33",
        BoostMode::TcPre => "tc_pre",
        BoostMode::RatFuzz => "rat_fuzz",
    }
}

fn dual_voice_id(voice: DualAmpVoice) -> &'static str {
    match voice {
        DualAmpVoice::Grind5150 => "grind_5150",
        DualAmpVoice::RectoModern => "recto_modern",
        DualAmpVoice::CleanClarity => "clean_clarity",
        DualAmpVoice::Valvestate8100 => "valvestate_8100",
    }
}

// ============================================================================
// Candidate Genome & ObsidianPreset Conversion
// ============================================================================

const ALL_BOOST_OPTS: [Option<BoostMode>; 5] = [
    None,
    Some(BoostMode::Od808),
    Some(BoostMode::Grind33),
    Some(BoostMode::TcPre),
    Some(BoostMode::RatFuzz),
];

const ALL_DUAL_VOICES: [DualAmpVoice; 4] = [
    DualAmpVoice::Grind5150,
    DualAmpVoice::RectoModern,
    DualAmpVoice::CleanClarity,
    DualAmpVoice::Valvestate8100,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DiscreteRig {
    channel: AmpChannel,
    boost_opt: Option<BoostMode>,
    dual_voice: DualAmpVoice,
    cab_a: usize,
    cab_b: usize,
    room_thump: bool,
}

/// Normalized continuous parameters `[0.0..=1.0]` for clean Differential Evolution & Pattern Search.
/// Indices:
/// 0: gain (`0.08..=0.95`)
/// 1: tight_hz (`60.0..=350.0`)
/// 2: dual_amp_blend (`0.0..=0.90`, snapped to 0 if `< 0.05`)
/// 3: bass (`0.05..=0.95`)
/// 4: mid (`0.05..=0.95`)
/// 5: treble (`0.05..=0.95`)
/// 6: depth (`0.05..=0.95`)
/// 7: presence (`0.05..=0.95`)
/// 8: mark_eq_80 (`-12.0..=+12.0`)
/// 9: mark_eq_240 (`-12.0..=+12.0`)
/// 10: mark_eq_750 (`-12.0..=+12.0`)
/// 11: mark_eq_2200 (`-12.0..=+12.0`)
/// 12: mark_eq_6600 (`-12.0..=+12.0`)
/// 13: cab_blend (`0.0..=1.0`)
/// 14: chug_tamer (`0.0..=0.85`)
#[derive(Debug, Clone, Copy)]
struct Candidate {
    disc: DiscreteRig,
    u: [f32; N_CONT],
}

#[derive(Debug, Clone, Copy)]
struct DecodedParams {
    channel: AmpChannel,
    boost: bool,
    boost_mode: BoostMode,
    tight_hz: f32,
    gain: f32,
    dual_amp_enabled: bool,
    dual_amp_voice: DualAmpVoice,
    dual_amp_blend: f32,
    bass: f32,
    mid: f32,
    treble: f32,
    depth: f32,
    presence: f32,
    mark_eq_enabled: bool,
    mark_eq: [f32; 5],
    cab_a: usize,
    cab_b: usize,
    dual_cab_enabled: bool,
    cab_blend: f32,
    chug_tamer: f32,
    room_thump: bool,
}

impl Candidate {
    fn decode(&self) -> DecodedParams {
        let lerp = |u: f32, lo: f32, hi: f32| lo + u.clamp(0.0, 1.0) * (hi - lo);

        let gain = lerp(self.u[0], 0.08, 0.95);
        let tight_hz = lerp(self.u[1], 60.0, 350.0);
        let raw_dual = lerp(self.u[2], 0.0, 0.90);
        let (dual_amp_enabled, dual_amp_blend) =
            if self.disc.channel.supports_preamp_blend() && raw_dual >= 0.06 {
                (true, raw_dual)
            } else {
                (false, 0.0)
            };

        let bass = lerp(self.u[3], 0.05, 0.95);
        let mid = lerp(self.u[4], 0.05, 0.95);
        let treble = lerp(self.u[5], 0.05, 0.95);
        let depth = lerp(self.u[6], 0.05, 0.95);
        let presence = lerp(self.u[7], 0.05, 0.95);

        let mut mark_eq = [
            lerp(self.u[8], -12.0, 12.0),
            lerp(self.u[9], -12.0, 12.0),
            lerp(self.u[10], -12.0, 12.0),
            lerp(self.u[11], -12.0, 12.0),
            lerp(self.u[12], -12.0, 12.0),
        ];
        // Cleanly zero tiny near-zero sliders so presets look tidy
        for g in &mut mark_eq {
            if g.abs() < 0.15 {
                *g = 0.0;
            }
        }
        let mark_eq_enabled = mark_eq.iter().any(|&g| g.abs() >= 0.15);

        let raw_cab_blend = self.u[13].clamp(0.0, 1.0);
        let (cab_a, cab_b, dual_cab_enabled, cab_blend) = if self.disc.cab_a == self.disc.cab_b {
            (self.disc.cab_a, self.disc.cab_b, false, 0.50)
        } else if raw_cab_blend <= 0.05 {
            (self.disc.cab_a, self.disc.cab_b, false, 0.0)
        } else if raw_cab_blend >= 0.95 {
            (self.disc.cab_b, self.disc.cab_a, false, 0.0)
        } else {
            (self.disc.cab_a, self.disc.cab_b, true, raw_cab_blend)
        };

        let chug_tamer = lerp(self.u[14], 0.0, 0.85);
        let (boost, boost_mode) = match self.disc.boost_opt {
            Some(m) => (true, m),
            None => (false, BoostMode::Od808),
        };

        DecodedParams {
            channel: self.disc.channel,
            boost,
            boost_mode,
            tight_hz,
            gain,
            dual_amp_enabled,
            dual_amp_voice: self.disc.dual_voice,
            dual_amp_blend,
            bass,
            mid,
            treble,
            depth,
            presence,
            mark_eq_enabled,
            mark_eq,
            cab_a,
            cab_b,
            dual_cab_enabled,
            cab_blend,
            chug_tamer,
            room_thump: self.disc.room_thump,
        }
    }

    /// Mild regularization prior discouraging extreme self-canceling EQ or extreme knob pegging
    /// so generated presets feel naturally dialed by a producer.
    fn regularization_penalty(&self) -> f64 {
        let d = self.decode();
        let mut pen = 0.0_f64;

        // 1. Penalize self-canceling EQ pairs
        let bass_push = (d.bass as f64 - 0.5) * 2.0 + (d.depth as f64 - 0.5) * 1.4;
        let eq80 = d.mark_eq[0] as f64 / 12.0;
        let cancel_low = -(bass_push * eq80);
        if cancel_low > 0.12 {
            pen += 0.22 * (cancel_low - 0.12);
        }

        let mid_push = (d.mid as f64 - 0.5) * 2.0;
        let eq750 = d.mark_eq[2] as f64 / 12.0;
        let cancel_mid = -(mid_push * eq750);
        if cancel_mid > 0.12 {
            pen += 0.22 * (cancel_mid - 0.12);
        }

        let hi_push = (d.treble as f64 - 0.5) * 2.0 + (d.presence as f64 - 0.5) * 1.4;
        let eq6600 = d.mark_eq[4] as f64 / 12.0;
        let cancel_hi = -(hi_push * eq6600);
        if cancel_hi > 0.12 {
            pen += 0.22 * (cancel_hi - 0.12);
        }

        // 2. Mild L2 penalty on extreme Mark EQ excursions (keeps sliders musical)
        let eq_l2: f64 = d
            .mark_eq
            .iter()
            .map(|&g| {
                let n = g as f64 / 12.0;
                n * n
            })
            .sum();
        pen += 0.045 * eq_l2;

        // 3. Mild quartic penalty on pegging tone stack knobs hard against 0 or 10
        for &knob in &[d.bass, d.mid, d.treble, d.depth, d.presence] {
            let dev = ((knob as f64 - 0.5) / 0.45).abs();
            if dev > 0.72 {
                let ex = dev - 0.72;
                pen += 0.15 * ex * ex;
            }
        }

        // 4. Mild penalty for marginal blend ratios (encourages clean 0% or decisive blends)
        if d.dual_amp_enabled && d.dual_amp_blend < 0.14 {
            pen += 0.04 * (0.14 - d.dual_amp_blend as f64);
        }
        if d.dual_cab_enabled {
            let edge = d.cab_blend.min(1.0 - d.cab_blend) as f64;
            if edge < 0.12 {
                pen += 0.04 * (0.12 - edge);
            }
        }

        pen
    }

    fn to_obsidian_preset(
        self,
        pool: &CabPool,
        preset_name: &str,
        matched_ir_override: Option<(&Path, &str)>,
    ) -> ObsidianPreset {
        let d = self.decode();
        let ch_str = channel_id(d.channel);
        let strip_def = ChannelStrip::default_for(ch_str);

        let mut p = ObsidianPreset {
            name: Some(preset_name.to_string()),
            channel: ch_str.to_string(),
            gate_thresh_db: strip_def.gate_thresh_db,
            gate_release_ms: strip_def.gate_release_ms,
            boost: d.boost,
            boost_mode: boost_mode_id(d.boost_mode).to_string(),
            tight_hz: (d.tight_hz * 10.0).round() / 10.0,
            gain: (d.gain * 1000.0).round() / 1000.0,
            dual_amp_enabled: d.dual_amp_enabled,
            dual_amp_voice: dual_voice_id(d.dual_amp_voice).to_string(),
            dual_amp_blend: (d.dual_amp_blend * 1000.0).round() / 1000.0,
            bass: (d.bass * 1000.0).round() / 1000.0,
            mid: (d.mid * 1000.0).round() / 1000.0,
            treble: (d.treble * 1000.0).round() / 1000.0,
            depth: (d.depth * 1000.0).round() / 1000.0,
            presence: (d.presence * 1000.0).round() / 1000.0,
            oversample_4x: true,
            mark_eq_enabled: d.mark_eq_enabled,
            mark_eq_80: (d.mark_eq[0] * 10.0).round() / 10.0,
            mark_eq_240: (d.mark_eq[1] * 10.0).round() / 10.0,
            mark_eq_750: (d.mark_eq[2] * 10.0).round() / 10.0,
            mark_eq_2200: (d.mark_eq[3] * 10.0).round() / 10.0,
            mark_eq_6600: (d.mark_eq[4] * 10.0).round() / 10.0,
            cab_enabled: true,
            cab_auto_align: true,
            cab_spread: 0.0,
            chug_tamer: (d.chug_tamer * 1000.0).round() / 1000.0,
            room_thump: d.room_thump,
            ..Default::default()
        };

        // Populate Cab A
        match &pool.entries[d.cab_a].source {
            CabSource::Builtin(cab) => {
                p.builtin_cab = builtin_cab_id(*cab).to_string();
                p.active_ir_name = cab.name().to_string();
                p.custom_ir_path = None;
            }
            CabSource::Custom { name, path } => {
                p.builtin_cab = "obsidian_v30".to_string();
                p.active_ir_name = name.clone();
                let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.clone());
                p.custom_ir_path = Some(resolved.to_string_lossy().to_string());
            }
        }

        // Populate Cab B
        p.dual_cab_enabled = d.dual_cab_enabled;
        p.cab_blend = (d.cab_blend * 1000.0).round() / 1000.0;
        match &pool.entries[d.cab_b].source {
            CabSource::Builtin(cab) => {
                p.builtin_cab_b = builtin_cab_id(*cab).to_string();
                p.active_ir_b_name = cab.name().to_string();
                p.custom_ir_b_path = None;
            }
            CabSource::Custom { name, path } => {
                p.builtin_cab_b = "greenback_4x12".to_string();
                p.active_ir_b_name = name.clone();
                let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.clone());
                p.custom_ir_b_path = Some(resolved.to_string_lossy().to_string());
            }
        }

        // If Stage 2 residual IR is provided, attach it as Cab A custom IR (keeping builtin_cab
        // as Stage 1's winning built-in fallback) and disable dual cab since both cabs are baked in.
        if let Some((ir_path, ir_label)) = matched_ir_override {
            let resolved = std::fs::canonicalize(ir_path).unwrap_or_else(|_| ir_path.to_path_buf());
            p.custom_ir_path = Some(resolved.to_string_lossy().to_string());
            p.active_ir_name = ir_label.to_string();
            p.dual_cab_enabled = false;
        }

        p.clamp_all();
        p
    }
}

// ============================================================================
// Fast Thread-Local Signal Chain Evaluator (Exact Obsidian-7 Core DSP)
// ============================================================================

struct FastRig {
    gate: NoiseGate,
    amp: MetalAmp,
    mark_eq: MarkGraphicEq,
    cab: CabConvolver,
    polish: PostCabPolish,
    block_buf: Vec<f32>,
}

impl FastRig {
    fn new(initial_ir: &[f32]) -> Self {
        let mut cab = CabConvolver::new();
        cab.prepare(1024, initial_ir);
        Self {
            gate: NoiseGate::new(TARGET_SR_F32),
            amp: MetalAmp::new(TARGET_SR_F64),
            mark_eq: MarkGraphicEq::new(TARGET_SR_F64),
            cab,
            polish: PostCabPolish::new(TARGET_SR_F32),
            block_buf: vec![0.0; 1024],
        }
    }

    fn render_amp_only(&mut self, di: &[f32], d: &DecodedParams) -> Vec<f32> {
        self.gate.reset();
        self.amp.reset();

        let strip_def = ChannelStrip::default_for(channel_id(d.channel));
        let ctrl = AmpControl {
            channel: d.channel,
            gain: d.gain,
            tight_hz: d.tight_hz,
            boost: d.boost,
            boost_mode: d.boost_mode,
            bass: d.bass,
            mid: d.mid,
            treble: d.treble,
            depth: d.depth,
            presence: d.presence,
            oversample: true,
            dual_amp: d.dual_amp_enabled,
            dual_voice: d.dual_amp_voice,
            dual_blend: d.dual_amp_blend,
        };

        // Settle boost_mix / dual_mix crossfades cleanly on 1024 silent samples
        for _ in 0..1024 {
            let _ = self.amp.process(0.0, &ctrl);
        }

        let mut amped = Vec::with_capacity(di.len());
        for &s in di {
            let (gated, _) =
                self.gate
                    .process(s, strip_def.gate_thresh_db, strip_def.gate_release_ms);
            amped.push(self.amp.process(gated, &ctrl));
        }
        amped
    }

    fn render_post_amp(
        &mut self,
        amped: &[f32],
        d: &DecodedParams,
        ir_mix: &[f32],
    ) -> Vec<f32> {
        self.mark_eq.reset();
        self.cab.reset();
        self.cab.set_ir_realtime(ir_mix);
        self.polish.reset();

        // Settle Mark EQ bypass_mix and PostCabPolish room_mix crossfades
        for _ in 0..1024 {
            let _ = self.mark_eq.process(0.0, d.mark_eq_enabled, d.mark_eq);
            let _ = self.polish.process(0.0, d.chug_tamer, true, d.room_thump);
        }

        let mut out = Vec::with_capacity(amped.len());
        let mut pos = 0usize;
        while pos < amped.len() {
            let chunk = (amped.len() - pos).min(self.block_buf.len());
            for i in 0..chunk {
                self.block_buf[i] =
                    self.mark_eq
                        .process(amped[pos + i], d.mark_eq_enabled, d.mark_eq);
            }
            self.cab.process_block_in_place(&mut self.block_buf[..chunk]);
            for i in 0..chunk {
                let (y, _) =
                    self.polish
                        .process(self.block_buf[i], d.chug_tamer, true, d.room_thump);
                out.push(y);
            }
            pos += chunk;
        }
        out
    }

    fn render_full(&mut self, di: &[f32], d: &DecodedParams, ir_mix: &[f32]) -> Vec<f32> {
        let amped = self.render_amp_only(di, d);
        self.render_post_amp(&amped, d, ir_mix)
    }
}

/// Exact production `RackDspProcessor` offline mono render for final A/B WAV exports & reporting.
fn render_with_rack_dsp(di: &[f32], preset: &ObsidianPreset, ir_a: &[f32], ir_b: Option<&[f32]>) -> Vec<f32> {
    let seq = MATCH_SCRATCH_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let scratch_guard = TempDirGuard(std::env::temp_dir().join(format!(
        "obsidian7_tone_match_scratch_{}_{}_{}",
        std::process::id(),
        nanos,
        seq
    )));
    let (shared, _rx, _rec) = RackShared::new_in_dir(scratch_guard.0.clone());

    let mut params = RackParams {
        tone: preset.clone(),
        foh_room_thump: preset.room_thump,
        iem_room_thump: preset.room_thump,
        ..Default::default()
    };
    params.clamp_all();

    let mut dsp = RackDspProcessor::new(TARGET_SR_F32, ir_a);
    if let Some(ib) = ir_b {
        dsp.set_ir_b_realtime(ib);
    }

    // Settle internal crossfades with 1024 silent samples
    let settle_in = vec![0.0_f32; 1024];
    let mut settle_out = vec![0.0_f32; 1024 * 4];
    dsp.process_block(&settle_in, &mut settle_out, 4, &params, &shared);

    let block = 256usize;
    let mut out_blk = vec![0.0_f32; block * 4];
    let mut mono_out = Vec::with_capacity(di.len());
    let mut pos = 0usize;
    while pos < di.len() {
        let end = (pos + block).min(di.len());
        let len = end - pos;
        dsp.process_block(&di[pos..end], &mut out_blk[..len * 4], 4, &params, &shared);
        for i in 0..len {
            // FOH stereo L/R (mono-coherent when cab_spread == 0)
            mono_out.push(0.5 * (out_blk[i * 4] + out_blk[i * 4 + 1]));
        }
        pos = end;
    }
    mono_out
}

// ============================================================================
// Multi-Core Parallel Evaluation Engine (Stage 1A / 1B / 1C)
// ============================================================================

#[derive(Debug, Clone)]
struct EvalItem {
    cand: Candidate,
    metrics: MatchMetrics,
}

struct EvalCtx<'a> {
    di_opt: &'a [f32],
    target: &'a ToneFeatures,
    plan: &'a AnalysisPlan,
    pool: &'a CabPool,
    threads: usize,
}

fn evaluate_batch_parallel(
    cands: &[Candidate],
    ctx: &EvalCtx<'_>,
    rigs: &mut [FastRig],
) -> Vec<MatchMetrics> {
    if cands.is_empty() {
        return Vec::new();
    }
    let n_threads = ctx.threads.min(cands.len()).min(rigs.len()).max(1);
    let mut results: Vec<Option<MatchMetrics>> = vec![None; cands.len()];
    let chunk_size = cands.len().div_ceil(n_threads);

    std::thread::scope(|s| {
        let mut rem_cands = cands;
        let mut rem_res = results.as_mut_slice();
        let mut rig_iter = rigs.iter_mut();
        while !rem_cands.is_empty() {
            let take = chunk_size.min(rem_cands.len());
            let (c_slice, c_rest) = rem_cands.split_at(take);
            let (r_slice, r_rest) = rem_res.split_at_mut(take);
            rem_cands = c_rest;
            rem_res = r_rest;
            let rig = rig_iter.next().expect("worker FastRig available");

            s.spawn(move || {
                for (cand, out_slot) in c_slice.iter().zip(r_slice.iter_mut()) {
                    let d = cand.decode();
                    let ir_mix =
                        ctx.pool
                            .blended_ir(d.cab_a, d.cab_b, d.cab_blend, d.dual_cab_enabled);
                    let wet = rig.render_full(ctx.di_opt, &d, &ir_mix);
                    let feat = extract_features(&wet, ctx.plan);
                    let reg = cand.regularization_penalty();
                    *out_slot = Some(evaluate_feature_loss(&feat, ctx.target, ctx.plan, reg));
                }
            });
        }
    });

    results
        .into_iter()
        .map(|o| o.expect("worker filled evaluation result"))
        .collect()
}

fn allowed_channels(mode: ChannelMode) -> Vec<AmpChannel> {
    match mode {
        ChannelMode::Auto => vec![AmpChannel::Rhythm, AmpChannel::Crunch, AmpChannel::Lead],
        ChannelMode::Fixed(ch) => vec![ch],
    }
}

fn random_candidate(
    rng: &mut Rng,
    channels: &[AmpChannel],
    pref_cabs: &[usize],
    eq_archetype: Option<usize>,
) -> Candidate {
    let channel = channels[rng.usize(channels.len())];
    let boost_opt = match channel {
        AmpChannel::Acoustic | AmpChannel::Clean => {
            if rng.chance(0.15) {
                Some(BoostMode::TcPre)
            } else {
                None
            }
        }
        AmpChannel::Crunch => {
            if rng.chance(0.45) {
                None
            } else {
                ALL_BOOST_OPTS[1 + rng.usize(ALL_BOOST_OPTS.len() - 1)]
            }
        }
        AmpChannel::Rhythm | AmpChannel::Lead => ALL_BOOST_OPTS[rng.usize(ALL_BOOST_OPTS.len())],
    };

    let dual_voice = ALL_DUAL_VOICES[rng.usize(ALL_DUAL_VOICES.len())];
    let cab_a = pref_cabs[rng.usize(pref_cabs.len())];
    let cab_b = if pref_cabs.len() > 1 && rng.chance(0.55) {
        let mut b = pref_cabs[rng.usize(pref_cabs.len())];
        if b == cab_a {
            b = pref_cabs[(rng.usize(pref_cabs.len() - 1) + 1) % pref_cabs.len()];
        }
        b
    } else {
        cab_a
    };
    let room_thump = rng.chance(0.45);

    let mut u = [0.5_f32; N_CONT];
    u[0] = match channel {
        AmpChannel::Clean => rng.range_f32(0.15, 0.65),
        AmpChannel::Acoustic => rng.range_f32(0.25, 0.80),
        AmpChannel::Crunch => rng.range_f32(0.25, 0.88),
        AmpChannel::Rhythm | AmpChannel::Lead => rng.range_f32(0.35, 0.92),
    };
    u[1] = rng.range_f32(0.12, 0.80); // tight_hz
    u[2] = if channel.supports_preamp_blend() && rng.chance(0.55) {
        rng.range_f32(0.18, 0.82)
    } else {
        0.0
    };
    // Tone stack centered near producer sweet spots
    u[3] = rng.range_f32(0.25, 0.78);
    u[4] = rng.range_f32(0.22, 0.78);
    u[5] = rng.range_f32(0.25, 0.78);
    u[6] = rng.range_f32(0.25, 0.78);
    u[7] = rng.range_f32(0.25, 0.78);

    // Mark V EQ archetypes or smooth random
    let eq_db: [f32; 5] = match eq_archetype {
        Some(0) => [0.0, 0.0, 0.0, 0.0, 0.0],               // Flat
        Some(1) => [3.5, 0.5, -5.5, 3.0, 2.0],              // Classic Mesa V-scoop
        Some(2) => [2.0, -1.5, 1.0, 3.5, 1.0],              // Loomis mid-push
        Some(3) => [1.5, 1.5, 1.0, -1.5, -2.5],             // Warm dark / vintage
        Some(4) => [-1.5, -2.5, 2.0, 4.0, 3.0],             // Tight bright chainsaw
        _ => [
            rng.range_f32(-5.5, 5.5),
            rng.range_f32(-5.5, 5.5),
            rng.range_f32(-6.5, 5.0),
            rng.range_f32(-5.0, 6.0),
            rng.range_f32(-5.5, 5.0),
        ],
    };
    for (k, &db) in eq_db.iter().enumerate() {
        let jitter = if eq_archetype.is_some() {
            rng.range_f32(-1.2, 1.2)
        } else {
            0.0
        };
        u[8 + k] = ((db + jitter + 12.0) / 24.0).clamp(0.0, 1.0);
    }

    u[13] = if cab_a == cab_b {
        0.0
    } else {
        rng.range_f32(0.15, 0.85)
    };
    u[14] = rng.range_f32(0.05, 0.70); // chug_tamer

    Candidate {
        disc: DiscreteRig {
            channel,
            boost_opt,
            dual_voice,
            cab_a,
            cab_b,
            room_thump,
        },
        u,
    }
}

/// Stage 1A: Stratified coarse architecture screen covering channels, boosts, dual voices,
/// cabs, and EQ archetypes.
fn run_phase_1a(
    count: usize,
    channels: &[AmpChannel],
    pref_cabs: &[usize],
    ctx: &EvalCtx<'_>,
    rigs: &mut [FastRig],
    rng: &mut Rng,
) -> Vec<EvalItem> {
    let mut cands = Vec::with_capacity(count);

    // Deterministic stratified grid of core rigs first so every channel + cab + boost gets coverage
    for (idx, &ch) in channels.iter().enumerate() {
        for (ci, &cab_a) in pref_cabs.iter().enumerate() {
            if cands.len() >= count / 2 {
                break;
            }
            let boost_opt = match ch {
                AmpChannel::Acoustic | AmpChannel::Clean => None,
                _ => ALL_BOOST_OPTS[(idx + ci + 1) % ALL_BOOST_OPTS.len()],
            };
            let dual_voice = ALL_DUAL_VOICES[(idx + ci) % ALL_DUAL_VOICES.len()];
            let mut c = random_candidate(rng, &[ch], &[cab_a], Some((idx + ci) % 5));
            c.disc.boost_opt = boost_opt;
            c.disc.dual_voice = dual_voice;
            c.disc.room_thump = (ci % 2) == 1;
            if ch.supports_preamp_blend() && (ci % 2) == 0 {
                c.u[2] = rng.range_f32(0.25, 0.65);
            } else {
                c.u[2] = 0.0;
            }
            cands.push(c);
        }
    }

    // Fill remainder with diverse randomized multi-cab + dual-amp combinations
    while cands.len() < count {
        let arch = if rng.chance(0.45) {
            Some(rng.usize(5))
        } else {
            None
        };
        cands.push(random_candidate(rng, channels, pref_cabs, arch));
    }

    let metrics = evaluate_batch_parallel(&cands, ctx, rigs);
    let mut items: Vec<EvalItem> = cands
        .into_iter()
        .zip(metrics)
        .map(|(cand, metrics)| EvalItem { cand, metrics })
        .collect();
    items.sort_by(|a, b| {
        a.metrics
            .total_loss
            .partial_cmp(&b.metrics.total_loss)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    items
}

#[inline]
fn reflect_unit(mut v: f32) -> f32 {
    if v < 0.0 {
        v = -v;
    }
    if v > 1.0 {
        v = 2.0 - v;
    }
    v.clamp(0.0, 1.0)
}

/// Stage 1B: Parallel Differential Evolution (`DE/current-to-best/1/bin`) over top architectures.
#[allow(clippy::too_many_arguments)]
fn run_phase_1b(
    initial_ranked: &[EvalItem],
    pop_size: usize,
    gens: usize,
    channels: &[AmpChannel],
    pref_cabs: &[usize],
    ctx: &EvalCtx<'_>,
    rigs: &mut [FastRig],
    rng: &mut Rng,
) -> (Vec<EvalItem>, usize) {
    let mut pop: Vec<EvalItem> = initial_ranked.iter().take(pop_size).cloned().collect();
    while pop.len() < pop_size {
        let c = random_candidate(rng, channels, pref_cabs, None);
        let m = evaluate_batch_parallel(&[c], ctx, rigs);
        pop.push(EvalItem {
            cand: c,
            metrics: m.into_iter().next().unwrap(),
        });
    }

    let mut total_evals = 0usize;
    for g in 0..gens {
        // Find current best index
        let mut best_idx = 0usize;
        for (i, item) in pop.iter().enumerate() {
            if item.metrics.total_loss < pop[best_idx].metrics.total_loss {
                best_idx = i;
            }
        }
        let best = pop[best_idx].cand;
        let progress = g as f32 / gens.max(1) as f32;
        let mut_disc_prob = 0.22 * (1.0 - 0.70 * progress);

        // Deterministically construct all P trial vectors before parallel evaluation
        let mut trials = Vec::with_capacity(pop_size);
        for i in 0..pop_size {
            let mut r1 = rng.usize(pop_size);
            while r1 == i {
                r1 = rng.usize(pop_size);
            }
            let mut r2 = rng.usize(pop_size);
            while r2 == i || r2 == r1 {
                r2 = rng.usize(pop_size);
            }

            let f_scale = rng.range_f32(0.42, 0.82);
            let cr = 0.85_f32;
            let j_rand = rng.usize(N_CONT);

            let xi = &pop[i].cand;
            let xr1 = &pop[r1].cand;
            let xr2 = &pop[r2].cand;

            let mut u = xi.u;
            for j in 0..N_CONT {
                if j == j_rand || rng.chance(cr) {
                    let v = xi.u[j]
                        + f_scale * (best.u[j] - xi.u[j])
                        + f_scale * (xr1.u[j] - xr2.u[j]);
                    u[j] = reflect_unit(v);
                }
            }

            // Discrete crossover + decaying mutation
            let mut disc = xi.disc;
            if rng.chance(0.40) {
                disc.channel = best.disc.channel;
            } else if rng.chance(0.20) {
                disc.channel = xr1.disc.channel;
            }
            if rng.chance(0.35) {
                disc.boost_opt = best.disc.boost_opt;
            }
            if rng.chance(0.35) {
                disc.dual_voice = best.disc.dual_voice;
            }
            if rng.chance(0.40) {
                disc.cab_a = best.disc.cab_a;
                disc.cab_b = best.disc.cab_b;
            } else if rng.chance(0.20) {
                disc.cab_b = xr1.disc.cab_b;
            }
            if rng.chance(0.35) {
                disc.room_thump = best.disc.room_thump;
            }

            if rng.chance(mut_disc_prob) {
                match rng.usize(6) {
                    0 => disc.channel = channels[rng.usize(channels.len())],
                    1 => disc.boost_opt = ALL_BOOST_OPTS[rng.usize(ALL_BOOST_OPTS.len())],
                    2 => disc.dual_voice = ALL_DUAL_VOICES[rng.usize(ALL_DUAL_VOICES.len())],
                    3 => disc.cab_a = pref_cabs[rng.usize(pref_cabs.len())],
                    4 => disc.cab_b = pref_cabs[rng.usize(pref_cabs.len())],
                    _ => disc.room_thump = !disc.room_thump,
                }
            }

            trials.push(Candidate { disc, u });
        }

        let trial_metrics = evaluate_batch_parallel(&trials, ctx, rigs);
        total_evals += trials.len();
        for (i, (trial, m)) in trials.into_iter().zip(trial_metrics).enumerate() {
            if m.total_loss < pop[i].metrics.total_loss {
                pop[i] = EvalItem {
                    cand: trial,
                    metrics: m,
                };
            }
        }
    }

    pop.sort_by(|a, b| {
        a.metrics
            .total_loss
            .partial_cmp(&b.metrics.total_loss)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    (pop, total_evals)
}

/// Fast cached post-amp coordinate polish on Mark V EQ (5 bands), `cab_blend`, and `chug_tamer`.
/// Computes `amp` ONCE, then optimizes post-amp parameters at ~1 ms/eval!
fn polish_post_amp_cached(best: &mut EvalItem, ctx: &EvalCtx<'_>, rig: &mut FastRig) -> usize {
    let base_d = best.cand.decode();
    let amped = rig.render_amp_only(ctx.di_opt, &base_d);

    let post_dims: [usize; 7] = [8, 9, 10, 11, 12, 13, 14];
    let steps = [0.10_f32, 0.045, 0.020, 0.008];
    let mut evals = 0usize;

    for &step in &steps {
        let mut improved = true;
        let mut passes = 0usize;
        while improved && passes < 3 {
            improved = false;
            passes += 1;
            for &dim in &post_dims {
                let cur = best.cand.u[dim];
                let mut best_local_u = cur;
                let mut best_local_m: Option<MatchMetrics> = None;

                for &delta in &[-step, step] {
                    let next_u = (cur + delta).clamp(0.0, 1.0);
                    if (next_u - cur).abs() < 1e-5 {
                        continue;
                    }
                    let mut trial = best.cand;
                    trial.u[dim] = next_u;
                    let td = trial.decode();
                    let ir_mix =
                        ctx.pool
                            .blended_ir(td.cab_a, td.cab_b, td.cab_blend, td.dual_cab_enabled);
                    let wet = rig.render_post_amp(&amped, &td, &ir_mix);
                    let feat = extract_features(&wet, ctx.plan);
                    let reg = trial.regularization_penalty();
                    let m = evaluate_feature_loss(&feat, ctx.target, ctx.plan, reg);
                    evals += 1;
                    let cur_best_loss = best_local_m
                        .as_ref()
                        .map(|x| x.total_loss)
                        .unwrap_or(best.metrics.total_loss);
                    if m.total_loss + 1e-6 < cur_best_loss {
                        best_local_u = next_u;
                        best_local_m = Some(m);
                    }
                }
                if let Some(m) = best_local_m {
                    best.cand.u[dim] = best_local_u;
                    best.metrics = m;
                    improved = true;
                }
            }
        }
    }

    // Also test flipping room_thump with cached amp output
    let mut flip_cand = best.cand;
    flip_cand.disc.room_thump = !flip_cand.disc.room_thump;
    let fd = flip_cand.decode();
    let ir_mix = ctx
        .pool
        .blended_ir(fd.cab_a, fd.cab_b, fd.cab_blend, fd.dual_cab_enabled);
    let wet = rig.render_post_amp(&amped, &fd, &ir_mix);
    let feat = extract_features(&wet, ctx.plan);
    let m = evaluate_feature_loss(&feat, ctx.target, ctx.plan, flip_cand.regularization_penalty());
    evals += 1;
    if m.total_loss + 1e-6 < best.metrics.total_loss {
        best.cand = flip_cand;
        best.metrics = m;
    }

    evals
}

/// Stage 1C: Parallel coordinate/pattern local polish on amp + discrete tweaks + cached post-amp polish.
fn run_phase_1c(
    winner: EvalItem,
    rounds: usize,
    pref_cabs: &[usize],
    ctx: &EvalCtx<'_>,
    rigs: &mut [FastRig],
) -> (EvalItem, usize) {
    let mut best = winner;
    let mut total_evals = 0usize;

    // 1. Discrete neighborhood check around winning rig (boost modes, dual voices, cab swaps)
    let mut disc_neighbors = Vec::new();
    for &bopt in &ALL_BOOST_OPTS {
        if bopt != best.cand.disc.boost_opt {
            let mut c = best.cand;
            c.disc.boost_opt = bopt;
            disc_neighbors.push(c);
        }
    }
    if best.cand.disc.channel.supports_preamp_blend() {
        for &dv in &ALL_DUAL_VOICES {
            if dv != best.cand.disc.dual_voice {
                let mut c = best.cand;
                c.disc.dual_voice = dv;
                if c.u[2] < 0.12 {
                    c.u[2] = 0.35;
                }
                disc_neighbors.push(c);
            }
        }
    }
    for &cab in pref_cabs {
        if cab != best.cand.disc.cab_a {
            let mut c = best.cand;
            c.disc.cab_a = cab;
            disc_neighbors.push(c);
        }
        if cab != best.cand.disc.cab_b {
            let mut c = best.cand;
            c.disc.cab_b = cab;
            disc_neighbors.push(c);
        }
    }
    if !disc_neighbors.is_empty() {
        let ms = evaluate_batch_parallel(&disc_neighbors, ctx, rigs);
        total_evals += disc_neighbors.len();
        for (c, m) in disc_neighbors.into_iter().zip(ms) {
            if m.total_loss + 1e-6 < best.metrics.total_loss {
                best = EvalItem {
                    cand: c,
                    metrics: m,
                };
            }
        }
    }

    // 2. Parallel coordinate pattern search on amp knobs (0..8) interleaved with fast post-amp polish
    let amp_dims: [usize; 8] = [0, 1, 2, 3, 4, 5, 6, 7];
    let step_schedule = [0.11_f32, 0.055, 0.025, 0.012];
    for &step in step_schedule.iter().take(rounds.min(step_schedule.len())) {
        let mut trials = Vec::with_capacity(amp_dims.len() * 2);
        let mut deltas = Vec::with_capacity(amp_dims.len() * 2);
        for &dim in &amp_dims {
            for &delta in &[-step, step] {
                let next_u = (best.cand.u[dim] + delta).clamp(0.0, 1.0);
                if (next_u - best.cand.u[dim]).abs() < 1e-5 {
                    continue;
                }
                let mut c = best.cand;
                c.u[dim] = next_u;
                trials.push(c);
                deltas.push((dim, next_u));
            }
        }
        if !trials.is_empty() {
            let ms = evaluate_batch_parallel(&trials, ctx, rigs);
            total_evals += trials.len();

            // Combine all individually-improving coordinate moves AND compare against the single best move
            let mut combined = best.cand;
            let mut any_improved = false;
            let mut best_single: Option<EvalItem> = None;

            for ((c, m), (dim, val)) in trials.into_iter().zip(ms).zip(deltas) {
                if m.total_loss + 1e-6 < best.metrics.total_loss {
                    any_improved = true;
                    // Keep the stronger direction per dimension
                    if best_single
                        .as_ref()
                        .is_none_or(|bs| m.total_loss < bs.metrics.total_loss)
                    {
                        best_single = Some(EvalItem {
                            cand: c,
                            metrics: m.clone(),
                        });
                    }
                    combined.u[dim] = val;
                }
            }
            if let Some(bs) = best_single {
                best = bs;
            }
            if any_improved {
                let cm = evaluate_batch_parallel(&[combined], ctx, rigs);
                total_evals += 1;
                if let Some(m) = cm.into_iter().next()
                    && m.total_loss + 1e-6 < best.metrics.total_loss
                {
                    best = EvalItem {
                        cand: combined,
                        metrics: m,
                    };
                }
            }
        }

        // Fast cached post-amp polish (Mark EQ + cab blend + chug tamer)
        total_evals += polish_post_amp_cached(&mut best, ctx, &mut rigs[0]);
    }

    (best, total_evals)
}

// ============================================================================
// Stage 2: Real Cepstrum Minimum-Phase Residual Cab IR Synthesizer
// ============================================================================

/// Convert a target dB magnitude curve defined on bins `0..=N/2` (where `N` is power of 2)
/// into a causal minimum-phase FIR filter via the real cepstrum method.
fn synthesize_min_phase_fir_from_db_bins(target_db_half: &[f64], fir_len: usize) -> Vec<f32> {
    let half = target_db_half.len() - 1;
    let n = half * 2;
    debug_assert!(n.is_power_of_two() && fir_len <= n);

    let mut re = vec![0.0_f64; n];
    let mut im = vec![0.0_f64; n];
    let db_to_ln = LN_10 / 20.0;

    re[0] = target_db_half[0] * db_to_ln;
    re[half] = target_db_half[half] * db_to_ln;
    for k in 1..half {
        let v = target_db_half[k] * db_to_ln;
        re[k] = v;
        re[n - k] = v;
    }

    // 1. Real cepstrum: c[n] = IFFT(log |H(k)|)
    fft_radix2_f64(&mut re, &mut im, true);

    // 2. Causal minimum-phase lifter: [1, 2, 2, ..., 2, 1, 0, ..., 0]
    im[0] = 0.0;
    for k in 1..half {
        re[k] *= 2.0;
        im[k] = 0.0;
    }
    im[half] = 0.0;
    for k in (half + 1)..n {
        re[k] = 0.0;
        im[k] = 0.0;
    }

    // 3. Forward FFT -> complex log-spectrum with exact Hilbert minimum phase
    fft_radix2_f64(&mut re, &mut im, false);

    // 4. Complex exponential -> H_min(k) = exp(Re) * (cos(Im) + i sin(Im))
    for k in 0..n {
        let mag = re[k].exp();
        let ph = im[k];
        re[k] = mag * ph.cos();
        im[k] = mag * ph.sin();
    }

    // 5. Inverse FFT -> causal minimum-phase impulse response h_min[n]
    fft_radix2_f64(&mut re, &mut im, true);

    let mut fir: Vec<f32> = re.iter().take(fir_len).map(|&v| v as f32).collect();
    if fir_len >= 256 {
        let fade = 128usize;
        for (i, slot) in fir[fir_len - fade..].iter_mut().enumerate() {
            let t = (fade - 1 - i) as f64 / fade as f64;
            *slot *= (0.5 * (1.0 - (PI * t).cos())) as f32;
        }
    }
    fir
}

/// Build a smooth, strictly clamped (`±max_ir_db`) residual correction curve across
/// `100 Hz .. 8 kHz` (tapered smoothly to `0 dB` below 80 Hz and above 8.5 kHz)
/// and synthesize its causal minimum-phase FIR filter.
fn build_residual_eq_fir(
    centers: &[f64; N_BANDS],
    raw_delta_db: &[f64; N_BANDS],
    max_ir_db: f64,
    sr: f64,
    fir_len: usize,
) -> (Vec<f32>, [f64; N_BANDS]) {
    // Mild 3-point binomial smoothing so narrow riff harmonics don't ring
    let mut smooth = [0.0_f64; N_BANDS];
    smooth[0] = (0.75 * raw_delta_db[0] + 0.25 * raw_delta_db[1]).clamp(-max_ir_db, max_ir_db);
    for i in 1..(N_BANDS - 1) {
        smooth[i] = (0.20 * raw_delta_db[i - 1]
            + 0.60 * raw_delta_db[i]
            + 0.20 * raw_delta_db[i + 1])
            .clamp(-max_ir_db, max_ir_db);
    }
    smooth[N_BANDS - 1] =
        (0.25 * raw_delta_db[N_BANDS - 2] + 0.75 * raw_delta_db[N_BANDS - 1])
            .clamp(-max_ir_db, max_ir_db);

    let taper_gain = |f: f64| -> f64 {
        if f <= 80.0 || f >= 8500.0 {
            0.0
        } else if f < 100.0 {
            0.5 * (1.0 - (PI * (f - 80.0) / 20.0).cos())
        } else if f > 8000.0 {
            0.5 * (1.0 + (PI * (f - 8000.0) / 500.0).cos())
        } else {
            1.0
        }
    };

    let log_centers: [f64; N_BANDS] = std::array::from_fn(|i| centers[i].log2());
    let interp_db = |f: f64| -> f64 {
        if f <= centers[0] {
            return smooth[0];
        }
        if f >= centers[N_BANDS - 1] {
            return smooth[N_BANDS - 1];
        }
        let lf = f.log2();
        let mut idx = 0usize;
        while idx + 1 < N_BANDS && log_centers[idx + 1] < lf {
            idx += 1;
        }
        let t = (lf - log_centers[idx]) / (log_centers[idx + 1] - log_centers[idx]).max(1e-9);
        smooth[idx] * (1.0 - t) + smooth[idx + 1] * t
    };

    let mut applied_band_db = [0.0_f64; N_BANDS];
    for i in 0..N_BANDS {
        applied_band_db[i] = (smooth[i] * taper_gain(centers[i])).clamp(-max_ir_db, max_ir_db);
    }

    const CEP_FFT: usize = 8192;
    let half = CEP_FFT / 2;
    let mut target_half = vec![0.0_f64; half + 1];
    for (k, slot) in target_half.iter_mut().enumerate() {
        let f = k as f64 * sr / CEP_FFT as f64;
        let db = interp_db(f) * taper_gain(f);
        *slot = db.clamp(-max_ir_db, max_ir_db);
    }

    let fir = synthesize_min_phase_fir_from_db_bins(&target_half, fir_len);
    (fir, applied_band_db)
}

/// Linearly convolve `base_ir` with `corr_fir` via zero-padded FFT, apply tail fade,
/// and normalize L2 energy to match Obsidian-7's exact IR normalization (`0.45`).
fn convolve_and_normalize_ir(base_ir: &[f32], corr_fir: &[f32]) -> Vec<f32> {
    let conv_len = (base_ir.len() + corr_fir.len()).next_power_of_two();
    let mut a_re = vec![0.0_f64; conv_len];
    let mut a_im = vec![0.0_f64; conv_len];
    let mut b_re = vec![0.0_f64; conv_len];
    let mut b_im = vec![0.0_f64; conv_len];

    for (dst, &src) in a_re.iter_mut().zip(base_ir.iter()) {
        *dst = src as f64;
    }
    for (dst, &src) in b_re.iter_mut().zip(corr_fir.iter()) {
        *dst = src as f64;
    }

    fft_radix2_f64(&mut a_re, &mut a_im, false);
    fft_radix2_f64(&mut b_re, &mut b_im, false);
    for k in 0..conv_len {
        let re = a_re[k] * b_re[k] - a_im[k] * b_im[k];
        let im = a_re[k] * b_im[k] + a_im[k] * b_re[k];
        a_re[k] = re;
        a_im[k] = im;
    }
    fft_radix2_f64(&mut a_re, &mut a_im, true);

    let out_len = base_ir.len().clamp(2048, MAX_IR_SAMPLES);
    let mut out: Vec<f32> = a_re.iter().take(out_len).map(|&v| v as f32).collect();

    let fade = 128usize.min(out.len() / 2);
    for (i, slot) in out[out_len - fade..].iter_mut().enumerate() {
        let t = (fade - 1 - i) as f64 / fade as f64;
        *slot *= (0.5 * (1.0 - (PI * t).cos())) as f32;
    }

    normalize_ir(&mut out);
    out
}

// ============================================================================
// Reporting & ASCII Spectral Error Chart
// ============================================================================

#[derive(Debug, Clone, Serialize)]
struct BandReportRow {
    freq_hz: f64,
    ref_p50_db: f64,
    knobs_p50_db: f64,
    knobs_err_db: f64,
    ir_applied_db: Option<f64>,
    with_ir_p50_db: Option<f64>,
    with_ir_err_db: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
struct ToneMatchReport {
    preset_name: String,
    reference_wav: String,
    di_source: String,
    budget: String,
    seed: u64,
    threads: usize,
    total_evals: usize,
    elapsed_sec: f64,
    stage1_knobs: MatchMetrics,
    stage2_with_ir: Option<MatchMetrics>,
    ref_crest_bands_db: [f64; 4],
    knobs_crest_bands_db: [f64; 4],
    with_ir_crest_bands_db: Option<[f64; 4]>,
    bands: Vec<BandReportRow>,
    preset: ObsidianPreset,
    outputs: OutputPathsReport,
}

#[derive(Debug, Clone, Serialize)]
struct OutputPathsReport {
    preset_json: String,
    knobs_preset_json: Option<String>,
    matched_cab_wav: Option<String>,
    reference_wav: String,
    matched_knobs_wav: String,
    matched_with_ir_wav: Option<String>,
    report_json: String,
}

fn r2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn ascii_error_bar(err_db: f64) -> String {
    // 25 chars wide: [-6 dB .. 0 .. +6 dB], center at index 12
    const HALF: usize = 12;
    let mut chars = ['-'; HALF * 2 + 1];
    chars[HALF] = '|';
    let pos = ((err_db / 6.0) * HALF as f64)
        .round()
        .clamp(-(HALF as f64), HALF as f64) as isize;
    let idx = (HALF as isize + pos) as usize;
    if pos > 0 {
        for c in &mut chars[(HALF + 1)..=idx] {
            *c = '#';
        }
    } else if pos < 0 {
        for c in &mut chars[idx..HALF] {
            *c = '#';
        }
    } else {
        chars[HALF] = '*';
    }
    chars.into_iter().collect()
}

fn print_summary(report: &ToneMatchReport, pool: &CabPool, winner: &DecodedParams) {
    println!();
    println!("=========================================================================");
    println!(
        "  OBSIDIAN-7 TONE MATCH COMPLETE — \"{}\" ({:.2}s, {} evals, {} threads)",
        report.preset_name, report.elapsed_sec, report.total_evals, report.threads
    );
    println!("=========================================================================");

    let boost_desc = if winner.boost {
        format!("ON ({})", boost_mode_id(winner.boost_mode))
    } else {
        "OFF".to_string()
    };
    let dual_desc = if winner.dual_amp_enabled {
        format!(
            "ON ({} @ {:.0}%)",
            dual_voice_id(winner.dual_amp_voice),
            winner.dual_amp_blend * 100.0
        )
    } else {
        "OFF".to_string()
    };
    let cab_desc = if winner.dual_cab_enabled {
        format!(
            "{} ({:.0}%) + {} ({:.0}%) [Phase-Aligned]",
            pool.entries[winner.cab_a].label,
            (1.0 - winner.cab_blend) * 100.0,
            pool.entries[winner.cab_b].label,
            winner.cab_blend * 100.0
        )
    } else {
        pool.entries[winner.cab_a].label.clone()
    };

    println!();
    println!("Matched Obsidian-7 Rig:");
    println!(
        "  Channel:    {}  |  Boost: {}  |  Tight HPF: {:.0} Hz  |  Gain: {:.2} ({:.1}/10)",
        channel_id(winner.channel).to_uppercase(),
        boost_desc,
        winner.tight_hz,
        winner.gain,
        winner.gain * 10.0
    );
    println!("  Dual-Amp:   {dual_desc}");
    println!(
        "  Tone Stack: Bass {:.1} | Mid {:.1} | Treble {:.1} | Depth {:.1} | Presence {:.1}  (0..10)",
        winner.bass * 10.0,
        winner.mid * 10.0,
        winner.treble * 10.0,
        winner.depth * 10.0,
        winner.presence * 10.0
    );
    println!(
        "  Mark V EQ:  {}  [80Hz: {:+.1} | 240Hz: {:+.1} | 750Hz: {:+.1} | 2.2k: {:+.1} | 6.6k: {:+.1} dB]",
        if winner.mark_eq_enabled { "ON " } else { "OFF" },
        winner.mark_eq[0],
        winner.mark_eq[1],
        winner.mark_eq[2],
        winner.mark_eq[3],
        winner.mark_eq[4]
    );
    println!("  Cabinet:    {cab_desc}");
    println!(
        "  Polish:     {}  |  Chug Tamer: {:.0}%",
        if winner.room_thump {
            "Room Thump (48 Hz)"
        } else {
            "Mix Cut (78 Hz)"
        },
        winner.chug_tamer * 100.0
    );

    println!();
    println!("Spectral & Dynamic Accuracy (30-band 1/3-octave, full DI vs reference):");
    println!(
        "  Stage 1 (Knobs Only):  Mean |dB|: {:.2} dB  (100Hz-8kHz: {:.2} dB)  |  Max |dB|: {:.2} dB  |  Crest RMS: {:.2} dB",
        report.stage1_knobs.mean_abs_err_db,
        report.stage1_knobs.core_mean_abs_err_db,
        report.stage1_knobs.max_abs_err_db,
        report.stage1_knobs.crest_rms_db
    );
    if let Some(ref s2) = report.stage2_with_ir {
        println!(
            "  Stage 2 (+ Match IR):  Mean |dB|: {:.2} dB  (100Hz-8kHz: {:.2} dB)  |  Max |dB|: {:.2} dB  |  Crest RMS: {:.2} dB",
            s2.mean_abs_err_db, s2.core_mean_abs_err_db, s2.max_abs_err_db, s2.crest_rms_db
        );
    }

    println!();
    println!(
        "  Crest Factors (dB):    [80-250 Hz | 250-1k | 1k-3.5k | 3.5k-8k]"
    );
    println!(
        "    Reference:           [{:6.2}    | {:6.2} | {:6.2}  | {:6.2}]",
        report.ref_crest_bands_db[0],
        report.ref_crest_bands_db[1],
        report.ref_crest_bands_db[2],
        report.ref_crest_bands_db[3]
    );
    println!(
        "    Stage 1 (Knobs):     [{:6.2}    | {:6.2} | {:6.2}  | {:6.2}]",
        report.knobs_crest_bands_db[0],
        report.knobs_crest_bands_db[1],
        report.knobs_crest_bands_db[2],
        report.knobs_crest_bands_db[3]
    );

    println!();
    if report.stage2_with_ir.is_some() {
        println!("  1/3-Octave Spectral Diff (Candidate - Reference, scale -6..0..+6 dB):");
        println!("  Freq      Knobs dB  With-IR dB  IR Corr   [-6dB      0      +6dB] (With-IR)");
        for row in &report.bands {
            let ir_err = row.with_ir_err_db.unwrap_or(row.knobs_err_db);
            let ir_app = row.ir_applied_db.unwrap_or(0.0);
            println!(
                "  {:6.0} Hz  {:+6.2}    {:+6.2}     {:+5.2}     {}",
                row.freq_hz,
                row.knobs_err_db,
                ir_err,
                ir_app,
                ascii_error_bar(ir_err)
            );
        }
    } else {
        println!("  1/3-Octave Spectral Diff (Knobs - Reference, scale -6..0..+6 dB):");
        println!("  Freq      Knobs dB  [-6dB      0      +6dB]");
        for row in &report.bands {
            println!(
                "  {:6.0} Hz  {:+6.2}    {}",
                row.freq_hz,
                row.knobs_err_db,
                ascii_error_bar(row.knobs_err_db)
            );
        }
    }

    println!();
    println!("Outputs Written:");
    println!("  Preset JSON:        {}", report.outputs.preset_json);
    if let Some(ref kp) = report.outputs.knobs_preset_json {
        println!("  Knobs-Only Preset:  {kp}");
    }
    if let Some(ref ir) = report.outputs.matched_cab_wav {
        println!("  Matched Cab IR:     {ir}");
    }
    println!("  01 Reference WAV:   {}", report.outputs.reference_wav);
    println!("  02 Knobs WAV:       {}", report.outputs.matched_knobs_wav);
    if let Some(ref w3) = report.outputs.matched_with_ir_wav {
        println!("  03 With-IR WAV:     {w3}");
    }
    println!("  Report JSON:        {}", report.outputs.report_json);
    println!("=========================================================================");
}

// ============================================================================
// Main Orchestrator
// ============================================================================

fn run_tone_match(cfg: CliConfig) -> Result<(), String> {
    let t_start = Instant::now();

    let derived_name = cfg.name.clone().unwrap_or_else(|| {
        cfg.ref_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Tone Match")
            .to_string()
    });
    let slug = slugify(&derived_name);
    let out_dir = cfg
        .out_dir
        .clone()
        .unwrap_or_else(|| PathBuf::from("eval/tone_match").join(&slug));
    std::fs::create_dir_all(&out_dir)
        .map_err(|e| format!("Failed creating out-dir '{}': {e}", out_dir.display()))?;

    let out_preset_path = cfg
        .out_preset
        .clone()
        .unwrap_or_else(|| out_dir.join("preset.json"));
    let out_ir_path = cfg
        .out_ir
        .clone()
        .unwrap_or_else(|| out_dir.join("matched_cab.wav"));

    // 1. Load reference clip & DI clip at 48 kHz mono
    let (ref_audio, ref_src_sr, ref_src_ch) =
        load_wav_mono_48k(&cfg.ref_path, cfg.ref_start, cfg.ref_dur)?;

    let (mut di_full, di_label) = if let Some(ref di_p) = cfg.di_path {
        let (audio, sr, ch) = load_wav_mono_48k(di_p, 0.0, MAX_DI_RENDER_SEC)?;
        (
            audio,
            format!("{} ({sr} Hz, {ch} ch)", di_p.display()),
        )
    } else {
        (
            builtin_demo_riff(TARGET_SR_F32),
            "built-in Obsidian-7 8s metal DI".to_string(),
        )
    };
    if !cfg.no_di_norm && cfg.di_path.is_some() {
        peak_normalize_di(&mut di_full, -9.0);
    }

    let di_opt = select_active_opt_slice(&di_full, OPT_SLICE_SEC);
    let plan = AnalysisPlan::new(TARGET_SR_F64);
    let ref_features = extract_features(&ref_audio, &plan);
    if ref_features.active_frames < 4 {
        return Err(format!(
            "Reference clip '{}' has too few active frames ({}) — check --ref-start / --ref-dur",
            cfg.ref_path.display(),
            ref_features.active_frames
        ));
    }

    let pool = CabPool::build(cfg.ir_dir.as_deref())?;
    let channels = allowed_channels(cfg.channel_mode);
    let pref_cabs = pool.preferred_indices(cfg.channel_mode);
    let (n_1a, de_pop, de_gens, polish_rounds) = cfg.budget.schedule();

    println!(
        "Obsidian-7 Tone Match | ref: {} ({:.2}s @ {}Hz/{}ch, {} active frames)",
        cfg.ref_path.display(),
        ref_audio.len() as f64 / TARGET_SR_F64,
        ref_src_sr,
        ref_src_ch,
        ref_features.active_frames
    );
    println!(
        "  DI: {di_label} (full {:.2}s, opt slice {:.2}s) | budget: {} | threads: {} | cabs: {}",
        di_full.len() as f64 / TARGET_SR_F64,
        di_opt.len() as f64 / TARGET_SR_F64,
        cfg.budget.as_str(),
        cfg.threads,
        pool.len()
    );

    let mut rng = Rng::new(cfg.seed);
    let eval_ctx = EvalCtx {
        di_opt: &di_opt,
        target: &ref_features,
        plan: &plan,
        pool: &pool,
        threads: cfg.threads,
    };
    let mut worker_rigs: Vec<FastRig> = (0..cfg.threads.max(1))
        .map(|_| FastRig::new(&pool.entries[0].ir))
        .collect();

    // Stage 1A: Coarse Architecture Screen
    let t_1a = Instant::now();
    let screen = run_phase_1a(
        n_1a,
        &channels,
        &pref_cabs,
        &eval_ctx,
        &mut worker_rigs,
        &mut rng,
    );
    println!(
        "  [Phase 1A] Coarse screen ({n_1a} evals, {:.2}s) -> best loss {:.3} (mean {:.2} dB)",
        t_1a.elapsed().as_secs_f64(),
        screen[0].metrics.total_loss,
        screen[0].metrics.mean_abs_err_db
    );

    // Stage 1B: Parallel Differential Evolution
    let t_1b = Instant::now();
    let (de_ranked, evals_1b) = run_phase_1b(
        &screen,
        de_pop,
        de_gens,
        &channels,
        &pref_cabs,
        &eval_ctx,
        &mut worker_rigs,
        &mut rng,
    );
    println!(
        "  [Phase 1B] Differential Evolution ({evals_1b} evals, {:.2}s) -> best loss {:.3} (mean {:.2} dB)",
        t_1b.elapsed().as_secs_f64(),
        de_ranked[0].metrics.total_loss,
        de_ranked[0].metrics.mean_abs_err_db
    );

    // Stage 1C: Local Pattern + Cached Post-Amp Polish
    let t_1c = Instant::now();
    let (winner, evals_1c) = run_phase_1c(
        de_ranked[0].clone(),
        polish_rounds,
        &pref_cabs,
        &eval_ctx,
        &mut worker_rigs,
    );
    let total_evals = n_1a + evals_1b + evals_1c;
    println!(
        "  [Phase 1C] Local polish ({evals_1c} evals, {:.2}s) -> best loss {:.3} (mean {:.2} dB)",
        t_1c.elapsed().as_secs_f64(),
        winner.metrics.total_loss,
        winner.metrics.mean_abs_err_db
    );

    // Full-DI final Stage 1 render through exact RackDspProcessor
    let winner_dec = winner.cand.decode();
    let knobs_preset = winner.cand.to_obsidian_preset(&pool, &derived_name, None);
    let stage1_ir_a = &pool.entries[winner_dec.cab_a].ir;
    let stage1_ir_b_aligned = if winner_dec.dual_cab_enabled {
        Some(&pool.aligned_pairs[winner_dec.cab_a * pool.len() + winner_dec.cab_b])
    } else {
        None
    };
    let knobs_wet_full = render_with_rack_dsp(
        &di_full,
        &knobs_preset,
        stage1_ir_a,
        stage1_ir_b_aligned.map(Vec::as_slice),
    );
    let knobs_feat_full = extract_features(&knobs_wet_full, &plan);
    let stage1_metrics_full = evaluate_feature_loss(
        &knobs_feat_full,
        &ref_features,
        &plan,
        winner.cand.regularization_penalty(),
    );

    // Optional Stage 2: Minimum-Phase Residual Cab IR Synthesis
    let mut stage2_metrics_full: Option<MatchMetrics> = None;
    let mut stage2_feat_full: Option<ToneFeatures> = None;
    let mut applied_ir_bands: Option<[f64; N_BANDS]> = None;
    let mut with_ir_wet_full: Option<Vec<f32>> = None;
    let mut written_ir_path: Option<PathBuf> = None;

    let final_preset = if cfg.match_ir {
        let t_s2 = Instant::now();
        let mut raw_delta = [0.0_f64; N_BANDS];
        for b in 0..N_BANDS {
            raw_delta[b] = ref_features.p50_db[b] - knobs_feat_full.p50_db[b];
        }
        let (corr_fir, applied_bands) = build_residual_eq_fir(
            &plan.centers,
            &raw_delta,
            cfg.max_ir_db as f64,
            TARGET_SR_F64,
            2048,
        );
        let base_blended_ir = pool.blended_ir(
            winner_dec.cab_a,
            winner_dec.cab_b,
            winner_dec.cab_blend,
            winner_dec.dual_cab_enabled,
        );
        let matched_ir = convolve_and_normalize_ir(&base_blended_ir, &corr_fir);
        write_mono_wav_24(&out_ir_path, &matched_ir, TARGET_SR)?;
        written_ir_path = Some(out_ir_path.clone());

        let ir_label = out_ir_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("matched_cab");
        let preset_with_ir =
            winner
                .cand
                .to_obsidian_preset(&pool, &derived_name, Some((&out_ir_path, ir_label)));

        let wet_ir = render_with_rack_dsp(&di_full, &preset_with_ir, &matched_ir, None);
        let feat_ir = extract_features(&wet_ir, &plan);
        let metrics_ir = evaluate_feature_loss(
            &feat_ir,
            &ref_features,
            &plan,
            winner.cand.regularization_penalty(),
        );
        println!(
            "  [Stage 2]  Residual min-phase IR (+/-{:.1} dB cap, {:.2}s) -> mean {:.2} dB (100Hz-8kHz: {:.2} dB)",
            cfg.max_ir_db,
            t_s2.elapsed().as_secs_f64(),
            metrics_ir.mean_abs_err_db,
            metrics_ir.core_mean_abs_err_db
        );

        applied_ir_bands = Some(applied_bands);
        stage2_feat_full = Some(feat_ir);
        stage2_metrics_full = Some(metrics_ir);
        with_ir_wet_full = Some(wet_ir);
        preset_with_ir
    } else {
        knobs_preset.clone()
    };

    // Export preset JSON + verify round-trip deserialization for both VST3/CLAP and RackParams
    if let Some(parent) = out_preset_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Failed creating dir '{}': {e}", parent.display()))?;
    }
    let preset_json_str = final_preset.to_json_pretty()?;
    let _verified_vst = ObsidianPreset::from_json(&preset_json_str)?;
    let _verified_rack: RackParams = serde_json::from_str(&preset_json_str)
        .map_err(|e| format!("RackParams compatibility verification failed: {e}"))?;
    std::fs::write(&out_preset_path, &preset_json_str)
        .map_err(|e| format!("Failed writing preset '{}': {e}", out_preset_path.display()))?;

    // If --match-ir was enabled, also save a standalone knobs-only preset for zero-file portability
    let knobs_preset_path = if cfg.match_ir {
        let kp = out_dir.join("preset_knobs.json");
        let kjson = knobs_preset.to_json_pretty()?;
        std::fs::write(&kp, kjson)
            .map_err(|e| format!("Failed writing knobs preset '{}': {e}", kp.display()))?;
        Some(kp)
    } else {
        None
    };

    // Export loudness-matched (-14.0 dBFS active RMS) 24-bit/48 kHz A/B WAVs
    let ref_wav_path = out_dir.join("01_reference.wav");
    let knobs_wav_path = out_dir.join("02_matched_knobs.wav");
    let (ref_norm, _) = loudness_match_mono(&ref_audio);
    let (knobs_norm, _) = loudness_match_mono(&knobs_wet_full);
    write_mono_wav_24(&ref_wav_path, &ref_norm, TARGET_SR)?;
    write_mono_wav_24(&knobs_wav_path, &knobs_norm, TARGET_SR)?;

    let with_ir_wav_path = if let Some(ref wet_ir) = with_ir_wet_full {
        let p = out_dir.join("03_matched_with_ir.wav");
        let (ir_norm, _) = loudness_match_mono(wet_ir);
        write_mono_wav_24(&p, &ir_norm, TARGET_SR)?;
        Some(p)
    } else {
        None
    };

    // Build and write report.json
    let mut band_rows = Vec::with_capacity(N_BANDS);
    for b in 0..N_BANDS {
        band_rows.push(BandReportRow {
            freq_hz: r2(plan.centers[b]),
            ref_p50_db: r2(ref_features.p50_db[b]),
            knobs_p50_db: r2(knobs_feat_full.p50_db[b]),
            knobs_err_db: r2(stage1_metrics_full.band_err_db[b]),
            ir_applied_db: applied_ir_bands.map(|arr| r2(arr[b])),
            with_ir_p50_db: stage2_feat_full.as_ref().map(|f| r2(f.p50_db[b])),
            with_ir_err_db: stage2_metrics_full
                .as_ref()
                .map(|m| r2(m.band_err_db[b])),
        });
    }

    let report_path = out_dir.join("report.json");
    let report = ToneMatchReport {
        preset_name: derived_name,
        reference_wav: cfg.ref_path.display().to_string(),
        di_source: di_label,
        budget: cfg.budget.as_str().to_string(),
        seed: cfg.seed,
        threads: cfg.threads,
        total_evals,
        elapsed_sec: r2(t_start.elapsed().as_secs_f64()),
        stage1_knobs: stage1_metrics_full,
        stage2_with_ir: stage2_metrics_full,
        ref_crest_bands_db: ref_features.crest_bands_db.map(r2),
        knobs_crest_bands_db: knobs_feat_full.crest_bands_db.map(r2),
        with_ir_crest_bands_db: stage2_feat_full.map(|f| f.crest_bands_db.map(r2)),
        bands: band_rows,
        preset: final_preset,
        outputs: OutputPathsReport {
            preset_json: out_preset_path.display().to_string(),
            knobs_preset_json: knobs_preset_path.map(|p| p.display().to_string()),
            matched_cab_wav: written_ir_path.map(|p| p.display().to_string()),
            reference_wav: ref_wav_path.display().to_string(),
            matched_knobs_wav: knobs_wav_path.display().to_string(),
            matched_with_ir_wav: with_ir_wav_path.map(|p| p.display().to_string()),
            report_json: report_path.display().to_string(),
        },
    };

    let report_json = serde_json::to_string_pretty(&report)
        .map_err(|e| format!("Failed serializing report.json: {e}"))?;
    std::fs::write(&report_path, report_json)
        .map_err(|e| format!("Failed writing report '{}': {e}", report_path.display()))?;

    print_summary(&report, &pool, &winner_dec);
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match parse_cli(&args) {
        Ok(Some(cfg)) => {
            if let Err(err) = run_tone_match(cfg) {
                eprintln!("Error: {err}");
                std::process::exit(1);
            }
        }
        Ok(None) => {}
        Err(err) => {
            eprintln!("Error: {err}");
            std::process::exit(2);
        }
    }
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fft_roundtrip_reconstructs_signal_accurately() {
        const N: usize = 1024;
        let orig: Vec<f64> = (0..N)
            .map(|i| {
                0.7 * (2.0 * PI * 7.0 * i as f64 / N as f64).sin()
                    + 0.3 * (2.0 * PI * 31.0 * i as f64 / N as f64).cos()
            })
            .collect();
        let mut re = orig.clone();
        let mut im = vec![0.0_f64; N];
        fft_radix2_f64(&mut re, &mut im, false);
        fft_radix2_f64(&mut re, &mut im, true);
        for i in 0..N {
            assert!(
                (re[i] - orig[i]).abs() < 1e-11 && im[i].abs() < 1e-11,
                "FFT roundtrip mismatch at {i}: got ({}, {}) vs {}",
                re[i],
                im[i],
                orig[i]
            );
        }
    }

    #[test]
    fn min_phase_cepstrum_flat_curve_yields_unit_impulse() {
        const N: usize = 4096;
        let flat_db = vec![0.0_f64; N / 2 + 1];
        let fir = synthesize_min_phase_fir_from_db_bins(&flat_db, 1024);
        assert!(
            (fir[0] - 1.0).abs() < 1e-5,
            "expected unit impulse at n=0, got {}",
            fir[0]
        );
        let max_tail = fir[1..].iter().map(|s| s.abs()).fold(0.0_f32, f32::max);
        assert!(
            max_tail < 1e-5,
            "flat minimum-phase FIR had non-zero tail: {max_tail}"
        );
    }

    #[test]
    fn min_phase_cepstrum_tracks_plus_minus_3db_curve_and_is_causal() {
        const N: usize = 8192;
        let half = N / 2;
        let mut target_db = vec![0.0_f64; half + 1];
        for (k, slot) in target_db.iter_mut().enumerate() {
            let f = k as f64 * TARGET_SR_F64 / N as f64;
            // Smooth +/-3 dB EQ curve across 150 Hz .. 6 kHz
            if (100.0..=8000.0).contains(&f) {
                let lf = (f / 1000.0).log2();
                let bell = 3.0 * (PI * lf / 2.2).sin();
                let env = if f < 200.0 {
                    (f - 100.0) / 100.0
                } else if f > 6000.0 {
                    (8000.0 - f) / 2000.0
                } else {
                    1.0
                };
                *slot = (bell * env).clamp(-3.0, 3.0);
            }
        }

        let fir = synthesize_min_phase_fir_from_db_bins(&target_db, 2048);

        // Verify magnitude response matches target within ±0.25 dB across 150 Hz..6 kHz
        let mut re = vec![0.0_f64; N];
        let mut im = vec![0.0_f64; N];
        for (dst, &s) in re.iter_mut().zip(fir.iter()) {
            *dst = s as f64;
        }
        fft_radix2_f64(&mut re, &mut im, false);

        let mut max_err = 0.0_f64;
        for k in 1..=half {
            let f = k as f64 * TARGET_SR_F64 / N as f64;
            if (150.0..=6000.0).contains(&f) {
                let mag_db = 20.0 * (re[k] * re[k] + im[k] * im[k]).sqrt().max(1e-12).log10();
                let err = (mag_db - target_db[k]).abs();
                if err > max_err {
                    max_err = err;
                }
            }
        }
        assert!(
            max_err < 0.25,
            "minimum-phase FIR magnitude error exceeded 0.25 dB: max_err={max_err:.4} dB"
        );

        // Verify causal minimum-phase energy concentration right at the start of the impulse
        let total_e: f64 = fir.iter().map(|&s| (s as f64) * (s as f64)).sum();
        let early_e: f64 = fir[..128].iter().map(|&s| (s as f64) * (s as f64)).sum();
        let early_ratio = early_e / total_e.max(1e-12);
        assert!(
            early_ratio > 0.98,
            "expected >98% minimum-phase energy in first 128 samples, got {:.2}%",
            early_ratio * 100.0
        );
    }

    #[test]
    fn riff_independent_features_rank_same_rig_closer_than_mismatched_rig() {
        let plan = AnalysisPlan::new(TARGET_SR_F64);
        let pool = CabPool::build(None).expect("built-in cab pool");

        // Synthesize two completely different guitar-like harmonic riffs (different root pitches & rhythms)
        let synth_riff = |freqs: &[f32], dur_s: f32| -> Vec<f32> {
            let n = (dur_s * TARGET_SR_F32) as usize;
            let seg = n / freqs.len();
            let mut out = vec![0.0_f32; n];
            for (si, &f0) in freqs.iter().enumerate() {
                let start = si * seg;
                let end = ((si + 1) * seg).min(n);
                for (i, slot) in out[start..end].iter_mut().enumerate() {
                    let t = i as f32 / TARGET_SR_F32;
                    let env = (-t * 2.2).exp() * (t * 140.0).min(1.0);
                    // Plucked string harmonic series (fundamental + 5 harmonics)
                    let mut s = 0.0_f32;
                    for h in 1..=6 {
                        let hf = f0 * h as f32;
                        let w = 1.0 / (h as f32).powf(0.85);
                        s += w * (2.0 * std::f32::consts::PI * hf * t).sin();
                    }
                    *slot = s * env * 0.14;
                }
            }
            peak_normalize_di(&mut out, -9.0);
            out
        };

        let riff_a = synth_riff(&[61.74, 65.41, 73.42, 61.74, 82.41, 61.74], 2.4);
        let riff_b = synth_riff(&[110.0, 130.81, 146.83, 123.47, 98.0, 110.0], 2.4);

        // Rig 1: Bright scooped high-gain Rhythm + V30
        let rig_bright = Candidate {
            disc: DiscreteRig {
                channel: AmpChannel::Rhythm,
                boost_opt: Some(BoostMode::Grind33),
                dual_voice: DualAmpVoice::Grind5150,
                cab_a: 0, // ObsidianV30
                cab_b: 0,
                room_thump: false,
            },
            u: [
                0.78, 0.65, 0.0, 0.45, 0.32, 0.78, 0.45, 0.78, 0.62, 0.38, 0.25, 0.72, 0.70, 0.0,
                0.40,
            ],
        };

        // Rig 2: Dark warm Clean + ShadowDark (completely different voicing & dynamics)
        let rig_dark_clean = Candidate {
            disc: DiscreteRig {
                channel: AmpChannel::Clean,
                boost_opt: None,
                dual_voice: DualAmpVoice::CleanClarity,
                cab_a: 1, // ShadowDark
                cab_b: 1,
                room_thump: true,
            },
            u: [
                0.20, 0.15, 0.0, 0.78, 0.65, 0.18, 0.78, 0.18, 0.75, 0.72, 0.60, 0.22, 0.15, 0.0,
                0.05,
            ],
        };

        let mut dsp = FastRig::new(&pool.entries[0].ir);
        let d1 = rig_bright.decode();
        let ir1 = pool.blended_ir(d1.cab_a, d1.cab_b, d1.cab_blend, d1.dual_cab_enabled);
        let ref_wet = dsp.render_full(&riff_a, &d1, &ir1);
        let same_rig_diff_riff = dsp.render_full(&riff_b, &d1, &ir1);

        let d2 = rig_dark_clean.decode();
        let ir2 = pool.blended_ir(d2.cab_a, d2.cab_b, d2.cab_blend, d2.dual_cab_enabled);
        let diff_rig_diff_riff = dsp.render_full(&riff_b, &d2, &ir2);

        let f_ref = extract_features(&ref_wet, &plan);
        let f_same = extract_features(&same_rig_diff_riff, &plan);
        let f_diff = extract_features(&diff_rig_diff_riff, &plan);

        let loss_same = evaluate_feature_loss(&f_same, &f_ref, &plan, 0.0);
        let loss_diff = evaluate_feature_loss(&f_diff, &f_ref, &plan, 0.0);

        assert!(
            loss_same.total_loss * 2.0 < loss_diff.total_loss,
            "same rig on different riff (loss {:.2}) should score far closer than mismatched rig (loss {:.2})",
            loss_same.total_loss,
            loss_diff.total_loss
        );
    }

    #[test]
    fn exported_preset_roundtrips_with_vst_and_rack_params() {
        let pool = CabPool::build(None).expect("built-in cab pool");
        let cand = Candidate {
            disc: DiscreteRig {
                channel: AmpChannel::Lead,
                boost_opt: Some(BoostMode::Od808),
                dual_voice: DualAmpVoice::RectoModern,
                cab_a: 1, // ShadowDark
                cab_b: 0, // ObsidianV30
                room_thump: true,
            },
            u: [
                0.72, 0.45, 0.42, 0.55, 0.58, 0.62, 0.48, 0.54, 0.58, 0.45, 0.35, 0.68, 0.56, 0.35,
                0.30,
            ],
        };

        let preset = cand.to_obsidian_preset(&pool, "Test Matched Lead", None);
        let json = preset.to_json_pretty().expect("serialize ObsidianPreset");

        // 1. Desktop VST3/CLAP round-trip
        let vst = ObsidianPreset::from_json(&json).expect("parse ObsidianPreset");
        assert_eq!(vst.format, "obsidian-7-preset");
        assert_eq!(vst.version, 1);
        assert_eq!(vst.name.as_deref(), Some("Test Matched Lead"));
        assert_eq!(vst.channel, "lead");
        assert!(vst.boost);
        assert_eq!(vst.boost_mode, "od808");
        assert!(vst.dual_amp_enabled);
        assert_eq!(vst.dual_amp_voice, "recto_modern");
        assert!(vst.dual_cab_enabled);
        assert_eq!(vst.builtin_cab, "shadow_dark");
        assert_eq!(vst.builtin_cab_b, "obsidian_v30");
        assert!(vst.room_thump);

        // 2. Standalone Rack / Pi 5 PWA `/api/preset/import` compatibility
        let rack: RackParams = serde_json::from_str(&json).expect("parse RackParams");
        assert_eq!(rack.channel, "lead");
        assert_eq!(rack.builtin_cab, "shadow_dark");
        assert_eq!(rack.builtin_cab_b, "obsidian_v30");
        assert!(rack.dual_cab_enabled);
        assert!((rack.gain - vst.gain).abs() < 1e-5);
    }
}
