//! Real-time DSP CPU benchmark for Obsidian-7 on this machine (post-optimization).
//! Measures 128-sample @ 48 kHz buffer processing time across every DSP stage.

use obsidian_7::dsp::amp::{AmpControl, MetalAmp};
use obsidian_7::dsp::cab::{BuiltinCab, CabConvolver, synthesize_builtin_ir};
use obsidian_7::dsp::chorus::StereoChorus;
use obsidian_7::dsp::delay::DuckingStereoDelay;
use obsidian_7::dsp::doubler::StereoDoubler;
use obsidian_7::dsp::drop_tune::DropTuner;
use obsidian_7::dsp::gate::NoiseGate;
use obsidian_7::dsp::mark_eq::MarkGraphicEq;
use obsidian_7::dsp::reverb::StudioReverb;
use obsidian_7::dsp::sneap_eq::PostCabPolish;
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

    let ir = synthesize_builtin_ir(BuiltinCab::ObsidianV30, sr as f64);

    let run_bench = |label: &str, channels: usize, oversample: bool, dual: bool, all_fx: bool| {
        let mut gates = [NoiseGate::new(sr), NoiseGate::new(sr)];
        let mut drops = [DropTuner::new(sr), DropTuner::new(sr)];
        let mut wahs = [InductorWah::new(sr), InductorWah::new(sr)];
        let mut amps = [MetalAmp::new(sr as f64), MetalAmp::new(sr as f64)];
        let mut geqs = [MarkGraphicEq::new(sr as f64), MarkGraphicEq::new(sr as f64)];
        let mut cabs = [CabConvolver::new(), CabConvolver::new()];
        cabs[0].prepare(block, &ir);
        cabs[1].prepare(block, &ir);
        let mut eqs = [PostCabPolish::new(sr), PostCabPolish::new(sr)];
        let mut doubler = StereoDoubler::new(sr);
        let mut chorus = StereoChorus::new(sr);
        let mut delay = DuckingStereoDelay::new(sr);
        let mut reverb = StudioReverb::new(sr);

        let ctrl = AmpControl {
            oversample,
            dual_amp: dual,
            dual_blend: 0.35,
            ..AmpControl::default()
        };
        let geq_gains = [3.5_f32, 1.0, -5.5, 3.0, 2.0];

        let mut bufs = [vec![0.0_f32; block], vec![0.0_f32; block]];
        let mut sink = 0.0_f32;

        // Warmup
        for _ in 0..200 {
            for i in 0..block {
                for ch in 0..channels {
                    let (g, _) = gates[ch].process(input[i], -56.0, 55.0);
                    let d = drops[ch].process(g, if all_fx { -2 } else { 0 }, 1.0);
                    let (w, _) = wahs[ch].process(d, all_fx, false, 0.55, 0.5);
                    let a = amps[ch].process(w, &ctrl);
                    bufs[ch][i] = geqs[ch].process(a, all_fx, geq_gains);
                }
            }
            for (ch, buf) in bufs.iter_mut().take(channels).enumerate() {
                cabs[ch].process_block_in_place(buf);
            }
        }

        let t0 = Instant::now();
        for _ in 0..num_blocks {
            for i in 0..block {
                for ch in 0..channels {
                    let (g, _) = gates[ch].process(input[i], -56.0, 55.0);
                    let d = drops[ch].process(g, if all_fx { -2 } else { 0 }, 1.0);
                    let (w, _) = wahs[ch].process(d, all_fx, false, 0.55, 0.5);
                    let a = amps[ch].process(w, &ctrl);
                    bufs[ch][i] = geqs[ch].process(a, all_fx, geq_gains);
                }
            }
            for (ch, buf) in bufs.iter_mut().take(channels).enumerate() {
                cabs[ch].process_block_in_place(buf);
            }
            for (&b0, &b1) in bufs[0].iter().zip(&bufs[1]).take(block) {
                let (p0, _) = eqs[0].process(b0, 0.50, true, true);
                let p1 = if channels == 2 {
                    eqs[1].process(b1, 0.50, true, true).0
                } else {
                    p0
                };
                if all_fx {
                    let (dl, dr) = doubler.process(p0, p1, true, 15.0);
                    let (cl, cr) = chorus.process(dl, dr, true, 0.65, 0.55, 0.42);
                    let ((tl, tr), _) = delay.process(cl, cr, true, 380.0, 0.40, 0.32, 0.65);
                    let (yl, yr) = reverb.process(tl, tr, true, 0.65, 4200.0, 0.25, 0.0);
                    sink += yl + yr;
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
            "{label:<50} | {us_per_block:6.1} us / {budget_us:.0} us | {rt_pct:5.2}% of 1 core (~{max_instances_1core:.0}x)"
        );
    };

    println!("=== Obsidian-7 OPTIMIZED Real-Time Benchmark (48 kHz, 128-sample block = 2667 us) ===");
    run_bench("Mono->Stereo (Rack) 4x OS, Rhythm (no FX)", 1, true, false, false);
    run_bench("Mono->Stereo (Rack) 4x OS + EVERYTHING ON", 1, true, true, true);
    run_bench("Full Stereo (DAW) 4x OS, Rhythm (no FX)", 2, true, false, false);
    run_bench("Full Stereo (DAW) 4x OS + EVERYTHING ON", 2, true, true, true);
    run_bench("Full Stereo (DAW) 1x OS + EVERYTHING ON", 2, false, true, true);
}
