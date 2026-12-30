//! Offline DI renderer and spectral analyzer for Obsidian-7.
//!
//! Renders single or double-tracked L/R DI `.wav` files through the exact
//! Obsidian-7 DSP chain and prints band-by-band spectral diagnostics.

use obsidian_7::dsp::amp::{AmpChannel, AmpControl, BoostMode, DualAmpVoice, MetalAmp};
use obsidian_7::dsp::cab::{BuiltinCab, CabConvolver, synthesize_builtin_ir};
use obsidian_7::dsp::chorus::StereoChorus;
use obsidian_7::dsp::delay::DuckingStereoDelay;
use obsidian_7::dsp::doubler::StereoDoubler;
use obsidian_7::dsp::gate::NoiseGate;
use obsidian_7::dsp::mark_eq::MarkGraphicEq;
use obsidian_7::dsp::reverb::StudioReverb;
use obsidian_7::dsp::sneap_eq::PostCabPolish;
use obsidian_7::dsp::svf::{SvfMode, TptSvf};
use obsidian_7::dsp::wah::InductorWah;
use std::path::Path;

fn load_wav_mono(path: &Path) -> Result<(Vec<f32>, u32), String> {
    let mut reader = hound::WavReader::open(path)
        .map_err(|e| format!("Could not open input WAV '{}': {e}", path.display()))?;
    let spec = reader.spec();
    let ch = spec.channels.max(1) as usize;
    let raw: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => reader.samples::<f32>().filter_map(Result::ok).collect(),
        hound::SampleFormat::Int => {
            let max = ((1_i64 << (spec.bits_per_sample.saturating_sub(1).min(31))) as f32).max(1.0);
            reader
                .samples::<i32>()
                .filter_map(Result::ok)
                .map(|s| s as f32 / max)
                .collect()
        }
    };
    let frames = raw.len() / ch;
    let mut mono = Vec::with_capacity(frames);
    for i in 0..frames {
        let mut sum = 0.0;
        for c in 0..ch {
            sum += raw[i * ch + c];
        }
        mono.push(sum / ch as f32);
    }
    Ok((mono, spec.sample_rate.max(8_000)))
}

fn require_wav_mono(path: &Path) -> (Vec<f32>, u32) {
    match load_wav_mono(path) {
        Ok(v) => v,
        Err(err) => {
            eprintln!("Error: {err}");
            eprintln!("Usage:");
            eprintln!(
                "  Place double-tracked DI WAVs ('71 Record.wav', '73 Record.wav', '131 Record-1.wav', '133 Record.wav')"
            );
            eprintln!(
                "  in ./samples/ or set OBSIDIAN_SAMPLE_DIR=/path/to/your/di_dir (and optionally OBSIDIAN_RENDERS_DIR)."
            );
            std::process::exit(1);
        }
    }
}

fn save_wav_stereo(path: &Path, left: &[f32], right: &[f32], sr: u32) {
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: sr,
        bits_per_sample: 24,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(path, spec).expect("create wav");
    let n = left.len().min(right.len());
    let scale = ((1_i32 << 23) - 1) as f32;
    for i in 0..n {
        let l = (left[i].clamp(-0.999, 0.999) * scale) as i32;
        let r = (right[i].clamp(-0.999, 0.999) * scale) as i32;
        writer.write_sample(l).unwrap();
        writer.write_sample(r).unwrap();
    }
    writer.finalize().unwrap();
}

fn db(x: f32) -> f32 {
    20.0 * x.max(1e-7).log10()
}

fn analyze(label: &str, samples: &[f32], sr: u32) {
    let peak = samples.iter().map(|s| s.abs()).fold(0.0_f32, f32::max);
    let rms = (samples.iter().map(|s| s * s).sum::<f32>() / samples.len().max(1) as f32).sqrt();
    let crest = db(peak) - db(rms);

    // Measure 7 spectral bands using bandpass SVFs
    let bands: &[(&str, f64, f64)] = &[
        ("Sub <75Hz", 50.0, 0.9),
        ("Low 110Hz", 110.0, 1.2),
        ("Chug 190Hz", 190.0, 1.4),
        ("Box 350Hz", 350.0, 1.4),
        ("Mid 900Hz", 900.0, 1.2),
        ("Bite 2.4kHz", 2400.0, 1.2),
        ("Top 5kHz", 5000.0, 1.4),
        ("Fizz 8.5kHz", 8500.0, 1.2),
    ];

    println!("=== {label} ===");
    println!(
        "  Peak: {:+.1} dBFS | RMS: {:+.1} dBFS | Crest: {:.1} dB",
        db(peak),
        db(rms),
        crest
    );
    print!("  Bands (rel to RMS): ");
    for &(name, freq, q) in bands {
        let mut bp = TptSvf::new(sr as f64, SvfMode::BandPass, freq, q, 0.0);
        let mut sum = 0.0_f64;
        for &s in samples {
            let y = bp.process(s) as f64;
            sum += y * y;
        }
        let b_rms = (sum / samples.len().max(1) as f64).sqrt() as f32;
        print!("{name}={:+.1}dB  ", db(b_rms) - db(rms));
    }
    println!();
}

#[allow(clippy::too_many_arguments)]
fn process_mono(
    di: &[f32],
    sr: u32,
    input_db: f32,
    gate_thresh_db: f32,
    ctrl: AmpControl,
    cab_preset: BuiltinCab,
    chug_tamer: f32,
    room_thump: bool,
    output_db: f32,
) -> Vec<f32> {
    let mut gate = NoiseGate::new(sr as f32);
    let mut amp = MetalAmp::new(sr as f64);
    let mut cab = CabConvolver::new();
    let ir = synthesize_builtin_ir(cab_preset, sr as f64);
    cab.prepare(512, &ir);
    let mut polish = PostCabPolish::new(sr as f32);

    let in_gain = 10.0_f32.powf(input_db / 20.0);
    let out_gain = 10.0_f32.powf(output_db / 20.0);

    let mut out = Vec::with_capacity(di.len());
    for &s in di {
        let dry = s * in_gain;
        let (gated, _) = gate.process(dry, gate_thresh_db, 50.0);
        out.push(amp.process(gated, &ctrl));
    }
    cab.process_block_in_place(&mut out);
    for s in &mut out {
        let (y, _) = polish.process(*s, chug_tamer, true, room_thump);
        *s = (y * out_gain).clamp(-1.0, 1.0);
    }
    out
}

fn main() {
    let sample_dir_str =
        std::env::var("OBSIDIAN_SAMPLE_DIR").unwrap_or_else(|_| "samples".to_string());
    let sample_dir = Path::new(&sample_dir_str);

    let (di_71, sr_71) = require_wav_mono(&sample_dir.join("71 Record.wav"));
    let (di_73, _) = require_wav_mono(&sample_dir.join("73 Record.wav"));
    let (di_131, sr_131) = require_wav_mono(&sample_dir.join("131 Record-1.wav"));
    let (di_133, _) = require_wav_mono(&sample_dir.join("133 Record.wav"));

    println!("Loaded 71/73 @ {sr_71} Hz ({} samples)", di_71.len());
    println!("Loaded 131/133 @ {sr_131} Hz ({} samples)", di_131.len());
    analyze("DRY DI 71", &di_71, sr_71);
    analyze("DRY DI 131", &di_131, sr_131);

    let rhythm_ctrl = AmpControl {
        channel: AmpChannel::Rhythm,
        gain: 0.58,
        tight_hz: 195.0,
        boost: true,
        boost_mode: BoostMode::Od808,
        bass: 0.50,
        mid: 0.50,
        treble: 0.50,
        depth: 0.50,
        presence: 0.50,
        oversample: true,
        dual_amp: false,
        dual_voice: DualAmpVoice::Grind5150,
        dual_blend: 0.35,
    };

    let l1 = process_mono(
        &di_71,
        sr_71,
        0.0,
        -56.0,
        rhythm_ctrl,
        BuiltinCab::ObsidianV30,
        0.50,
        false,
        0.0,
    );
    let r1 = process_mono(
        &di_73,
        sr_71,
        0.0,
        -56.0,
        rhythm_ctrl,
        BuiltinCab::ObsidianV30,
        0.50,
        false,
        0.0,
    );
    analyze("RENDER 71/73 RHYTHM (Mix Cut)", &l1, sr_71);
    let renders_dir_str =
        std::env::var("OBSIDIAN_RENDERS_DIR").unwrap_or_else(|_| "renders".to_string());
    let renders_dir = Path::new(&renders_dir_str);
    let _ = std::fs::create_dir_all(renders_dir);
    save_wav_stereo(&renders_dir.join("render_71_73_rhythm_mix_cut.wav"), &l1, &r1, sr_71);

    let l2 = process_mono(
        &di_131,
        sr_131,
        0.0,
        -56.0,
        rhythm_ctrl,
        BuiltinCab::ObsidianV30,
        0.50,
        false,
        0.0,
    );
    let r2 = process_mono(
        &di_133,
        sr_131,
        0.0,
        -56.0,
        rhythm_ctrl,
        BuiltinCab::ObsidianV30,
        0.50,
        false,
        0.0,
    );
    analyze("RENDER 131/133 RHYTHM (Mix Cut)", &l2, sr_131);
    save_wav_stereo(&renders_dir.join("render_131_133_rhythm_mix_cut.wav"), &l2, &r2, sr_131);

    // ROOM THUMP (Live 4x12 chest punch) on 131/133!
    let l2_rt = process_mono(
        &di_131,
        sr_131,
        0.0,
        -56.0,
        rhythm_ctrl,
        BuiltinCab::ObsidianV30,
        0.50,
        true,
        0.0,
    );
    let r2_rt = process_mono(
        &di_133,
        sr_131,
        0.0,
        -56.0,
        rhythm_ctrl,
        BuiltinCab::ObsidianV30,
        0.50,
        true,
        0.0,
    );
    analyze("RENDER 131/133 RHYTHM (Room Thump)", &l2_rt, sr_131);
    save_wav_stereo(
        &renders_dir.join("render_131_133_rhythm_room_thump.wav"),
        &l2_rt,
        &r2_rt,
        sr_131,
    );

    // 1. Single-guitar LIVE DOUBLER + ROOM THUMP test on 131 (ultimate live jamming combo!)
    let mut doubler = StereoDoubler::new(sr_131 as f32);
    let mut dbl_l = Vec::with_capacity(l2_rt.len());
    let mut dbl_r = Vec::with_capacity(l2_rt.len());
    for &s in &l2_rt {
        let (dl, dr) = doubler.process(s, s, true, 15.0);
        dbl_l.push(dl);
        dbl_r.push(dr);
    }
    analyze("RENDER 131 LIVE DOUBLER + ROOM THUMP", &dbl_l, sr_131);
    save_wav_stereo(
        &renders_dir.join("render_131_live_doubler_room_thump.wav"),
        &dbl_l,
        &dbl_r,
        sr_131,
    );

    // 2. LEAD channel defaults + Ducking Stereo Tape Delay on 71 (with tail padding)
    let lead_ctrl = AmpControl {
        channel: AmpChannel::Lead,
        gain: 0.66,
        tight_hz: 160.0,
        boost: true,
        bass: 0.48,
        mid: 0.61,
        treble: 0.51,
        depth: 0.50,
        presence: 0.54,
        ..AmpControl::default()
    };
    let mut di_71_tail = di_71.clone();
    di_71_tail.resize(di_71.len() + sr_71 as usize * 2, 0.0);
    let lead_mono = process_mono(
        &di_71_tail,
        sr_71,
        0.0,
        -54.0,
        lead_ctrl,
        BuiltinCab::ShadowDark,
        0.30,
        false,
        0.0,
    );
    let mut delay = DuckingStereoDelay::new(sr_71 as f32);
    let mut lead_l = Vec::with_capacity(lead_mono.len());
    let mut lead_r = Vec::with_capacity(lead_mono.len());
    for &s in &lead_mono {
        let ((yl, yr), _) = delay.process(s, s, true, 380.0, 0.40, 0.32, 0.70);
        lead_l.push(yl);
        lead_r.push(yr);
    }
    analyze("RENDER 71 LEAD + DUCKING DELAY", &lead_l, sr_71);
    save_wav_stereo(
        &renders_dir.join("render_71_lead_ducking_delay.wav"),
        &lead_l,
        &lead_r,
        sr_71,
    );

    // 3. CLEAN channel defaults + Analog Chorus + Dark Tape Delay on 71 (volume-match check!)
    let clean_ctrl = AmpControl {
        channel: AmpChannel::Clean,
        gain: 0.38,
        tight_hz: 95.0,
        boost: false,
        bass: 0.50,
        mid: 0.50,
        treble: 0.50,
        depth: 0.50,
        presence: 0.50,
        ..AmpControl::default()
    };
    let clean_mono = process_mono(
        &di_71_tail,
        sr_71,
        0.0,
        -66.0,
        clean_ctrl,
        BuiltinCab::GlassOpen,
        0.15,
        false,
        0.0,
    );
    let mut chorus = StereoChorus::new(sr_71 as f32);
    delay.reset();
    let mut cln_l = Vec::with_capacity(clean_mono.len());
    let mut cln_r = Vec::with_capacity(clean_mono.len());
    for &s in &clean_mono {
        let (cl, cr) = chorus.process(s, s, true, 0.65, 0.55, 0.42);
        let ((yl, yr), _) = delay.process(cl, cr, true, 420.0, 0.42, 0.28, 0.45);
        cln_l.push(yl);
        cln_r.push(yr);
    }
    analyze("RENDER 71 CLEAN + CHORUS + DELAY", &cln_l, sr_71);
    save_wav_stereo(
        &renders_dir.join("render_71_clean_chorus_delay.wav"),
        &cln_l,
        &cln_r,
        sr_71,
    );

    // 4. Test real external CLEAN stems (Sample2 & Sample7) + LEAD stem (Sample4)
    let dry_dir_str = std::env::var("OBSIDIAN_DRY_DIR")
        .unwrap_or_else(|_| "test_samples/DryGuitarSamples/Samples".to_string());
    let dry_dir = Path::new(&dry_dir_str);
    if dry_dir.exists() {
        for (fname, out_name) in [
            ("Sample2.wav", "render_clean_chorus_sample2.wav"),
            ("Sample7.wav", "render_clean_chorus_sample7.wav"),
        ] {
            let (mut di_c, sr_c) = require_wav_mono(&dry_dir.join(fname));
            analyze(&format!("DRY CLEAN {fname}"), &di_c, sr_c);
            di_c.resize(di_c.len() + sr_c as usize * 2, 0.0);
            let mono_c = process_mono(
                &di_c,
                sr_c,
                0.0,
                -66.0,
                clean_ctrl,
                BuiltinCab::GlassOpen,
                0.15,
                false,
                0.0,
            );
            let mut ch = StereoChorus::new(sr_c as f32);
            let mut d = DuckingStereoDelay::new(sr_c as f32);
            let mut rev = StudioReverb::new(sr_c as f32);
            let mut l = Vec::with_capacity(mono_c.len());
            let mut r = Vec::with_capacity(mono_c.len());
            for &s in &mono_c {
                let (cl, cr) = ch.process(s, s, true, 0.65, 0.55, 0.42);
                let ((tl, tr), _) = d.process(cl, cr, true, 420.0, 0.42, 0.28, 0.45);
                let (yl, yr) = rev.process(tl, tr, true, 0.68, 4800.0, 0.24, 0.0);
                l.push(yl);
                r.push(yr);
            }
            analyze(&format!("RENDER CLEAN + CHORUS + REVERB {fname}"), &l, sr_c);
            save_wav_stereo(&renders_dir.join(out_name), &l, &r, sr_c);
        }

        // Test ACOUSTIC SIMULATOR channel (Dreadnought Body IR + Subtle Chorus + Hall Reverb) on Sample2 & Sample7!
        let acoustic_ctrl = AmpControl {
            channel: AmpChannel::Acoustic,
            gain: 0.55,
            tight_hz: 85.0,
            boost: false,
            bass: 0.44,
            mid: 0.38,
            treble: 0.52,
            depth: 0.36,
            presence: 0.50,
            ..AmpControl::default()
        };
        for (fname, out_name) in [
            ("Sample2.wav", "render_acoustic_sample2.wav"),
            ("Sample7.wav", "render_acoustic_sample7.wav"),
        ] {
            let (mut di_a, sr_a) = require_wav_mono(&dry_dir.join(fname));
            di_a.resize(di_a.len() + sr_a as usize * 2, 0.0);
            let mono_a = process_mono(
                &di_a,
                sr_a,
                0.0,
                -68.0,
                acoustic_ctrl,
                BuiltinCab::AcousticDread,
                0.10,
                false,
                0.0,
            );
            let mut ch = StereoChorus::new(sr_a as f32);
            let mut rev = StudioReverb::new(sr_a as f32);
            let mut l = Vec::with_capacity(mono_a.len());
            let mut r = Vec::with_capacity(mono_a.len());
            for &s in &mono_a {
                let (cl, cr) = ch.process(s, s, true, 0.50, 0.35, 0.24);
                let (yl, yr) = rev.process(cl, cr, true, 0.66, 5200.0, 0.28, 0.0);
                l.push(yl);
                r.push(yr);
            }
            analyze(&format!("RENDER ACOUSTIC SIM {fname}"), &l, sr_a);
            save_wav_stereo(&renders_dir.join(out_name), &l, &r, sr_a);
        }

        // Real Lead solo lick (Sample4.wav) through LEAD + Auto-Wah Sweep + Ducking Delay + Reverb!
        let (mut di_l, sr_l) = require_wav_mono(&dry_dir.join("Sample4.wav"));
        analyze("DRY LEAD Sample4.wav", &di_l, sr_l);
        di_l.resize(di_l.len() + sr_l as usize * 2, 0.0);
        let mono_l = process_mono(
            &di_l,
            sr_l,
            0.0,
            -54.0,
            lead_ctrl,
            BuiltinCab::ShadowDark,
            0.30,
            false,
            0.0,
        );
        let mut d = DuckingStereoDelay::new(sr_l as f32);
        let mut rev = StudioReverb::new(sr_l as f32);
        let mut l = Vec::with_capacity(mono_l.len());
        let mut r = Vec::with_capacity(mono_l.len());
        for &s in &mono_l {
            let ((tl, tr), _) = d.process(s, s, true, 380.0, 0.40, 0.32, 0.70);
            let (yl, yr) = rev.process(tl, tr, true, 0.58, 3600.0, 0.18, 0.0);
            l.push(yl);
            r.push(yr);
        }
        analyze("RENDER LEAD Sample4.wav (+Reverb)", &l, sr_l);
        save_wav_stereo(&renders_dir.join("render_lead_sample4.wav"), &l, &r, sr_l);

        // Showcase render: 131/133 Rhythm with Mark V V-Scoop + Dual Amp (5150 Grind)
        let dual_ctrl = AmpControl {
            dual_amp: true,
            dual_voice: DualAmpVoice::Grind5150,
            dual_blend: 0.35,
            boost_mode: BoostMode::Grind33,
            ..rhythm_ctrl
        };
        let render_showcase = |di: &[f32], sr: u32| -> Vec<f32> {
            let mut gate = NoiseGate::new(sr as f32);
            let mut wah = InductorWah::new(sr as f32);
            let mut amp = MetalAmp::new(sr as f64);
            let mut geq = MarkGraphicEq::new(sr as f64);
            let mut cab = CabConvolver::new();
            let ir = synthesize_builtin_ir(BuiltinCab::ObsidianV30, sr as f64);
            cab.prepare(512, &ir);
            let mut polish = PostCabPolish::new(sr as f32);
            let mut out = Vec::with_capacity(di.len());
            for &s in di {
                let (g, _) = gate.process(s, -56.0, 50.0);
                let (w, _) = wah.process(g, false, false, 0.0, 0.5);
                let a = amp.process(w, &dual_ctrl);
                out.push(geq.process(a, true, [2.5, -1.0, -4.5, 3.0, 1.5]));
            }
            cab.process_block_in_place(&mut out);
            for s in &mut out {
                *s = polish.process(*s, 0.50, true, true).0.clamp(-1.0, 1.0);
            }
            out
        };
        let sh_l = render_showcase(&di_131, sr_131);
        let sh_r = render_showcase(&di_133, sr_131);
        analyze("RENDER 131/133 MARK V + DUAL AMP", &sh_l, sr_131);
        save_wav_stereo(
            &renders_dir.join("render_131_133_markv_dual.wav"),
            &sh_l,
            &sh_r,
            sr_131,
        );
    }
}
