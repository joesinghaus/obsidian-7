//! Cabinet Impulse Response (IR) Engine.
//!
//! - Zero-latency real-time partitioned FFT convolution (`fft-convolver`).
//! - 5 built-in physically modeled dual-mic / modal cab IRs (no external files required):
//!   1. **Obsidian 4x12 V30**: Closed-back Baltic birch 4x12 V30 + phase-aligned SM57/MD421 blend
//!   2. **Shadow 4x12 Dark**: Royer R121 ribbon + off-axis SM57 4x12 for liquid singing leads
//!   3. **Glass 2x12 Open**: Open-back 2x12 JC-120/Twin + U87/R121 blend for shimmering cleans
//!   4. **Acoustic Dreadnought**: Physical modal spruce-top + Helmholtz cavity synthesizer
//!   5. **Greenback 4x12 Vintage**: 1960AX G12M-25 + KM184/M160 blend for woody British crunch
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

/// Lock-free IR hot-swap packet passed to the audio thread (`slot`: 0 = Cab A, 1 = Cab B).
#[derive(Debug, Clone)]
pub struct IrSwapPacket {
    pub slot: u8,
    pub samples: Vec<f32>,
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

/// Generate a realistic, studio-voiced built-in cabinet IR at `sample_rate`.
///
/// Combines speaker enclosure resonance, boxiness carve, cone breakup presence,
/// off-axis mic comb notches, steep voice-coil HF rolloff, and micro early
/// cabinet reflections so raw amp gain immediately sounds mix-ready.
pub fn synthesize_builtin_ir(cab: BuiltinCab, sample_rate: f64) -> Vec<f32> {
    let sr = sample_rate.max(8000.0);
    let sr_scale = sr / 48_000.0;
    let electric_len = ((BUILTIN_IR_LEN as f64 * sr_scale).round() as usize)
        .clamp(512, MAX_IR_SAMPLES);
    let acoustic_len = ((ACOUSTIC_IR_LEN as f64 * sr_scale).round() as usize)
        .clamp(1024, MAX_IR_SAMPLES);
    let electric_fade = ((128.0 * sr_scale).round() as usize).clamp(32, electric_len / 2);
    let acoustic_fade = ((256.0 * sr_scale).round() as usize).clamp(64, acoustic_len / 2);

    match cab {
        // Physical modal + wood-chamber impulse response synthesizer for AcousticDread:
        // models a studio-mic'd Martin/Taylor spruce-top Dreadnought (KM184 @ 12th fret + U87 @ lower bout)
        // with authentic decaying body modes (Helmholtz A0, spruce top T(1,1), back plate, X-brace wood
        // modes) and warm diffuse hollow-box early reflections — zero metallic comb-filter buzz!
        BuiltinCab::AcousticDread => {
            let mut ir = vec![0.0_f32; acoustic_len];
            ir[0] = 1.0;

            // 1. Direct string/saddle + condenser mic voicing filter chain
            //    Calibrated against real Neumann U87 studio steel-string recordings:
            //    rich 98 Hz A0 Helmholtz + 195 Hz spruce top, deep 360-850 Hz de-humbuck scoop,
            //    and crisp 3-14 kHz phosphor-bronze shimmer & condenser air.
            let mut direct_filters = [
                TptSvf::new(sr, SvfMode::HighPass, 83.0, 0.76, 0.0),
                TptSvf::new(sr, SvfMode::Bell, 98.0, 1.70, 1.5), // Balanced Helmholtz A0 soundhole warmth
                TptSvf::new(sr, SvfMode::Bell, 195.0, 1.50, -0.8), // Balanced spruce top for 7-string neck pickups
                TptSvf::new(sr, SvfMode::Bell, 340.0, 0.76, -9.5), // Clear electric-pickup boxiness
                TptSvf::new(sr, SvfMode::Bell, 780.0, 0.75, -9.6), // Scoop magnetic-pickup 500-1.2k honk
                TptSvf::new(sr, SvfMode::Bell, 2950.0, 0.95, -0.8), // Smooth bronze string articulation
                TptSvf::new(sr, SvfMode::HighShelf, 5200.0, 0.707, 4.2), // U87/KM184 bronze sheen
                TptSvf::new(sr, SvfMode::LowPass, 16500.0, 0.707, 0.0), // Open condenser mic air
            ];
            apply_filter_chain(&mut ir, &mut direct_filters);

            // 2. Physical damped spruce/rosewood Dreadnought cavity & top-plate modal resonances
            let modes: &[(f64, f64, f64, f64)] = &[
                (98.0, 0.021, 0.0096, 0.2),   // A0 Helmholtz soundhole air mode (warm, controlled)
                (196.0, 0.018, 0.0076, 1.1),  // T(1,1) main spruce top monopole (balanced for 7-string)
                (256.0, 0.013, 0.0038, 2.4),  // Back-plate coupled resonance
                (388.0, 0.0095, 0.0028, 0.7), // T(2,1) cross-dipole top mode
                (545.0, 0.0075, 0.0026, 1.9), // Lower-bout X-brace wood mode
                (740.0, 0.0062, 0.0024, 3.1), // Mid soundboard mode
                (990.0, 0.0052, 0.0028, 0.4), // Upper-bout wood resonance
                (1420.0, 0.0041, 0.0032, 2.2),
                (2150.0, 0.0029, 0.0029, 1.3),
                (3380.0, 0.0021, 0.0023, 0.8),
                (4950.0, 0.0015, 0.0017, 2.1), // Treble-bout spruce shimmer mode
            ];
            add_damped_modes(&mut ir, sr, 0.00035, 0.0012, modes);

            // 3. Subtle diffuse internal cavity & near-field studio wood reflections (1.4-28 ms)
            add_diffuse_reflections(&mut ir, sr, 0x5A17_D28E, 0.0014, 0.032, 0.010, 0.016, 650.0, 6200.0);
            apply_tail_fade(&mut ir, acoustic_fade);
            normalize_ir(&mut ir);
            ir
        }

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
        assert_eq!(synthesize_builtin_ir(BuiltinCab::AcousticDread, 48_000.0).len(), 4096);
        assert_eq!(synthesize_builtin_ir(BuiltinCab::AcousticDread, 96_000.0).len(), 8192);
        assert_eq!(
            synthesize_builtin_ir(BuiltinCab::AcousticDread, 192_000.0).len(),
            MAX_IR_SAMPLES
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
