//! Cabinet Impulse Response (IR) Engine.
//!
//! - Zero-latency real-time partitioned FFT convolution (`fft-convolver`).
//! - 3 built-in studio-voiced synthetic cab IRs (no external files required):
//!   1. **Obsidian 4x12 V30**: Tight modern metal V30 + SM57/MD421 blend
//!   2. **Shadow 4x12 Dark**: Off-axis smooth cab for singing leads & heavy lows
//!   3. **Glass 2x12 Open**: Shimmering open-back cab for Nevermore-style cleans
//! - Custom `.wav` IR loader (`hound`) with sample-rate resampling, RMS
//!   loudness normalization, and lock-free hot-swapping onto the audio thread.

use crate::dsp::svf::{SvfMode, TptSvf};
use fft_convolver::FFTConvolver;
use std::path::Path;

/// Maximum IR length supported for real-time zero-allocation `set_response()` swaps.
/// 16,384 samples ≈ 341 ms at 48 kHz (typical guitar cab IRs are 20–100 ms).
pub const MAX_IR_SAMPLES: usize = 16_384;
/// Built-in synthesized cab IR length (2048 samples ≈ 42.6 ms at 48 kHz).
const BUILTIN_IR_LEN: usize = 2048;
/// Partition size for zero-latency FFT convolution.
const CONV_BLOCK_SIZE: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuiltinCab {
    ObsidianV30 = 0,
    ShadowDark = 1,
    GlassOpen = 2,
    AcousticDread = 3,
}

impl BuiltinCab {
    pub fn name(self) -> &'static str {
        match self {
            BuiltinCab::ObsidianV30 => "Obsidian 4x12 V30",
            BuiltinCab::ShadowDark => "Shadow 4x12 Dark",
            BuiltinCab::GlassOpen => "Glass 2x12 Open",
            BuiltinCab::AcousticDread => "Acoustic Dreadnought",
        }
    }
}

/// Prepared IR data ready to be swapped onto the audio thread without allocation.
#[derive(Debug, Clone)]
pub struct LoadedIr {
    pub name: String,
    pub path: Option<String>,
    pub samples: Vec<f32>,
}

/// Generate a realistic, studio-voiced built-in cabinet IR at `sample_rate`.
///
/// Combines speaker enclosure resonance, boxiness carve, cone breakup presence,
/// off-axis mic comb notches, steep voice-coil HF rolloff, and micro early
/// cabinet reflections so raw amp gain immediately sounds mix-ready.
pub fn synthesize_builtin_ir(cab: BuiltinCab, sample_rate: f64) -> Vec<f32> {
    let sr = sample_rate.max(8000.0);
    let len = BUILTIN_IR_LEN;
    let mut ir = vec![0.0_f32; len];
    ir[0] = 1.0;

    // Subtle 4x12 birch enclosure reflections (gentle amplitudes avoid harsh HF comb spikes)
    let refl: &[(f64, f32)] = match cab {
        BuiltinCab::ObsidianV30 => &[
            (0.00045, -0.10),
            (0.00095, 0.08),
            (0.00165, -0.065),
            (0.00255, 0.045),
            (0.00380, -0.030),
            (0.00540, 0.018),
        ],
        BuiltinCab::ShadowDark => &[
            (0.00052, -0.11),
            (0.00110, 0.085),
            (0.00190, -0.06),
            (0.00310, 0.04),
            (0.00460, -0.025),
        ],
        BuiltinCab::GlassOpen => &[
            (0.00055, -0.10),
            (0.00125, 0.09),
            (0.00220, -0.07),
            (0.00350, 0.045),
            (0.00520, -0.025),
        ],
        // Hollow spruce Dreadnought acoustic box cavity early reflections (0.65–18.5 ms)
        BuiltinCab::AcousticDread => &[
            (0.00065, -0.22),
            (0.00135, 0.19),
            (0.00215, -0.17),
            (0.00320, 0.15),
            (0.00445, -0.13),
            (0.00590, 0.11),
            (0.00760, -0.09),
            (0.00950, 0.075),
            (0.01180, -0.060),
            (0.01420, 0.045),
            (0.01680, -0.032),
            (0.01950, 0.022),
        ],
    };
    for &(delay_sec, amp) in refl {
        let idx = (delay_sec * sr).round() as usize;
        if idx > 0 && idx < len {
            ir[idx] += amp;
        }
    }

    // Build speaker + microphone resonant filter chain
    // Modeled on real oversized Mesa 4x12 Vintage 30 + SM57/MD421 studio captures:
    // massive tight 105 Hz thump, clean 420 Hz boxiness dip, aggressive 2.1 kHz
    // V30 roar, deep 4.0 kHz fizz notch, and silky steep speaker rolloff above 4.2 kHz.
    let mut filters: Vec<TptSvf> = match cab {
        BuiltinCab::ObsidianV30 => vec![
            // Subsonic speaker protection (<50 Hz); studio 78 Hz cut vs live 48 Hz room thump
            // is switched cleanly in PostCabPolish so low-B (61.7 Hz) stays intact for live play
            TptSvf::new(sr, SvfMode::HighPass, 52.0, 0.85, 0.0),
            TptSvf::new(sr, SvfMode::HighPass, 48.0, 0.707, 0.0),
            TptSvf::new(sr, SvfMode::LowShelf, 145.0, 0.72, 4.8),
            TptSvf::new(sr, SvfMode::Bell, 108.0, 1.6, 4.2),
            // Carve cardboard boxiness (390 Hz) without nasal 900 Hz honk
            TptSvf::new(sr, SvfMode::Bell, 390.0, 1.05, -5.8),
            TptSvf::new(sr, SvfMode::Bell, 850.0, 1.05, -0.8),
            // Iconic Celestion Vintage 30 + SM57 upper-mid bark & metallic pick bite (2.45 kHz)
            TptSvf::new(sr, SvfMode::Bell, 2450.0, 1.25, 5.2),
            // Narrower SM57 fizz notch (~4.35 kHz) kills sandiness without choking 2.5-3.5 kHz bite
            TptSvf::new(sr, SvfMode::Bell, 4350.0, 2.8, -8.5),
            // Authentic 48 dB/oct guitar speaker cone rolloff above 4.9 kHz (crisp pick air, zero fizz)
            TptSvf::new(sr, SvfMode::LowPass, 4850.0, 0.76, 0.0),
            TptSvf::new(sr, SvfMode::LowPass, 5300.0, 0.707, 0.0),
            TptSvf::new(sr, SvfMode::LowPass, 5850.0, 0.707, 0.0),
            TptSvf::new(sr, SvfMode::LowPass, 6400.0, 0.707, 0.0),
        ],
        BuiltinCab::ShadowDark => vec![
            // Smooth Royer R121 Ribbon + off-axis SM57 on Mesa 4x12 V30:
            // Fat singing low-mids for high frets, zero 900 Hz megaphone honk,
            // liquid 2.25 kHz vocal presence, and silky harmonic air without fizz.
            TptSvf::new(sr, SvfMode::HighPass, 55.0, 0.85, 0.0),
            TptSvf::new(sr, SvfMode::HighPass, 50.0, 0.707, 0.0),
            TptSvf::new(sr, SvfMode::LowShelf, 175.0, 0.72, 3.6),
            TptSvf::new(sr, SvfMode::Bell, 115.0, 1.4, 3.0),
            TptSvf::new(sr, SvfMode::Bell, 400.0, 1.05, -4.8),
            TptSvf::new(sr, SvfMode::Bell, 920.0, 1.0, -2.2),
            TptSvf::new(sr, SvfMode::Bell, 2250.0, 1.05, 4.2),
            TptSvf::new(sr, SvfMode::Bell, 4450.0, 2.6, -7.2),
            TptSvf::new(sr, SvfMode::LowPass, 5000.0, 0.76, 0.0),
            TptSvf::new(sr, SvfMode::LowPass, 5500.0, 0.707, 0.0),
            TptSvf::new(sr, SvfMode::LowPass, 6100.0, 0.707, 0.0),
            TptSvf::new(sr, SvfMode::LowPass, 6700.0, 0.707, 0.0),
        ],
        BuiltinCab::GlassOpen => vec![
            // Sparkling open-back 2x12 (JC-120 / Twin style): tight lows, scooped boxiness, chimey highs
            TptSvf::new(sr, SvfMode::HighPass, 68.0, 0.72, 0.0),
            TptSvf::new(sr, SvfMode::LowShelf, 130.0, 0.72, 1.5),
            TptSvf::new(sr, SvfMode::Bell, 360.0, 0.95, -4.5),
            TptSvf::new(sr, SvfMode::Bell, 850.0, 1.0, -2.0),
            TptSvf::new(sr, SvfMode::Bell, 2400.0, 1.1, 2.5),
            TptSvf::new(sr, SvfMode::Bell, 5000.0, 1.4, 2.2),
            TptSvf::new(sr, SvfMode::LowPass, 7800.0, 0.75, 0.0),
            TptSvf::new(sr, SvfMode::LowPass, 9200.0, 0.707, 0.0),
        ],
        BuiltinCab::AcousticDread => vec![
            // Authentic Martin/Taylor spruce-top Dreadnought acoustic body modal response:
            // Helmholtz soundhole air resonance (102 Hz), top-plate main mode (208 Hz),
            // electric-pickup mid-boxiness carve (460 Hz), brace resonances, and 13.5 kHz steel-string air!
            TptSvf::new(sr, SvfMode::HighPass, 78.0, 0.78, 0.0),
            TptSvf::new(sr, SvfMode::Bell, 102.0, 2.6, 6.2),
            TptSvf::new(sr, SvfMode::Bell, 208.0, 3.0, 4.6),
            TptSvf::new(sr, SvfMode::Bell, 460.0, 1.15, -6.5),
            TptSvf::new(sr, SvfMode::Bell, 880.0, 2.4, 2.6),
            TptSvf::new(sr, SvfMode::Bell, 1550.0, 1.6, -3.5),
            TptSvf::new(sr, SvfMode::Bell, 3200.0, 1.4, 3.4),
            TptSvf::new(sr, SvfMode::HighShelf, 6200.0, 0.707, 4.5),
            TptSvf::new(sr, SvfMode::LowPass, 13500.0, 0.707, 0.0),
        ],
    };

    for s in &mut ir {
        let mut v = *s;
        for f in &mut filters {
            v = f.process(v);
        }
        *s = v;
    }

    // Smooth fade-out on the last 128 samples so there is zero truncation click
    let fade = 128.min(len);
    for i in 0..fade {
        let t = (fade - 1 - i) as f32 / fade as f32;
        ir[len - fade + i] *= 0.5 * (1.0 - (std::f32::consts::PI * (1.0 - t)).cos());
    }

    normalize_ir(&mut ir);
    ir
}

/// Normalize an IR by its energy (L2 norm) so swapping cabinets keeps consistent volume
/// with generous digital headroom (never clipping the output bus).
pub fn normalize_ir(ir: &mut [f32]) {
    let energy: f64 = ir.iter().map(|&s| (s as f64) * (s as f64)).sum();
    let norm = energy.sqrt();
    if norm > 1e-9 {
        let scale = (0.45 / norm) as f32;
        for s in ir.iter_mut() {
            *s *= scale;
        }
    }
}

/// Load a `.wav` cab IR from disk, mix to mono if stereo, resample to `target_sr`,
/// clamp to `MAX_IR_SAMPLES`, and energy-normalize.
pub fn load_wav_ir(path: &Path, target_sr: f64) -> Result<LoadedIr, String> {
    let mut reader = hound::WavReader::open(path)
        .map_err(|e| format!("Could not open WAV '{}': {e}", path.display()))?;
    let spec = reader.spec();
    let channels = spec.channels.max(1) as usize;
    let src_sr = spec.sample_rate.max(8000) as f64;

    let interleaved: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => reader
            .samples::<f32>()
            .map(|s| s.unwrap_or(0.0))
            .collect(),
        hound::SampleFormat::Int => {
            let max_val = ((1_i64 << (spec.bits_per_sample.saturating_sub(1).min(31))) as f32)
                .max(1.0);
            reader
                .samples::<i32>()
                .map(|s| s.unwrap_or(0) as f32 / max_val)
                .collect()
        }
    };

    if interleaved.is_empty() {
        return Err("WAV file contains no audio samples".to_string());
    }

    // Downmix to mono
    let frame_count = interleaved.len() / channels;
    let mut mono = Vec::with_capacity(frame_count);
    for frame in 0..frame_count {
        let mut sum = 0.0_f32;
        for ch in 0..channels {
            sum += interleaved[frame * channels + ch];
        }
        mono.push(sum / channels as f32);
    }

    // Resample via linear interpolation if file sample rate differs from host sample rate
    let mut resampled = if (src_sr - target_sr).abs() > 1.0 {
        let ratio = src_sr / target_sr;
        let out_len = ((mono.len() as f64) / ratio).ceil() as usize;
        let out_len = out_len.min(MAX_IR_SAMPLES);
        let mut out = Vec::with_capacity(out_len);
        for i in 0..out_len {
            let pos = i as f64 * ratio;
            let idx = pos.floor() as usize;
            let frac = (pos - idx as f64) as f32;
            let s0 = mono.get(idx).copied().unwrap_or(0.0);
            let s1 = mono.get(idx + 1).copied().unwrap_or(0.0);
            out.push(s0 + (s1 - s0) * frac);
        }
        out
    } else {
        if mono.len() > MAX_IR_SAMPLES {
            mono.truncate(MAX_IR_SAMPLES);
        }
        mono
    };

    normalize_ir(&mut resampled);

    let name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Custom IR")
        .to_string();

    Ok(LoadedIr {
        name,
        path: Some(path.to_string_lossy().to_string()),
        samples: resampled,
    })
}

/// Real-time partitioned FFT Cabinet Convolver (mono-to-mono per channel or dual mono).
pub struct CabConvolver {
    convolver: FFTConvolver<f32>,
    in_buf: Vec<f32>,
    out_buf: Vec<f32>,
    initialized: bool,
}

impl Default for CabConvolver {
    fn default() -> Self {
        Self::new()
    }
}

impl CabConvolver {
    pub fn new() -> Self {
        Self {
            convolver: FFTConvolver::default(),
            in_buf: Vec::new(),
            out_buf: Vec::new(),
            initialized: false,
        }
    }

    /// Pre-allocate convolver capacity (`MAX_IR_SAMPLES`) and scratch buffers in `activate()`.
    pub fn prepare(&mut self, max_block_size: usize, initial_ir: &[f32]) {
        let mut padded = vec![0.0_f32; MAX_IR_SAMPLES];
        let copy_len = initial_ir.len().min(MAX_IR_SAMPLES);
        padded[..copy_len].copy_from_slice(&initial_ir[..copy_len]);

        if self.convolver.init(CONV_BLOCK_SIZE, &padded).is_ok() {
            // Trim active segment count to actual IR length right away (zero allocation!)
            let _ = self.convolver.set_response(&initial_ir[..copy_len]);
            self.initialized = true;
        }

        let cap = max_block_size.max(256);
        self.in_buf.resize(cap, 0.0);
        self.out_buf.resize(cap, 0.0);
    }

    /// Real-time safe (allocation-free) hot-swap of the impulse response!
    pub fn set_ir_realtime(&mut self, ir: &[f32]) {
        if !self.initialized || ir.is_empty() {
            return;
        }
        let len = ir.len().min(MAX_IR_SAMPLES);
        let _ = self.convolver.set_response(&ir[..len]);
    }

    pub fn reset(&mut self) {
        self.convolver.reset();
        self.in_buf.fill(0.0);
        self.out_buf.fill(0.0);
    }

    /// Convolve a block of samples in-place. Zero allocations!
    pub fn process_block_in_place(&mut self, samples: &mut [f32]) {
        if !self.initialized || samples.is_empty() {
            return;
        }

        let mut offset = 0;
        while offset < samples.len() {
            let chunk = (samples.len() - offset).min(self.in_buf.len());
            self.in_buf[..chunk].copy_from_slice(&samples[offset..offset + chunk]);
            if self
                .convolver
                .process(&self.in_buf[..chunk], &mut self.out_buf[..chunk])
                .is_ok()
            {
                samples[offset..offset + chunk].copy_from_slice(&self.out_buf[..chunk]);
            }
            offset += chunk;
        }
    }
}
