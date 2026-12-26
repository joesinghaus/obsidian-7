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
/// Built-in synthesized cab IR length (2048 samples ≈ 42.6 ms at 48 kHz for electric cabs,
/// 4096 samples ≈ 85.3 ms for physical modal spruce-top Acoustic Dreadnought resonance).
const BUILTIN_IR_LEN: usize = 2048;
const ACOUSTIC_IR_LEN: usize = 4096;
/// Partition size for zero-latency FFT convolution.
const CONV_BLOCK_SIZE: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuiltinCab {
    ObsidianV30 = 0,
    ShadowDark = 1,
    GlassOpen = 2,
    AcousticDread = 3,
    GreenbackVintage = 4,
}

impl BuiltinCab {
    pub fn name(self) -> &'static str {
        match self {
            BuiltinCab::ObsidianV30 => "Obsidian 4x12 V30",
            BuiltinCab::ShadowDark => "Shadow 4x12 Dark",
            BuiltinCab::GlassOpen => "Glass 2x12 Open",
            BuiltinCab::AcousticDread => "Acoustic Dreadnought",
            BuiltinCab::GreenbackVintage => "Greenback 4x12 Vintage",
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

    // Physical modal + wood-chamber impulse response synthesizer for AcousticDread:
    // models a studio-mic'd Martin/Taylor spruce-top Dreadnought (KM184 @ 12th fret + U87 @ lower bout)
    // with authentic decaying body modes (Helmholtz A0, spruce top T(1,1), back plate, X-brace wood
    // modes) and warm diffuse hollow-box early reflections — zero metallic comb-filter buzz!
    if cab == BuiltinCab::AcousticDread {
        let len = ACOUSTIC_IR_LEN;
        let mut ir = vec![0.0_f32; len];
        ir[0] = 1.0;

        // 1. Direct string/saddle + condenser mic voicing filter chain
        let mut direct_filters = vec![
            TptSvf::new(sr, SvfMode::HighPass, 75.0, 0.72, 0.0),
            TptSvf::new(sr, SvfMode::Bell, 102.0, 2.0, 3.4),   // Helmholtz soundhole warmth
            TptSvf::new(sr, SvfMode::Bell, 202.0, 1.9, 2.4),   // Spruce top-plate body
            TptSvf::new(sr, SvfMode::Bell, 370.0, 0.92, -5.4), // Clear electric-pickup wooliness
            TptSvf::new(sr, SvfMode::Bell, 1180.0, 1.35, -3.5), // Kill nasal electric/piezo quack
            TptSvf::new(sr, SvfMode::Bell, 2850.0, 1.10, 1.8), // Crisp string articulation
            TptSvf::new(sr, SvfMode::HighShelf, 5600.0, 0.707, 4.2), // Phosphor-bronze sheen
            TptSvf::new(sr, SvfMode::LowPass, 15500.0, 0.707, 0.0),  // Open condenser mic air
        ];
        for s in &mut ir {
            let mut v = *s;
            for f in &mut direct_filters {
                v = f.process(v);
            }
            *s = v;
        }

        // 2. Physical damped spruce/rosewood Dreadnought cavity & top-plate modal resonances
        //    (freq_hz, decay_tau_sec, amplitude, phase_rad)
        let modes: &[(f64, f64, f64, f64)] = &[
            (98.0, 0.030, 0.024, 0.2),    // A0 Helmholtz soundhole air mode
            (196.0, 0.023, 0.022, 1.1),   // T(1,1) main spruce top monopole
            (256.0, 0.018, 0.015, 2.4),   // Back-plate coupled resonance
            (388.0, 0.012, 0.010, 0.7),   // T(2,1) cross-dipole top mode
            (545.0, 0.009, 0.0085, 1.9),  // Lower-bout X-brace wood mode
            (740.0, 0.007, 0.0075, 3.1),  // Mid soundboard mode
            (990.0, 0.0055, 0.0055, 0.4), // Upper-bout wood resonance
            (1420.0, 0.0042, 0.0040, 2.2),
            (2150.0, 0.0030, 0.0030, 1.3),
            (3380.0, 0.0020, 0.0022, 0.8),
        ];
        let start_idx = (0.00035 * sr).round() as usize;
        let ramp_samples = (0.0012 * sr).max(1.0);
        for i in start_idx..len {
            let t = (i - start_idx) as f64 / sr;
            let attack = ((i - start_idx) as f64 / ramp_samples).min(1.0);
            let mut modal_sum = 0.0_f64;
            for &(freq, tau, amp, phase) in modes {
                modal_sum += amp * (-t / tau).exp() * (std::f64::consts::TAU * freq * t + phase).sin();
            }
            ir[i] += (modal_sum * attack) as f32;
        }

        // 3. Subtle low-passed diffuse internal cavity & near-field studio wood reflections (1.4-28 ms)
        let mut cavity = vec![0.0_f32; len];
        let mut seed: u32 = 0x5A17_D28E;
        let mut next_rand = || -> f32 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            ((seed >> 8) as f32 / 8_388_608.0) - 1.0
        };
        let cav_start = (0.0014 * sr).round() as usize;
        let cav_end = ((0.032 * sr).round() as usize).min(len);
        for i in cav_start..cav_end {
            let t = (i - cav_start) as f64 / sr;
            let env = (-t / 0.011).exp() as f32;
            cavity[i] = next_rand() * env * 0.026;
        }
        let mut cav_hp = TptSvf::new(sr, SvfMode::HighPass, 140.0, 0.707, 0.0);
        let mut cav_lp = TptSvf::new(sr, SvfMode::LowPass, 3800.0, 0.707, 0.0);
        for i in 0..len {
            ir[i] += cav_lp.process(cav_hp.process(cavity[i]));
        }

        // Smooth fade-out on the last 256 samples (zero truncation click)
        let fade = 256.min(len);
        for i in 0..fade {
            let t = (fade - 1 - i) as f32 / fade as f32;
            ir[len - fade + i] *= 0.5 * (1.0 - (std::f32::consts::PI * (1.0 - t)).cos());
        }

        normalize_ir(&mut ir);
        return ir;
    }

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
        BuiltinCab::GreenbackVintage => &[
            (0.00048, -0.11),
            (0.00105, 0.09),
            (0.00180, -0.07),
            (0.00285, 0.05),
            (0.00425, -0.032),
            (0.00580, 0.020),
        ],
        BuiltinCab::AcousticDread => unreachable!(),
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
            TptSvf::new(sr, SvfMode::Bell, 2450.0, 1.25, 5.0),
            // Studio SM57 fizz notch (~4.25 kHz) kills sandy/static fizz without choking 2.5-3.4 kHz bite
            TptSvf::new(sr, SvfMode::Bell, 4250.0, 2.3, -9.5),
            // Authentic 48 dB/oct guitar speaker cone rolloff above 4.6 kHz (crisp pick air, zero fizz)
            TptSvf::new(sr, SvfMode::LowPass, 4600.0, 0.76, 0.0),
            TptSvf::new(sr, SvfMode::LowPass, 5050.0, 0.707, 0.0),
            TptSvf::new(sr, SvfMode::LowPass, 5550.0, 0.707, 0.0),
            TptSvf::new(sr, SvfMode::LowPass, 6100.0, 0.707, 0.0),
        ],
        BuiltinCab::ShadowDark => vec![
            // Smooth Royer R121 Ribbon + off-axis SM57 on Mesa 4x12 V30:
            // Fat singing low-mids for high frets, creamy 1.95 kHz vocal presence (zero
            // 2.5-5 kHz ice-pick spike), deep 3.95 kHz fizz carve, and true ribbon rolloff.
            TptSvf::new(sr, SvfMode::HighPass, 55.0, 0.85, 0.0),
            TptSvf::new(sr, SvfMode::HighPass, 50.0, 0.707, 0.0),
            TptSvf::new(sr, SvfMode::LowShelf, 185.0, 0.72, 4.0),
            TptSvf::new(sr, SvfMode::Bell, 115.0, 1.4, 2.8),
            TptSvf::new(sr, SvfMode::Bell, 400.0, 1.05, -3.6),
            TptSvf::new(sr, SvfMode::Bell, 920.0, 1.0, -1.4),
            TptSvf::new(sr, SvfMode::Bell, 1950.0, 0.85, 3.0),
            TptSvf::new(sr, SvfMode::Bell, 3950.0, 2.1, -9.5),
            TptSvf::new(sr, SvfMode::LowPass, 4200.0, 0.76, 0.0),
            TptSvf::new(sr, SvfMode::LowPass, 4650.0, 0.707, 0.0),
            TptSvf::new(sr, SvfMode::LowPass, 5150.0, 0.707, 0.0),
            TptSvf::new(sr, SvfMode::LowPass, 5700.0, 0.707, 0.0),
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
        BuiltinCab::GreenbackVintage => vec![
            // Classic 1970s Marshall 1960AX 4x12 with Celestion G12M-25 Greenbacks (off-axis SM57 + R121):
            // Warm woody 115-250 Hz low-mids, light mud clean-up (no deep modern scoop),
            // iconic 1.55 kHz woody British "kerrang" roar, and airy chimey top end without V30 spike.
            TptSvf::new(sr, SvfMode::HighPass, 62.0, 0.78, 0.0),
            TptSvf::new(sr, SvfMode::HighPass, 56.0, 0.707, 0.0),
            TptSvf::new(sr, SvfMode::LowShelf, 165.0, 0.72, 3.6),
            TptSvf::new(sr, SvfMode::Bell, 112.0, 1.35, 2.8),
            TptSvf::new(sr, SvfMode::Bell, 340.0, 0.95, -2.6),
            TptSvf::new(sr, SvfMode::Bell, 1550.0, 1.05, 3.8),
            TptSvf::new(sr, SvfMode::Bell, 3850.0, 2.2, -5.8),
            TptSvf::new(sr, SvfMode::LowPass, 5200.0, 0.74, 0.0),
            TptSvf::new(sr, SvfMode::LowPass, 5900.0, 0.707, 0.0),
            TptSvf::new(sr, SvfMode::LowPass, 6700.0, 0.707, 0.0),
        ],
        BuiltinCab::AcousticDread => unreachable!(),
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
