//! Tone Lab & Diagnostics engine (non-RT):
//! - 4-tap synchronized WAV capture writer (`01_raw_di`, `02_pre_cab`, `03_post_cab`, `04_final_out`)
//! - Per-stage level, crest factor, clipping, and active zero-gap glitch detector
//! - Pure-Rust Welch PSD 8-band spectral analyzer (mud & fizz ratios + centroid)
//! - Instant offline re-amp renderer (`POST /api/render`) using the exact `RackDspProcessor`
//!   so both the user and an AI assistant can A/B test tones and inspect spectral diffs in ~30 ms.

use crate::dsp::cab::{align_ir_to_reference, load_wav_ir, synthesize_builtin_ir};
use crate::rack::engine::{RackDspProcessor, build_demo_riff};
use crate::rack::state::{RackParams, RackShared, TelemetrySnapshot};
use serde::{Deserialize, Serialize};
use std::f32::consts::PI;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StageMetrics {
    pub peak_dbfs: f32,
    pub rms_dbfs: f32,
    pub crest_db: f32,
    pub clipped_samples: usize,
    pub near_ceiling_samples: usize,
    pub active_zero_glitches: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SpectralProfile {
    pub active_frames: usize,
    pub sub_60_120_db: f32,
    pub chug_120_250_db: f32,
    pub low_mid_250_500_db: f32,
    pub mid_500_1200_db: f32,
    pub upper_mid_1200_2800_db: f32,
    pub pres_2800_6000_db: f32,
    pub fizz_6000_12000_db: f32,
    pub air_12000_20000_db: f32,
    pub spectral_centroid_hz: f32,
    /// `fizz_6000_12000_db - mean(mid, upper_mid, pres)`: higher (> -14 dB) indicates elevated post-cab fizz.
    pub fizz_ratio_db: f32,
    /// `chug_120_250_db - upper_mid_1200_2800_db`: higher (> +8 dB) indicates heavy low-end mud/boom.
    pub mud_ratio_db: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureFiles {
    pub folder: String,
    pub latest_dir: String,
    pub raw_di_wav: String,
    pub pre_cab_wav: String,
    pub post_cab_wav: String,
    pub final_out_wav: String,
    pub snapshot_json: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureStages {
    pub raw_di: StageMetrics,
    pub pre_cab: StageMetrics,
    pub post_cab: StageMetrics,
    pub final_out: StageMetrics,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureSpectra {
    pub raw_di: SpectralProfile,
    pub pre_cab: SpectralProfile,
    pub post_cab: SpectralProfile,
    pub final_out: SpectralProfile,
}

#[derive(Debug, Clone, Serialize)]
pub struct CaptureReport {
    pub ok: bool,
    pub kind: String,
    pub timestamp_unix: u64,
    pub sample_rate: u32,
    pub frames: usize,
    pub duration_s: f32,
    pub peak_limiter_gr_db: f32,
    pub peak_chug_gr_db: f32,
    pub files: CaptureFiles,
    pub stages: CaptureStages,
    pub spectra: CaptureSpectra,
    pub hints: Vec<String>,
    pub params: RackParams,
    pub telemetry: Option<TelemetrySnapshot>,
}

#[inline]
pub fn lin_to_dbfs(x: f32) -> f32 {
    if x <= 1e-6 {
        -120.0
    } else {
        (20.0 * x.log10()).max(-120.0)
    }
}

#[inline]
fn round1(v: f32) -> f32 {
    (v * 10.0).round() / 10.0
}

/// Analyze peak, active RMS, crest factor, clipping, and mid-signal zero-dropouts on a mono tap.
pub fn analyze_stage_mono(samples: &[f32]) -> StageMetrics {
    if samples.is_empty() {
        return StageMetrics {
            peak_dbfs: -120.0,
            rms_dbfs: -120.0,
            crest_db: 0.0,
            clipped_samples: 0,
            near_ceiling_samples: 0,
            active_zero_glitches: 0,
        };
    }

    let mut peak = 0.0_f32;
    let mut sum_sq = 0.0_f64;
    let mut clipped = 0usize;
    let mut near_ceil = 0usize;
    let mut glitches = 0usize;

    let mut zero_run = 0usize;
    let mut had_active = false;
    for &s in samples {
        let a = s.abs();
        if a > peak {
            peak = a;
        }
        sum_sq += (s as f64) * (s as f64);
        if a >= 0.995 {
            clipped += 1;
        }
        if a >= 0.940 {
            near_ceil += 1;
        }
        if a == 0.0 {
            zero_run += 1;
        } else {
            if had_active && (8..=2048).contains(&zero_run) && a > 1e-3 {
                glitches += 1;
            }
            zero_run = 0;
            if a > 1e-3 {
                had_active = true;
            }
        }
    }

    let rms = (sum_sq / samples.len() as f64).sqrt() as f32;
    let peak_db = lin_to_dbfs(peak);
    let rms_db = lin_to_dbfs(rms);
    StageMetrics {
        peak_dbfs: round1(peak_db),
        rms_dbfs: round1(rms_db),
        crest_db: round1((peak_db - rms_db).max(0.0)),
        clipped_samples: clipped,
        near_ceiling_samples: near_ceil,
        active_zero_glitches: glitches,
    }
}

/// Analyze stereo L/R output tap (peaks across max(|L|, |R|), RMS across both channels).
pub fn analyze_stage_stereo(l: &[f32], r: &[f32]) -> StageMetrics {
    let n = l.len().min(r.len());
    if n == 0 {
        return analyze_stage_mono(&[]);
    }
    let mut mono_max = Vec::with_capacity(n);
    let mut sum_sq = 0.0_f64;
    for i in 0..n {
        let lv = l[i];
        let rv = r[i];
        sum_sq += 0.5 * ((lv as f64) * (lv as f64) + (rv as f64) * (rv as f64));
        mono_max.push(if lv.abs() >= rv.abs() { lv } else { rv });
    }
    let mut m = analyze_stage_mono(&mono_max);
    let rms = (sum_sq / n as f64).sqrt() as f32;
    let rms_db = lin_to_dbfs(rms);
    m.rms_dbfs = round1(rms_db);
    m.crest_db = round1((m.peak_dbfs - m.rms_dbfs).max(0.0));
    m
}

/// In-place iterative radix-2 Cooley-Tukey FFT (`n` must be a power of two).
pub fn fft_radix2(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    debug_assert!(n.is_power_of_two() && im.len() == n);

    // Bit-reversal permutation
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

    // Butterfly stages
    let mut len = 2usize;
    while len <= n {
        let half = len >> 1;
        let ang = -2.0 * PI / len as f32;
        let wlen_re = ang.cos();
        let wlen_im = ang.sin();
        let mut i = 0usize;
        while i < n {
            let mut w_re = 1.0_f32;
            let mut w_im = 0.0_f32;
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
}

/// Compute Hann-windowed Welch PSD across active frames (`RMS > -55 dBFS`) into 8 guitar bands.
/// Band energies are reported in dB relative to full-band active energy (`0 dB` = 100% of signal energy),
/// making tonal balance directly comparable across presets and output levels!
pub fn analyze_spectrum(samples: &[f32], sample_rate: u32) -> SpectralProfile {
    const N: usize = 2048;
    const HOP: usize = 1024;
    let sr = sample_rate.max(8000) as f32;

    if samples.len() < N {
        return SpectralProfile {
            active_frames: 0,
            sub_60_120_db: -90.0,
            chug_120_250_db: -90.0,
            low_mid_250_500_db: -90.0,
            mid_500_1200_db: -90.0,
            upper_mid_1200_2800_db: -90.0,
            pres_2800_6000_db: -90.0,
            fizz_6000_12000_db: -90.0,
            air_12000_20000_db: -90.0,
            spectral_centroid_hz: 0.0,
            fizz_ratio_db: -40.0,
            mud_ratio_db: 0.0,
        };
    }

    let win: Vec<f32> = (0..N)
        .map(|i| 0.5 * (1.0 - (2.0 * PI * i as f32 / N as f32).cos()))
        .collect();
    let mut psd = vec![0.0_f64; N / 2 + 1];
    let mut re = vec![0.0_f32; N];
    let mut im = vec![0.0_f32; N];
    let mut active_frames = 0usize;

    let mut pos = 0usize;
    while pos + N <= samples.len() {
        let frame = &samples[pos..pos + N];
        let mut sq = 0.0_f64;
        for &s in frame {
            sq += (s as f64) * (s as f64);
        }
        let rms = (sq / N as f64).sqrt();
        // Skip silent pauses so gaps between riffs don't skew tonal balance
        if rms > 0.0018 {
            for i in 0..N {
                re[i] = frame[i] * win[i];
                im[i] = 0.0;
            }
            fft_radix2(&mut re, &mut im);
            for k in 0..=N / 2 {
                let p = (re[k] as f64) * (re[k] as f64) + (im[k] as f64) * (im[k] as f64);
                psd[k] += p;
            }
            active_frames += 1;
        }
        pos += HOP;
    }

    if active_frames == 0 {
        return SpectralProfile {
            active_frames: 0,
            sub_60_120_db: -90.0,
            chug_120_250_db: -90.0,
            low_mid_250_500_db: -90.0,
            mid_500_1200_db: -90.0,
            upper_mid_1200_2800_db: -90.0,
            pres_2800_6000_db: -90.0,
            fizz_6000_12000_db: -90.0,
            air_12000_20000_db: -90.0,
            spectral_centroid_hz: 0.0,
            fizz_ratio_db: -40.0,
            mud_ratio_db: 0.0,
        };
    }

    let bin_hz = sr / N as f32;
    let band_energy = |lo_hz: f32, hi_hz: f32| -> f64 {
        let b0 = ((lo_hz / bin_hz).floor() as usize).clamp(1, N / 2);
        let b1 = ((hi_hz / bin_hz).ceil() as usize).clamp(b0, N / 2);
        psd[b0..=b1].iter().sum()
    };

    let total_e = band_energy(40.0, (sr * 0.49).min(20_000.0)).max(1e-20);
    let rel_db = |lo: f32, hi: f32| -> f32 {
        let e = band_energy(lo, hi);
        if e <= 1e-24 {
            -90.0
        } else {
            round1((10.0 * (e / total_e).log10() as f32).max(-90.0))
        }
    };

    let sub = rel_db(60.0, 120.0);
    let chug = rel_db(120.0, 250.0);
    let low_mid = rel_db(250.0, 500.0);
    let mid = rel_db(500.0, 1200.0);
    let upper_mid = rel_db(1200.0, 2800.0);
    let pres = rel_db(2800.0, 6000.0);
    let fizz = rel_db(6000.0, 12000.0);
    let air = rel_db(12000.0, 20000.0);

    // Spectral centroid across 60 Hz..16 kHz
    let mut num = 0.0_f64;
    let mut den = 0.0_f64;
    let c0 = ((60.0 / bin_hz).floor() as usize).clamp(1, N / 2);
    let c1 = (((sr * 0.49).min(16_000.0) / bin_hz).ceil() as usize).clamp(c0, N / 2);
    for (k, &p) in psd.iter().enumerate().take(c1 + 1).skip(c0) {
        let mag = p.sqrt();
        num += (k as f64 * bin_hz as f64) * mag;
        den += mag;
    }
    let centroid = if den > 1e-12 {
        (num / den).round() as f32
    } else {
        0.0
    };

    let core_mid_pres = (mid + upper_mid + pres) / 3.0;
    let fizz_ratio = round1(fizz - core_mid_pres);
    let mud_ratio = round1(chug - upper_mid);

    SpectralProfile {
        active_frames,
        sub_60_120_db: sub,
        chug_120_250_db: chug,
        low_mid_250_500_db: low_mid,
        mid_500_1200_db: mid,
        upper_mid_1200_2800_db: upper_mid,
        pres_2800_6000_db: pres,
        fizz_6000_12000_db: fizz,
        air_12000_20000_db: air,
        spectral_centroid_hz: centroid,
        fizz_ratio_db: fizz_ratio,
        mud_ratio_db: mud_ratio,
    }
}

/// Generate actionable engineering hints from captured stage levels & spectral balance.
pub fn build_diagnostic_hints(
    stages: &CaptureStages,
    spectra: &CaptureSpectra,
    peak_lim_gr_db: f32,
    params: &RackParams,
) -> Vec<String> {
    let mut hints = Vec::new();
    let effective_di_peak = stages.raw_di.peak_dbfs + params.input_db;

    if stages.raw_di.peak_dbfs > -1.0 {
        hints.push(format!(
            "Raw hardware DI clipped ({:.1} dBFS): lower interface preamp or enable pad.",
            stages.raw_di.peak_dbfs
        ));
    } else if effective_di_peak > -6.0 {
        hints.push(format!(
            "Effective DI into amp is hot ({:.1} dBFS > -6.0): trim input_db by ~{:.1} dB.",
            effective_di_peak,
            effective_di_peak - (-9.0)
        ));
    } else if effective_di_peak > -50.0 && effective_di_peak < -16.0 {
        hints.push(format!(
            "Effective DI into amp is soft ({:.1} dBFS < -16.0): raise input_db for tighter attack & sustain.",
            effective_di_peak
        ));
    } else if effective_di_peak <= -50.0 {
        hints.push("No significant DI signal detected during capture.".to_string());
    }

    if peak_lim_gr_db > 0.5 {
        hints.push(format!(
            "Output safety limiter engaged (-{:.1} dB GR): lower output_db / bus trim to preserve transient punch.",
            peak_lim_gr_db
        ));
    }
    if stages.final_out.clipped_samples > 0 {
        hints.push(format!(
            "{} clipped samples detected on final output.",
            stages.final_out.clipped_samples
        ));
    }
    if stages.final_out.active_zero_glitches > 0 {
        hints.push(format!(
            "{} active zero-gap audio dropouts detected! Check buffer size / USB cable.",
            stages.final_out.active_zero_glitches
        ));
    }

    if (params.channel == "acoustic" || params.channel == "clean")
        && !params.comp_enabled
        && stages.raw_di.crest_db > 10.0
        && stages.pre_cab.crest_db > 0.0
    {
        let crest_drop = stages.raw_di.crest_db - stages.pre_cab.crest_db;
        if crest_drop > 7.5 {
            hints.push(format!(
                "Pre-cab dynamics collapsed on {} channel (crest {:.1} -> {:.1} dB, -{:.1} dB): possible internal preamp/power-stage clipping; try lowering input_db or gain.",
                params.channel, stages.raw_di.crest_db, stages.pre_cab.crest_db, crest_drop
            ));
        }
    }

    if spectra.final_out.active_frames > 0 && params.channel != "acoustic" && params.channel != "clean" {
        if spectra.final_out.fizz_ratio_db > -13.0 {
            hints.push(format!(
                "6–12 kHz fizz band is elevated (fizz_ratio {:+.1} dB): try lowering treble/presence, cutting 6600 Hz on Mark EQ, or switching to Shadow Dark cab.",
                spectra.final_out.fizz_ratio_db
            ));
        }
        if spectra.final_out.mud_ratio_db > 9.0 {
            hints.push(format!(
                "120–250 Hz chug band dominates upper-mids (mud_ratio {:+.1} dB): raise tight_hz or chug_tamer, or cut 240 Hz.",
                spectra.final_out.mud_ratio_db
            ));
        }
    }

    if hints.is_empty() {
        hints.push("All stages clean: 0 dropouts, 0 clips, balanced spectrum & headroom.".to_string());
    }
    hints
}

fn write_mono_wav_24(path: &Path, samples: &[f32], sr: u32) -> Result<(), String> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: sr,
        bits_per_sample: 24,
        sample_format: hound::SampleFormat::Int,
    };
    let mut w = hound::WavWriter::create(path, spec).map_err(|e| format!("{}: {e}", path.display()))?;
    let scale = 8_388_607.0_f32;
    for &s in samples {
        w.write_sample((s.clamp(-1.0, 1.0) * scale).round() as i32)
            .map_err(|e| e.to_string())?;
    }
    w.finalize().map_err(|e| e.to_string())
}

fn write_stereo_wav_24(path: &Path, l: &[f32], r: &[f32], sr: u32) -> Result<(), String> {
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: sr,
        bits_per_sample: 24,
        sample_format: hound::SampleFormat::Int,
    };
    let mut w = hound::WavWriter::create(path, spec).map_err(|e| format!("{}: {e}", path.display()))?;
    let scale = 8_388_607.0_f32;
    let n = l.len().min(r.len());
    for i in 0..n {
        w.write_sample((l[i].clamp(-1.0, 1.0) * scale).round() as i32)
            .map_err(|e| e.to_string())?;
        w.write_sample((r[i].clamp(-1.0, 1.0) * scale).round() as i32)
            .map_err(|e| e.to_string())?;
    }
    w.finalize().map_err(|e| e.to_string())
}

fn load_mono_wav(path: &Path) -> Result<(Vec<f32>, u32), String> {
    let mut reader = hound::WavReader::open(path)
        .map_err(|e| format!("Failed opening WAV '{}': {e}", path.display()))?;
    let spec = reader.spec();
    let ch = spec.channels.max(1) as usize;
    let raw: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => reader.samples::<f32>().filter_map(Result::ok).collect(),
        hound::SampleFormat::Int => {
            let max = (1_i64 << (spec.bits_per_sample.saturating_sub(1))) as f32;
            reader
                .samples::<i32>()
                .filter_map(Result::ok)
                .map(|s| s as f32 / max)
                .collect()
        }
    };
    let frames = raw.len() / ch;
    let mono = (0..frames).map(|i| raw[i * ch]).collect();
    Ok((mono, spec.sample_rate))
}

/// Write 4 sample-aligned 24-bit WAV taps + `snapshot.json` and return a complete `CaptureReport`.
#[allow(clippy::too_many_arguments)]
pub fn write_and_analyze_4tap(
    kind: &str,
    frames: &[[f32; 5]],
    sr: u32,
    save_dir: &Path,
    latest_dir: &Path,
    params: &RackParams,
    telemetry: Option<TelemetrySnapshot>,
    peak_limiter_gr_db: f32,
    peak_chug_gr_db: f32,
) -> Result<CaptureReport, String> {
    std::fs::create_dir_all(save_dir).map_err(|e| format!("mkdir {}: {e}", save_dir.display()))?;
    std::fs::create_dir_all(latest_dir)
        .map_err(|e| format!("mkdir {}: {e}", latest_dir.display()))?;

    let n = frames.len();
    let mut raw_di = Vec::with_capacity(n);
    let mut pre_cab = Vec::with_capacity(n);
    let mut post_cab = Vec::with_capacity(n);
    let mut out_l = Vec::with_capacity(n);
    let mut out_r = Vec::with_capacity(n);
    let mut out_mono = Vec::with_capacity(n);

    for &[di, pre, post, ol, or_] in frames {
        raw_di.push(di);
        pre_cab.push(pre);
        post_cab.push(post);
        out_l.push(ol);
        out_r.push(or_);
        out_mono.push(0.5 * (ol + or_));
    }

    let p_di = save_dir.join("01_raw_di.wav");
    let p_pre = save_dir.join("02_pre_cab.wav");
    let p_post = save_dir.join("03_post_cab.wav");
    let p_out = save_dir.join("04_final_out.wav");
    let p_snap = save_dir.join("snapshot.json");

    write_mono_wav_24(&p_di, &raw_di, sr)?;
    write_mono_wav_24(&p_pre, &pre_cab, sr)?;
    write_mono_wav_24(&p_post, &post_cab, sr)?;
    write_stereo_wav_24(&p_out, &out_l, &out_r, sr)?;

    // Mirror to `latest_dir` (e.g. `/tmp/obsidian_capture_latest/` or `/tmp/obsidian_render_latest/`)
    if save_dir != latest_dir {
        let _ = std::fs::copy(&p_di, latest_dir.join("01_raw_di.wav"));
        let _ = std::fs::copy(&p_pre, latest_dir.join("02_pre_cab.wav"));
        let _ = std::fs::copy(&p_post, latest_dir.join("03_post_cab.wav"));
        let _ = std::fs::copy(&p_out, latest_dir.join("04_final_out.wav"));
    }

    let stages = CaptureStages {
        raw_di: analyze_stage_mono(&raw_di),
        pre_cab: analyze_stage_mono(&pre_cab),
        post_cab: analyze_stage_mono(&post_cab),
        final_out: analyze_stage_stereo(&out_l, &out_r),
    };
    let spectra = CaptureSpectra {
        raw_di: analyze_spectrum(&raw_di, sr),
        pre_cab: analyze_spectrum(&pre_cab, sr),
        post_cab: analyze_spectrum(&post_cab, sr),
        final_out: analyze_spectrum(&out_mono, sr),
    };
    let hints = build_diagnostic_hints(&stages, &spectra, peak_limiter_gr_db, params);

    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    let report = CaptureReport {
        ok: true,
        kind: kind.to_string(),
        timestamp_unix: ts,
        sample_rate: sr,
        frames: n,
        duration_s: round1(n as f32 / sr.max(1) as f32),
        peak_limiter_gr_db: round1(peak_limiter_gr_db),
        peak_chug_gr_db: round1(peak_chug_gr_db),
        files: CaptureFiles {
            folder: save_dir.to_string_lossy().to_string(),
            latest_dir: latest_dir.to_string_lossy().to_string(),
            raw_di_wav: p_di.to_string_lossy().to_string(),
            pre_cab_wav: p_pre.to_string_lossy().to_string(),
            post_cab_wav: p_post.to_string_lossy().to_string(),
            final_out_wav: p_out.to_string_lossy().to_string(),
            snapshot_json: p_snap.to_string_lossy().to_string(),
        },
        stages,
        spectra,
        hints,
        params: params.clone(),
        telemetry,
    };

    if let Ok(json) = serde_json::to_string_pretty(&report) {
        let _ = std::fs::write(&p_snap, &json);
        if save_dir != latest_dir {
            let _ = std::fs::write(latest_dir.join("snapshot.json"), &json);
        }
    }

    Ok(report)
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct OfflineRenderRequest {
    /// `"captured_di"` (default), `"demo"`, or an absolute path to a mono/stereo `.wav` DI file.
    #[serde(default)]
    pub source: Option<String>,
    /// Optional output directory suffix under `/tmp/obsidian_render_<label>/` (default: `"latest"`).
    #[serde(default)]
    pub label: Option<String>,
    /// Optional partial `RackParams` JSON overrides to test without touching live audio.
    #[serde(default)]
    pub patch: Option<serde_json::Value>,
    /// Optional channel switch with curated defaults applied before `patch`.
    #[serde(default)]
    pub channel_with_defaults: Option<String>,
    /// Optional factory preset ID applied before `patch`.
    #[serde(default)]
    pub factory_preset: Option<String>,
}

/// Offline instant re-amp renderer: processes a captured DI (or WAV file / demo riff) through
/// a fresh `RackDspProcessor` with optional parameter overrides, never interrupting live audio!
pub fn render_offline_reamp(
    shared: &RackShared,
    req: &OfflineRenderRequest,
) -> Result<CaptureReport, String> {
    let base_sr = shared
        .telemetry
        .sample_rate
        .load(Ordering::Relaxed)
        .max(8000.0)
        .round() as u32;

    // 1. Resolve source mono DI samples & sample rate
    let src_spec = req.source.as_deref().unwrap_or("captured_di").trim();
    let (di_samples, sr) = if src_spec.eq_ignore_ascii_case("demo") {
        (build_demo_riff(base_sr as f32), base_sr)
    } else if src_spec.eq_ignore_ascii_case("captured_di") || src_spec.is_empty() {
        let buf = shared
            .captured_di
            .read()
            .map(|g| g.as_ref().clone())
            .unwrap_or_default();
        if buf.is_empty() {
            return Err("No captured DI in memory yet — run POST /api/capture first (or pass source:\"demo\" or a .wav path).".to_string());
        }
        (buf, base_sr)
    } else {
        load_mono_wav(Path::new(src_spec))?
    };

    // 2. Build candidate RackParams starting from current live rack state + requested overrides
    let mut cand = shared.params.read().map(|p| p.clone()).unwrap_or_default();
    cand.demo_loop = false;
    cand.reamp_captured_di = false;
    cand.tuner_enabled = false;

    if let Some(ref fid) = req.factory_preset {
        let preset = crate::preset::ObsidianPreset::factory_preset(fid)
            .ok_or_else(|| format!("Unknown factory_preset '{fid}'"))?;
        cand.tone = preset;
    }
    if let Some(ref ch) = req.channel_with_defaults {
        cand.apply_channel_defaults(ch);
    }
    if let Some(ref patch_val) = req.patch
        && let Ok(mut cur_val) = serde_json::to_value(&cand)
    {
        if let (Some(dst), Some(src)) = (cur_val.as_object_mut(), patch_val.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
        cand = serde_json::from_value::<RackParams>(cur_val)
            .map_err(|e| format!("Invalid patch fields: {e}"))?;
    }
    cand.demo_loop = false;
    cand.reamp_captured_di = false;
    cand.tuner_enabled = false;
    cand.clamp_all();

    // 3. Build matching cab IRs (Cab A + optional Cab B, auto phase-aligned if enabled)
    let ir = if let Some(ref p) = cand.custom_ir_path {
        load_wav_ir(Path::new(p), sr as f64)
            .map(|l| l.samples)
            .unwrap_or_else(|_| synthesize_builtin_ir(cand.builtin_cab_enum(), sr as f64))
    } else {
        synthesize_builtin_ir(cand.builtin_cab_enum(), sr as f64)
    };
    let raw_ir_b = if let Some(ref p) = cand.custom_ir_b_path {
        load_wav_ir(Path::new(p), sr as f64)
            .map(|l| l.samples)
            .unwrap_or_else(|_| synthesize_builtin_ir(cand.builtin_cab_b_enum(), sr as f64))
    } else {
        synthesize_builtin_ir(cand.builtin_cab_b_enum(), sr as f64)
    };
    let ir_b = if cand.cab_auto_align {
        align_ir_to_reference(&ir, &raw_ir_b)
    } else {
        raw_ir_b
    };

    // 4. Process offline using an isolated RackShared & RackDspProcessor so live audio is untouched
    let scratch_dir = std::env::temp_dir().join("obsidian7_offline_scratch");
    let (iso_shared, _rx, _rec) = RackShared::new_in_dir(scratch_dir);
    let mut dsp = RackDspProcessor::new(sr as f32, &ir);
    dsp.set_ir_b_realtime(&ir_b);

    let total = di_samples.len();
    if let Ok(mut b) = iso_shared.capture_buf.lock() {
        b.clear();
        b.reserve_exact(total);
    }
    iso_shared.capture_remaining.store(total, Ordering::Release);

    let block = 256usize;
    let mut out_blk = vec![0.0_f32; block * 4];
    let mut peak_lim_gr = 0.0_f32;
    let mut peak_chug_gr = 0.0_f32;

    let mut pos = 0usize;
    while pos < total {
        let end = (pos + block).min(total);
        let len = end - pos;
        dsp.process_block(
            &di_samples[pos..end],
            &mut out_blk[..len * 4],
            4,
            &cand,
            &iso_shared,
        );
        peak_lim_gr = peak_lim_gr.max(iso_shared.telemetry.limiter_gr_db.load(Ordering::Relaxed));
        peak_chug_gr = peak_chug_gr.max(iso_shared.telemetry.chug_gr_db.load(Ordering::Relaxed));
        pos = end;
    }

    let captured_frames: Vec<[f32; 5]> = iso_shared
        .capture_buf
        .lock()
        .map(|mut b| std::mem::take(&mut *b))
        .unwrap_or_default();

    let safe_label: String = req
        .label
        .as_deref()
        .unwrap_or("latest")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let safe_label = if safe_label.is_empty() {
        "latest".to_string()
    } else {
        safe_label
    };
    let tmp = std::env::temp_dir();
    let save_dir = tmp.join(format!("obsidian_render_{safe_label}"));
    let latest_dir = tmp.join("obsidian_render_latest");

    write_and_analyze_4tap(
        "offline_render",
        &captured_frames,
        sr,
        &save_dir,
        &latest_dir,
        &cand,
        None,
        peak_lim_gr,
        peak_chug_gr,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spectral_analyzer_identifies_tone_frequency_band_accurately() {
        let sr = 48_000u32;
        // Pure 180 Hz chug sine -> should peak strongly in chug_120_250_db
        let low: Vec<f32> = (0..sr as usize)
            .map(|i| 0.5 * (2.0 * PI * 180.0 * i as f32 / sr as f32).sin())
            .collect();
        let sp_low = analyze_spectrum(&low, sr);
        assert!(sp_low.active_frames > 10);
        assert!(sp_low.chug_120_250_db > -1.0, "expected 180 Hz energy in chug band, got {:?}", sp_low);
        assert!(sp_low.fizz_6000_12000_db < -40.0);

        // Pure 8000 Hz fizz sine -> should peak strongly in fizz_6000_12000_db
        let hi: Vec<f32> = (0..sr as usize)
            .map(|i| 0.5 * (2.0 * PI * 8000.0 * i as f32 / sr as f32).sin())
            .collect();
        let sp_hi = analyze_spectrum(&hi, sr);
        assert!(sp_hi.fizz_6000_12000_db > -1.0, "expected 8 kHz energy in fizz band, got {:?}", sp_hi);
        assert!(sp_hi.spectral_centroid_hz > 7500.0 && sp_hi.spectral_centroid_hz < 8500.0);
    }

    #[test]
    fn glitch_detector_catches_mid_signal_zero_dropouts() {
        let mut sig: Vec<f32> = (0..4096).map(|i| 0.3 * (i as f32 * 0.1).sin()).collect();
        let clean = analyze_stage_mono(&sig);
        assert_eq!(clean.active_zero_glitches, 0);

        // Inject two 64-sample buffer-underrun zero gaps
        sig[1000..1064].fill(0.0);
        sig[2500..2564].fill(0.0);
        let glitched = analyze_stage_mono(&sig);
        assert_eq!(glitched.active_zero_glitches, 2);
    }

    #[test]
    fn offline_reamp_renders_4_taps_and_spectral_report() {
        let (shared, _rx, _rec) = RackShared::new();
        let req = OfflineRenderRequest {
            source: Some("demo".to_string()),
            label: Some("unit_test".to_string()),
            patch: Some(serde_json::json!({ "channel": "rhythm", "gain": 0.65 })),
            channel_with_defaults: None,
            factory_preset: None,
        };
        let rep = render_offline_reamp(&shared, &req).expect("offline render should succeed");
        assert!(rep.ok);
        assert!(rep.frames > 40_000);
        assert!(rep.stages.final_out.peak_dbfs > -30.0 && rep.stages.final_out.peak_dbfs <= -0.4);
        assert_eq!(rep.stages.final_out.active_zero_glitches, 0);
        assert!(Path::new(&rep.files.raw_di_wav).exists());
        assert!(Path::new(&rep.files.pre_cab_wav).exists());
        assert!(Path::new(&rep.files.post_cab_wav).exists());
        assert!(Path::new(&rep.files.final_out_wav).exists());
        assert!(Path::new(&rep.files.snapshot_json).exists());
        let _ = std::fs::remove_dir_all(&rep.files.folder);
    }

    #[test]
    fn diagnostic_hints_flag_clean_or_acoustic_pre_cab_crest_collapse() {
        let mut p = RackParams::default();
        p.apply_channel_defaults("acoustic");
        p.input_db = -4.0;
        p.comp_enabled = false;

        let empty_sp = CaptureSpectra {
            raw_di: SpectralProfile::default(),
            pre_cab: SpectralProfile::default(),
            post_cab: SpectralProfile::default(),
            final_out: SpectralProfile::default(),
        };

        // Broken clipping profile: 18.0 dB DI crest collapsed to 9.8 dB pre-cab (-8.2 dB drop)
        let clipped_stages = CaptureStages {
            raw_di: StageMetrics { peak_dbfs: -5.9, rms_dbfs: -23.9, crest_db: 18.0, ..Default::default() },
            pre_cab: StageMetrics { peak_dbfs: 4.2, rms_dbfs: -5.6, crest_db: 9.8, ..Default::default() },
            post_cab: StageMetrics { peak_dbfs: -5.0, rms_dbfs: -17.4, crest_db: 12.4, ..Default::default() },
            final_out: StageMetrics { peak_dbfs: -4.4, rms_dbfs: -17.6, crest_db: 13.2, ..Default::default() },
        };
        let warn_hints = build_diagnostic_hints(&clipped_stages, &empty_sp, 0.0, &p);
        assert!(
            warn_hints.iter().any(|h| h.contains("Pre-cab dynamics collapsed")),
            "Expected pre-cab crest collapse warning, got: {warn_hints:?}"
        );

        // Healthy fixed profile: 18.0 dB DI crest -> 12.7 dB pre-cab (-5.3 dB optical leveling)
        let healthy_stages = CaptureStages {
            pre_cab: StageMetrics { peak_dbfs: 7.4, rms_dbfs: -5.3, crest_db: 12.7, ..Default::default() },
            ..clipped_stages
        };
        let ok_hints = build_diagnostic_hints(&healthy_stages, &empty_sp, 0.0, &p);
        assert!(
            ok_hints.iter().all(|h| !h.contains("Pre-cab dynamics collapsed")),
            "Did not expect crest collapse warning on healthy acoustic capture: {ok_hints:?}"
        );
    }
}
