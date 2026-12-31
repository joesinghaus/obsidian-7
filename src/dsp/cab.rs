//! Cabinet Impulse Response (IR) Engine.
//!
//! - Zero-latency real-time partitioned FFT convolution (`fft-convolver`).
//! - 7 built-in physically modeled dual-mic / modal cab IRs (no external files required):
//!   1. **Obsidian 4x12 V30**: Closed-back Baltic birch 4x12 V30 + phase-aligned SM57/MD421 blend
//!   2. **Shadow 4x12 Dark**: Royer R121 ribbon + off-axis SM57 4x12 for liquid singing leads
//!   3. **Glass 2x12 Open**: Open-back 2x12 JC-120/Twin + U87/R121 blend for shimmering cleans
//!   4. **Alnico 2x12 Blue**: Open-back AC30 2x12 Celestion Alnico Blue + U47 FET/R121 blend
//!   5. **Greenback 4x12 Vintage**: 1960AX G12M-25 + KM184/M160 blend for woody British crunch
//!   6. **Acoustic Dreadnought**: True stereo dual-mic modal spruce-top + Helmholtz cavity synthesizer
//!   7. **Acoustic Concert**: True stereo dual-mic cedar/mahogany small-body concert synthesizer
//! - Custom `.wav` IR loader (`hound`) with sample-rate resampling, RMS
//!   loudness normalization, and lock-free hot-swapping onto the audio thread.

use crate::dsp::svf::{SvfMode, TptSvf};
use fft_convolver::FFTConvolver;
use std::path::Path;

/// Maximum IR length supported for real-time zero-allocation `set_response()` swaps.
/// 16,384 samples ≈ 341 ms at 48 kHz (typical guitar cab IRs are 20–170 ms).
pub const MAX_IR_SAMPLES: usize = 16_384;
/// Built-in synthesized cab IR length (2048 samples ≈ 42.6 ms at 48 kHz for electric cabs,
/// 8192 samples ≈ 170.7 ms for physical modal acoustic body & wooden cavity resonance).
const BUILTIN_IR_LEN: usize = 2048;
const ACOUSTIC_IR_LEN: usize = 8192;
/// Partition size for zero-latency FFT convolution.
const CONV_BLOCK_SIZE: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuiltinCab {
    ObsidianV30 = 0,
    ShadowDark = 1,
    GlassOpen = 2,
    AcousticDread = 3,
    GreenbackVintage = 4,
    AlnicoBlue = 5,
    AcousticConcert = 6,
}

impl BuiltinCab {
    pub fn name(self) -> &'static str {
        match self {
            BuiltinCab::ObsidianV30 => "Obsidian 4x12 V30",
            BuiltinCab::ShadowDark => "Shadow 4x12 Dark",
            BuiltinCab::GlassOpen => "Glass 2x12 Open",
            BuiltinCab::AcousticDread => "Acoustic Dreadnought",
            BuiltinCab::GreenbackVintage => "Greenback 4x12 Vintage",
            BuiltinCab::AlnicoBlue => "Alnico 2x12 Blue",
            BuiltinCab::AcousticConcert => "Acoustic Concert",
        }
    }

    /// Whether this built-in cab ships a true stereo dual-mic L/R impulse pair.
    pub fn is_stereo_acoustic(self) -> bool {
        matches!(self, BuiltinCab::AcousticDread | BuiltinCab::AcousticConcert)
    }
}

/// Prepared IR data ready to be swapped onto the audio thread without allocation.
#[derive(Debug, Clone)]
pub struct LoadedIr {
    pub name: String,
    pub path: Option<String>,
    pub samples: Vec<f32>,
}

/// Lock-free IR hot-swap packet passed to the audio thread (`slot`: 0 = Cab A, 1 = Cab B).
/// When `samples_r` is `Some(...)` on slot 0, Cab A engages true stereo dual-mic convolution.
#[derive(Debug, Clone)]
pub struct IrSwapPacket {
    pub slot: u8,
    pub samples: Vec<f32>,
    pub samples_r: Option<Vec<f32>>,
}

impl IrSwapPacket {
    pub fn mono(slot: u8, samples: Vec<f32>) -> Self {
        Self {
            slot,
            samples,
            samples_r: None,
        }
    }

    pub fn stereo(slot: u8, samples_l: Vec<f32>, samples_r: Vec<f32>) -> Self {
        Self {
            slot,
            samples: samples_l,
            samples_r: Some(samples_r),
        }
    }
}

/// Apply a series of TPT state-variable filters to an impulse response in-place.
fn apply_filter_chain(buf: &mut [f32], filters: &mut [TptSvf]) {
    for s in buf.iter_mut() {
        let mut v = *s;
        for f in filters.iter_mut() {
            v = f.process(v);
        }
        *s = v;
    }
}

/// Build a phase-aligned dual-mic impulse pair `(mic1, mic2)` with fractional acoustic path offset
/// `d2_sec` and shared internal cabinet early reflections.
fn build_dual_mic_impulses(
    len: usize,
    sr: f64,
    d2_sec: f64,
    reflections: &[(f64, f32)],
    m2_refl_scale: f32,
) -> (Vec<f32>, Vec<f32>) {
    let mut mic1 = vec![0.0_f32; len];
    let mut mic2 = vec![0.0_f32; len];
    mic1[0] = 1.0;

    let d2_samples = d2_sec * sr;
    let d2_i = d2_samples.floor() as usize;
    let d2_frac = (d2_samples - d2_i as f64) as f32;
    if d2_i + 1 < len {
        mic2[d2_i] = 1.0 - d2_frac;
        mic2[d2_i + 1] = d2_frac;
    }

    for &(delay_sec, amp) in reflections {
        let idx = (delay_sec * sr).round() as usize;
        if idx > 0 && idx < len {
            mic1[idx] += amp;
            let idx2 = (idx + d2_i).min(len - 1);
            mic2[idx2] += amp * m2_refl_scale;
        }
    }

    (mic1, mic2)
}

/// Superpose physical damped modal resonances `(freq_hz, decay_tau_sec, amplitude, phase_rad)`.
fn add_damped_modes(
    ir: &mut [f32],
    sr: f64,
    start_sec: f64,
    ramp_sec: f64,
    modes: &[(f64, f64, f64, f64)],
) {
    let start_idx = (start_sec * sr).round() as usize;
    let ramp_samples = (ramp_sec * sr).max(1.0);
    for (rel, slot) in ir.iter_mut().skip(start_idx).enumerate() {
        let t = rel as f64 / sr;
        let atk = (rel as f64 / ramp_samples).min(1.0);
        let mut sum = 0.0_f64;
        for &(freq, tau, amp, phase) in modes {
            sum += amp * (-t / tau).exp() * (std::f64::consts::TAU * freq * t + phase).sin();
        }
        *slot += (sum * atk) as f32;
    }
}

/// Add band-limited deterministic diffuse early cabinet/cavity reflections.
#[allow(clippy::too_many_arguments)]
fn add_diffuse_reflections(
    ir: &mut [f32],
    sr: f64,
    mut seed: u32,
    start_sec: f64,
    end_sec: f64,
    tau_sec: f64,
    amp: f32,
    hp_hz: f64,
    lp_hz: f64,
) {
    let len = ir.len();
    let mut er = vec![0.0_f32; len];
    let mut next_rand = || -> f32 {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        ((seed >> 8) as f32 / 8_388_608.0) - 1.0
    };
    let er_start = (start_sec * sr).round() as usize;
    let er_end = ((end_sec * sr).round() as usize).min(len);
    for (rel, slot) in er.iter_mut().take(er_end).skip(er_start).enumerate() {
        let t = rel as f64 / sr;
        let env = (-t / tau_sec).exp() as f32;
        *slot = next_rand() * env * amp;
    }
    let mut er_hp = TptSvf::new(sr, SvfMode::HighPass, hp_hz, 0.707, 0.0);
    let mut er_lp = TptSvf::new(sr, SvfMode::LowPass, lp_hz, 0.707, 0.0);
    for (dst, src) in ir.iter_mut().zip(er.iter()) {
        *dst += er_lp.process(er_hp.process(*src));
    }
}

/// Apply a smooth raised-cosine fade-out on the last `fade_samples` (zero truncation click).
fn apply_tail_fade(ir: &mut [f32], fade_samples: usize) {
    let len = ir.len();
    let fade = fade_samples.min(len);
    if fade == 0 {
        return;
    }
    for (i, slot) in ir[len - fade..].iter_mut().enumerate() {
        let t = (fade - 1 - i) as f32 / fade as f32;
        *slot *= 0.5 * (1.0 - (std::f32::consts::PI * t).cos());
    }
}

/// Apply an exact bilinear 1st-order unity-magnitude allpass filter in-place.
///
/// Used in matched pairs across L/R acoustic mic channels to model frequency-dispersed
/// soundboard/body propagation arrival offsets (~0.35–0.45 ms in the wooden body band)
/// while keeping exact `0.00 dB` magnitude response and bounded inter-channel phase shift
/// so `(L + R) * 0.5` mono collapse stays free of hollow comb-filter nulls.
fn apply_allpass_1st(buf: &mut [f32], sr: f64, fc_hz: f64) {
    let fc = fc_hz.clamp(20.0, sr * 0.42);
    let t = (std::f64::consts::PI * fc / sr).tan();
    let a = (t - 1.0) / (t + 1.0);
    let mut x1 = 0.0_f64;
    let mut y1 = 0.0_f64;
    for slot in buf.iter_mut() {
        let x0 = *slot as f64;
        let y0 = a * x0 + x1 - a * y1;
        *slot = y0 as f32;
        x1 = x0;
        y1 = y0;
    }
}

/// Compute scaled electric cabinet IR length (`2048` @ 48 kHz) and raised-cosine tail fade.
fn electric_ir_len_and_fade(sr: f64) -> (usize, usize) {
    let sr_scale = sr / 48_000.0;
    let len = ((BUILTIN_IR_LEN as f64 * sr_scale).round() as usize).clamp(512, MAX_IR_SAMPLES);
    let fade = ((128.0 * sr_scale).round() as usize).clamp(32, len / 2);
    (len, fade)
}

/// Compute scaled acoustic body IR length (`8192` @ 48 kHz) and raised-cosine tail fade (`512` @ 48 kHz).
fn acoustic_ir_len_and_fade(sr: f64) -> (usize, usize) {
    let sr_scale = sr / 48_000.0;
    let len = ((ACOUSTIC_IR_LEN as f64 * sr_scale).round() as usize).clamp(1024, MAX_IR_SAMPLES);
    let fade = ((512.0 * sr_scale).round() as usize).clamp(128, len / 2);
    (len, fade)
}

/// Collapse a matched stereo IR pair `(L, R)` into a phase-coherent, `0.45`-normalized mono IR.
fn collapse_stereo_ir_to_mono(ir_l: &[f32], ir_r: &[f32]) -> Vec<f32> {
    let mut mono: Vec<f32> = ir_l
        .iter()
        .zip(ir_r.iter())
        .map(|(&l, &r)| 0.5 * (l + r))
        .collect();
    normalize_ir(&mut mono);
    mono
}

/// Synthesize a true stereo dual-mic physical modal **Acoustic Dreadnought** IR pair `(ir_l, ir_r)`
/// (`8192` samples ≈ 170.7 ms @ 48 kHz, scaled proportionally with `sample_rate`).
///
/// - **Left (`ir_l` — Neumann KM184 @ 12th fret):** Crisp phosphor-bronze string articulation,
///   clearer 3–12 kHz fret detail, slightly tighter 98 Hz Helmholtz bass, earlier direct arrival.
/// - **Right (`ir_r` — Neumann U87 @ lower bout/bridge):** Deeper 98 Hz Helmholtz warmth (`tau ~ 36 ms`),
///   fuller 196 Hz spruce top `T(1,1)` (`tau ~ 29 ms`), richer woody body, smooth upper mids,
///   natural acoustic propagation offset (`~0.45 ms` cavity onset + matched dispersive allpass pair
///   that guarantees zero hollow comb-filter cancellation across 100 Hz – 4 kHz on mono collapse),
///   distinct modal phase distribution, and uncorrelated diffuse wooden cavity tail out to ~65 ms.
///
/// Both channels are individually energy-normalized to `0.45` L2 norm for centered stereo balance.
pub fn synthesize_acoustic_dread_stereo_ir(sample_rate: f64) -> (Vec<f32>, Vec<f32>) {
    let sr = sample_rate.max(8000.0);
    let (acoustic_len, acoustic_fade) = acoustic_ir_len_and_fade(sr);
    let d_body_r = 0.00045; // 0.45 ms acoustic propagation offset from 12th fret to lower bout

    // Left: KM184 @ 12th fret — crisp bronze articulation, natural woody balance, tighter 98 Hz bass.
    // Uses a focused 4.2 kHz presence bell + controlled 13 kHz LP rather than an excessive wide
    // high shelf so broadband L2 normalization (`0.45`) keeps L and R loudness-balanced on guitar!
    let mut ir_l = vec![0.0_f32; acoustic_len];
    ir_l[0] = 1.0;
    let mut filters_l = [
        TptSvf::new(sr, SvfMode::HighPass, 86.0, 0.76, 0.0),
        TptSvf::new(sr, SvfMode::Bell, 98.0, 1.65, -0.8), // Tighter Helmholtz A0 at 12th fret
        TptSvf::new(sr, SvfMode::Bell, 195.0, 1.48, -2.0), // Cleaner 12th-fret spruce warmth
        TptSvf::new(sr, SvfMode::Bell, 340.0, 0.76, -11.4), // Clear electric-pickup boxiness
        TptSvf::new(sr, SvfMode::Bell, 780.0, 0.75, -11.6), // Scoop magnetic-pickup 500-1.2k honk
        TptSvf::new(sr, SvfMode::Bell, 4200.0, 0.80, 0.3), // Natural KM184 bronze articulation (zero thin glare)
        TptSvf::new(sr, SvfMode::HighShelf, 5800.0, 0.707, 1.0), // Natural fret air without L2 skew
        TptSvf::new(sr, SvfMode::LowPass, 13200.0, 0.707, 0.0), // Smooth condenser rolloff
    ];
    apply_filter_chain(&mut ir_l, &mut filters_l);

    // Right: Neumann U87 @ lower bout/bridge — deeper 98 Hz & 196 Hz warmth, richer wood, smooth upper mids
    let mut ir_r = vec![0.0_f32; acoustic_len];
    ir_r[0] = 1.0;
    let mut filters_r = [
        TptSvf::new(sr, SvfMode::HighPass, 74.0, 0.76, 0.0),
        TptSvf::new(sr, SvfMode::Bell, 98.0, 1.62, 3.0), // Deeper 98 Hz Helmholtz soundhole warmth
        TptSvf::new(sr, SvfMode::Bell, 195.0, 1.45, 0.9), // Fuller 195 Hz spruce top body
        TptSvf::new(sr, SvfMode::Bell, 340.0, 0.76, -12.4), // Clean de-humbuck clarity at lower bout
        TptSvf::new(sr, SvfMode::Bell, 780.0, 0.75, -11.2), // Smooth woody midrange
        TptSvf::new(sr, SvfMode::Bell, 2850.0, 0.92, -2.5), // Smooth warm U87 upper mids
        TptSvf::new(sr, SvfMode::HighShelf, 6200.0, 0.707, 1.6), // Airy U87 capsule sheen (balances L2)
        TptSvf::new(sr, SvfMode::LowPass, 16800.0, 0.707, 0.0), // Natural condenser air
    ];
    apply_filter_chain(&mut ir_r, &mut filters_r);

    // Physical damped spruce/rosewood Dreadnought cavity & top-plate modal resonances:
    // Longer realistic wood decay on lowest Helmholtz A0 (98 Hz, tau ~ 34-36 ms) and
    // spruce top T(1,1) (196 Hz, tau ~ 27-29 ms), with distinct stereo nodal phase distribution.
    let modes_l: &[(f64, f64, f64, f64)] = &[
        (98.0, 0.034, 0.0034, 0.20),   // A0 Helmholtz soundhole air mode (tighter at 12th fret)
        (196.0, 0.027, 0.0030, 1.10),  // T(1,1) main spruce top monopole
        (256.0, 0.019, 0.0019, 2.40),  // Back-plate coupled resonance
        (388.0, 0.013, 0.0018, 0.70),  // T(2,1) cross-dipole top mode
        (545.0, 0.010, 0.0019, 1.90),  // Lower-bout X-brace wood mode
        (740.0, 0.0080, 0.0018, 3.10), // Mid soundboard mode
        (990.0, 0.0066, 0.0023, 0.40), // Upper-bout wood resonance
        (1420.0, 0.0052, 0.0032, 2.20),
        (2150.0, 0.0036, 0.0031, 1.30),
        (3380.0, 0.0025, 0.0025, 0.80),
        (4950.0, 0.0018, 0.0019, 2.10), // Treble-bout spruce shimmer mode
    ];
    let modes_r: &[(f64, f64, f64, f64)] = &[
        (98.0, 0.036, 0.0055, 0.40),   // Deeper lower-bout A0 Helmholtz resonance
        (196.0, 0.029, 0.0046, 1.36),  // Richer lower-bout T(1,1) spruce top resonance
        (256.0, 0.021, 0.0027, 2.72),  // Stronger back-plate coupling near bridge
        (388.0, 0.014, 0.0021, 1.05),  // Phase-offset T(2,1) dipole
        (545.0, 0.011, 0.0021, 2.28),  // Lower-bout X-brace wood mode
        (740.0, 0.0085, 0.0019, 3.48), // Mid soundboard mode
        (990.0, 0.0068, 0.0021, 0.82), // Upper-bout wood resonance
        (1420.0, 0.0050, 0.0025, 2.62),
        (2150.0, 0.0034, 0.0021, 1.75),
        (3380.0, 0.0023, 0.0016, 1.25),
        (4950.0, 0.0016, 0.0011, 2.52),
    ];
    add_damped_modes(&mut ir_l, sr, 0.00035, 0.0012, modes_l);
    add_damped_modes(&mut ir_r, sr, 0.00035, 0.0012, modes_r);

    // Matched 2nd-order unity-magnitude dispersive allpass pair:
    // preserves DC & Nyquist polarity while imparting natural acoustic wavefront lag on R
    // with bounded inter-channel phase difference across 100 Hz – 4 kHz (zero comb nulls in mono!).
    apply_allpass_1st(&mut ir_l, sr, 1280.0);
    apply_allpass_1st(&mut ir_l, sr, 5800.0);
    apply_allpass_1st(&mut ir_r, sr, 700.0);
    apply_allpass_1st(&mut ir_r, sr, 3400.0);

    // Uncorrelated diffuse wooden cavity & near-field reflections extending out to ~65 ms
    add_diffuse_reflections(
        &mut ir_l,
        sr,
        0x5A17_D28E,
        0.0014,
        0.065,
        0.019,
        0.0110,
        720.0,
        6800.0,
    );
    add_diffuse_reflections(
        &mut ir_r,
        sr,
        0x87B4_C391,
        0.0014 + d_body_r,
        0.068,
        0.021,
        0.0120,
        500.0,
        5000.0,
    );

    apply_tail_fade(&mut ir_l, acoustic_fade);
    apply_tail_fade(&mut ir_r, acoustic_fade);
    normalize_ir(&mut ir_l);
    normalize_ir(&mut ir_r);
    (ir_l, ir_r)
}

/// Synthesize a true stereo dual-mic physical modal **Small-Body Concert Cedar/Mahogany** IR pair
/// `(ir_l, ir_r)` (`8192` samples ≈ 170.7 ms @ 48 kHz, scaled proportionally with `sample_rate`).
///
/// Voiced to clearly contrast with the booming spruce Dreadnought:
/// - Smaller chamber resonances (`A0 = 114 Hz`, cedar top `T(1,1) = 224 Hz`, mahogany back `285 Hz`).
/// - Tighter low-B / low-E control for intricate fingerpicking and progressive acoustic passages.
/// - Sweeter cedar upper-mid singing bloom (`1.2–2.8 kHz`) and silky balanced top-end.
/// - Same phase-safe dual-mic stereo architecture (KM184 @ 12th fret L + Neumann U87 @ lower bout R,
///   matched `0.45` L2 norm per channel, clean mono collapse).
pub fn synthesize_acoustic_concert_stereo_ir(sample_rate: f64) -> (Vec<f32>, Vec<f32>) {
    let sr = sample_rate.max(8000.0);
    let (acoustic_len, acoustic_fade) = acoustic_ir_len_and_fade(sr);
    let d_body_r = 0.00042; // Compact concert soundboard propagation offset (~0.42 ms)

    // Left: KM184 @ 12th fret — crisp fingerstyle string detail, tight low-B/low-E.
    // Focused presence bell + 12.8 kHz LP keeps L/R guitar loudness balanced under 0.45 L2 norm.
    let mut ir_l = vec![0.0_f32; acoustic_len];
    ir_l[0] = 1.0;
    let mut filters_l = [
        TptSvf::new(sr, SvfMode::HighPass, 118.0, 0.78, 0.0), // Tight low-B/low-E for fingerpicking
        TptSvf::new(sr, SvfMode::Bell, 114.0, 1.90, -1.2), // Controlled compact Concert Helmholtz A0
        TptSvf::new(sr, SvfMode::Bell, 224.0, 1.55, -2.6), // Clean cedar top T(1,1) without wolf-note boom
        TptSvf::new(sr, SvfMode::Bell, 385.0, 0.78, -10.8), // De-humbuck clarity
        TptSvf::new(sr, SvfMode::Bell, 830.0, 0.78, -9.8), // Intimate cedar/mahogany focus
        TptSvf::new(sr, SvfMode::Bell, 1850.0, 0.85, 2.4), // Sweet cedar upper-mid bloom
        TptSvf::new(sr, SvfMode::Bell, 3800.0, 0.85, 1.8), // Crisp fingerstyle articulation
        TptSvf::new(sr, SvfMode::HighShelf, 5800.0, 0.707, 1.2), // KM184 harmonic detail (L2-balanced)
        TptSvf::new(sr, SvfMode::LowPass, 12800.0, 0.707, 0.0), // Smooth open air
    ];
    apply_filter_chain(&mut ir_l, &mut filters_l);

    // Right: Neumann U87 @ lower bout — warm cedar top 224 Hz & mahogany back intimacy
    let mut ir_r = vec![0.0_f32; acoustic_len];
    ir_r[0] = 1.0;
    let mut filters_r = [
        TptSvf::new(sr, SvfMode::HighPass, 106.0, 0.78, 0.0), // Controlled compact low-end
        TptSvf::new(sr, SvfMode::Bell, 114.0, 1.85, 1.4), // Focused 114 Hz Concert A0 warmth
        TptSvf::new(sr, SvfMode::Bell, 224.0, 1.50, -0.4), // Warm yet controlled cedar top T(1,1)
        TptSvf::new(sr, SvfMode::Bell, 395.0, 0.78, -11.2), // Clean woody lower mids (zero mud)
        TptSvf::new(sr, SvfMode::Bell, 830.0, 0.78, -9.4), // Intimate cedar/mahogany voice
        TptSvf::new(sr, SvfMode::Bell, 1750.0, 0.85, 1.8), // Sweet cedar upper-mids
        TptSvf::new(sr, SvfMode::Bell, 3000.0, 0.95, -2.0), // Smooth U87 upper mids
        TptSvf::new(sr, SvfMode::HighShelf, 6200.0, 0.707, 2.8), // Silky cedar top-end (balances L2)
        TptSvf::new(sr, SvfMode::LowPass, 16600.0, 0.707, 0.0),
    ];
    apply_filter_chain(&mut ir_r, &mut filters_r);

    // Physical damped Concert Cedar/Mahogany cavity & top-plate modal resonances:
    // Nimble, wolf-tone-free decay on A0 (114 Hz, tau ~ 25-27 ms) and cedar T(1,1) (224 Hz, tau ~ 18-20 ms).
    let modes_l: &[(f64, f64, f64, f64)] = &[
        (114.0, 0.025, 0.0022, 0.35),  // Compact A0 Helmholtz (tight for fingerpicking)
        (224.0, 0.018, 0.0020, 1.25),  // Cedar top T(1,1) monopole (balanced — no A3 wolf-note)
        (285.0, 0.014, 0.0014, 2.30),  // Mahogany back-plate coupled resonance
        (435.0, 0.012, 0.0020, 0.85),  // Concert T(2,1) cross-dipole mode
        (620.0, 0.0092, 0.0020, 2.05), // Compact X-brace wood mode
        (845.0, 0.0074, 0.0020, 3.00), // Mid cedar soundboard mode
        (1130.0, 0.0060, 0.0026, 0.55), // Upper-bout mahogany resonance
        (1610.0, 0.0048, 0.0034, 2.10), // Sweet cedar singing upper-mid mode
        (2380.0, 0.0034, 0.0028, 1.20),
        (3650.0, 0.0023, 0.0023, 0.75),
        (5250.0, 0.0016, 0.0016, 1.95),
    ];
    let modes_r: &[(f64, f64, f64, f64)] = &[
        (114.0, 0.027, 0.0034, 0.58),  // Lower-bout Concert A0 warmth
        (224.0, 0.020, 0.0028, 1.54),  // Richer cedar top T(1,1) without wolf-note buildup
        (285.0, 0.015, 0.0020, 2.64),  // Mahogany back-plate resonance
        (435.0, 0.013, 0.0024, 1.22),
        (620.0, 0.010, 0.0023, 2.44),
        (845.0, 0.0078, 0.0021, 3.40),
        (1130.0, 0.0062, 0.0023, 0.98),
        (1610.0, 0.0046, 0.0026, 2.52),
        (2380.0, 0.0032, 0.0020, 1.66),
        (3650.0, 0.0021, 0.0015, 1.22),
        (5250.0, 0.0014, 0.0010, 2.40),
    ];
    add_damped_modes(&mut ir_l, sr, 0.00032, 0.0011, modes_l);
    add_damped_modes(&mut ir_r, sr, 0.00032, 0.0011, modes_r);

    // Matched 2nd-order dispersive allpass pair for natural stereo depth + comb-free mono collapse
    apply_allpass_1st(&mut ir_l, sr, 1340.0);
    apply_allpass_1st(&mut ir_l, sr, 6000.0);
    apply_allpass_1st(&mut ir_r, sr, 740.0);
    apply_allpass_1st(&mut ir_r, sr, 3600.0);

    // Intimate small-chamber uncorrelated diffuse wood reflections (~56-60 ms)
    add_diffuse_reflections(
        &mut ir_l,
        sr,
        0xC0CE_114A,
        0.0012,
        0.056,
        0.016,
        0.0105,
        760.0,
        6200.0,
    );
    add_diffuse_reflections(
        &mut ir_r,
        sr,
        0xC0CE_224B,
        0.0012 + d_body_r,
        0.060,
        0.018,
        0.0115,
        520.0,
        4800.0,
    );

    apply_tail_fade(&mut ir_l, acoustic_fade);
    apply_tail_fade(&mut ir_r, acoustic_fade);
    normalize_ir(&mut ir_l);
    normalize_ir(&mut ir_r);
    (ir_l, ir_r)
}

/// Synthesize a phase-coherent mono **Small-Body Concert Cedar/Mahogany** IR
/// (`8192` samples @ 48 kHz, normalized to `0.45` L2 norm) derived directly from the stereo pair.
pub fn synthesize_acoustic_concert_ir(sample_rate: f64) -> Vec<f32> {
    let (ir_l, ir_r) = synthesize_acoustic_concert_stereo_ir(sample_rate);
    collapse_stereo_ir_to_mono(&ir_l, &ir_r)
}

/// Synthesize a **Vox AC30 2x12 Celestion Alnico Blue** impulse response
/// (`2048` samples ≈ 42.6 ms @ 48 kHz, scaled proportionally with `sample_rate`, normalized to `0.45`).
///
/// Models an open-back birch 2x12 loaded with Celestion Alnico Blue 15W drivers, captured with a
/// phase-aligned **Neumann U47 FET (56%) + Royer R121 ribbon (44%)** dual-mic blend:
/// - Classic open-back 2x12 rear-wave dipole warmth (`~78–110 Hz`).
/// - Woody British vocal midrange (`650–1100 Hz`).
/// - Iconic bell-like Alnico chime (`1.8–3.3 kHz`).
/// - Smooth, sweet top-end rolloff above `5.5 kHz` (musical on both Clean and British Crunch).
pub fn synthesize_alnico_blue_ir(sample_rate: f64) -> Vec<f32> {
    let sr = sample_rate.max(8000.0);
    let (electric_len, electric_fade) = electric_ir_len_and_fade(sr);

    let cab_refl: &[(f64, f32)] = &[
        (0.00052, -0.088),
        (0.00112, 0.072),
        (0.00185, -0.056),
        (0.00280, 0.044),
        (0.00405, -0.032),
        (0.00570, 0.022),
        (0.00780, -0.014),
    ];
    let (mut mic47, mut mic121) =
        build_dual_mic_impulses(electric_len, sr, 0.000040, cab_refl, 0.84);

    // Neumann U47 FET: open-back 2x12 dipole warmth, British vocal mids, bell-like Alnico chime
    let mut f47 = [
        TptSvf::new(sr, SvfMode::HighPass, 62.0, 0.80, 0.0),
        TptSvf::new(sr, SvfMode::Bell, 92.0, 1.30, 3.2), // Open-back 2x12 rear-wave dipole warmth
        TptSvf::new(sr, SvfMode::Bell, 290.0, 0.85, -0.8), // Clear birch combo low-mid balance
        TptSvf::new(sr, SvfMode::Bell, 850.0, 0.90, 1.6), // Woody British vocal midrange
        TptSvf::new(sr, SvfMode::Bell, 2480.0, 1.15, 5.4), // Iconic bell-like Alnico Blue chime
        TptSvf::new(sr, SvfMode::Bell, 4400.0, 1.10, -1.6), // Natural Alnico cone compression
        TptSvf::new(sr, SvfMode::LowPass, 6000.0, 0.74, 0.0), // Smooth sweet top-end rolloff > 5.5 kHz
        TptSvf::new(sr, SvfMode::LowPass, 7800.0, 0.707, 0.0),
    ];
    apply_filter_chain(&mut mic47, &mut f47);

    // Royer R121 ribbon: lush low-end weight, warm vocal mids, silky fizz-free treble taper
    let mut f121 = [
        TptSvf::new(sr, SvfMode::HighPass, 56.0, 0.78, 0.0),
        TptSvf::new(sr, SvfMode::Bell, 96.0, 1.25, 3.6), // Lush ribbon 2x12 open-back warmth
        TptSvf::new(sr, SvfMode::Bell, 790.0, 0.85, 1.5), // Woody British vocal body
        TptSvf::new(sr, SvfMode::Bell, 2300.0, 1.10, 3.4), // Musical Alnico upper-mid chime
        TptSvf::new(sr, SvfMode::Bell, 4050.0, 1.00, -2.2), // Silky ribbon smoothness
        TptSvf::new(sr, SvfMode::LowPass, 5400.0, 0.74, 0.0),
        TptSvf::new(sr, SvfMode::LowPass, 7200.0, 0.707, 0.0),
    ];
    apply_filter_chain(&mut mic121, &mut f121);

    let mut ir: Vec<f32> = mic47
        .iter()
        .zip(mic121.iter())
        .map(|(&a, &b)| a * 0.56 + b * 0.44)
        .collect();

    // Celestion Alnico Blue 15W Pulsonic paper-cone modal resonances
    let cone_modes: &[(f64, f64, f64, f64)] = &[
        (94.0, 0.0042, 0.0068, 0.3),  // Open-back 2x12 dipole air warmth
        (260.0, 0.0023, 0.0042, 0.5),
        (480.0, 0.0020, -0.0040, 1.4),
        (760.0, 0.0019, 0.0068, 2.4), // Woody British vocal mode
        (1060.0, 0.0017, 0.0048, 0.9),
        (1520.0, 0.0015, -0.0048, 2.1),
        (2080.0, 0.0015, 0.0105, 0.7), // Alnico bell chime lower peak
        (2680.0, 0.0014, 0.0115, 1.8), // Iconic Alnico Blue 2.68 kHz shimmer bell
        (3250.0, 0.0011, 0.0065, 2.8),
        (4300.0, 0.0009, -0.0042, 1.2),
    ];
    add_damped_modes(&mut ir, sr, 0.00022, 0.00045, cone_modes);
    add_diffuse_reflections(
        &mut ir,
        sr,
        0xAC30_B10E,
        0.0022,
        0.020,
        0.0062,
        0.022,
        180.0,
        4400.0,
    );

    let mut post_cab = [
        TptSvf::new(sr, SvfMode::HighPass, 54.0, 0.75, 0.0),
        TptSvf::new(sr, SvfMode::LowPass, 7400.0, 0.707, 0.0),
    ];
    apply_filter_chain(&mut ir, &mut post_cab);
    apply_tail_fade(&mut ir, electric_fade);
    normalize_ir(&mut ir);
    ir
}

/// Synthesize a true stereo dual-mic L/R impulse pair for built-in acoustic body cabs
/// (`AcousticDread` and `AcousticConcert`), or `None` for mono electric speaker cabinets.
pub fn synthesize_builtin_stereo_ir(
    cab: BuiltinCab,
    sample_rate: f64,
) -> Option<(Vec<f32>, Vec<f32>)> {
    match cab {
        BuiltinCab::AcousticDread => Some(synthesize_acoustic_dread_stereo_ir(sample_rate)),
        BuiltinCab::AcousticConcert => Some(synthesize_acoustic_concert_stereo_ir(sample_rate)),
        _ => None,
    }
}

/// Generate a realistic, studio-voiced built-in cabinet IR at `sample_rate`.
///
/// Combines speaker enclosure resonance, boxiness carve, cone breakup presence,
/// off-axis mic comb notches, steep voice-coil HF rolloff, and micro early
/// cabinet reflections so raw amp gain immediately sounds mix-ready.
pub fn synthesize_builtin_ir(cab: BuiltinCab, sample_rate: f64) -> Vec<f32> {
    let sr = sample_rate.max(8000.0);
    let (electric_len, electric_fade) = electric_ir_len_and_fade(sr);

    match cab {
        // Derived directly from the phase-coherent mono sum `(L + R) * 0.5` of the true stereo
        // dual-mic Acoustic Dreadnought IR so mono and stereo share the exact same signature tone!
        BuiltinCab::AcousticDread => {
            let (ir_l, ir_r) = synthesize_acoustic_dread_stereo_ir(sr);
            collapse_stereo_ir_to_mono(&ir_l, &ir_r)
        }
        BuiltinCab::AcousticConcert => synthesize_acoustic_concert_ir(sr),
        BuiltinCab::AlnicoBlue => synthesize_alnico_blue_ir(sr),

        // Physical dual-mic + modal paper-cone impulse response synthesizer for ObsidianV30:
        // Models a closed-back Baltic birch 4x12 loaded with Celestion Vintage 30 12" drivers,
        // captured via a phase-aligned studio dual-mic blend (on-axis dynamic SM57 cap-edge +
        // off-axis MD421 cone-edge with realistic 0.035 ms micro-offset).
        BuiltinCab::ObsidianV30 => {
            let cab_refl: &[(f64, f32)] = &[
                (0.00046, -0.095),
                (0.00094, 0.078),
                (0.00155, -0.062),
                (0.00235, 0.046),
                (0.00345, -0.032),
                (0.00490, 0.020),
                (0.00660, -0.012),
            ];
            let (mut mic57, mut mic421) =
                build_dual_mic_impulses(electric_len, sr, 0.000035, cab_refl, 0.80);

            let mut f57 = [
                TptSvf::new(sr, SvfMode::HighPass, 68.0, 0.82, 0.0),
                TptSvf::new(sr, SvfMode::Bell, 320.0, 0.80, 1.8),
                TptSvf::new(sr, SvfMode::Bell, 1340.0, 0.78, -6.8),
                TptSvf::new(sr, SvfMode::Bell, 2350.0, 1.05, 1.8),
                TptSvf::new(sr, SvfMode::Bell, 3600.0, 1.15, 0.6),
                TptSvf::new(sr, SvfMode::LowPass, 5200.0, 0.78, 0.0),
                TptSvf::new(sr, SvfMode::LowPass, 6200.0, 0.707, 0.0),
                TptSvf::new(sr, SvfMode::LowPass, 7400.0, 0.707, 0.0),
            ];
            apply_filter_chain(&mut mic57, &mut f57);

            let mut f421 = [
                TptSvf::new(sr, SvfMode::HighPass, 58.0, 0.80, 0.0),
                TptSvf::new(sr, SvfMode::Bell, 130.0, 1.15, 1.6),
                TptSvf::new(sr, SvfMode::Bell, 340.0, 0.75, 2.8),
                TptSvf::new(sr, SvfMode::Bell, 1460.0, 0.78, -7.4),
                TptSvf::new(sr, SvfMode::Bell, 2700.0, 1.05, 1.0),
                TptSvf::new(sr, SvfMode::LowPass, 4700.0, 0.76, 0.0),
                TptSvf::new(sr, SvfMode::LowPass, 5800.0, 0.707, 0.0),
                TptSvf::new(sr, SvfMode::LowPass, 7000.0, 0.707, 0.0),
            ];
            apply_filter_chain(&mut mic421, &mut f421);

            let mut ir: Vec<f32> = mic57
                .iter()
                .zip(mic421.iter())
                .map(|(&a, &b)| a * 0.54 + b * 0.46)
                .collect();

            let cone_modes: &[(f64, f64, f64, f64)] = &[
                (315.0, 0.0022, 0.0060, 0.4),
                (490.0, 0.0020, -0.0055, 1.5),
                (720.0, 0.0019, 0.0075, 2.5),
                (1040.0, 0.0017, -0.0080, 0.8),
                (1380.0, 0.0015, -0.0095, 2.1),
                (1820.0, 0.0014, 0.0085, 0.6),
                (2280.0, 0.0013, 0.0100, 1.9),
                (2880.0, 0.0011, -0.0075, 3.0),
                (3540.0, 0.0009, 0.0080, 1.1),
                (4480.0, 0.0008, 0.0065, 2.3),
            ];
            add_damped_modes(&mut ir, sr, 0.00020, 0.00045, cone_modes);
            add_diffuse_reflections(&mut ir, sr, 0x4C12_B30F, 0.0020, 0.011, 0.0038, 0.022, 220.0, 3400.0);

            let mut post_cab = [
                TptSvf::new(sr, SvfMode::HighPass, 54.0, 0.75, 0.0),
                TptSvf::new(sr, SvfMode::LowPass, 7000.0, 0.707, 0.0),
            ];
            apply_filter_chain(&mut ir, &mut post_cab);
            apply_tail_fade(&mut ir, electric_fade);
            normalize_ir(&mut ir);
            ir
        }

        // Physical dual-mic + modal paper-cone impulse response synthesizer for ShadowDark:
        // Royer R121 ribbon (60%) + smooth off-axis SM57 cone-edge (40%) on closed-back
        // Baltic birch 4x12 — voiced for creamy, singing vocal leads with rich 1.0-2.6 kHz
        // harmonic bloom, warm lower-mid body, and silky fizz-free ribbon top-end rolloff.
        BuiltinCab::ShadowDark => {
            let cab_refl: &[(f64, f32)] = &[
                (0.00050, -0.090),
                (0.00102, 0.072),
                (0.00168, -0.056),
                (0.00255, 0.042),
                (0.00370, -0.028),
                (0.00520, 0.018),
                (0.00690, -0.011),
            ];
            let (mut mic121, mut mic57) =
                build_dual_mic_impulses(electric_len, sr, 0.000042, cab_refl, 0.82);

            let mut f121 = [
                TptSvf::new(sr, SvfMode::HighPass, 62.0, 0.80, 0.0),
                TptSvf::new(sr, SvfMode::Bell, 340.0, 0.78, 2.6),
                TptSvf::new(sr, SvfMode::Bell, 700.0, 0.85, -1.6),
                TptSvf::new(sr, SvfMode::Bell, 1550.0, 0.72, 1.6),
                TptSvf::new(sr, SvfMode::LowPass, 5000.0, 0.72, 0.0),
                TptSvf::new(sr, SvfMode::LowPass, 6200.0, 0.707, 0.0),
                TptSvf::new(sr, SvfMode::LowPass, 7400.0, 0.707, 0.0),
            ];
            apply_filter_chain(&mut mic121, &mut f121);

            let mut f57 = [
                TptSvf::new(sr, SvfMode::HighPass, 72.0, 0.82, 0.0),
                TptSvf::new(sr, SvfMode::Bell, 360.0, 0.80, 1.8),
                TptSvf::new(sr, SvfMode::Bell, 780.0, 0.85, -1.5),
                TptSvf::new(sr, SvfMode::Bell, 2100.0, 0.72, 1.8),
                TptSvf::new(sr, SvfMode::Bell, 3250.0, 1.10, -1.4),
                TptSvf::new(sr, SvfMode::LowPass, 5400.0, 0.72, 0.0),
                TptSvf::new(sr, SvfMode::LowPass, 6600.0, 0.707, 0.0),
                TptSvf::new(sr, SvfMode::LowPass, 7800.0, 0.707, 0.0),
            ];
            apply_filter_chain(&mut mic57, &mut f57);

            let mut ir: Vec<f32> = mic121
                .iter()
                .zip(mic57.iter())
                .map(|(&a, &b)| a * 0.58 + b * 0.42)
                .collect();

            let cone_modes: &[(f64, f64, f64, f64)] = &[
                (330.0, 0.0022, 0.0085, 0.5),
                (510.0, 0.0020, -0.0070, 1.6),
                (740.0, 0.0018, 0.0085, 2.4),
                (1080.0, 0.0016, -0.0090, 0.9),
                (1420.0, 0.0015, -0.0085, 2.2),
                (1880.0, 0.0014, 0.0090, 0.7),
                (2360.0, 0.0012, 0.0085, 1.8),
                (2960.0, 0.0011, -0.0070, 2.9),
                (3650.0, 0.0009, 0.0055, 1.2),
                (4550.0, 0.0008, 0.0060, 2.1),
            ];
            add_damped_modes(&mut ir, sr, 0.00022, 0.00045, cone_modes);
            add_diffuse_reflections(&mut ir, sr, 0x5D0A_121B, 0.0022, 0.012, 0.0040, 0.024, 220.0, 3400.0);

            let mut post_cab = [
                TptSvf::new(sr, SvfMode::HighPass, 54.0, 0.75, 0.0),
                TptSvf::new(sr, SvfMode::LowPass, 6800.0, 0.707, 0.0),
            ];
            apply_filter_chain(&mut ir, &mut post_cab);
            apply_tail_fade(&mut ir, electric_fade);
            normalize_ir(&mut ir);
            ir
        }

        // Physical dual-mic + modal paper-cone impulse response synthesizer for GreenbackVintage:
        // Vintage 1960AX 4x12 G12M-25 captured with Neumann KM184 (58%) + Beyerdynamic M160 (42%).
        BuiltinCab::GreenbackVintage => {
            let cab_refl: &[(f64, f32)] = &[
                (0.00048, -0.095),
                (0.00100, 0.076),
                (0.00165, -0.058),
                (0.00250, 0.044),
                (0.00365, -0.030),
                (0.00515, 0.019),
                (0.00695, -0.012),
            ];
            let (mut mic184, mut mic160) =
                build_dual_mic_impulses(electric_len, sr, 0.000038, cab_refl, 0.84);

            let mut f184 = [
                TptSvf::new(sr, SvfMode::HighPass, 66.0, 0.80, 0.0),
                TptSvf::new(sr, SvfMode::Bell, 275.0, 0.78, 1.5),
                TptSvf::new(sr, SvfMode::Bell, 1380.0, 0.76, -5.8),
                TptSvf::new(sr, SvfMode::Bell, 3900.0, 1.15, 1.4),
                TptSvf::new(sr, SvfMode::LowPass, 5500.0, 0.76, 0.0),
                TptSvf::new(sr, SvfMode::LowPass, 6500.0, 0.707, 0.0),
                TptSvf::new(sr, SvfMode::LowPass, 7600.0, 0.707, 0.0),
            ];
            apply_filter_chain(&mut mic184, &mut f184);

            let mut f160 = [
                TptSvf::new(sr, SvfMode::HighPass, 70.0, 0.82, 0.0),
                TptSvf::new(sr, SvfMode::Bell, 260.0, 0.78, 2.4),
                TptSvf::new(sr, SvfMode::Bell, 680.0, 0.95, 1.2),
                TptSvf::new(sr, SvfMode::Bell, 1420.0, 0.80, -5.4),
                TptSvf::new(sr, SvfMode::Bell, 2650.0, 1.05, 1.6),
                TptSvf::new(sr, SvfMode::LowPass, 5100.0, 0.76, 0.0),
                TptSvf::new(sr, SvfMode::LowPass, 6150.0, 0.707, 0.0),
                TptSvf::new(sr, SvfMode::LowPass, 7250.0, 0.707, 0.0),
            ];
            apply_filter_chain(&mut mic160, &mut f160);

            let mut ir: Vec<f32> = mic184
                .iter()
                .zip(mic160.iter())
                .map(|(&a, &b)| a * 0.58 + b * 0.42)
                .collect();

            let cone_modes: &[(f64, f64, f64, f64)] = &[
                (275.0, 0.0022, 0.0055, 0.3),
                (455.0, 0.0020, -0.0045, 1.4),
                (690.0, 0.0019, 0.0065, 2.6),
                (1020.0, 0.0017, -0.0070, 0.8),
                (1360.0, 0.0015, -0.0080, 2.0),
                (1780.0, 0.0014, 0.0065, 0.5),
                (2280.0, 0.0012, 0.0075, 1.9),
                (2920.0, 0.0011, -0.0055, 2.9),
                (3620.0, 0.0009, 0.0065, 1.1),
                (4420.0, 0.0008, 0.0055, 2.2),
            ];
            add_damped_modes(&mut ir, sr, 0.00020, 0.00045, cone_modes);
            add_diffuse_reflections(&mut ir, sr, 0x1960_A160, 0.0021, 0.012, 0.0040, 0.020, 210.0, 3400.0);

            let mut post_cab = [
                TptSvf::new(sr, SvfMode::HighPass, 56.0, 0.75, 0.0),
                TptSvf::new(sr, SvfMode::LowPass, 7200.0, 0.707, 0.0),
            ];
            apply_filter_chain(&mut ir, &mut post_cab);
            apply_tail_fade(&mut ir, electric_fade);
            normalize_ir(&mut ir);
            ir
        }

        // Physical dual-mic + open-baffle rear-wave + modal 12" cone synthesizer for GlassOpen:
        // Open-back 2x12 Fender Twin / JC-120 captured with Neumann U87 (62%) + Royer R121 (38%).
        BuiltinCab::GlassOpen => {
            let cab_refl: &[(f64, f32)] = &[
                (0.00055, -0.090),
                (0.00118, 0.075),
                (0.00195, -0.060),
                (0.00295, 0.048),
                (0.00430, -0.036),
                (0.00610, 0.025),
                (0.00840, -0.016),
            ];
            let (mut mic87, mut mic121) =
                build_dual_mic_impulses(electric_len, sr, 0.000045, cab_refl, 0.85);

            let mut f87 = [
                TptSvf::new(sr, SvfMode::HighPass, 78.0, 0.78, 0.0),
                TptSvf::new(sr, SvfMode::Bell, 280.0, 0.85, -1.0),
                TptSvf::new(sr, SvfMode::Bell, 1280.0, 0.85, -2.8),
                TptSvf::new(sr, SvfMode::Bell, 3600.0, 0.95, 3.0),
                TptSvf::new(sr, SvfMode::Bell, 6000.0, 1.15, 2.0),
                TptSvf::new(sr, SvfMode::LowPass, 7800.0, 0.74, 0.0),
                TptSvf::new(sr, SvfMode::LowPass, 9800.0, 0.707, 0.0),
            ];
            apply_filter_chain(&mut mic87, &mut f87);

            let mut f121 = [
                TptSvf::new(sr, SvfMode::HighPass, 68.0, 0.78, 0.0),
                TptSvf::new(sr, SvfMode::Bell, 240.0, 0.80, 0.8),
                TptSvf::new(sr, SvfMode::Bell, 1400.0, 0.85, -3.5),
                TptSvf::new(sr, SvfMode::LowPass, 5800.0, 0.75, 0.0),
                TptSvf::new(sr, SvfMode::LowPass, 7600.0, 0.707, 0.0),
            ];
            apply_filter_chain(&mut mic121, &mut f121);

            let mut ir: Vec<f32> = mic87
                .iter()
                .zip(mic121.iter())
                .map(|(&a, &b)| a * 0.62 + b * 0.38)
                .collect();

            let cone_modes: &[(f64, f64, f64, f64)] = &[
                (235.0, 0.0022, 0.0045, 0.4),
                (410.0, 0.0020, -0.0040, 1.5),
                (660.0, 0.0018, 0.0055, 2.5),
                (980.0, 0.0016, -0.0055, 0.9),
                (1380.0, 0.0015, -0.0065, 2.1),
                (1860.0, 0.0014, 0.0060, 0.6),
                (2480.0, 0.0012, 0.0070, 1.8),
                (3250.0, 0.0010, -0.0055, 2.8),
                (4250.0, 0.0009, 0.0070, 1.2),
                (5450.0, 0.0007, 0.0055, 2.3),
            ];
            add_damped_modes(&mut ir, sr, 0.00022, 0.00045, cone_modes);
            add_diffuse_reflections(&mut ir, sr, 0x2C12_8712, 0.0024, 0.022, 0.0068, 0.024, 190.0, 4800.0);

            let mut post_cab = [
                TptSvf::new(sr, SvfMode::HighPass, 58.0, 0.75, 0.0),
                TptSvf::new(sr, SvfMode::LowPass, 9500.0, 0.707, 0.0),
            ];
            apply_filter_chain(&mut ir, &mut post_cab);
            apply_tail_fade(&mut ir, electric_fade);
            normalize_ir(&mut ir);
            ir
        }
    }
}

/// Normalize an IR by its energy (L2 norm) so swapping cabinets keeps consistent volume
/// with generous digital headroom (never clipping the output bus).
pub fn normalize_ir(ir: &mut [f32]) {
    for s in ir.iter_mut() {
        if !s.is_finite() {
            *s = 0.0;
        }
    }
    let energy: f64 = ir.iter().map(|&s| (s as f64) * (s as f64)).sum();
    let norm = energy.sqrt();
    if norm > 1e-9 {
        let scale = (0.45 / norm) as f32;
        for s in ir.iter_mut() {
            *s *= scale;
        }
    }
}

/// Phase- and time-align `ir_b` to `ref_ir` via cross-correlation across `±64` samples
/// (`±1.33 ms` @ 48 kHz), automatically correcting both arrival-time skew and polarity
/// inversion so blending any two built-in or custom `.wav` IRs stays punchy and comb-free.
/// Runs strictly off the audio thread when loading/swapping IRs.
pub fn align_ir_to_reference(ref_ir: &[f32], ir_b: &[f32]) -> Vec<f32> {
    if ref_ir.is_empty() || ir_b.is_empty() {
        return ir_b.to_vec();
    }
    const MAX_LAG: isize = 64;
    let check_len = ref_ir.len().min(ir_b.len()).min(512);
    let mut best_lag: isize = 0;
    let mut best_corr: f64 = 0.0;
    let mut best_abs: f64 = -1.0;

    for lag in -MAX_LAG..=MAX_LAG {
        let mut sum = 0.0_f64;
        for (i, &r) in ref_ir.iter().take(check_len).enumerate() {
            let j = i as isize - lag;
            if j >= 0 && (j as usize) < ir_b.len() {
                sum += (r as f64) * (ir_b[j as usize] as f64);
            }
        }
        let a = sum.abs();
        if a > best_abs {
            best_abs = a;
            best_corr = sum;
            best_lag = lag;
        }
    }

    let polarity = if best_corr < 0.0 { -1.0_f32 } else { 1.0_f32 };
    let n = ir_b.len();
    let mut aligned = vec![0.0_f32; n];
    for (i, slot) in aligned.iter_mut().enumerate() {
        let src = i as isize - best_lag;
        if src >= 0 && (src as usize) < n {
            *slot = ir_b[src as usize] * polarity;
        }
    }
    // Preserve exact L2 norm if shifting truncated any tiny tail
    normalize_ir(&mut aligned);
    aligned
}

/// Mix Cab A (`a`) and Cab B (`b`) into a balanced stereo pair `(left, right)`:
/// - `blend`: `0.0` = 100% Cab A, `0.5` = 50/50, `1.0` = 100% Cab B.
/// - `spread`: `0.0` = coherent mono sum `(L == R)`, `1.0` = hard L/R pan (Cab A Left, Cab B Right).
///   Effective stereo spread smoothly tapers to `0` at `blend = 0.0` or `1.0` so neither ear
///   ever drops silent when sweeping the blend knob!
#[inline(always)]
pub fn mix_dual_cab_stereo(a: f32, b: f32, blend: f32, spread: f32) -> (f32, f32) {
    let bl = blend.clamp(0.0, 1.0);
    let sp = spread.clamp(0.0, 1.0);
    let mono = a * (1.0 - bl) + b * bl;
    if sp <= 1e-5 {
        return (mono, mono);
    }
    let eff = sp * (2.0 * bl.min(1.0 - bl));
    let l = mono * (1.0 - eff) + a * eff;
    let r = mono * (1.0 - eff) + b * eff;
    (l, r)
}

/// Load a `.wav` cab IR from disk, mix to mono if stereo, resample to `target_sr`,
/// clamp to `MAX_IR_SAMPLES`, and energy-normalize.
pub fn load_wav_ir(path: &Path, target_sr: f64) -> Result<LoadedIr, String> {
    let mut reader = hound::WavReader::open(path)
        .map_err(|e| format!("Could not open WAV '{}': {e}", path.display()))?;
    let spec = reader.spec();
    let channels = spec.channels.max(1) as usize;
    let src_sr = spec.sample_rate.max(8000) as f64;
    let target_sr = if target_sr.is_finite() {
        target_sr.max(8000.0)
    } else {
        48_000.0
    };

    // Cap decoded samples read from disk so corrupt or multi-minute WAV files cannot OOM
    let ratio = src_sr / target_sr;
    let max_src_frames = ((MAX_IR_SAMPLES as f64 * ratio).ceil() as usize)
        .saturating_add(4)
        .min(MAX_IR_SAMPLES * 8);
    let max_interleaved = max_src_frames.saturating_mul(channels);

    let interleaved: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => {
            let mut out = Vec::with_capacity(max_interleaved.min(MAX_IR_SAMPLES * 2));
            for sample in reader.samples::<f32>().take(max_interleaved) {
                let v = sample.map_err(|e| format!("Invalid float WAV sample: {e}"))?;
                if !v.is_finite() {
                    return Err("WAV IR contains non-finite (NaN/Inf) samples".to_string());
                }
                out.push(v);
            }
            out
        }
        hound::SampleFormat::Int => {
            let max_val = ((1_i64 << (spec.bits_per_sample.saturating_sub(1).min(31))) as f32)
                .max(1.0);
            let mut out = Vec::with_capacity(max_interleaved.min(MAX_IR_SAMPLES * 2));
            for sample in reader.samples::<i32>().take(max_interleaved) {
                let v = sample.map_err(|e| format!("Invalid PCM WAV sample: {e}"))?;
                out.push(v as f32 / max_val);
            }
            out
        }
    };

    // Downmix to mono (also catches truncated multi-channel files where len < channels)
    let frame_count = interleaved.len() / channels;
    if frame_count == 0 {
        return Err("WAV file contains no complete audio frames".to_string());
    }
    let mut mono = Vec::with_capacity(frame_count);
    let mut peak = 0.0_f32;
    for frame in 0..frame_count {
        let mut sum = 0.0_f32;
        for ch in 0..channels {
            sum += interleaved[frame * channels + ch];
        }
        let s = sum / channels as f32;
        if !s.is_finite() {
            return Err("WAV IR contains non-finite (NaN/Inf) samples".to_string());
        }
        peak = peak.max(s.abs());
        mono.push(s);
    }
    if peak <= 1e-9 {
        return Err("WAV IR is silent (all zero samples)".to_string());
    }

    // Resample via linear interpolation if file sample rate differs from host sample rate
    let mut resampled = if (src_sr - target_sr).abs() > 1.0 {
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

    if resampled.is_empty() || resampled.iter().all(|s| s.abs() <= 1e-9) {
        return Err("WAV IR is empty or silent after resampling".to_string());
    }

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_fade_fades_monotonically_from_one_to_zero() {
        let mut buf = vec![1.0_f32; 256];
        apply_tail_fade(&mut buf, 128);

        // Pre-fade region untouched
        assert_eq!(buf[0], 1.0);
        assert_eq!(buf[127], 1.0);
        // Start of fade stays continuous near 1.0 (not notched to 0.0!)
        assert!(buf[128] > 0.99, "tail fade inverted at start: {}", buf[128]);
        // End of fade reaches exact 0.0 (no hard truncation step!)
        assert!(buf[255].abs() < 1e-6, "tail fade did not end at 0.0: {}", buf[255]);
        // Monotonically non-increasing across the fade window
        for i in 128..255 {
            assert!(
                buf[i] >= buf[i + 1] - 1e-6,
                "tail fade non-monotonic at {i}: {} -> {}",
                buf[i],
                buf[i + 1]
            );
        }
    }

    #[test]
    fn builtin_ir_lengths_scale_proportionally_with_sample_rate() {
        assert_eq!(synthesize_builtin_ir(BuiltinCab::ObsidianV30, 48_000.0).len(), 2048);
        assert_eq!(synthesize_builtin_ir(BuiltinCab::ObsidianV30, 96_000.0).len(), 4096);
        assert_eq!(synthesize_builtin_ir(BuiltinCab::ObsidianV30, 192_000.0).len(), 8192);
        assert_eq!(synthesize_builtin_ir(BuiltinCab::AcousticDread, 44_100.0).len(), 7526);
        assert_eq!(synthesize_builtin_ir(BuiltinCab::AcousticDread, 48_000.0).len(), 8192);
        assert_eq!(
            synthesize_builtin_ir(BuiltinCab::AcousticDread, 96_000.0).len(),
            MAX_IR_SAMPLES
        );
        assert_eq!(
            synthesize_builtin_ir(BuiltinCab::AcousticDread, 192_000.0).len(),
            MAX_IR_SAMPLES
        );
        assert_eq!(synthesize_acoustic_concert_ir(44_100.0).len(), 7526);
        assert_eq!(synthesize_acoustic_concert_ir(48_000.0).len(), 8192);
        assert_eq!(synthesize_acoustic_concert_ir(96_000.0).len(), MAX_IR_SAMPLES);
        assert_eq!(synthesize_acoustic_concert_ir(192_000.0).len(), MAX_IR_SAMPLES);
        assert_eq!(synthesize_alnico_blue_ir(44_100.0).len(), 1882);
        assert_eq!(synthesize_alnico_blue_ir(48_000.0).len(), 2048);
        assert_eq!(synthesize_alnico_blue_ir(96_000.0).len(), 4096);
        assert_eq!(synthesize_alnico_blue_ir(192_000.0).len(), 8192);
    }

    /// Minimal radix-2 FFT helper for spectral band and phase-coherence verification in tests.
    fn test_fft_real(samples: &[f32], nfft: usize) -> Vec<(f64, f64)> {
        let mut buf: Vec<(f64, f64)> = (0..nfft)
            .map(|i| (samples.get(i).copied().unwrap_or(0.0) as f64, 0.0))
            .collect();
        let mut j = 0usize;
        for i in 1..nfft {
            let mut bit = nfft >> 1;
            while j & bit != 0 {
                j ^= bit;
                bit >>= 1;
            }
            j ^= bit;
            if i < j {
                buf.swap(i, j);
            }
        }
        let mut len = 2usize;
        while len <= nfft {
            let ang = -std::f64::consts::TAU / len as f64;
            let (ws, wc) = ang.sin_cos();
            let half = len >> 1;
            for i in (0..nfft).step_by(len) {
                let (mut wr, mut wi) = (1.0_f64, 0.0_f64);
                for k in 0..half {
                    let (ur, ui) = buf[i + k];
                    let (tr, ti) = buf[i + k + half];
                    let vr = tr * wr - ti * wi;
                    let vi = tr * wi + ti * wr;
                    buf[i + k] = (ur + vr, ui + vi);
                    buf[i + k + half] = (ur - vr, ui - vi);
                    let nwr = wr * wc - wi * ws;
                    let nwi = wr * ws + wi * wc;
                    wr = nwr;
                    wi = nwi;
                }
            }
            len <<= 1;
        }
        buf
    }

    /// Mean spectral power in dB across `[lo_hz, hi_hz]` for a real IR.
    fn test_band_db(ir: &[f32], sr: f64, lo_hz: f64, hi_hz: f64) -> f64 {
        let nfft = ir.len().next_power_of_two().max(16_384);
        let spec = test_fft_real(ir, nfft);
        let k_lo = ((lo_hz * nfft as f64 / sr).ceil() as usize).max(1);
        let k_hi = ((hi_hz * nfft as f64 / sr).floor() as usize).min(nfft / 2);
        let count = (k_hi.saturating_sub(k_lo) + 1).max(1);
        let sum_p: f64 = spec[k_lo..=k_hi]
            .iter()
            .map(|&(re, im)| re * re + im * im)
            .sum();
        10.0 * (sum_p / count as f64).max(1e-20).log10()
    }

    #[test]
    fn stereo_acoustic_irs_have_balanced_decorrelation_and_clean_mono_collapse() {
        let sample_rates = [44_100.0, 48_000.0, 96_000.0, 192_000.0];
        let expected_lens = [7526usize, 8192, MAX_IR_SAMPLES, MAX_IR_SAMPLES];

        for (&sr, &expected_len) in sample_rates.iter().zip(expected_lens.iter()) {
            for (name, (ir_l, ir_r), mono_ref) in [
                (
                    "AcousticDread",
                    synthesize_acoustic_dread_stereo_ir(sr),
                    synthesize_builtin_ir(BuiltinCab::AcousticDread, sr),
                ),
                (
                    "AcousticConcert",
                    synthesize_acoustic_concert_stereo_ir(sr),
                    synthesize_acoustic_concert_ir(sr),
                ),
            ] {
                assert_eq!(ir_l.len(), expected_len, "{name} L len @ {sr}");
                assert_eq!(ir_r.len(), expected_len, "{name} R len @ {sr}");
                assert!(ir_l.iter().all(|s| s.is_finite()), "{name} L finite @ {sr}");
                assert!(ir_r.iter().all(|s| s.is_finite()), "{name} R finite @ {sr}");
                assert!(
                    ir_l[expected_len - 1].abs() < 1e-6 && ir_r[expected_len - 1].abs() < 1e-6,
                    "{name} tail must fade smoothly to 0 @ {sr}"
                );

                // Matched L/R RMS energy (`0.45` L2 norm per channel, balanced well within ±0.5 dB)
                let energy_l: f64 = ir_l.iter().map(|&s| (s as f64) * (s as f64)).sum();
                let energy_r: f64 = ir_r.iter().map(|&s| (s as f64) * (s as f64)).sum();
                assert!(
                    (energy_l.sqrt() - 0.45).abs() < 1e-3 && (energy_r.sqrt() - 0.45).abs() < 1e-3,
                    "{name} L/R L2 norm mismatch @ {sr}: L={}, R={}",
                    energy_l.sqrt(),
                    energy_r.sqrt()
                );
                let bal_db = 10.0 * (energy_l / energy_r).log10();
                assert!(
                    bal_db.abs() < 0.5,
                    "{name} L/R balance {bal_db:+.3} dB exceeds +/-0.5 dB @ {sr}"
                );

                // Genuine stereo decorrelation (L != R, measurable L-R side energy)
                assert_ne!(ir_l, ir_r, "{name} L and R must be distinct @ {sr}");
                let avg_energy = 0.5 * (energy_l + energy_r);
                let mono_energy: f64 = ir_l
                    .iter()
                    .zip(ir_r.iter())
                    .map(|(&l, &r)| {
                        let m = 0.5 * (l as f64 + r as f64);
                        m * m
                    })
                    .sum();
                let side_energy: f64 = ir_l
                    .iter()
                    .zip(ir_r.iter())
                    .map(|(&l, &r)| {
                        let s = 0.5 * (l as f64 - r as f64);
                        s * s
                    })
                    .sum();
                let side_ratio = side_energy / avg_energy;
                let mono_ratio = mono_energy / avg_energy;
                assert!(
                    side_ratio > 0.02,
                    "{name} stereo side energy too weak ({:.1}%) @ {sr}",
                    side_ratio * 100.0
                );
                assert!(
                    mono_ratio > 0.65,
                    "{name} mono collapse too weak ({:.1}% <= 65%) @ {sr}",
                    mono_ratio * 100.0
                );

                // Mono function must match `(L + R) * 0.5` normalized to `0.45`
                let mut expected_mono: Vec<f32> =
                    ir_l.iter().zip(ir_r.iter()).map(|(&l, &r)| 0.5 * (l + r)).collect();
                normalize_ir(&mut expected_mono);
                let max_diff = mono_ref
                    .iter()
                    .zip(expected_mono.iter())
                    .map(|(&a, &b)| (a - b).abs())
                    .fold(0.0_f32, f32::max);
                assert!(
                    max_diff < 1e-6,
                    "{name} mono IR diverges from normalized (L+R)*0.5 by {max_diff} @ {sr}"
                );
            }
        }

        // At 48 kHz, verify zero hollow comb-filter cancellation across 100 Hz - 4 kHz,
        // dual-mic KM184 (L) vs U87 (R) voicing, longer physical modal tail, and Dread vs Concert contrast.
        let sr = 48_000.0;
        let (dl, dr) = synthesize_acoustic_dread_stereo_ir(sr);
        let (cl, cr) = synthesize_acoustic_concert_stereo_ir(sr);

        for (name, ir_l, ir_r) in [("AcousticDread", &dl, &dr), ("AcousticConcert", &cl, &cr)] {
            let nfft = 16_384;
            let hl = test_fft_real(ir_l, nfft);
            let hr = test_fft_real(ir_r, nfft);

            // Check 1/6-octave smoothed mono vs stereo-average across 100 Hz - 4 kHz
            let mut f = 100.0_f64;
            let mut worst_dip_db = 0.0_f64;
            while f <= 4000.0 {
                let f1 = f / 2.0_f64.powf(1.0 / 12.0);
                let f2 = f * 2.0_f64.powf(1.0 / 12.0);
                let a = ((f1 * nfft as f64 / sr).ceil() as usize).max(1);
                let b = ((f2 * nfft as f64 / sr).floor() as usize).min(nfft / 2);
                let mut pm = 0.0_f64;
                let mut pa = 0.0_f64;
                for k in a..=b {
                    let mr = 0.5 * (hl[k].0 + hr[k].0);
                    let mi = 0.5 * (hl[k].1 + hr[k].1);
                    pm += mr * mr + mi * mi;
                    pa += 0.5
                        * ((hl[k].0 * hl[k].0 + hl[k].1 * hl[k].1)
                            + (hr[k].0 * hr[k].0 + hr[k].1 * hr[k].1));
                }
                if pa > 1e-12 {
                    let dip = 10.0 * (pm.max(1e-20) / pa).log10();
                    worst_dip_db = worst_dip_db.min(dip);
                }
                f *= 2.0_f64.powf(1.0 / 24.0);
            }
            assert!(
                worst_dip_db > -4.0,
                "{name} has hollow comb-filter dip {worst_dip_db:.2} dB in 100 Hz - 4 kHz"
            );

            // L (KM184 @ 12th fret) is tighter in low bass & crisper in 2.8-6 kHz than R (U87 @ lower bout)
            let l_bass = test_band_db(ir_l, sr, 60.0, 250.0);
            let r_bass = test_band_db(ir_r, sr, 60.0, 250.0);
            let l_pres = test_band_db(ir_l, sr, 2800.0, 6000.0);
            let r_pres = test_band_db(ir_r, sr, 2800.0, 6000.0);
            assert!(
                r_bass > l_bass + 2.0,
                "{name} R (U87 lower bout) should be warmer in 60-250 Hz than L (KM184): R={r_bass:.1}, L={l_bass:.1}"
            );
            assert!(
                l_pres > r_pres + 0.4,
                "{name} L (KM184 12th fret) should be crisper in 2.8-6 kHz than R (U87): L={l_pres:.1}, R={r_pres:.1}"
            );
            // Pink-weighted (1/f) guitar-band (80 Hz - 4 kHz) L/R loudness balance stays centered
            // (prevents wide HF shelves from skewing real-guitar stereo balance under L2 norm)
            let k_lo = ((80.0 * nfft as f64 / sr).ceil() as usize).max(1);
            let k_hi = ((4000.0 * nfft as f64 / sr).floor() as usize).min(nfft / 2);
            let (mut pl_pink, mut pr_pink) = (0.0_f64, 0.0_f64);
            for k in k_lo..=k_hi {
                let w = 1.0 / (k as f64);
                pl_pink += (hl[k].0 * hl[k].0 + hl[k].1 * hl[k].1) * w;
                pr_pink += (hr[k].0 * hr[k].0 + hr[k].1 * hr[k].1) * w;
            }
            let pink_diff_db = 10.0 * (pl_pink.max(1e-20) / pr_pink.max(1e-20)).log10();
            assert!(
                pink_diff_db.abs() < 2.0,
                "{name} guitar-weighted (80 Hz - 4 kHz) L/R imbalance too large: {pink_diff_db:+.2} dB"
            );
        }

        // Dreadnought has realistic extended modal/cavity tail past 30 ms
        let dm = synthesize_builtin_ir(BuiltinCab::AcousticDread, sr);
        let tail_start = (0.030 * sr).round() as usize;
        let tail_energy: f64 = dm[tail_start..].iter().map(|&s| (s as f64) * (s as f64)).sum();
        let total_energy: f64 = dm.iter().map(|&s| (s as f64) * (s as f64)).sum();
        let tail_rel_db = 10.0 * (tail_energy / total_energy).max(1e-20).log10();
        assert!(
            tail_rel_db > -40.0,
            "AcousticDread extended wood tail past 30 ms too weak: {tail_rel_db:.1} dB"
        );

        // Concert Cedar/Mahogany contrasts cleanly against big booming Dreadnought
        let cm = synthesize_acoustic_concert_ir(sr);
        let dread_sub = test_band_db(&dm, sr, 60.0, 120.0);
        let concert_sub = test_band_db(&cm, sr, 60.0, 120.0);
        let dread_umid = test_band_db(&dm, sr, 1200.0, 2800.0);
        let concert_umid = test_band_db(&cm, sr, 1200.0, 2800.0);
        assert!(
            concert_sub < dread_sub - 2.0,
            "AcousticConcert should have tighter 60-120 Hz low end than Dreadnought: concert={concert_sub:.1}, dread={dread_sub:.1}"
        );
        assert!(
            concert_umid > dread_umid + 1.5,
            "AcousticConcert should have sweeter 1.2-2.8 kHz cedar upper-mids than Dreadnought: concert={concert_umid:.1}, dread={dread_umid:.1}"
        );
    }

    #[test]
    fn alnico_blue_ir_is_normalized_and_distinct_from_glass_open_and_obsidian_v30() {
        let sr = 48_000.0;
        let alnico = synthesize_alnico_blue_ir(sr);
        let glass = synthesize_builtin_ir(BuiltinCab::GlassOpen, sr);
        let v30 = synthesize_builtin_ir(BuiltinCab::ObsidianV30, sr);

        assert_eq!(alnico.len(), 2048);
        assert!(alnico.iter().all(|s| s.is_finite()));
        assert!(alnico[2047].abs() < 1e-6, "AlnicoBlue tail must fade to 0");
        let norm = alnico
            .iter()
            .map(|&s| (s as f64) * (s as f64))
            .sum::<f64>()
            .sqrt();
        assert!(
            (norm - 0.45).abs() < 1e-3,
            "AlnicoBlue must be normalized to 0.45 L2 norm, got {norm}"
        );

        // Iconic Alnico Blue chime (1.8-3.3 kHz) clearly stands out above GlassOpen and ObsidianV30
        let ab_chime = test_band_db(&alnico, sr, 1800.0, 3300.0);
        let glass_chime = test_band_db(&glass, sr, 1800.0, 3300.0);
        let v30_chime = test_band_db(&v30, sr, 1800.0, 3300.0);
        assert!(
            ab_chime > glass_chime + 1.5 && ab_chime > v30_chime + 1.0,
            "AlnicoBlue 1.8-3.3 kHz chime ({ab_chime:.1} dB) must exceed GlassOpen ({glass_chime:.1} dB) and ObsidianV30 ({v30_chime:.1} dB)"
        );

        // Woody British vocal midrange (650-1100 Hz) exceeds scooped GlassOpen and V30
        let ab_vocal = test_band_db(&alnico, sr, 650.0, 1100.0);
        let glass_vocal = test_band_db(&glass, sr, 650.0, 1100.0);
        let v30_vocal = test_band_db(&v30, sr, 650.0, 1100.0);
        assert!(
            ab_vocal > glass_vocal + 1.5 && ab_vocal > v30_vocal + 1.0,
            "AlnicoBlue 650-1100 Hz British vocal mids ({ab_vocal:.1} dB) must exceed GlassOpen ({glass_vocal:.1} dB) and ObsidianV30 ({v30_vocal:.1} dB)"
        );

        // Smooth top-end rolloff above 5.5 kHz compared to glassy bright GlassOpen
        let ab_top = test_band_db(&alnico, sr, 5500.0, 10000.0);
        let glass_top = test_band_db(&glass, sr, 5500.0, 10000.0);
        assert!(
            ab_top < glass_top - 4.0,
            "AlnicoBlue top end > 5.5 kHz ({ab_top:.1} dB) must roll off smoother than GlassOpen ({glass_top:.1} dB)"
        );

        // Open-back 2x12 low end: warmer 60-120 Hz than GlassOpen, tighter 60-250 Hz than closed 4x12 V30
        let ab_sub = test_band_db(&alnico, sr, 60.0, 120.0);
        let glass_sub = test_band_db(&glass, sr, 60.0, 120.0);
        let ab_low = test_band_db(&alnico, sr, 60.0, 250.0);
        let v30_low = test_band_db(&v30, sr, 60.0, 250.0);
        assert!(
            ab_sub > glass_sub + 0.3,
            "AlnicoBlue 60-120 Hz open-back warmth ({ab_sub:.1} dB) should exceed GlassOpen ({glass_sub:.1} dB)"
        );
        assert!(
            ab_low < v30_low - 3.0,
            "AlnicoBlue 60-250 Hz ({ab_low:.1} dB) should stay tighter than closed 4x12 V30 ({v30_low:.1} dB)"
        );
    }

    #[test]
    fn load_wav_ir_rejects_nan_inf_silent_and_truncated_files() {
        let dir = std::env::temp_dir().join("obsidian7_cab_ir_guard_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let write_f32_wav = |name: &str, channels: u16, samples: &[f32]| {
            let p = dir.join(name);
            let spec = hound::WavSpec {
                channels,
                sample_rate: 48_000,
                bits_per_sample: 32,
                sample_format: hound::SampleFormat::Float,
            };
            let mut w = hound::WavWriter::create(&p, spec).unwrap();
            for &s in samples {
                w.write_sample(s).unwrap();
            }
            w.finalize().unwrap();
            p
        };

        let p_nan = write_f32_wav("nan.wav", 1, &[0.5, f32::NAN, 0.1]);
        assert!(load_wav_ir(&p_nan, 48_000.0).is_err(), "NaN WAV must be rejected");

        let p_inf = write_f32_wav("inf.wav", 1, &[0.5, f32::INFINITY, 0.1]);
        assert!(load_wav_ir(&p_inf, 48_000.0).is_err(), "Inf WAV must be rejected");

        let p_zero = write_f32_wav("zero.wav", 1, &[0.0; 64]);
        assert!(load_wav_ir(&p_zero, 48_000.0).is_err(), "All-zero WAV must be rejected");

        let p_empty = write_f32_wav("empty.wav", 1, &[]);
        assert!(load_wav_ir(&p_empty, 48_000.0).is_err(), "Empty WAV must be rejected");

        // Truncated stereo WAV: write valid stereo file then truncate data payload to 4 bytes (< 1 stereo frame)
        let p_trunc = write_f32_wav("trunc_stereo.wav", 2, &[0.5, 0.5]);
        let raw = std::fs::read(&p_trunc).unwrap();
        std::fs::write(&p_trunc, &raw[..raw.len() - 4]).unwrap();
        assert!(
            load_wav_ir(&p_trunc, 48_000.0).is_err(),
            "Truncated stereo WAV with <2 samples must be rejected"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
