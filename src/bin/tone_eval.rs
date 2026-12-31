//! Obsidian-7 Golden DI Tone Evaluation & Hillclimbing Scorecard CLI.
//!
//! Runs the exact `RackDspProcessor` offline across the 5 recorded Golden Scarlett DIs
//! plus a 3713 Hz high-gain aliasing test, computes guitar-specific perceptual/DSP metrics
//! (attack vs decay-tail fizz, chug low-end T20 tightness, sustain hold, dynamics cleanup,
//! 2.5–6 kHz harshness spikiness, 8-band balance, limiter GR, clipping/glitches), exports
//! loudness-matched (`-14 dBFS` active RMS) stereo WAVs for fair blind A/B listening, and
//! prints side-by-side `--compare` diffs against any saved baseline `scorecard.json`.
//!
//! Usage:
//!   tone-eval --name baseline_main
//!   tone-eval --name exp_01 --compare eval/runs/baseline_main/scorecard.json
//!   tone-eval --name exp_rhythm --preset modern_rhythm --patch '{"treble":0.52,"gain":0.76}'

use obsidian_7::dsp::cab::{
    align_ir_to_reference, load_wav_ir, synthesize_builtin_ir, synthesize_builtin_stereo_ir,
};
use obsidian_7::preset::ObsidianPreset;
use obsidian_7::rack::diagnostics::{
    SpectralProfile, StageMetrics, analyze_spectrum, analyze_stage_mono, analyze_stage_stereo,
    fft_radix2, lin_to_dbfs,
};
use obsidian_7::rack::engine::RackDspProcessor;
use obsidian_7::rack::state::{RackParams, RackShared};
use serde::{Deserialize, Serialize};
use std::f32::consts::PI;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static EVAL_SCRATCH_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CaseEval {
    case_id: String,
    di_file: String,
    role: String,
    channel: String,
    cab: String,
    duration_s: f32,
    raw_peak_dbfs: f32,
    active_rms_dbfs: f32,
    lufs_gain_applied_db: f32,
    peak_lim_gr_db: f32,
    peak_chug_gr_db: f32,
    clips: usize,
    glitches: usize,
    // Guitar-specific perceptual & dynamic metrics
    centroid_hz: f32,
    fizz_ratio_db: f32,
    attack_fizz_ratio_db: f32,
    decay_fizz_ratio_db: f32,
    tail_fizz_delta_db: f32,
    mud_ratio_db: f32,
    chug_t20_ms: f32,
    sustain_hold_s: f32,
    dynamics_range_db: f32,
    harsh_spike_db: f32,
    cab_texture_db: f32,
    spectrum: SpectralProfile,
    stage_out: StageMetrics,
    rendered_wav: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AliasingEval {
    test_freq_hz: f32,
    pre_cab_alias_floor_db: f32,
    post_cab_alias_floor_db: f32,
    pass: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CrunchTouchEval {
    volume_range_db: f32,
    breakup_centroid_delta_hz: f32,
    breakup_harm_delta_db: f32,
    pass: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct CleanAcousticLinearityEval {
    acoustic_odd_thd_db: f32,
    acoustic_imd3_db: f32,
    clean_odd_thd_db: f32,
    clean_imd3_db: f32,
    pass: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct LeadSingingEval {
    probe_freq_hz: f32,
    lead_overtone_ratio_db: f32,
    rhythm_overtone_ratio_db: f32,
    lead_even_odd_db: f32,
    rhythm_even_odd_db: f32,
    lead_h2_rel_db: f32,
    lead_h3_rel_db: f32,
    lead_alias_floor_db: f32,
    pass: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Scorecard {
    run_name: String,
    input_db: f32,
    room_thump: bool,
    patch_note: Option<String>,
    aliasing: AliasingEval,
    #[serde(default)]
    linearity: CleanAcousticLinearityEval,
    #[serde(default)]
    lead_singing: Option<LeadSingingEval>,
    crunch_touch: Option<CrunchTouchEval>,
    cases: Vec<CaseEval>,
    gates_passed: bool,
    gate_failures: Vec<String>,
}

#[inline]
fn r1(v: f32) -> f32 {
    (v * 10.0).round() / 10.0
}

fn load_mono_wav(path: &Path) -> Result<(Vec<f32>, u32), String> {
    let mut reader = hound::WavReader::open(path)
        .map_err(|e| format!("Failed opening '{}': {e}", path.display()))?;
    let spec = reader.spec();
    if spec.sample_rate < 8_000 || spec.sample_rate > 384_000 {
        return Err(format!(
            "Unsupported WAV sample rate {} Hz in '{}'",
            spec.sample_rate,
            path.display()
        ));
    }
    let ch = spec.channels.max(1) as usize;
    let raw: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => reader
            .samples::<f32>()
            .filter_map(Result::ok)
            .map(|s| if s.is_finite() { s } else { 0.0 })
            .collect(),
        hound::SampleFormat::Int => {
            if spec.bits_per_sample == 0 || spec.bits_per_sample > 32 {
                return Err(format!(
                    "Unsupported PCM bit depth {} in '{}'",
                    spec.bits_per_sample,
                    path.display()
                ));
            }
            let max = ((1_i64 << (spec.bits_per_sample.saturating_sub(1).min(31))) as f32).max(1.0);
            reader
                .samples::<i32>()
                .filter_map(Result::ok)
                .map(|s| s as f32 / max)
                .collect()
        }
    };
    let frames = raw.len() / ch;
    Ok(((0..frames).map(|i| raw[i * ch]).collect(), spec.sample_rate))
}

fn write_stereo_wav_24(path: &Path, l: &[f32], r: &[f32], sr: u32) -> Result<(), String> {
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: sr,
        bits_per_sample: 24,
        sample_format: hound::SampleFormat::Int,
    };
    let mut w =
        hound::WavWriter::create(path, spec).map_err(|e| format!("{}: {e}", path.display()))?;
    let scale = 8_388_607.0_f32;
    for i in 0..l.len().min(r.len()) {
        w.write_sample((l[i].clamp(-1.0, 1.0) * scale).round() as i32)
            .map_err(|e| e.to_string())?;
        w.write_sample((r[i].clamp(-1.0, 1.0) * scale).round() as i32)
            .map_err(|e| e.to_string())?;
    }
    w.finalize().map_err(|e| e.to_string())
}

fn run_dsp(
    di: &[f32],
    sr: u32,
    params: &RackParams,
) -> (Vec<f32>, Vec<f32>, Vec<f32>, Vec<f32>, f32, f32) {
    let (ir, ir_r) = if let Some(ref p) = params.custom_ir_path {
        if let Ok(l) = load_wav_ir(Path::new(p), sr as f64) {
            (l.samples, None)
        } else if let Some((l, r)) = synthesize_builtin_stereo_ir(params.builtin_cab_enum(), sr as f64) {
            (l, Some(r))
        } else {
            (synthesize_builtin_ir(params.builtin_cab_enum(), sr as f64), None)
        }
    } else if let Some((l, r)) = synthesize_builtin_stereo_ir(params.builtin_cab_enum(), sr as f64) {
        (l, Some(r))
    } else {
        (synthesize_builtin_ir(params.builtin_cab_enum(), sr as f64), None)
    };
    let raw_ir_b = if let Some(ref p) = params.custom_ir_b_path {
        load_wav_ir(Path::new(p), sr as f64)
            .map(|l| l.samples)
            .unwrap_or_else(|_| synthesize_builtin_ir(params.builtin_cab_b_enum(), sr as f64))
    } else {
        synthesize_builtin_ir(params.builtin_cab_b_enum(), sr as f64)
    };
    let ir_b = if params.cab_auto_align {
        align_ir_to_reference(&ir, &raw_ir_b)
    } else {
        raw_ir_b
    };

    let seq = EVAL_SCRATCH_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let scratch_guard = TempDirGuard(std::env::temp_dir().join(format!(
        "obsidian7_tone_eval_scratch_{}_{}_{}",
        std::process::id(),
        nanos,
        seq
    )));
    let (shared, _rx, _rec) = RackShared::new_in_dir(scratch_guard.0.clone());
    let mut dsp = RackDspProcessor::new(sr as f32, &ir);
    if let Some(ref r) = ir_r {
        dsp.set_stereo_ir_realtime(&ir, r);
    }
    dsp.set_ir_b_realtime(&ir_b);

    let total = di.len();
    if let Ok(mut b) = shared.capture_buf.lock() {
        b.clear();
        b.reserve_exact(total);
    }
    shared.capture_remaining.store(total, Ordering::Release);

    let block = 256usize;
    let mut out_blk = vec![0.0_f32; block * 4];
    let mut peak_lim = 0.0_f32;
    let mut peak_chug = 0.0_f32;

    let mut pos = 0usize;
    while pos < total {
        let end = (pos + block).min(total);
        let len = end - pos;
        dsp.process_block(
            &di[pos..end],
            &mut out_blk[..len * 4],
            4,
            params,
            &shared,
        );
        peak_lim = peak_lim.max(shared.telemetry.limiter_gr_db.load(Ordering::Relaxed));
        peak_chug = peak_chug.max(shared.telemetry.chug_gr_db.load(Ordering::Relaxed));
        pos = end;
    }

    let frames: Vec<[f32; 5]> = shared
        .capture_buf
        .lock()
        .map(|mut b| std::mem::take(&mut *b))
        .unwrap_or_default();

    let mut pre = Vec::with_capacity(frames.len());
    let mut post = Vec::with_capacity(frames.len());
    let mut ol = Vec::with_capacity(frames.len());
    let mut or_ = Vec::with_capacity(frames.len());
    for &[_, p, po, l, r] in &frames {
        pre.push(p);
        post.push(po);
        ol.push(l);
        or_.push(r);
    }
    (pre, post, ol, or_, peak_lim, peak_chug)
}

/// Active RMS (over 40 ms frames above -45 dBFS) so silence doesn't skew loudness matching.
fn active_rms(samples: &[f32], sr: u32) -> f32 {
    let win = ((sr as f32 * 0.040) as usize).max(64);
    let mut sum_sq = 0.0_f64;
    let mut count = 0usize;
    for chunk in samples.chunks(win) {
        let mut sq = 0.0_f64;
        for &s in chunk {
            sq += (s as f64) * (s as f64);
        }
        let rms = (sq / chunk.len() as f64).sqrt();
        if rms > 0.0056 {
            sum_sq += sq;
            count += chunk.len();
        }
    }
    if count == 0 {
        return 1e-6;
    }
    (sum_sq / count as f64).sqrt() as f32
}

/// Separate note attacks (onset windows `[0..80 ms]`) from decay tails (`[200..750 ms]`)
/// using the dry DI envelope, then measure `fizz_ratio_db` on each!
fn measure_attack_vs_decay_fizz(di: &[f32], out_mono: &[f32], sr: u32) -> (f32, f32, f32) {
    let hop = ((sr as f32 * 0.020) as usize).max(64); // 20 ms hop
    let n_hops = di.len().min(out_mono.len()) / hop;
    if n_hops < 20 {
        return (-40.0, -40.0, 0.0);
    }

    let mut env = vec![0.0_f32; n_hops];
    for h in 0..n_hops {
        let mut sq = 0.0_f32;
        for i in 0..hop {
            let s = di[h * hop + i];
            sq += s * s;
        }
        env[h] = (sq / hop as f32).sqrt();
    }
    let max_e = env.iter().copied().fold(0.0_f32, f32::max).max(1e-6);

    // Detect onsets: sudden rise > 2.2x over previous hop and above -28 dB of max DI
    let mut onsets = Vec::new();
    let mut last_onset = 0usize;
    for h in 1..n_hops {
        let prev = env[h - 1].max(1e-5);
        if env[h] > max_e * 0.04 && env[h] > prev * 2.2 && (onsets.is_empty() || h >= last_onset + 6)
        {
            onsets.push(h);
            last_onset = h;
        }
    }

    let mut atk_samples = Vec::new();
    let mut dec_samples = Vec::new();
    let atk_hops = 4usize; // 80 ms
    let dec_start = 10usize; // 200 ms
    let dec_end = 36usize; // 720 ms

    for (idx, &oh) in onsets.iter().enumerate() {
        let next_oh = onsets.get(idx + 1).copied().unwrap_or(n_hops);
        let a_end = (oh + atk_hops).min(next_oh).min(n_hops);
        for h in oh..a_end {
            atk_samples.extend_from_slice(&out_mono[h * hop..(h + 1) * hop]);
        }
        let d0 = (oh + dec_start).min(next_oh).min(n_hops);
        let d1 = (oh + dec_end).min(next_oh).min(n_hops);
        for h in d0..d1 {
            // Only count active decaying audio (not dead silence after a palm-mute stop)
            if env[h] > max_e * 0.015 {
                dec_samples.extend_from_slice(&out_mono[h * hop..(h + 1) * hop]);
            }
        }
    }

    let atk_sp = analyze_spectrum(&atk_samples, sr);
    let dec_sp = analyze_spectrum(&dec_samples, sr);
    let atk_f = if atk_sp.active_frames > 0 {
        atk_sp.fizz_ratio_db
    } else {
        -40.0
    };
    let dec_f = if dec_sp.active_frames > 0 {
        dec_sp.fizz_ratio_db
    } else {
        atk_f
    };
    (r1(atk_f), r1(dec_f), r1(dec_f - atk_f))
}

/// Measure low-end (`60–220 Hz`) palm-mute recovery time `T_20` in ms:
/// how quickly the 60–220 Hz band drops by 20 dB after a chug hit stops.
fn measure_chug_t20_ms(out_mono: &[f32], sr: u32) -> f32 {
    let srf = sr as f32;
    // Simple 2-pole HP@60 Hz + 2-pole LP@220 Hz biquad cascade
    let bp = bandpass_low_chug(out_mono, srf);
    let hop = ((srf * 0.005) as usize).max(16); // 5 ms hops
    let n_hops = bp.len() / hop;
    if n_hops < 40 {
        return 0.0;
    }

    let mut env = vec![0.0_f32; n_hops];
    for h in 0..n_hops {
        let mut sq = 0.0_f32;
        for i in 0..hop {
            let s = bp[h * hop + i];
            sq += s * s;
        }
        env[h] = (sq / hop as f32).sqrt();
    }
    let pk_all = env.iter().copied().fold(0.0_f32, f32::max).max(1e-6);

    // Find local peaks above -12 dB of overall max, then measure ms until env drops by -20 dB (0.1x)
    let mut t20_list = Vec::new();
    let mut h = 3usize;
    while h + 3 < n_hops {
        if env[h] > pk_all * 0.25
            && env[h] >= env[h - 1]
            && env[h] >= env[h - 2]
            && env[h] >= env[h + 1]
            && env[h] >= env[h + 2]
        {
            let target = env[h] * 0.1; // -20 dB
            let max_look = (h + 100).min(n_hops); // up to 500 ms
            for (k, &ek) in env.iter().enumerate().take(max_look).skip(h + 1) {
                // Abort if another hit begins before decay finishes
                if ek > env[h] * 0.65 && k > h + 6 {
                    break;
                }
                if ek <= target {
                    t20_list.push((k - h) as f32 * 5.0);
                    h = k;
                    break;
                }
            }
        }
        h += 1;
    }

    if t20_list.is_empty() {
        return 0.0;
    }
    t20_list.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    r1(t20_list[t20_list.len() / 2])
}

fn bandpass_low_chug(x: &[f32], sr: f32) -> Vec<f32> {
    // 1st-order HP@60Hz + 2nd-order Butterworth LP@220Hz
    let rc_hp = 1.0 / (2.0 * PI * 60.0);
    let dt = 1.0 / sr;
    let a_hp = rc_hp / (rc_hp + dt);

    let w0 = 2.0 * PI * 220.0 / sr;
    let cosw = w0.cos();
    let alpha = w0.sin() / (2.0 * std::f32::consts::FRAC_1_SQRT_2);
    let b0 = (1.0 - cosw) * 0.5;
    let b1 = 1.0 - cosw;
    let b2 = b0;
    let a0 = 1.0 + alpha;
    let a1 = -2.0 * cosw;
    let a2 = 1.0 - alpha;
    let (b0, b1, b2, a1, a2) = (b0 / a0, b1 / a0, b2 / a0, a1 / a0, a2 / a0);

    let mut y = Vec::with_capacity(x.len());
    let mut prev_x = 0.0_f32;
    let mut hp_y = 0.0_f32;
    let (mut z1, mut z2) = (0.0_f32, 0.0_f32);
    for &s in x {
        hp_y = a_hp * (hp_y + s - prev_x);
        prev_x = s;
        let out = b0 * hp_y + z1;
        z1 = b1 * hp_y - a1 * out + z2;
        z2 = b2 * hp_y - a2 * out;
        y.push(out);
    }
    y
}

/// Longest contiguous sustain segment where 40 ms RMS stays within -14 dB of the file's peak RMS.
fn measure_sustain_hold_s(out_mono: &[f32], sr: u32) -> f32 {
    let hop = ((sr as f32 * 0.040) as usize).max(64);
    let mut envs = Vec::new();
    for ch in out_mono.chunks(hop) {
        let mut sq = 0.0_f32;
        for &s in ch {
            sq += s * s;
        }
        envs.push((sq / ch.len() as f32).sqrt());
    }
    let pk = envs.iter().copied().fold(0.0_f32, f32::max).max(1e-6);
    let thresh = pk * 0.20; // -14 dB
    let mut best = 0usize;
    let mut cur = 0usize;
    for e in envs {
        if e >= thresh {
            cur += 1;
            best = best.max(cur);
        } else {
            cur = 0;
        }
    }
    r1(best as f32 * 0.040)
}

/// Dynamic range between loud active frames (90th percentile) and quiet active frames (15th percentile).
fn measure_dynamics_range_db(out_mono: &[f32], sr: u32) -> f32 {
    let hop = ((sr as f32 * 0.050) as usize).max(64);
    let mut active_dbs = Vec::new();
    for ch in out_mono.chunks(hop) {
        let mut sq = 0.0_f32;
        for &s in ch {
            sq += s * s;
        }
        let rms = (sq / ch.len() as f32).sqrt();
        if rms > 0.0025 {
            active_dbs.push(lin_to_dbfs(rms));
        }
    }
    if active_dbs.len() < 8 {
        return 0.0;
    }
    active_dbs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let p15 = active_dbs[(active_dbs.len() * 15) / 100];
    let p90 = active_dbs[(active_dbs.len() * 90) / 100];
    r1((p90 - p15).max(0.0))
}

/// Measure Crunch touch-response by separating quiet active DI passages (bottom 35% active DI RMS)
/// from loud strum passages (top 25% active DI RMS) and computing the timbral breakup shift
/// (centroid rise + upper-mid/presence 1.2–6 kHz harmonic density rise relative to 60–500 Hz).
/// A clean linear amp has ~0 dB timbral shift; a real tube crunch amp shifts harmonically (+2+ dB)
/// while keeping volume range in a musical 7–12.5 dB window.
fn measure_crunch_touch(di: &[f32], out_mono: &[f32], sr: u32, vol_range_db: f32) -> CrunchTouchEval {
    let hop = ((sr as f32 * 0.050) as usize).max(64);
    let n_hops = di.len().min(out_mono.len()) / hop;
    let mut active_hops: Vec<(usize, f32)> = Vec::new();
    for h in 0..n_hops {
        let mut sq = 0.0_f32;
        for i in 0..hop {
            let s = di[h * hop + i];
            sq += s * s;
        }
        let rms = (sq / hop as f32).sqrt();
        if rms > 0.0025 {
            active_hops.push((h, rms));
        }
    }
    if active_hops.len() < 12 {
        return CrunchTouchEval {
            volume_range_db: vol_range_db,
            breakup_centroid_delta_hz: 0.0,
            breakup_harm_delta_db: 0.0,
            pass: false,
        };
    }
    let mut sorted = active_hops.clone();
    sorted.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
    let q_cut = sorted[(sorted.len() * 35) / 100].1;
    let l_cut = sorted[(sorted.len() * 75) / 100].1;

    let mut quiet_out = Vec::new();
    let mut loud_out = Vec::new();
    for &(h, rms) in &active_hops {
        if rms <= q_cut {
            quiet_out.extend_from_slice(&out_mono[h * hop..(h + 1) * hop]);
        } else if rms >= l_cut {
            loud_out.extend_from_slice(&out_mono[h * hop..(h + 1) * hop]);
        }
    }
    let q_sp = analyze_spectrum(&quiet_out, sr);
    let l_sp = analyze_spectrum(&loud_out, sr);
    if q_sp.active_frames == 0 || l_sp.active_frames == 0 {
        return CrunchTouchEval {
            volume_range_db: vol_range_db,
            breakup_centroid_delta_hz: 0.0,
            breakup_harm_delta_db: 0.0,
            pass: false,
        };
    }
    let band_ratio = |sp: &SpectralProfile| -> f32 {
        let hi = 10.0_f32.powf(sp.upper_mid_1200_2800_db / 10.0)
            + 10.0_f32.powf(sp.pres_2800_6000_db / 10.0);
        let lo = 10.0_f32.powf(sp.sub_60_120_db / 10.0)
            + 10.0_f32.powf(sp.chug_120_250_db / 10.0)
            + 10.0_f32.powf(sp.low_mid_250_500_db / 10.0);
        10.0 * (hi / lo.max(1e-12)).max(1e-12).log10()
    };
    let cent_delta = r1(l_sp.spectral_centroid_hz - q_sp.spectral_centroid_hz);
    let harm_delta = r1(band_ratio(&l_sp) - band_ratio(&q_sp));
    let pass = (5.5..=13.0).contains(&vol_range_db) && (harm_delta >= 1.5 || cent_delta >= 80.0);
    CrunchTouchEval {
        volume_range_db: vol_range_db,
        breakup_centroid_delta_hz: cent_delta,
        breakup_harm_delta_db: harm_delta,
        pass,
    }
}

/// Measure peak-to-mean harshness spikiness (dB) across narrow bins in the 2.5–6.0 kHz ice-pick zone.
fn measure_harsh_spikiness_db(samples: &[f32], sr: u32) -> f32 {
    const N: usize = 2048;
    const HOP: usize = 1024;
    if samples.len() < N {
        return 0.0;
    }
    let win: Vec<f32> = (0..N)
        .map(|i| 0.5 * (1.0 - (2.0 * PI * i as f32 / N as f32).cos()))
        .collect();
    let mut psd = vec![0.0_f64; N / 2 + 1];
    let mut re = vec![0.0_f32; N];
    let mut im = vec![0.0_f32; N];
    let mut frames = 0usize;
    let mut pos = 0usize;
    while pos + N <= samples.len() {
        let fr = &samples[pos..pos + N];
        let sq: f64 = fr.iter().map(|&s| (s as f64) * (s as f64)).sum();
        if (sq / N as f64).sqrt() > 0.003 {
            for i in 0..N {
                re[i] = fr[i] * win[i];
                im[i] = 0.0;
            }
            fft_radix2(&mut re, &mut im);
            for k in 0..=N / 2 {
                psd[k] += (re[k] as f64) * (re[k] as f64) + (im[k] as f64) * (im[k] as f64);
            }
            frames += 1;
        }
        pos += HOP;
    }
    if frames == 0 || sr < 12_000 {
        return 0.0;
    }
    let bin_hz = sr as f32 / N as f32;
    let b0 = ((2500.0 / bin_hz).floor() as usize).clamp(1, N / 2 - 1);
    let b1 = ((6000.0 / bin_hz).ceil() as usize).clamp(b0 + 1, N / 2);
    let mut max_p = 0.0_f64;
    let mut sum_p = 0.0_f64;
    for &p in &psd[b0..=b1] {
        if p > max_p {
            max_p = p;
        }
        sum_p += p;
    }
    let mean_p = (sum_p / (b1 - b0 + 1) as f64).max(1e-20);
    r1(10.0 * (max_p / mean_p).max(1.0).log10() as f32)
}

/// Measure 1/12-octave fine-band spectral modal texture (RMS deviation in dB from a
/// half-octave smoothed envelope across 250 Hz – 5 kHz).
/// Flat parametric-EQ cabs score ~0.7–0.9 dB; physical 12" paper-cone + mic captures
/// sit around 1.2–1.9 dB.
fn measure_cab_texture_db(samples: &[f32], sr: u32) -> f32 {
    const N: usize = 2048;
    const HOP: usize = 2048;
    if samples.len() < N {
        return 0.0;
    }
    let win: Vec<f32> = (0..N)
        .map(|i| 0.5 * (1.0 - (2.0 * PI * i as f32 / N as f32).cos()))
        .collect();
    let mut psd = vec![0.0_f64; N / 2 + 1];
    let mut re = vec![0.0_f32; N];
    let mut im = vec![0.0_f32; N];
    let mut frames = 0usize;
    let mut pos = 0usize;
    while pos + N <= samples.len() {
        let fr = &samples[pos..pos + N];
        let sq: f64 = fr.iter().map(|&s| (s as f64) * (s as f64)).sum();
        if (sq / N as f64).sqrt() > 0.012 {
            for i in 0..N {
                re[i] = fr[i] * win[i];
                im[i] = 0.0;
            }
            fft_radix2(&mut re, &mut im);
            for k in 0..=N / 2 {
                psd[k] += (re[k] as f64) * (re[k] as f64) + (im[k] as f64) * (im[k] as f64);
            }
            frames += 1;
        }
        pos += HOP;
    }
    if frames == 0 {
        return 0.0;
    }
    let bin_hz = sr as f64 / N as f64;
    let mut vals = Vec::with_capacity(54);
    for k in 0..54 {
        let fc = 250.0 * 2.0_f64.powf(k as f64 / 12.0);
        let lo = fc * 2.0_f64.powf(-1.0 / 24.0);
        let hi = fc * 2.0_f64.powf(1.0 / 24.0);
        let i0 = ((lo / bin_hz).floor() as usize).clamp(1, N / 2);
        let i1 = ((hi / bin_hz).ceil() as usize).clamp(i0, N / 2);
        let mean = psd[i0..=i1].iter().sum::<f64>() / ((i1 - i0 + 1) as f64);
        vals.push(10.0 * (mean / frames as f64 + 1e-18).log10());
    }
    let mut sq_sum = 0.0_f64;
    for (i, &val) in vals.iter().enumerate() {
        let a = i.saturating_sub(3);
        let b = (i + 4).min(vals.len());
        let env = vals[a..b].iter().sum::<f64>() / (b - a) as f64;
        let d = val - env;
        sq_sum += d * d;
    }
    ((sq_sum / vals.len() as f64).sqrt() * 100.0).round() as f32 / 100.0
}

/// Pure 3713 Hz sine high-gain aliasing test: measures total non-harmonic aliased energy
/// relative to fundamental+harmonics on both pre-cab and post-cab outputs.
fn run_aliasing_test(sr: u32, input_db: f32) -> AliasingEval {
    let f0 = 3713.0_f32;
    let len = (sr as usize * 3) / 2; // 1.5s
    let di: Vec<f32> = (0..len)
        .map(|i| 0.3548 * (2.0 * PI * f0 * i as f32 / sr as f32).sin())
        .collect();
    let p = RackParams {
        tone: ObsidianPreset {
            input_db,
            gate_thresh_db: -80.0,
            gain: 0.80,
            boost: true,
            oversample_4x: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let (pre, _post, ol, or_, _, _) = run_dsp(&di, sr, &p);
    let out_mono: Vec<f32> = ol.iter().zip(&or_).map(|(l, r)| 0.5 * (l + r)).collect();

    // Skip first 0.25s transient settle
    let skip = (sr as usize) / 4;
    let pre_floor = measure_alias_floor_db(&pre[skip..], sr, f0);
    let post_floor = measure_alias_floor_db(&out_mono[skip..], sr, f0);
    AliasingEval {
        test_freq_hz: f0,
        pre_cab_alias_floor_db: r1(pre_floor),
        post_cab_alias_floor_db: r1(post_floor),
        pass: post_floor <= -55.0,
    }
}

/// Evaluate Lead channel singing harmonic richness & even-order warmth vs Rhythm on a sustained
/// high-register lead note (E5 = 659.25 Hz @ -28 dBFS DI, matching real lead bend levels),
/// plus a 3713 Hz high-gain aliasing check on the Lead channel itself.
fn run_lead_singing_test(sr: u32, input_db: f32, room_thump: bool) -> LeadSingingEval {
    let f0 = 659.25_f32;
    let len = sr as usize; // 1.0 s
    let amp_lin = 10.0_f32.powf(-28.0 / 20.0) * std::f32::consts::SQRT_2;
    let di: Vec<f32> = (0..len)
        .map(|i| amp_lin * (2.0 * PI * f0 * i as f32 / sr as f32).sin())
        .collect();

    let dft_mag = |slice: &[f32], freq: f32| -> f64 {
        let (mut re, mut im) = (0.0_f64, 0.0_f64);
        let sr_f = sr as f64;
        for (i, &s) in slice.iter().enumerate() {
            let ph = 2.0 * std::f64::consts::PI * freq as f64 * i as f64 / sr_f;
            re += s as f64 * ph.cos();
            im -= s as f64 * ph.sin();
        }
        (re * re + im * im).sqrt() / slice.len() as f64
    };

    let measure_channel = |ch: &str| -> (f32, f32, f32, f32) {
        let mut p = RackParams::default();
        p.apply_channel_defaults(ch);
        p.input_db = input_db;
        p.gate_thresh_db = -80.0;
        p.delay_enabled = false;
        p.reverb_enabled = false;
        p.foh_room_thump = room_thump;
        p.iem_room_thump = room_thump;
        let (_pre, _post, ol, or_, _, _) = run_dsp(&di, sr, &p);
        let skip = (sr as usize) / 2;
        let mono: Vec<f32> = ol[skip..]
            .iter()
            .zip(&or_[skip..])
            .map(|(l, r)| 0.5 * (l + r))
            .collect();
        let h1 = dft_mag(&mono, f0).max(1e-12);
        let h2 = dft_mag(&mono, 2.0 * f0);
        let h3 = dft_mag(&mono, 3.0 * f0);
        let h4 = dft_mag(&mono, 4.0 * f0);
        let h5 = dft_mag(&mono, 5.0 * f0);
        let ov = (h2 * h2 + h3 * h3 + h4 * h4 + h5 * h5).sqrt();
        let even = (h2 * h2 + h4 * h4).sqrt();
        let odd = (h3 * h3 + h5 * h5).sqrt();
        let ov_db = (20.0 * (ov / h1).max(1e-12).log10()) as f32;
        let eo_db = (20.0 * (even / odd.max(1e-12)).max(1e-12).log10()) as f32;
        let h2_db = (20.0 * (h2 / h1).max(1e-12).log10()) as f32;
        let h3_db = (20.0 * (h3 / h1).max(1e-12).log10()) as f32;
        (ov_db, eo_db, h2_db, h3_db)
    };

    let (lead_ov, lead_eo, lead_h2, lead_h3) = measure_channel("lead");
    let (rhy_ov, rhy_eo, _, _) = measure_channel("rhythm");

    // 3713 Hz high-gain aliasing check specifically on the Lead channel
    let af0 = 3713.0_f32;
    let alen = (sr as usize * 3) / 2;
    let adi: Vec<f32> = (0..alen)
        .map(|i| 0.3548 * (2.0 * PI * af0 * i as f32 / sr as f32).sin())
        .collect();
    let mut ap = RackParams::default();
    ap.apply_channel_defaults("lead");
    ap.input_db = input_db;
    ap.gate_thresh_db = -80.0;
    ap.gain = 0.85;
    ap.delay_enabled = false;
    ap.reverb_enabled = false;
    let (_pre, _post, aol, aor, _, _) = run_dsp(&adi, sr, &ap);
    let amono: Vec<f32> = aol.iter().zip(&aor).map(|(l, r)| 0.5 * (l + r)).collect();
    let lead_alias = measure_alias_floor_db(&amono[(sr as usize) / 4..], sr, af0);

    // Singing Lead targets:
    // - Richer overtone bloom than -9.0 dB (old sterile lead sat around -13.5 dB!)
    // - Stronger even-order (2nd/4th) harmonic warmth than Rhythm (E/O >= -1.5 dB)
    // - Clean alias floor <= -55 dB
    let pass = lead_ov >= -9.0 && lead_eo >= -1.5 && lead_alias <= -55.0;
    LeadSingingEval {
        probe_freq_hz: f0,
        lead_overtone_ratio_db: r1(lead_ov),
        rhythm_overtone_ratio_db: r1(rhy_ov),
        lead_even_odd_db: r1(lead_eo),
        rhythm_even_odd_db: r1(rhy_eo),
        lead_h2_rel_db: r1(lead_h2),
        lead_h3_rel_db: r1(lead_h3),
        lead_alias_floor_db: r1(lead_alias),
        pass,
    }
}

/// Measure pre-cab odd-order THD & two-tone IMD3 on Acoustic and Clean channels at hot -6 dBFS DI,
/// catching power-stage clipping even when downstream cab IR attenuation hides it on output meters.
fn run_clean_acoustic_linearity_test(sr: u32) -> CleanAcousticLinearityEval {
    use obsidian_7::dsp::amp::{AmpChannel, AmpControl, MetalAmp};

    let sr_f = sr as f64;
    let n_total = 16_384usize;
    let skip = 8_192usize;
    let dft_mag = |slice: &[f32], freq: f64| -> f64 {
        let (mut re, mut im) = (0.0_f64, 0.0_f64);
        for (i, &s) in slice.iter().enumerate() {
            let ph = 2.0 * std::f64::consts::PI * freq * i as f64 / sr_f;
            re += s as f64 * ph.cos();
            im -= s as f64 * ph.sin();
        }
        (re * re + im * im).sqrt() / slice.len() as f64
    };

    let measure_channel = |ch: AmpChannel| -> (f32, f32) {
        let mut p = ObsidianPreset::default();
        p.apply_channel_defaults(if ch == AmpChannel::Acoustic { "acoustic" } else { "clean" });
        let ctrl = AmpControl {
            channel: ch,
            gain: p.gain,
            tight_hz: p.tight_hz,
            boost: false,
            bass: p.bass,
            mid: p.mid,
            treble: p.treble,
            depth: p.depth,
            presence: p.presence,
            oversample: true,
            ..AmpControl::default()
        };

        // 1. Single-tone odd-harmonic THD at -6 dBFS (300 Hz)
        let f0 = 300.0_f64;
        let mut amp = MetalAmp::new(sr_f);
        let mut out = Vec::with_capacity(n_total);
        for n in 0..n_total {
            let x = 0.50 * (2.0 * std::f64::consts::PI * f0 * n as f64 / sr_f).sin() as f32;
            out.push(amp.process(x, &ctrl));
        }
        let s1 = &out[skip..];
        let h1 = dft_mag(s1, f0);
        let h3 = dft_mag(s1, 3.0 * f0);
        let h5 = dft_mag(s1, 5.0 * f0);
        let odd_thd = (20.0 * ((h3 * h3 + h5 * h5).sqrt() / h1.max(1e-12)).max(1e-12).log10()) as f32;

        // 2. Two-tone chord IMD3 at -6 dBFS combined peak (E4 330 Hz + C#5 554.37 Hz)
        let (f1, f2) = (330.0_f64, 554.37_f64);
        let mut amp2 = MetalAmp::new(sr_f);
        let mut out2 = Vec::with_capacity(n_total);
        for n in 0..n_total {
            let t = 2.0 * std::f64::consts::PI * n as f64 / sr_f;
            let x = 0.25 * ((f1 * t).sin() + (f2 * t).sin()) as f32;
            out2.push(amp2.process(x, &ctrl));
        }
        let s2 = &out2[skip..];
        let fund = (dft_mag(s2, f1).powi(2) + dft_mag(s2, f2).powi(2)).sqrt();
        let imd_lo = dft_mag(s2, 2.0 * f1 - f2);
        let imd_hi = dft_mag(s2, 2.0 * f2 - f1);
        let imd3 = (20.0
            * ((imd_lo.powi(2) + imd_hi.powi(2)).sqrt() / fund.max(1e-12))
                .max(1e-12)
                .log10()) as f32;

        (odd_thd, imd3)
    };

    let (ac_thd, ac_imd) = measure_channel(AmpChannel::Acoustic);
    let (cl_thd, cl_imd) = measure_channel(AmpChannel::Clean);
    let pass = ac_thd <= -40.0 && ac_imd <= -36.0 && cl_thd <= -36.0 && cl_imd <= -32.0;
    CleanAcousticLinearityEval {
        acoustic_odd_thd_db: r1(ac_thd),
        acoustic_imd3_db: r1(ac_imd),
        clean_odd_thd_db: r1(cl_thd),
        clean_imd3_db: r1(cl_imd),
        pass,
    }
}

fn measure_alias_floor_db(samples: &[f32], sr: u32, f0: f32) -> f32 {
    const N: usize = 8192;
    if samples.len() < N {
        return -90.0;
    }
    let mut re = vec![0.0_f32; N];
    let mut im = vec![0.0_f32; N];
    // Blackman-Harris window for >90 dB sidelobe suppression
    for i in 0..N {
        let ph = 2.0 * PI * i as f32 / N as f32;
        let w = 0.35875 - 0.48829 * ph.cos() + 0.14128 * (2.0 * ph).cos() - 0.01168 * (3.0 * ph).cos();
        re[i] = samples[i] * w;
    }
    fft_radix2(&mut re, &mut im);
    let bin_hz = sr as f32 / N as f32;
    let mut harm_e = 0.0_f64;
    let mut alias_e = 0.0_f64;
    let nyq = sr as f32 * 0.5;
    let mut top_aliases: Vec<(f32, f32)> = Vec::new();
    for k in 4..=(N / 2 - 4) {
        let freq = k as f32 * bin_hz;
        if freq < 80.0 || freq > nyq - 200.0 {
            continue;
        }
        let p = (re[k] as f64) * (re[k] as f64) + (im[k] as f64) * (im[k] as f64);
        // Check if within ±55 Hz of any true harmonic k*f0 (without folding)
        let nearest = (freq / f0).round().max(1.0) * f0;
        if (freq - nearest).abs() <= 55.0 {
            harm_e += p;
        } else {
            alias_e += p;
            if p > 1e-18 {
                top_aliases.push((freq, p as f32));
            }
        }
    }
    if std::env::var("ALIAS_DEBUG").is_ok() && harm_e > 1e-20 {
        top_aliases.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        let mut shown = Vec::new();
        for (fr, p) in top_aliases {
            if shown.iter().all(|(f2, _): &(f32, f32)| (f2 - fr).abs() > 80.0) {
                shown.push((fr, 10.0 * (p as f64 / harm_e).log10() as f32));
                if shown.len() >= 8 {
                    break;
                }
            }
        }
        eprintln!("  [ALIAS_DEBUG] top non-harmonic peaks (Hz: dB rel harm): {:?}", shown);
    }
    if harm_e <= 1e-20 || alias_e <= 1e-24 {
        -100.0
    } else {
        (10.0 * (alias_e / harm_e).log10() as f32).max(-100.0)
    }
}

fn build_params(
    preset_id: Option<&str>,
    channel: Option<&str>,
    input_db: f32,
    room_thump: bool,
    patch: Option<&serde_json::Value>,
) -> Result<RackParams, String> {
    let mut p = RackParams::default();
    if let Some(pid) = preset_id {
        p.tone = ObsidianPreset::factory_preset(pid)
            .ok_or_else(|| format!("Unknown factory preset '{pid}'"))?;
    } else if let Some(ch) = channel {
        p.apply_channel_defaults(ch);
    }
    p.input_db = input_db;
    p.foh_room_thump = room_thump;
    p.iem_room_thump = room_thump;

    if let Some(patch_val) = patch {
        let mut cur = serde_json::to_value(&p).map_err(|e| e.to_string())?;
        if let (Some(dst), Some(src)) = (cur.as_object_mut(), patch_val.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
        p = serde_json::from_value(cur).map_err(|e| format!("Invalid --patch JSON: {e}"))?;
    }
    p.demo_loop = false;
    p.reamp_captured_di = false;
    p.tuner_enabled = false;
    p.clamp_all();
    Ok(p)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut run_name = "baseline".to_string();
    let mut di_dir = PathBuf::from("eval/golden_dis");
    let mut out_root = PathBuf::from("eval/runs");
    let mut input_db = -3.0_f32;
    let mut room_thump = true;
    let mut only_preset: Option<String> = None;
    let mut only_channel: Option<String> = None;
    let mut patch_str: Option<String> = None;
    let mut compare_path: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--name" if i + 1 < args.len() => {
                run_name = args[i + 1].clone();
                i += 2;
            }
            "--di-dir" if i + 1 < args.len() => {
                di_dir = PathBuf::from(&args[i + 1]);
                i += 2;
            }
            "--out-dir" if i + 1 < args.len() => {
                out_root = PathBuf::from(&args[i + 1]);
                i += 2;
            }
            "--input-db" if i + 1 < args.len() => {
                match args[i + 1].parse::<f32>() {
                    Ok(v) if v.is_finite() => input_db = v,
                    _ => {
                        eprintln!("Error: --input-db must be a finite number, got '{}'", args[i + 1]);
                        std::process::exit(2);
                    }
                }
                i += 2;
            }
            "--mix-cut" => {
                room_thump = false;
                i += 1;
            }
            "--preset" if i + 1 < args.len() => {
                only_preset = Some(args[i + 1].clone());
                i += 2;
            }
            "--channel" if i + 1 < args.len() => {
                only_channel = Some(args[i + 1].clone());
                i += 2;
            }
            "--patch" if i + 1 < args.len() => {
                patch_str = Some(args[i + 1].clone());
                i += 2;
            }
            "--compare" if i + 1 < args.len() => {
                compare_path = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            _ => i += 1,
        }
    }

    let patch_json: Option<serde_json::Value> = patch_str.as_ref().map(|s| {
        serde_json::from_str(s).expect("--patch must be valid JSON object")
    });

    let run_dir = out_root.join(&run_name);
    std::fs::create_dir_all(&run_dir).expect("failed creating run_dir");

    let clean_di = if di_dir.join("06_clean_arpeggios.wav").exists() {
        "06_clean_arpeggios.wav"
    } else {
        "05_dynamics_rolloff.wav"
    };

    // Canonical evaluation matrix across all real Scarlett Golden DIs
    let matrix: Vec<(&str, &str, Option<&str>, Option<&str>)> =
        if only_preset.is_some() || only_channel.is_some() {
            let mut m = vec![
                ("01_chug", "01_chug_low_b.wav", only_preset.as_deref(), only_channel.as_deref()),
                ("02_fast_riff", "02_fast_riff_single_note.wav", only_preset.as_deref(), only_channel.as_deref()),
                ("03_dense_chords", "03_dense_chords.wav", only_preset.as_deref(), only_channel.as_deref()),
                ("04_lead_sustain", "04_lead_sustain_bends.wav", only_preset.as_deref(), only_channel.as_deref()),
                ("05_dynamics", "05_dynamics_rolloff.wav", only_preset.as_deref(), only_channel.as_deref()),
            ];
            if di_dir.join("06_clean_arpeggios.wav").exists() {
                m.push(("06_clean_arp", "06_clean_arpeggios.wav", only_preset.as_deref(), only_channel.as_deref()));
            }
            m
        } else {
            vec![
                ("rhythm_chug", "01_chug_low_b.wav", None, Some("rhythm")),
                ("rhythm_riff", "02_fast_riff_single_note.wav", None, Some("rhythm")),
                ("rhythm_chords", "03_dense_chords.wav", None, Some("rhythm")),
                ("atmo_black_chords", "03_dense_chords.wav", Some("atmospheric_black"), None),
                ("tech_grind_riff", "02_fast_riff_single_note.wav", Some("tech_grind"), None),
                ("lead_sustain", "04_lead_sustain_bends.wav", None, Some("lead")),
                ("crunch_dyn", "05_dynamics_rolloff.wav", None, Some("crunch")),
                ("clean_arp", clean_di, None, Some("clean")),
                ("acoustic_arp", clean_di, None, Some("acoustic")),
                ("acoustic_strum", "05_dynamics_rolloff.wav", None, Some("acoustic")),
            ]
        };

    let aliasing = run_aliasing_test(48_000, input_db);
    let linearity = run_clean_acoustic_linearity_test(48_000);
    let lead_singing = run_lead_singing_test(48_000, input_db, room_thump);
    let mut cases = Vec::new();
    let mut crunch_touch: Option<CrunchTouchEval> = None;
    let mut gate_failures = Vec::new();
    if !aliasing.pass {
        gate_failures.push(format!(
            "Aliasing floor too high: post-cab {:.1} dB (> -55 dB)",
            aliasing.post_cab_alias_floor_db
        ));
    }
    if !linearity.pass {
        gate_failures.push(format!(
            "Clean/Acoustic linearity failed (-6 dBFS): acoustic THD {:+.1} dB / IMD3 {:+.1} dB (limits -40/-36), clean THD {:+.1} dB / IMD3 {:+.1} dB (limits -36/-32)",
            linearity.acoustic_odd_thd_db,
            linearity.acoustic_imd3_db,
            linearity.clean_odd_thd_db,
            linearity.clean_imd3_db,
        ));
    }
    if !lead_singing.pass {
        gate_failures.push(format!(
            "Lead singing harmonic probe failed (659 Hz): Ov/H1 {:+.1} dB (min -9.0), E/O {:+.1} dB (min -1.5), alias {:+.1} dB (max -55.0)",
            lead_singing.lead_overtone_ratio_db,
            lead_singing.lead_even_odd_db,
            lead_singing.lead_alias_floor_db,
        ));
    }

    for (case_id, di_name, preset_id, ch) in matrix {
        let di_path = di_dir.join(di_name);
        let (di, sr) = load_mono_wav(&di_path).expect("failed loading Golden DI");
        let params = build_params(preset_id, ch, input_db, room_thump, patch_json.as_ref())
            .expect("failed building params");

        let (_pre, _post, ol, or_, peak_lim, peak_chug) = run_dsp(&di, sr, &params);
        let out_mono: Vec<f32> = ol.iter().zip(&or_).map(|(l, r)| 0.5 * (l + r)).collect();

        let stage_out = analyze_stage_stereo(&ol, &or_);
        let _stage_di = analyze_stage_mono(&di);
        let sp = analyze_spectrum(&out_mono, sr);
        let (atk_fizz, dec_fizz, tail_delta) = measure_attack_vs_decay_fizz(&di, &out_mono, sr);
        let chug_t20 = measure_chug_t20_ms(&out_mono, sr);
        let sustain_s = measure_sustain_hold_s(&out_mono, sr);
        let dyn_db = measure_dynamics_range_db(&out_mono, sr);
        let harsh_db = measure_harsh_spikiness_db(&out_mono, sr);
        let cab_tex_db = measure_cab_texture_db(&out_mono, sr);

        // Loudness-match stereo output WAV to exact -14.0 dBFS active RMS (clamped below -1.0 dBFS peak)
        let act_rms = active_rms(&out_mono, sr);
        let act_rms_db = lin_to_dbfs(act_rms);
        let raw_pk = ol
            .iter()
            .chain(&or_)
            .map(|s| s.abs())
            .fold(0.0_f32, f32::max)
            .max(1e-6);
        let target_rms = 10.0_f32.powf(-14.0 / 20.0);
        let max_safe_gain = 0.891 / raw_pk; // keep matched WAV <= -1.0 dBFS
        let match_gain = (target_rms / act_rms).min(max_safe_gain);
        let match_db = 20.0 * match_gain.log10();

        let matched_l: Vec<f32> = ol.iter().map(|s| s * match_gain).collect();
        let matched_r: Vec<f32> = or_.iter().map(|s| s * match_gain).collect();
        let wav_path = run_dir.join(format!("{case_id}_matched.wav"));
        write_stereo_wav_24(&wav_path, &matched_l, &matched_r, sr)
            .expect("failed writing matched WAV");

        if stage_out.clipped_samples > 0 {
            gate_failures.push(format!("{case_id}: {} clipped samples", stage_out.clipped_samples));
        }
        if stage_out.active_zero_glitches > 0 {
            gate_failures.push(format!(
                "{case_id}: {} zero-gap glitches",
                stage_out.active_zero_glitches
            ));
        }
        if peak_lim > 1.5 {
            gate_failures.push(format!("{case_id}: limiter GR -{:.1} dB (> 1.5 dB)", peak_lim));
        }

        if case_id == "rhythm_chug" || case_id == "01_chug" {
            if sp.fizz_ratio_db < -34.0 {
                gate_failures.push(format!(
                    "{case_id}: fizz_ratio {:.1} dB (< -34.0 dB — cab/HF blanketed; real V30 target -34..-22 dB)",
                    sp.fizz_ratio_db
                ));
            } else if sp.fizz_ratio_db > -22.0 {
                gate_failures.push(format!(
                    "{case_id}: fizz_ratio {:.1} dB (> -22.0 dB — excessive HF fizz; target -34..-22 dB)",
                    sp.fizz_ratio_db
                ));
            }
            if sp.mud_ratio_db < 3.5 {
                gate_failures.push(format!(
                    "{case_id}: low-mid body ratio {:+.1} dB (< +3.5 dB — thin/over-scooped 250-500 Hz vs 4x12 target +3.5..+8.5 dB)",
                    sp.mud_ratio_db
                ));
            } else if sp.mud_ratio_db > 8.5 {
                gate_failures.push(format!(
                    "{case_id}: low-mid body ratio {:+.1} dB (> +8.5 dB — muddy/boomy low-mids)",
                    sp.mud_ratio_db
                ));
            }
            if cab_tex_db < 1.10 {
                gate_failures.push(format!(
                    "{case_id}: cab modal texture {:.2} dB (< 1.10 dB — flat EQ cab; real 4x12 target 1.2..1.9 dB)",
                    cab_tex_db
                ));
            }
            if harsh_db > 10.5 {
                gate_failures.push(format!(
                    "{case_id}: harsh resonance spike {:.1} dB (> 10.5 dB)",
                    harsh_db
                ));
            }
        }

        if case_id == "lead_sustain" {
            if sp.fizz_ratio_db < -39.0 {
                gate_failures.push(format!(
                    "lead_sustain: fizz_ratio {:.1} dB (< -39.0 dB — blanketed lead cab; real ribbon/V30 target -38..-27 dB)",
                    sp.fizz_ratio_db
                ));
            } else if sp.fizz_ratio_db > -26.0 {
                gate_failures.push(format!(
                    "lead_sustain: fizz_ratio {:.1} dB (> -26.0 dB — fizzy lead top end)",
                    sp.fizz_ratio_db
                ));
            }
            if harsh_db > 12.0 {
                gate_failures.push(format!(
                    "lead_sustain: harsh resonance spike {:.1} dB (> 12.0 dB — nasal/spiky lead)",
                    harsh_db
                ));
            }
        }

        if case_id == "crunch_dyn" {
            let ct = measure_crunch_touch(&di, &out_mono, sr, dyn_db);
            if ct.volume_range_db > 13.0 {
                gate_failures.push(format!(
                    "crunch_dyn: volume range {:.1} dB (> 13.0 dB — under-compressed volume jump)",
                    ct.volume_range_db
                ));
            } else if ct.volume_range_db < 5.5 {
                gate_failures.push(format!(
                    "crunch_dyn: volume range {:.1} dB (< 5.5 dB — over-squashed)",
                    ct.volume_range_db
                ));
            }
            if ct.breakup_harm_delta_db < 1.5 && ct.breakup_centroid_delta_hz < 80.0 {
                gate_failures.push(format!(
                    "crunch_dyn: weak timbral breakup ({:+.1} dB harm, {:+.0} Hz centroid)",
                    ct.breakup_harm_delta_db, ct.breakup_centroid_delta_hz
                ));
            }
            crunch_touch = Some(ct);
        }

        // Real studio condenser-mic steel-string acoustic regression gates
        // (calibrated against 5 GuitarSet Neumann U87 recordings:
        //  mean 250-500 -6.5 dB, 500-1.2k -13.4 dB, 2.8-6k -20.6 dB, 6-12k -27.2 dB)
        if case_id == "acoustic_arp" || case_id == "acoustic_strum" {
            let max_sub = if case_id == "acoustic_arp" { -6.2 } else { -5.8 };
            let max_mid = if case_id == "acoustic_arp" { -10.0 } else { -8.5 };
            if sp.sub_60_120_db > max_sub {
                gate_failures.push(format!(
                    "{case_id}: 60-120 Hz sub boom {:.1} dB (> {:.1} dB; real U87 acoustic mean -8.2 dB)",
                    sp.sub_60_120_db, max_sub
                ));
            }
            if sp.chug_120_250_db > -1.2 {
                gate_failures.push(format!(
                    "{case_id}: 120-250 Hz bass weight {:.1} dB (> -1.2 dB; real U87 acoustic mean -2.9 dB)",
                    sp.chug_120_250_db
                ));
            }
            if sp.low_mid_250_500_db > -4.0 {
                gate_failures.push(format!(
                    "{case_id}: 250-500 Hz boxiness {:.1} dB (> -4.0 dB; real U87 acoustic mean -6.5 dB)",
                    sp.low_mid_250_500_db
                ));
            }
            if sp.mid_500_1200_db > max_mid {
                gate_failures.push(format!(
                    "{case_id}: 500-1.2k electric mid hump {:.1} dB (> {:.1} dB; real U87 acoustic mean -13.4 dB)",
                    sp.mid_500_1200_db, max_mid
                ));
            }
            if sp.pres_2800_6000_db < -25.5 {
                gate_failures.push(format!(
                    "{case_id}: 2.8-6k pick presence {:.1} dB (< -25.5 dB — dark/dull vs real U87 mean -20.6 dB)",
                    sp.pres_2800_6000_db
                ));
            } else if sp.pres_2800_6000_db > -14.5 {
                gate_failures.push(format!(
                    "{case_id}: 2.8-6k pick presence {:.1} dB (> -14.5 dB — brittle/harsh vs real U87 mean -20.6 dB)",
                    sp.pres_2800_6000_db
                ));
            }
            if sp.fizz_6000_12000_db < -34.5 {
                gate_failures.push(format!(
                    "{case_id}: 6-12k bronze shimmer {:.1} dB (< -34.5 dB — missing steel-string air vs real U87 mean -27.2 dB)",
                    sp.fizz_6000_12000_db
                ));
            } else if sp.fizz_6000_12000_db > -20.0 {
                gate_failures.push(format!(
                    "{case_id}: 6-12k bronze shimmer {:.1} dB (> -20.0 dB — excessive plastic sizzle vs real U87 mean -27.2 dB)",
                    sp.fizz_6000_12000_db
                ));
            }
            if sp.spectral_centroid_hz < 1200.0 || sp.spectral_centroid_hz > 2800.0 {
                gate_failures.push(format!(
                    "{case_id}: centroid {:.0} Hz (outside real acoustic target 1200..2800 Hz)",
                    sp.spectral_centroid_hz
                ));
            }
        }

        cases.push(CaseEval {
            case_id: case_id.to_string(),
            di_file: di_name.to_string(),
            role: preset_id.or(ch).unwrap_or("default").to_string(),
            channel: params.channel.clone(),
            cab: params.builtin_cab.clone(),
            duration_s: r1(di.len() as f32 / sr as f32),
            raw_peak_dbfs: stage_out.peak_dbfs,
            active_rms_dbfs: r1(act_rms_db),
            lufs_gain_applied_db: r1(match_db),
            peak_lim_gr_db: r1(peak_lim),
            peak_chug_gr_db: r1(peak_chug),
            clips: stage_out.clipped_samples,
            glitches: stage_out.active_zero_glitches,
            centroid_hz: sp.spectral_centroid_hz,
            fizz_ratio_db: sp.fizz_ratio_db,
            attack_fizz_ratio_db: atk_fizz,
            decay_fizz_ratio_db: dec_fizz,
            tail_fizz_delta_db: tail_delta,
            mud_ratio_db: sp.mud_ratio_db,
            chug_t20_ms: chug_t20,
            sustain_hold_s: sustain_s,
            dynamics_range_db: dyn_db,
            harsh_spike_db: harsh_db,
            cab_texture_db: cab_tex_db,
            spectrum: sp,
            stage_out,
            rendered_wav: wav_path.to_string_lossy().to_string(),
        });
    }

    // Live channel unity balance gate: compare all channels against median Rhythm active RMS.
    let mut rhy_rms: Vec<f32> = cases
        .iter()
        .filter(|c| c.case_id.starts_with("rhythm_"))
        .map(|c| c.active_rms_dbfs)
        .collect();
    if !rhy_rms.is_empty() {
        rhy_rms.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let ref_rms = rhy_rms[rhy_rms.len() / 2];
        for c in &cases {
            let diff = c.active_rms_dbfs - ref_rms;
            if c.case_id == "lead_sustain" {
                if !(0.5..=3.0).contains(&diff) {
                    gate_failures.push(format!(
                        "lead_sustain: live solo balance {:+.1} dB vs Rhythm (target +0.5..+3.0 dB)",
                        diff
                    ));
                }
            } else if c.case_id == "clean_arp" || c.case_id == "acoustic_arp" {
                // Fingerpicked/clean & acoustic parts naturally have higher crest factor and lower RMS
                // than saturated metal rhythm (-4.5..+1.0 dB vs Rhythm median is musical unity)
                if !(-4.5..=1.0).contains(&diff) {
                    gate_failures.push(format!(
                        "{}: live balance {:+.1} dB vs Rhythm (target -4.5..+1.0 dB)",
                        c.case_id, diff
                    ));
                }
            } else if c.case_id == "acoustic_strum" {
                // `05_dynamics_rolloff.wav` intentionally begins with guitar volume rolled down ~12 dB,
                // so active RMS naturally sits ~3.5 dB lower than full-volume `acoustic_arp`.
                if !(-8.0..=1.0).contains(&diff) {
                    gate_failures.push(format!(
                        "acoustic_strum: live balance {:+.1} dB vs Rhythm (target -8.0..+1.0 dB)",
                        diff
                    ));
                }
            } else if diff.abs() > 2.5 {
                gate_failures.push(format!(
                    "{}: live unity balance {:+.1} dB vs Rhythm (target +/-2.5 dB)",
                    c.case_id, diff
                ));
            }
        }
    }

    let card = Scorecard {
        run_name: run_name.clone(),
        input_db,
        room_thump,
        patch_note: patch_str,
        aliasing: aliasing.clone(),
        linearity: linearity.clone(),
        lead_singing: Some(lead_singing.clone()),
        crunch_touch: crunch_touch.clone(),
        cases: cases.clone(),
        gates_passed: gate_failures.is_empty(),
        gate_failures: gate_failures.clone(),
    };

    let card_path = run_dir.join("scorecard.json");
    std::fs::write(&card_path, serde_json::to_string_pretty(&card).unwrap())
        .expect("failed writing scorecard.json");

    println!("=====================================================================================================================");
    println!(
        "  OBSIDIAN-7 TONE EVAL: {}  (in_db={:+.1}, thump={}, gates={})",
        run_name,
        input_db,
        room_thump,
        if card.gates_passed { "PASS" } else { "WARN" }
    );
    println!(
        "  Aliasing (3713 Hz @ Rhythm gain=0.80): pre-cab {:+.1} dB | post-cab {:+.1} dB [{}]",
        aliasing.pre_cab_alias_floor_db,
        aliasing.post_cab_alias_floor_db,
        if aliasing.pass { "PASS" } else { "FAIL" }
    );
    println!(
        "  Clean/Acoustic Linearity (-6 dBFS): acoustic THD {:+.1} dB / IMD3 {:+.1} dB | clean THD {:+.1} dB / IMD3 {:+.1} dB [{}]",
        linearity.acoustic_odd_thd_db,
        linearity.acoustic_imd3_db,
        linearity.clean_odd_thd_db,
        linearity.clean_imd3_db,
        if linearity.pass { "PASS" } else { "FAIL" }
    );
    println!(
        "  Lead Singing Probe (659 Hz @ -28 dBFS): Ov/H1 {:+.1} dB (Rhy {:+.1}) | E/O {:+.1} dB (Rhy {:+.1}) | H2 {:+.1} H3 {:+.1} | alias {:+.1} dB [{}]",
        lead_singing.lead_overtone_ratio_db,
        lead_singing.rhythm_overtone_ratio_db,
        lead_singing.lead_even_odd_db,
        lead_singing.rhythm_even_odd_db,
        lead_singing.lead_h2_rel_db,
        lead_singing.lead_h3_rel_db,
        lead_singing.lead_alias_floor_db,
        if lead_singing.pass { "PASS" } else { "WARN" }
    );
    if let Some(ct) = &crunch_touch {
        println!(
            "  Crunch Touch-Response: vol_range {:.1} dB (target 5.5..13.0) | breakup {:+.1} dB harm, {:+.0} Hz centroid [{}]",
            ct.volume_range_db,
            ct.breakup_harm_delta_db,
            ct.breakup_centroid_delta_hz,
            if ct.pass { "PASS" } else { "WARN" }
        );
    }
    for ac in cases.iter().filter(|c| c.case_id.starts_with("acoustic_")) {
        let sp = &ac.spectrum;
        println!(
            "  Acoustic U87 Check ({}): 60-120 {:+.1} (-8.2) | 120-250 {:+.1} (-2.9) | 250-500 {:+.1} (-6.5) | 500-1.2k {:+.1} (-13.4) | 2.8-6k {:+.1} (-20.6) | 6-12k {:+.1} (-27.2)",
            ac.case_id,
            sp.sub_60_120_db,
            sp.chug_120_250_db,
            sp.low_mid_250_500_db,
            sp.mid_500_1200_db,
            sp.pres_2800_6000_db,
            sp.fizz_6000_12000_db
        );
    }
    println!("=====================================================================================================================");
    println!(
        "{:<15} {:<8} {:>6} {:>6} {:>5} {:>6} {:>7} {:>6} {:>6} {:>6} {:>6} {:>6} {:>6} {:>5}",
        "CASE", "CH", "RMS", "PEAK", "LIM", "CENTR", "FIZZ", "TAILΔ", "MUD", "T20ms", "SUSTs", "DYNdB", "SPIKE", "TEX"
    );
    println!("{}", "-".repeat(123));
    for c in &cases {
        println!(
            "{:<15} {:<8} {:>6.1} {:>6.1} {:>5.1} {:>6.0} {:>+7.1} {:>+6.1} {:>+6.1} {:>6.1} {:>6.1} {:>6.1} {:>6.1} {:>5.2}",
            c.case_id,
            c.channel,
            c.active_rms_dbfs,
            c.raw_peak_dbfs,
            c.peak_lim_gr_db,
            c.centroid_hz,
            c.fizz_ratio_db,
            c.tail_fizz_delta_db,
            c.mud_ratio_db,
            c.chug_t20_ms,
            c.sustain_hold_s,
            c.dynamics_range_db,
            c.harsh_spike_db,
            c.cab_texture_db,
        );
    }
    if !gate_failures.is_empty() {
        println!("\nGATE WARNINGS:");
        for g in &gate_failures {
            println!("  - {g}");
        }
    }

    if let Some(cmp_path) = compare_path {
        match std::fs::read_to_string(&cmp_path) {
            Ok(txt) => match serde_json::from_str::<Scorecard>(&txt) {
                Ok(base) => {
                    println!("\n=== DIFF vs {} ===", base.run_name);
                    println!(
                        "{:<15} {:>7} {:>7} {:>7} {:>7} {:>7} {:>7} {:>7}",
                        "CASE", "ΔCENTR", "ΔFIZZ", "ΔTAILΔ", "ΔMUD", "ΔT20ms", "ΔSUSTs", "ΔSPIKE"
                    );
                    for c in &cases {
                        if let Some(b) = base.cases.iter().find(|x| x.case_id == c.case_id) {
                            println!(
                                "{:<15} {:>+7.0} {:>+7.1} {:>+7.1} {:>+7.1} {:>+7.1} {:>+7.1} {:>+7.1}",
                                c.case_id,
                                c.centroid_hz - b.centroid_hz,
                                c.fizz_ratio_db - b.fizz_ratio_db,
                                c.tail_fizz_delta_db - b.tail_fizz_delta_db,
                                c.mud_ratio_db - b.mud_ratio_db,
                                c.chug_t20_ms - b.chug_t20_ms,
                                c.sustain_hold_s - b.sustain_hold_s,
                                c.harsh_spike_db - b.harsh_spike_db,
                            );
                        }
                    }
                }
                Err(e) => {
                    eprintln!(
                        "Warning: could not parse --compare scorecard '{}': {e}",
                        cmp_path.display()
                    );
                }
            },
            Err(e) => {
                eprintln!(
                    "Warning: could not read --compare scorecard '{}': {e}",
                    cmp_path.display()
                );
            }
        }
    }

    println!("\nSaved scorecard + LUFS-matched WAVs -> {}", run_dir.display());
    if !card.gates_passed {
        std::process::exit(1);
    }
}
