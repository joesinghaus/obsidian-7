//! Real-time DSP CPU benchmark for Obsidian-7 on this machine (post-optimization).
//! Measures 128-sample @ 48 kHz buffer processing time across the full current DSP chain
//! (including Pre-Amp Compressor, Dual-Cab B, Harmonizer, Phaser, Tremolo, Doubler, Chorus,
//! Ducking Delay, and Shimmer Reverb).

use obsidian_7::dsp::amp::{AmpControl, MetalAmp};
use obsidian_7::dsp::cab::{
    BuiltinCab, CabConvolver, align_ir_to_reference, mix_dual_cab_stereo, synthesize_builtin_ir,
};
use obsidian_7::dsp::compressor::PreAmpCompressor;
use obsidian_7::dsp::chorus::ChorusMode;
use obsidian_7::dsp::fx_chain::{StereoFxChain, StereoFxParams};
use obsidian_7::dsp::reverb::ReverbMode;
use obsidian_7::dsp::gate::NoiseGate;
use obsidian_7::dsp::harmonizer::{HarmInterval, HarmScale};
use obsidian_7::dsp::mark_eq::MarkGraphicEq;
use obsidian_7::dsp::sneap_eq::PostCabPolish;
use obsidian_7::dsp::tremolo::TremMode;
use obsidian_7::dsp::wah::InductorWah;
use std::f32::consts::PI;
use std::hint::black_box;
use std::time::Instant;

fn main() {
    let sr = 48_000.0_f32;
    let block = 128usize;
    let seconds = 30.0_f64;
    let num_blocks = ((sr as f64 * seconds) as usize) / block;
    let total_samples = num_blocks * block;
    let audio_dur_sec = total_samples as f64 / sr as f64;
    let budget_us = (block as f64 / sr as f64) * 1e6;

    let input: Vec<f32> = (0..block)
        .map(|i| {
            let t = i as f32 / sr;
            0.25 * (2.0 * PI * 61.74 * t).sin() + 0.15 * (2.0 * PI * 247.0 * t).sin()
        })
        .collect();

    let ir_a = synthesize_builtin_ir(BuiltinCab::ObsidianV30, sr as f64);
    let ir_b_raw = synthesize_builtin_ir(BuiltinCab::GreenbackVintage, sr as f64);
    let ir_b = align_ir_to_reference(&ir_a, &ir_b_raw);

    let run_bench = |label: &str, channels: usize, oversample: bool, dual: bool, all_fx: bool| {
        let mut gates = [NoiseGate::new(sr), NoiseGate::new(sr)];
        let mut wahs = [InductorWah::new(sr), InductorWah::new(sr)];
        let mut comps = [PreAmpCompressor::new(sr), PreAmpCompressor::new(sr)];
        let mut amps = [MetalAmp::new(sr as f64), MetalAmp::new(sr as f64)];
        let mut geqs = [MarkGraphicEq::new(sr as f64), MarkGraphicEq::new(sr as f64)];
        let mut cabs_a = [CabConvolver::new(), CabConvolver::new()];
        let mut cabs_b = [CabConvolver::new(), CabConvolver::new()];
        for ch in 0..2 {
            cabs_a[ch].prepare(block, &ir_a);
            cabs_b[ch].prepare(block, &ir_b);
        }
        let mut eqs = [PostCabPolish::new(sr), PostCabPolish::new(sr)];
        let mut fx = StereoFxChain::new(sr);

        let ctrl = AmpControl {
            oversample,
            dual_amp: dual,
            dual_blend: 0.35,
            ..AmpControl::default()
        };
        let geq_gains = [3.5_f32, 1.0, -5.5, 3.0, 2.0];
        let fx_params = StereoFxParams {
            harm_enabled: all_fx,
            harm_key: 4,
            harm_scale: HarmScale::NaturalMinor,
            harm_interval: HarmInterval::ThirdUp,
            harm_mix: 0.45,
            harm_spread: 0.50,
            phaser_enabled: all_fx,
            phaser_rate_hz: 0.45,
            phaser_depth: 0.65,
            phaser_feedback: 0.45,
            phaser_mix: 0.50,
            trem_enabled: all_fx,
            trem_mode: TremMode::Harmonic,
            trem_rate_hz: 3.8,
            trem_depth: 0.68,
            trem_stereo: 0.50,
            doubler_enabled: all_fx,
            doubler_spread_ms: 15.0,
            chorus_enabled: all_fx,
            chorus_mode: ChorusMode::Stereo,
            chorus_rate_hz: 0.65,
            chorus_depth: 0.55,
            chorus_mix: 0.42,
            delay_enabled: all_fx,
            delay_time_ms: 380.0,
            delay_feedback: 0.40,
            delay_mix: 0.32,
            delay_duck: 0.65,
            reverb_enabled: all_fx,
            reverb_mode: ReverbMode::Hall,
            reverb_decay: 0.65,
            reverb_tone_hz: 4200.0,
            reverb_mix: 0.25,
            reverb_shimmer: if all_fx { 0.25 } else { 0.0 },
        };

        let mut bufs_a = [vec![0.0_f32; block], vec![0.0_f32; block]];
        let mut bufs_b = [vec![0.0_f32; block], vec![0.0_f32; block]];
        let mut sink = 0.0_f32;

        // Warmup
        for _ in 0..200 {
            for (i, &in_s) in input.iter().enumerate() {
                for ch in 0..channels {
                    let (g, _) = gates[ch].process(in_s, -56.0, 55.0);
                    if all_fx && ch == 0 {
                        fx.analyze_di(g);
                    }
                    let (w, _) = wahs[ch].process(g, all_fx, false, 0.55, 0.5);
                    let (c, _) = comps[ch].process(w, all_fx, 0.45, 0.70);
                    let a = amps[ch].process(c, &ctrl);
                    bufs_a[ch][i] = geqs[ch].process(a, all_fx, geq_gains);
                }
            }
            for ch in 0..channels {
                if all_fx {
                    bufs_b[ch].copy_from_slice(&bufs_a[ch]);
                    cabs_b[ch].process_block_in_place(&mut bufs_b[ch]);
                }
                cabs_a[ch].process_block_in_place(&mut bufs_a[ch]);
            }
        }

        let t0 = Instant::now();
        for _ in 0..num_blocks {
            for (i, &in_s) in input.iter().enumerate() {
                for ch in 0..channels {
                    let (g, _) = gates[ch].process(in_s, -56.0, 55.0);
                    if all_fx && ch == 0 {
                        fx.analyze_di(g);
                    }
                    let (w, _) = wahs[ch].process(g, all_fx, false, 0.55, 0.5);
                    let (c, _) = comps[ch].process(w, all_fx, 0.45, 0.70);
                    let a = amps[ch].process(c, &ctrl);
                    bufs_a[ch][i] = geqs[ch].process(a, all_fx, geq_gains);
                }
            }
            for ch in 0..channels {
                if all_fx {
                    bufs_b[ch].copy_from_slice(&bufs_a[ch]);
                    cabs_b[ch].process_block_in_place(&mut bufs_b[ch]);
                }
                cabs_a[ch].process_block_in_place(&mut bufs_a[ch]);
            }
            for i in 0..block {
                let (cab_l, cab_r) = if all_fx {
                    if channels == 2 {
                        let (l, _) = mix_dual_cab_stereo(bufs_a[0][i], bufs_b[0][i], 0.5, 0.0);
                        let (_, r) = mix_dual_cab_stereo(bufs_a[1][i], bufs_b[1][i], 0.5, 0.0);
                        (l, r)
                    } else {
                        mix_dual_cab_stereo(bufs_a[0][i], bufs_b[0][i], 0.5, 0.75)
                    }
                } else {
                    let a0 = bufs_a[0][i];
                    let a1 = if channels == 2 { bufs_a[1][i] } else { a0 };
                    (a0, a1)
                };
                let (p0, _) = eqs[0].process(cab_l, 0.50, true, true);
                let p1 = if channels == 2 || all_fx {
                    eqs[1].process(cab_r, 0.50, true, true).0
                } else {
                    p0
                };
                if all_fx {
                    let out = fx.process(p0, p1, &fx_params);
                    sink += out.left + out.right;
                } else {
                    sink += p0 + p1;
                }
            }
        }
        let elapsed = t0.elapsed().as_secs_f64();
        black_box(sink);

        let rt_pct = (elapsed / audio_dur_sec) * 100.0;
        let us_per_block = (elapsed / num_blocks as f64) * 1e6;
        let max_instances_1core = audio_dur_sec / elapsed;
        println!(
            "{label:<52} | {us_per_block:6.1} us / {budget_us:.0} us | {rt_pct:5.2}% of 1 core (~{max_instances_1core:.0}x)"
        );
    };

    println!("=== Obsidian-7 FULL-CHAIN Real-Time Benchmark (48 kHz, 128-sample block = 2667 us) ===");
    run_bench("Mono->Stereo (Rack) 4x OS, Rhythm (no FX)", 1, true, false, false);
    run_bench("Mono->Stereo (Rack) 4x OS + EVERYTHING ON", 1, true, true, true);
    run_bench("Full Stereo (DAW) 4x OS, Rhythm (no FX)", 2, true, false, false);
    run_bench("Full Stereo (DAW) 4x OS + EVERYTHING ON", 2, true, true, true);
    run_bench("Full Stereo (DAW) 1x OS + EVERYTHING ON", 2, false, true, true);
}
