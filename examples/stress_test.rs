//! Automated 9-part DSP & Real-Time Stress Test Suite for Obsidian-7.
//! Exercises the real `RackDspProcessor` + `RackShared` + MIDI/IR hot-swap pipeline.
//!
//! Run with:
//!   cargo run --release --offline --features rack --example stress_test

use obsidian_7::dsp::cab::{BuiltinCab, synthesize_builtin_ir};
use obsidian_7::rack::engine::RackDspProcessor;
use obsidian_7::rack::state::{RackParams, RackShared};
use std::f32::consts::PI;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

const SR: f32 = 48_000.0;
static RIG_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct TestRig {
    shared: std::sync::Arc<RackShared>,
    dsp: RackDspProcessor,
    ir_rx: rtrb::Consumer<obsidian_7::dsp::cab::IrSwapPacket>,
    ir_rec: rtrb::Producer<obsidian_7::dsp::cab::IrSwapPacket>,
    _temp_dir: TempDirGuard,
}

fn rms_db(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return -120.0;
    }
    let mean_sq = samples.iter().map(|&x| (x as f64) * (x as f64)).sum::<f64>() / samples.len() as f64;
    if mean_sq <= 1e-12 {
        -120.0
    } else {
        (10.0 * mean_sq.log10()) as f32
    }
}

fn peak_abs(samples: &[f32]) -> f32 {
    samples.iter().fold(0.0_f32, |m, &x| m.max(x.abs()))
}

fn max_delta(samples: &[f32]) -> f32 {
    samples
        .windows(2)
        .fold(0.0_f32, |m, w| m.max((w[1] - w[0]).abs()))
}

/// Realistic synthetic 7-string DI guitar note/chord with harmonics.
fn gen_guitar_di(len: usize, freqs: &[f32], amp: f32, start_sample: usize) -> Vec<f32> {
    (0..len)
        .map(|i| {
            let t = (start_sample + i) as f32 / SR;
            let mut s = 0.0_f32;
            for &f in freqs {
                s += 0.55 * (2.0 * PI * f * t).sin()
                    + 0.25 * (2.0 * PI * f * 2.0 * t + 0.3).sin()
                    + 0.13 * (2.0 * PI * f * 3.0 * t + 0.7).sin()
                    + 0.07 * (2.0 * PI * f * 4.0 * t + 1.1).sin();
            }
            (s / (freqs.len().max(1) as f32)) * amp
        })
        .collect()
}

fn new_test_rig() -> TestRig {
    let seq = RIG_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "obsidian7_stress_{}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        seq
    ));
    let guard = TempDirGuard(dir.clone());
    let (shared, ir_rx, ir_rec) = RackShared::new_in_dir(dir);
    let ir_a = shared.build_initial_ir(SR as f64);
    let ir_b = shared.build_initial_ir_b(SR as f64);
    let mut dsp = RackDspProcessor::new(SR, &ir_a);
    dsp.set_ir_b_realtime(&ir_b);
    TestRig {
        shared,
        dsp,
        ir_rx,
        ir_rec,
        _temp_dir: guard,
    }
}

fn run_blocks(
    dsp: &mut RackDspProcessor,
    shared: &RackShared,
    ir_rx: &mut rtrb::Consumer<obsidian_7::dsp::cab::IrSwapPacket>,
    ir_rec: &mut rtrb::Producer<obsidian_7::dsp::cab::IrSwapPacket>,
    input: &[f32],
    block: usize,
    params: &RackParams,
) -> (Vec<f32>, Vec<f32>, usize) {
    let mut out_l = Vec::with_capacity(input.len());
    let mut out_r = Vec::with_capacity(input.len());
    let mut out_buf = vec![0.0_f32; block * 4];
    let mut non_finite = 0usize;

    for chunk in input.chunks(block) {
        while let Ok(pkt) = ir_rx.pop() {
            dsp.apply_ir_packet(&pkt);
            let _ = ir_rec.push(pkt);
        }
        let n = chunk.len();
        out_buf.resize(n * 4, 0.0);
        dsp.process_block(chunk, &mut out_buf, 4, params, shared);
        for i in 0..n {
            let l = out_buf[i * 4];
            let r = out_buf[i * 4 + 1];
            let il = out_buf[i * 4 + 2];
            let ir = out_buf[i * 4 + 3];
            if !l.is_finite() || !r.is_finite() || !il.is_finite() || !ir.is_finite() {
                non_finite += 1;
            }
            out_l.push(l);
            out_r.push(r);
        }
    }
    (out_l, out_r, non_finite)
}

fn main() {
    println!("==================================================================");
    println!("  OBSIDIAN-7 AUTOMATED 9-PART DSP & REAL-TIME STRESS SUITE");
    println!("==================================================================\n");

    // ── TEST 1: Channel Switching Click/Pop & Gain-Staging Audit ──
    {
        println!("[1/9] CHANNEL SWITCHING (CLICKS/POPS, TRAILS & GAIN STAGING)");
        let TestRig {
            shared,
            mut dsp,
            mut ir_rx,
            mut ir_rec,
            _temp_dir,
        } = new_test_rig();
        let channels = ["acoustic", "clean", "crunch", "rhythm", "lead"];
        let mut p = RackParams::default();
        p.tone.delay_enabled = true;
        p.tone.reverb_enabled = true;
        p.tone.reverb_shimmer = 0.25;
        p.tone.gate_thresh_db = -80.0; // gate off so chord rings continuously

        let mut ch_rms = Vec::new();
        let mut worst_jump = 0.0_f32;
        let mut worst_pair = String::new();
        let mut steady_max_jump = 0.0_f32;
        let mut total_nan = 0usize;
        let mut sample_cursor = 0usize;

        for &ch in &channels {
            let cab = p.apply_channel_defaults(ch);
            let ir = synthesize_builtin_ir(cab, SR as f64);
            dsp.set_ir_realtime(&ir);
            p.tone.delay_enabled = true;
            p.tone.reverb_enabled = true;
            p.tone.gate_thresh_db = -80.0;
            let di = gen_guitar_di(SR as usize, &[110.0, 164.81, 220.0, 329.63], 0.22, sample_cursor);
            sample_cursor += di.len();
            let (l, _, nf) = run_blocks(&mut dsp, &shared, &mut ir_rx, &mut ir_rec, &di, 128, &p);
            total_nan += nf;
            let tail = &l[l.len() / 2..];
            ch_rms.push((ch, rms_db(tail), peak_abs(tail)));
            steady_max_jump = steady_max_jump.max(max_delta(tail));
        }

        // Now test all 20 directed channel switches mid-ringing chord!
        for &from in &channels {
            for &to in &channels {
                if from == to {
                    continue;
                }
                let cab = p.apply_channel_defaults(from);
                dsp.set_ir_realtime(&synthesize_builtin_ir(cab, SR as f64));
                p.tone.delay_enabled = true;
                p.tone.reverb_enabled = true;
                p.tone.gate_thresh_db = -80.0;
                let di_pre = gen_guitar_di(12_000, &[82.41, 123.47, 164.81], 0.22, sample_cursor);
                sample_cursor += di_pre.len();
                let (pre_l, _, nf1) = run_blocks(&mut dsp, &shared, &mut ir_rx, &mut ir_rec, &di_pre, 128, &p);
                total_nan += nf1;

                // Switch channel (including its default cab!)
                let cab = p.apply_channel_defaults(to);
                dsp.set_ir_realtime(&synthesize_builtin_ir(cab, SR as f64));
                p.tone.delay_enabled = true;
                p.tone.reverb_enabled = true;
                p.tone.gate_thresh_db = -80.0;
                let di_post = gen_guitar_di(4_096, &[82.41, 123.47, 164.81], 0.22, sample_cursor);
                sample_cursor += di_post.len();
                let (post_l, _, nf2) = run_blocks(&mut dsp, &shared, &mut ir_rx, &mut ir_rec, &di_post, 128, &p);
                total_nan += nf2;

                // Measure discontinuity right across boundary + first 512 samples
                let mut seam = Vec::with_capacity(520);
                seam.extend_from_slice(&pre_l[pre_l.len() - 8..]);
                seam.extend_from_slice(&post_l[..512]);
                let jump = max_delta(&seam);
                if jump > worst_jump {
                    worst_jump = jump;
                    worst_pair = format!("{from} -> {to}");
                }
            }
        }

        for (ch, r, pk) in &ch_rms {
            println!("  {ch:<9} RMS: {r:6.1} dBFS | Peak: {pk:.3}");
        }
        let min_r = ch_rms.iter().map(|x| x.1).fold(f32::INFINITY, f32::min);
        let max_r = ch_rms.iter().map(|x| x.1).fold(f32::NEG_INFINITY, f32::max);
        println!(
            "  Loudness spread across 5 channels: {:.1} dB | Steady max |Δx|: {:.3} | Worst switch |Δx|: {:.3} ({}) | NaNs: {}\n",
            max_r - min_r,
            steady_max_jump,
            worst_jump,
            worst_pair,
            total_nan
        );
        assert_eq!(total_nan, 0, "[1/9] Channel switching produced non-finite samples");
        assert!(
            worst_jump < 0.25,
            "[1/9] Channel switch produced excessive click/pop: |Δx| = {worst_jump:.3} ({worst_pair})"
        );
    }

    // ── TEST 2: High-Fret Bend Aliasing Stress (4x OS ON vs OFF) ──
    {
        println!("[2/9] HIGH-FRET BEND ALIASING STRESS (15th-22nd fret, 4x OS ON vs OFF)");
        // Pure 1174.66 Hz (D6, 22nd fret B-string) through Lead high-gain; measure non-harmonic energy
        let f0 = 1174.66_f64;
        let len = 48_000usize;
        let di: Vec<f32> = (0..len)
            .map(|i| 0.30 * (2.0 * std::f64::consts::PI * f0 * i as f64 / SR as f64).sin() as f32)
            .collect();

        for (lbl, os4x) in [("Lead 4x OS ON ", true), ("Lead 4x OS OFF", false)] {
            let TestRig {
                shared,
                mut dsp,
                mut ir_rx,
                mut ir_rec,
                _temp_dir,
            } = new_test_rig();
            let mut p = RackParams::default();
            p.apply_channel_defaults("lead");
            p.tone.oversample_4x = os4x;
            p.tone.gain = 0.85;
            p.tone.gate_thresh_db = -80.0;
            p.tone.delay_enabled = false;
            p.tone.reverb_enabled = false;
            let (l, _, nf) = run_blocks(&mut dsp, &shared, &mut ir_rx, &mut ir_rec, &di, 128, &p);
            // Simple DFT on steady 8192-sample window: compare energy at harmonics k*f0 vs non-harmonic bins
            let n = 8192usize;
            let seg = &l[len - n..len];
            let mut harm_e = 0.0_f64;
            let mut alias_e = 0.0_f64;
            let bin_hz = SR as f64 / n as f64;
            for k in 10..(n / 2) {
                let mut re = 0.0_f64;
                let mut im = 0.0_f64;
                for (i, &x) in seg.iter().enumerate() {
                    let w = 0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / n as f64).cos();
                    let ang = 2.0 * std::f64::consts::PI * (k as f64) * (i as f64) / (n as f64);
                    re += (x as f64) * w * ang.cos();
                    im -= (x as f64) * w * ang.sin();
                }
                let mag2 = re * re + im * im;
                let hz = k as f64 * bin_hz;
                // Check if within ±35 Hz of an integer multiple of f0
                let ratio = hz / f0;
                let dist_hz = (ratio - ratio.round()).abs() * f0;
                if ratio >= 0.5 && dist_hz <= 35.0 {
                    harm_e += mag2;
                } else if hz > 200.0 && hz < 18_000.0 {
                    alias_e += mag2;
                }
            }
            let alias_db = 10.0 * ((alias_e + 1e-18) / (harm_e + 1e-18)).log10();
            println!(
                "  {lbl}: Non-harmonic aliasing = {alias_db:6.1} dBc | RMS = {:5.1} dBFS | NaNs: {nf}",
                rms_db(seg)
            );
            assert_eq!(nf, 0, "[2/9] Aliasing test ({lbl}) produced non-finite samples");
            if os4x {
                assert!(
                    alias_db < -45.0,
                    "[2/9] Lead 4x OS aliasing floor regressed: {alias_db:.1} dBc"
                );
            }
        }
        println!();
    }

    // ── TEST 3: Rapid Parameter Sweep & Zipper/Stability Torture ──
    {
        println!("[3/9] RAPID PARAMETER SWEEP & STABILITY TORTURE");
        let TestRig {
            shared,
            mut dsp,
            _temp_dir,
            ..
        } = new_test_rig();
        let mut p = RackParams::default();
        p.apply_channel_defaults("rhythm");
        p.tone.wah_enabled = true;
        p.tone.wah_auto_engage = false;
        p.tone.mark_eq_enabled = true;
        p.tone.dual_cab_enabled = true;
        p.tone.delay_enabled = true;
        p.tone.reverb_enabled = true;
        p.tone.gate_thresh_db = -80.0;

        let block = 64usize;
        let blocks = 1500usize; // ~2 seconds of insane simultaneous sweeping
        let mut out_l = Vec::with_capacity(block * blocks);
        let mut out_buf = vec![0.0_f32; block * 4];
        let mut non_finite = 0usize;
        let mut max_pk = 0.0_f32;

        for b in 0..blocks {
            let phase = b as f32 / blocks as f32;
            let lfo = 0.5 + 0.5 * (2.0 * PI * phase * 11.0).sin();
            p.tone.gain = 0.1 + 0.9 * lfo;
            p.tone.wah_pos = 0.5 + 0.5 * (2.0 * PI * phase * 17.0).sin();
            p.swell_pedal = 0.2 + 0.8 * (0.5 + 0.5 * (2.0 * PI * phase * 7.0).cos());
            p.tone.delay_time_ms = 60.0 + 890.0 * lfo;
            p.tone.cab_blend = lfo;
            p.tone.cab_spread = 1.0 - lfo;
            p.tone.mark_eq_80 = (lfo - 0.5) * 24.0;
            p.tone.mark_eq_750 = (0.5 - lfo) * 24.0;
            p.tone.mark_eq_2200 = (lfo - 0.5) * 24.0;

            let di = gen_guitar_di(block, &[73.42, 110.0, 146.83], 0.28, b * block);
            dsp.process_block(&di, &mut out_buf, 4, &p, &shared);
            for i in 0..block {
                let l = out_buf[i * 4];
                let r = out_buf[i * 4 + 1];
                if !l.is_finite() || !r.is_finite() {
                    non_finite += 1;
                }
                max_pk = max_pk.max(l.abs()).max(r.abs());
                out_l.push(l);
            }
        }
        let dc_offset = (out_l.iter().map(|&x| x as f64).sum::<f64>() / out_l.len() as f64).abs();
        println!(
            "  Peak: {max_pk:.3} (safety ceiling <= 1.0) | DC offset: {dc_offset:.5} | Max |Δx|: {:.3} | NaNs: {non_finite}\n",
            max_delta(&out_l)
        );
        assert_eq!(non_finite, 0, "[3/9] Parameter sweep produced non-finite samples");
        assert!(max_pk <= 1.0, "[3/9] Parameter sweep exceeded safety ceiling: {max_pk:.3}");
        assert!(dc_offset < 0.02, "[3/9] Parameter sweep developed DC offset: {dc_offset:.5}");
    }

    // ── TEST 4: Dual-Cab A/B + Live Doubler Mono-Collapse Phase Check ──
    {
        println!("[4/9] DUAL-CAB A/B + LIVE DOUBLER MONO-COLLAPSE PHASE CHECK");
        let di = gen_guitar_di(48_000, &[61.74, 92.5, 123.47, 185.0], 0.25, 0);
        let configs = [
            ("Single Cab A (mono)", false, true, 0.0_f32, false),
            ("Dual Cab A+B (mono, align ON )", true, true, 0.0, false),
            ("Dual Cab A+B (mono, align OFF)", true, false, 0.0, false),
            ("Dual Cab A+B (100% pan, align ON )", true, true, 1.0, false),
            ("Dual Cab A+B (100% pan, align OFF)", true, false, 1.0, false),
            ("Single Cab + Live Doubler ON", false, true, 0.0, true),
            ("Dual Cab (100% pan) + Doubler ON ", true, true, 1.0, true),
        ];
        for (name, dual_cab, align, spread, doubler) in configs {
            let TestRig {
                shared,
                mut dsp,
                mut ir_rx,
                mut ir_rec,
                _temp_dir,
            } = new_test_rig();
            let mut p = RackParams::default();
            p.apply_channel_defaults("rhythm");
            p.tone.gate_thresh_db = -80.0;
            p.tone.delay_enabled = false;
            p.tone.reverb_enabled = false;
            p.tone.dual_cab_enabled = dual_cab;
            p.tone.cab_auto_align = align;
            p.tone.cab_blend = 0.5;
            p.tone.cab_spread = spread;
            p.tone.doubler_enabled = doubler;
            if dual_cab {
                let mut guard = shared.params.write().unwrap();
                *guard = p.clone();
                drop(guard);
                shared.load_builtin_cab(BuiltinCab::ObsidianV30);
                shared.load_builtin_cab_b(BuiltinCab::GreenbackVintage);
                shared.realign_cab_b();
            }
            let (l, r, nf) = run_blocks(&mut dsp, &shared, &mut ir_rx, &mut ir_rec, &di, 128, &p);
            let sl = &l[16_000..];
            let sr_s = &r[16_000..];
            let stereo_rms = 0.5 * (rms_db(sl) + rms_db(sr_s));
            let mono: Vec<f32> = sl.iter().zip(sr_s.iter()).map(|(&a, &b)| 0.5 * (a + b)).collect();
            let mono_rms = rms_db(&mono);
            let loss_db = stereo_rms - mono_rms;
            // Correlation r(L, R)
            let num: f64 = sl.iter().zip(sr_s.iter()).map(|(&a, &b)| a as f64 * b as f64).sum();
            let den = (sl.iter().map(|&a| (a as f64).powi(2)).sum::<f64>()
                * sr_s.iter().map(|&b| (b as f64).powi(2)).sum::<f64>())
            .sqrt()
            .max(1e-12);
            let corr = num / den;
            println!(
                "  {name:<35} Stereo: {stereo_rms:5.1} dB | Mono: {mono_rms:5.1} dB | Loss: {loss_db:+4.1} dB | Corr: {corr:+.2} | NaNs: {nf}"
            );
            assert_eq!(nf, 0, "[4/9] {name} produced non-finite samples");
        }
        println!();
    }

    // ── TEST 5: Drop-A Staccato Chugs — Noise Gate Chatter & 170 Hz Chug Tamer ──
    {
        println!("[5/9] DROP-A STACCATO CHUGS (GATE CHATTER, ATTACK & CHUG TAMER)");
        let TestRig {
            shared,
            mut dsp,
            _temp_dir,
            ..
        } = new_test_rig();
        let mut p = RackParams::default();
        p.apply_channel_defaults("rhythm");
        p.tone.delay_enabled = false;
        p.tone.reverb_enabled = false;
        p.tone.chug_tamer = 0.65;

        // Build 4 palm-muted hits (120 ms hit + 200 ms silence with -68 dBFS pickup hum) + 600 ms open chord
        let mut di = Vec::new();
        for hit in 0..4 {
            let hit_len = (0.12 * SR) as usize;
            for i in 0..hit_len {
                let t = i as f32 / SR;
                let env = (-t * 18.0).exp();
                let pick = if i < 240 { 0.45 * (1.0 - i as f32 / 240.0) * (2.0 * PI * 1800.0 * t).sin() } else { 0.0 };
                let s = (0.55 * (2.0 * PI * 55.0 * t).sin()
                    + 0.35 * (2.0 * PI * 110.0 * t).sin()
                    + 0.25 * (2.0 * PI * 165.0 * t).sin())
                    * env
                    * 0.40
                    + pick;
                di.push(s);
            }
            let gap_len = (0.20 * SR) as usize;
            for i in 0..gap_len {
                let t = (hit * 10000 + i) as f32 / SR;
                // -68 dBFS single-coil/humbucker noise floor
                di.push(0.0004 * (2.0 * PI * 60.0 * t).sin());
            }
        }
        // Open chord (600 ms)
        let open_start = di.len();
        di.extend(gen_guitar_di((0.60 * SR) as usize, &[55.0, 110.0, 165.0, 220.0, 329.63], 0.26, 0));

        // Process block-by-block and track peak chug GR during mutes vs open chord
        let mut out_l = Vec::with_capacity(di.len());
        let mut out_buf = vec![0.0_f32; 128 * 4];
        let mut max_chug_mute = 0.0_f32;
        let mut open_chug_end = 0.0_f32;
        for (bi, chunk) in di.chunks(128).enumerate() {
            let n = chunk.len();
            out_buf.resize(n * 4, 0.0);
            dsp.process_block(chunk, &mut out_buf, 4, &p, &shared);
            let gr = shared.telemetry_snapshot().chug_gr_db;
            if bi * 128 < open_start {
                max_chug_mute = max_chug_mute.max(gr);
            } else {
                open_chug_end = gr;
            }
            for i in 0..n {
                out_l.push(out_buf[i * 4]);
            }
        }

        // Measure silent gap RMS (last 100 ms of gap #2) & first hit attack RMS (first 25 ms)
        let hit_stride = ((0.12 + 0.20) * SR) as usize;
        let gap2_start = hit_stride + (0.22 * SR) as usize;
        let gap2_end = hit_stride + (0.31 * SR) as usize;
        let gap_rms = rms_db(&out_l[gap2_start..gap2_end]);
        let hit1_rms = rms_db(&out_l[0..(0.025 * SR) as usize]);
        let open_rms = rms_db(&out_l[open_start + 4800..]);
        println!(
            "  Hit1 attack (25 ms): {hit1_rms:5.1} dBFS | Silent gap floor: {gap_rms:6.1} dBFS | Open chord: {open_rms:5.1} dBFS"
        );
        println!(
            "  Chug Tamer GR: peak during palm mutes = -{max_chug_mute:.2} dB | settled on open chord = -{open_chug_end:.2} dB\n"
        );
        assert!(
            out_l.iter().all(|s| s.is_finite()),
            "[5/9] Drop-A chug test produced non-finite samples"
        );
        assert!(
            peak_abs(&out_l) <= 1.0,
            "[5/9] Drop-A chug test exceeded safety ceiling"
        );
    }

    // ── TEST 6: Diatonic Harmonizer Double-Stop / Bend Torture ──
    {
        println!("[6/9] DIATONIC HARMONIZER TORTURE (SINGLE -> BEND -> POWER CHORD -> SINGLE)");
        let TestRig {
            shared,
            mut dsp,
            mut ir_rx,
            mut ir_rec,
            _temp_dir,
        } = new_test_rig();
        let mut p = RackParams::default();
        p.apply_channel_defaults("lead");
        p.tone.harm_enabled = true;
        p.tone.harm_key = 4; // E
        p.tone.harm_scale = "nat_min".to_string();
        p.tone.harm_interval = "third_up".to_string();
        p.tone.harm_mix = 0.5;
        p.tone.gate_thresh_db = -80.0;
        p.tone.delay_enabled = false;
        p.tone.reverb_enabled = false;

        // 0.5s E4 (329.63 Hz, MIDI 64, +3 st in E Nat Min)
        let s1 = gen_guitar_di(24_000, &[329.63], 0.25, 0);
        // 0.5s whole-step bend E4 -> F#4 with 5 Hz vibrato
        let s2: Vec<f32> = (0..24_000)
            .map(|i| {
                let t = i as f32 / SR;
                let f = 329.63 + 40.36 * (t / 0.5).min(1.0) + 6.0 * (2.0 * PI * 5.5 * t).sin();
                0.25 * (2.0 * PI * f * t).sin()
            })
            .collect();
        // 0.5s dissonant power chord + tritone (E3 + B3 + Bb3)
        let s3 = gen_guitar_di(24_000, &[164.81, 246.94, 233.08], 0.28, 0);
        // 0.5s return to clean G4 (392.0 Hz, MIDI 67, +4 st in E Nat Min -> B4!)
        let s4 = gen_guitar_di(24_000, &[392.0], 0.25, 0);

        let (l1, _, nf1) = run_blocks(&mut dsp, &shared, &mut ir_rx, &mut ir_rec, &s1, 128, &p);
        let t1 = shared.telemetry_snapshot();
        let (l2, _, nf2) = run_blocks(&mut dsp, &shared, &mut ir_rx, &mut ir_rec, &s2, 128, &p);
        let (l3, _, nf3) = run_blocks(&mut dsp, &shared, &mut ir_rx, &mut ir_rec, &s3, 128, &p);
        let (l4, _, nf4) = run_blocks(&mut dsp, &shared, &mut ir_rx, &mut ir_rec, &s4, 128, &p);
        let t4 = shared.telemetry_snapshot();

        println!(
            "  E4 lock: MIDI {} (exp 64), shift {:+.1} st (exp +3.0) | Post-chord G4 recovery: MIDI {} (exp 67), shift {:+.1} st (exp +4.0)",
            t1.harm_detected_midi, t1.harm_shift_st, t4.harm_detected_midi, t4.harm_shift_st
        );
        println!(
            "  Peaks: single={:.3}, bend={:.3}, tritone-chord={:.3}, recover={:.3} | NaNs: {}\n",
            peak_abs(&l1),
            peak_abs(&l2),
            peak_abs(&l3),
            peak_abs(&l4),
            nf1 + nf2 + nf3 + nf4
        );
        assert_eq!(nf1 + nf2 + nf3 + nf4, 0, "[6/9] Harmonizer torture produced non-finite samples");
        assert_eq!(t1.harm_detected_midi, 64, "[6/9] Harmonizer failed E4 lock");
        assert_eq!(t4.harm_detected_midi, 67, "[6/9] Harmonizer failed G4 recovery after chord");
    }

    // ── TEST 7: Chromatic Tuner Extreme Range (49 Hz Drop G -> 1318.5 Hz E6) & Mute ──
    {
        println!("[7/9] CHROMATIC TUNER EXTREME RANGE & MUTE-TO-TUNE SILENCE");
        let TestRig {
            shared,
            mut dsp,
            mut ir_rx,
            mut ir_rec,
            _temp_dir,
        } = new_test_rig();
        let mut p = RackParams::default();
        p.apply_channel_defaults("rhythm");
        p.tuner_enabled = true;
        p.tuner_mute = true;

        let notes = [
            ("G1 (Drop G)", 49.00_f32, 31),
            ("A1 (Drop A)", 55.00_f32, 33),
            ("B1 (7-str )", 61.74_f32, 35),
            ("E2 (Std E )", 82.41_f32, 40),
            ("E4 (Open E)", 329.63_f32, 64),
            ("E6 (22nd f)", 1318.51_f32, 88),
        ];
        let mut max_muted_ramp = 0.0_f32;
        let mut max_muted_settled = 0.0_f32;
        for (idx, (lbl, hz, exp_midi)) in notes.iter().enumerate() {
            let di = gen_guitar_di(24_000, &[*hz], 0.25, 0);
            let (l, r, _) = run_blocks(&mut dsp, &shared, &mut ir_rx, &mut ir_rec, &di, 128, &p);
            if idx == 0 {
                // First 60 ms (2880 samples) is the smooth 10 ms anti-click mute ramp-down
                max_muted_ramp = peak_abs(&l[..2880]).max(peak_abs(&r[..2880]));
                max_muted_settled = max_muted_settled
                    .max(peak_abs(&l[2880..]))
                    .max(peak_abs(&r[2880..]));
            } else {
                max_muted_settled = max_muted_settled.max(peak_abs(&l)).max(peak_abs(&r));
            }
            let t = shared.telemetry_snapshot();
            let err_c = if t.tuner_freq_hz > 0.0 {
                1200.0 * (t.tuner_freq_hz / *hz).log2()
            } else {
                999.0
            };
            println!(
                "  {lbl:<12} ({hz:7.2} Hz) -> detected {:7.2} Hz | MIDI {:>2} (exp {exp_midi}) | error {err_c:+5.2} cents",
                t.tuner_freq_hz, t.tuner_midi
            );
            assert_eq!(t.tuner_midi, *exp_midi, "[7/9] Tuner MIDI mismatch for {lbl}");
            assert!(err_c.abs() < 5.0, "[7/9] Tuner pitch error too high for {lbl}: {err_c:+.2} cents");
        }
        // Test unmute transition click
        p.tuner_enabled = false;
        let di_unmute = gen_guitar_di(2048, &[110.0], 0.25, 0);
        let (l_un, _, nf_un) = run_blocks(&mut dsp, &shared, &mut ir_rx, &mut ir_rec, &di_unmute, 128, &p);
        println!(
            "  Mute ramp-down peak (0-60ms): {max_muted_ramp:.4} | Settled muted leak (>60ms): {max_muted_settled:.6} | Unmute max |Δx|: {:.3}\n",
            max_delta(&l_un)
        );
        assert_eq!(nf_un, 0, "[7/9] Tuner unmute produced non-finite samples");
        assert!(
            max_muted_settled < 0.01,
            "[7/9] Tuner mute leak too high after 60 ms: {max_muted_settled:.6}"
        );
    }

    // ── TEST 8: Guitar Volume-Knob Roll-Back & Hard-Picked Headroom ──
    {
        println!("[8/9] VOLUME-KNOB ROLL-BACK (-36..0 dBFS) & HARD-PICKED HEADROOM");
        let levels_db = [-36.0_f32, -24.0, -12.0, -6.0, 0.0];
        for ch in ["acoustic", "clean", "crunch", "rhythm"] {
            let TestRig {
                shared,
                mut dsp,
                mut ir_rx,
                mut ir_rec,
                _temp_dir,
            } = new_test_rig();
            let mut p = RackParams::default();
            let cab = p.apply_channel_defaults(ch);
            dsp.set_ir_realtime(&synthesize_builtin_ir(cab, SR as f64));
            p.tone.delay_enabled = false;
            p.tone.reverb_enabled = false;
            let mut row = format!("  {ch:<9}");
            for &db in &levels_db {
                let amp = 10.0_f32.powf(db / 20.0);
                let di = gen_guitar_di(16_000, &[110.0, 164.81, 220.0, 277.18], amp, 0);
                let (l, _, nf) = run_blocks(&mut dsp, &shared, &mut ir_rx, &mut ir_rec, &di, 128, &p);
                assert_eq!(nf, 0, "[8/9] {ch} @ {db} dBFS produced non-finite samples");
                let r = rms_db(&l[4000..]);
                let pk = peak_abs(&l[4000..]);
                assert!(pk <= 1.0, "[8/9] {ch} @ {db} dBFS exceeded safety ceiling: {pk:.3}");
                row.push_str(&format!(" | {db:>3.0}->{r:5.1}dB(pk{pk:.2})"));
            }
            println!("{row}");
        }
        println!();
    }

    // ── TEST 9: Worst-Case Full-Stack 64-Sample @ 48 kHz Endurance + MIDI Hammering ──
    {
        println!("[9/9] WORST-CASE FULL-STACK 64-SAMPLE ENDURANCE + MIDI HAMMERING (30s audio)");
        let TestRig {
            shared,
            mut dsp,
            mut ir_rx,
            mut ir_rec,
            _temp_dir,
        } = new_test_rig();
        {
            let mut g = shared.params.write().unwrap();
            g.apply_channel_defaults("rhythm");
            g.tone.oversample_4x = true;
            g.tone.boost = true;
            g.tone.dual_amp_enabled = true;
            g.tone.mark_eq_enabled = true;
            g.tone.dual_cab_enabled = true;
            g.tone.cab_spread = 0.75;
            g.tone.chug_tamer = 0.55;
            g.tone.wah_enabled = true;
            g.tone.doubler_enabled = true;
            g.tone.harm_enabled = true;
            g.tone.phaser_enabled = true;
            g.tone.chorus_enabled = true;
            g.tone.trem_enabled = true;
            g.tone.delay_enabled = true;
            g.tone.reverb_enabled = true;
            g.tone.reverb_shimmer = 0.30;
        }
        shared.load_builtin_cab_b(BuiltinCab::GreenbackVintage);
        shared.realign_cab_b();

        let block = 64usize;
        let budget_us = (block as f64 / SR as f64) * 1e6; // 1333.3 us
        let num_blocks = (30.0 * SR as f64 / block as f64) as usize; // 22,500 blocks
        let di_block = gen_guitar_di(block, &[61.74, 123.47, 185.0], 0.25, 0);
        let mut out_buf = vec![0.0_f32; block * 4];
        let mut times_us = Vec::with_capacity(num_blocks);
        let mut non_finite = 0usize;
        let mut over_budget = 0usize;

        for b in 0..num_blocks {
            // Hammer MIDI CCs & Program Changes every 500 blocks (~0.66s)
            if b > 0 && b % 500 == 0 {
                let cc = match (b / 500) % 5 {
                    0 => [0xB0, 20, if (b / 1000) % 2 == 0 { 127 } else { 0 }], // Boost
                    1 => [0xB0, 24, if (b / 1000) % 2 == 0 { 127 } else { 0 }], // Delay
                    2 => [0xB0, 4, ((b * 37) % 127) as u8],                     // Wah sweep
                    3 => [0xB0, 64, 127],                                       // Tap tempo
                    _ => [0xC0, ((b / 500) % 4) as u8, 0],                      // Scene PC
                };
                if cc[0] == 0xC0 {
                    shared.handle_midi_message(&cc[..2]);
                } else {
                    shared.handle_midi_message(&cc);
                }
            }
            while let Ok(pkt) = ir_rx.pop() {
                dsp.apply_ir_packet(&pkt);
                let _ = ir_rec.push(pkt);
            }
            let snap = shared.params.read().unwrap().clone();
            let t0 = Instant::now();
            dsp.process_block(&di_block, &mut out_buf, 4, &snap, &shared);
            let us = t0.elapsed().as_secs_f64() * 1e6;
            times_us.push(us);
            if us > budget_us {
                over_budget += 1;
            }
            for &x in &out_buf {
                if !x.is_finite() {
                    non_finite += 1;
                }
            }
        }
        times_us.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let mean_us = times_us.iter().sum::<f64>() / times_us.len() as f64;
        let p95 = times_us[(times_us.len() as f64 * 0.95) as usize];
        let p99 = times_us[(times_us.len() as f64 * 0.99) as usize];
        let max_us = *times_us.last().unwrap();
        let telem = shared.telemetry_snapshot();
        println!(
            "  64-smp budget = {budget_us:.1} us | Mean: {mean_us:.1} us ({:.2}% core) | p95: {p95:.1} us | p99: {p99:.1} us | Max: {max_us:.1} us",
            (mean_us / budget_us) * 100.0
        );
        println!(
            "  Blocks > budget: {over_budget}/{num_blocks} | Output NaNs: {non_finite} | Internal NaN recoveries: {}",
            telem.nan_recoveries
        );
        assert_eq!(non_finite, 0, "[9/9] Endurance run produced non-finite output samples");
        assert_eq!(telem.nan_recoveries, 0, "[9/9] Endurance run triggered internal NaN recoveries");
        assert_eq!(telem.xrun_count, 0, "[9/9] Endurance run reported XRUNs");
        #[cfg(not(debug_assertions))]
        assert_eq!(
            over_budget, 0,
            "[9/9] Release endurance run exceeded 64-sample real-time budget ({over_budget}/{num_blocks} blocks)"
        );
    }
}
