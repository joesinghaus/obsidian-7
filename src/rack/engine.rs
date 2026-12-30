//! Real-time standalone DSP engine (`cpal` 2-ch / 4-ch audio + `midir` FCB1010 MIDI).
//!
//! Runs the exact Obsidian-7 DSP chain with dual independent output buses:
//! - **Outs 1–2 (FOH PA):** Cab Sim ON + independent `MIX CUT` / `ROOM THUMP`, trim & mute
//! - **Outs 3–4 (Band IEMs):** Cab Sim ON + independent `ROOM THUMP` / `MIX CUT`, trim & mute
//!
//! On a 2-channel stereo device (e.g., MacBook speakers), routes the IEM/monitor bus cleanly.

use crate::dsp::amp::{AmpChannel, AmpControl, MetalAmp};
use crate::dsp::cab::{
    BuiltinCab, CabConvolver, IrSwapPacket, mix_dual_cab_stereo, synthesize_builtin_ir,
};
use crate::dsp::compressor::PreAmpCompressor;
use crate::dsp::fx_chain::{StereoFxChain, StereoFxParams};
use crate::dsp::gate::NoiseGate;
use crate::dsp::mark_eq::MarkGraphicEq;
use crate::dsp::metronome::Metronome;
use crate::dsp::sneap_eq::PostCabPolish;
use crate::dsp::tuner::ChromaticTuner;
use crate::dsp::wah::InductorWah;
use crate::rack::recorder::{RecorderFrame, spawn_recorder_drain};
use crate::rack::state::{RackParams, RackShared};
use crate::rack::telemetry_log::{
    TELEMETRY_RING_CAPACITY, TelemetryWindow, TelemetryWindowAccum, spawn_telemetry_log_drain,
};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::f32::consts::PI;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Real-time 1-in -> 4-out (FOH L/R + IEM L/R) Obsidian-7 rack processor.
pub struct RackDspProcessor {
    sr: f32,
    gate: NoiseGate,
    wah: InductorWah,
    comp: PreAmpCompressor,
    amp: MetalAmp,
    mark_eq: MarkGraphicEq,
    cab: CabConvolver,
    cab_b: CabConvolver,
    // Independent FOH (Mix Cut) and IEM (Room Thump) post-cab stereo chains
    foh_polish: PostCabPolish,
    foh_polish_r: PostCabPolish,
    iem_polish: PostCabPolish,
    iem_polish_r: PostCabPolish,
    foh_fx: StereoFxChain,
    iem_fx: StereoFxChain,
    swell_smooth: f32,
    cab_blend_smooth: f32,
    cab_spread_smooth: f32,
    block_buf: Vec<f32>,
    block_buf_b: Vec<f32>,
    raw_in_buf: Vec<f32>,
    pre_cab_buf: Vec<f32>,
    post_cab_buf: Vec<f32>,
    // Optional built-in demo riff & captured-DI hands-free re-amp looper
    demo_buf: Vec<f32>,
    demo_pos: usize,
    reamp_pos: usize,
    in_hold_samples: u32,
    // 6 ms click-free raised-cosine hold-and-crossfade on channel or IR switches
    last_channel: Option<AmpChannel>,
    switch_fade_pos: u32,
    switch_fade_len: u32,
    prev_pf: [f32; 2],
    prev_pi: [f32; 2],
    switch_hold_pf: [f32; 2],
    switch_hold_pi: [f32; 2],
    // Pre-gate Chromatic Tuner + smooth 10 ms Mute-to-Tune
    tuner: ChromaticTuner,
    tuner_mute_smooth: f32,
    // True gain-envelope peak limiters for FOH & IEM (zero post-cab harmonic fizz!)
    foh_lim_env: f32,
    iem_lim_env: f32,
    // Opt-in RT-safe 100 ms telemetry window accumulator + wait-free ring producer
    tlog_accum: TelemetryWindowAccum,
    tlog_tx: Option<rtrb::Producer<TelemetryWindow>>,
    // IEM-only sample-accurate click / metronome + lock-free 24-bit WAV recorder producer
    metronome: Metronome,
    rec_tx: Option<rtrb::Producer<RecorderFrame>>,
}

#[derive(Debug, Clone)]
pub struct AudioOptions {
    pub device_hint: Option<String>,
    pub buffer_size: u32,
    pub sample_rate: u32,
    pub headless: bool,
    pub no_input: bool,
    /// Optional Linux CPU core index (e.g. `Some(3)` on Raspberry Pi 5 with `isolcpus=3`)
    /// to pin ONLY the real-time audio I/O threads via `sched_setaffinity`.
    pub audio_core: Option<usize>,
}

impl Default for AudioOptions {
    fn default() -> Self {
        Self {
            device_hint: None,
            buffer_size: 128,
            sample_rate: 48_000,
            headless: false,
            no_input: false,
            audio_core: None,
        }
    }
}

impl RackDspProcessor {
    pub fn new(sample_rate: f32, initial_ir: &[f32]) -> Self {
        let sr = sample_rate.max(8000.0);
        let mut cab = CabConvolver::new();
        cab.prepare(1024, initial_ir);
        let mut cab_b = CabConvolver::new();
        let default_ir_b = synthesize_builtin_ir(BuiltinCab::GreenbackVintage, sr as f64);
        cab_b.prepare(1024, &default_ir_b);

        let demo_buf = build_demo_riff(sr);

        Self {
            sr,
            gate: NoiseGate::new(sr),
            wah: InductorWah::new(sr),
            comp: PreAmpCompressor::new(sr),
            amp: MetalAmp::new(sr as f64),
            mark_eq: MarkGraphicEq::new(sr as f64),
            cab,
            cab_b,
            foh_polish: PostCabPolish::new(sr),
            foh_polish_r: PostCabPolish::new(sr),
            iem_polish: PostCabPolish::new(sr),
            iem_polish_r: PostCabPolish::new(sr),
            foh_fx: StereoFxChain::new(sr),
            iem_fx: StereoFxChain::new(sr),
            swell_smooth: 1.0,
            cab_blend_smooth: 0.5,
            cab_spread_smooth: 0.0,
            block_buf: vec![0.0; 2048],
            block_buf_b: vec![0.0; 2048],
            raw_in_buf: vec![0.0; 2048],
            pre_cab_buf: vec![0.0; 2048],
            post_cab_buf: vec![0.0; 2048],
            demo_buf,
            demo_pos: 0,
            reamp_pos: 0,
            in_hold_samples: 0,
            last_channel: None,
            switch_fade_pos: (sr * 0.006).round().max(1.0) as u32,
            switch_fade_len: (sr * 0.006).round().max(1.0) as u32,
            prev_pf: [0.0; 2],
            prev_pi: [0.0; 2],
            switch_hold_pf: [0.0; 2],
            switch_hold_pi: [0.0; 2],
            tuner: ChromaticTuner::new(sr),
            tuner_mute_smooth: 1.0,
            foh_lim_env: 0.0,
            iem_lim_env: 0.0,
            tlog_accum: TelemetryWindowAccum::new(sr),
            tlog_tx: None,
            metronome: Metronome::new(sr),
            rec_tx: None,
        }
    }

    /// Attach a fresh wait-free telemetry log ring buffer between this audio-thread processor
    /// and the background `obsidian-tlog` consumer (runs only during stream setup/reconnect).
    pub fn attach_telemetry_log(&mut self, shared: &RackShared) {
        let (tx, rx) = rtrb::RingBuffer::new(TELEMETRY_RING_CAPACITY);
        self.tlog_tx = Some(tx);
        self.tlog_accum.reset();
        if let Ok(mut slot) = shared.telemetry_log_rx.lock() {
            *slot = Some(rx);
        }
    }

    /// Attach a fresh wait-free 24-bit WAV recorder ring buffer between this audio-thread
    /// processor and the background `obsidian-rec` disk writer (runs only during stream setup/reconnect).
    pub fn attach_recorder(&mut self, shared: &RackShared) {
        shared.recorder.set_sample_rate(self.sr.round() as u32);
        self.rec_tx = Some(shared.recorder.attach_producer());
    }

    #[inline]
    fn trigger_switch_fade(&mut self) {
        self.switch_hold_pf = self.prev_pf;
        self.switch_hold_pi = self.prev_pi;
        self.switch_fade_pos = 0;
    }

    pub fn set_ir_realtime(&mut self, ir: &[f32]) {
        self.cab.set_ir_realtime(ir);
        // Trigger smooth 6 ms click-free hold-and-crossfade across cab IR hot-swap
        self.trigger_switch_fade();
    }

    pub fn set_ir_b_realtime(&mut self, ir: &[f32]) {
        self.cab_b.set_ir_realtime(ir);
        self.trigger_switch_fade();
    }

    pub fn apply_ir_packet(&mut self, pkt: &IrSwapPacket) {
        if pkt.slot == 0 {
            self.set_ir_realtime(&pkt.samples);
        } else {
            self.set_ir_b_realtime(&pkt.samples);
        }
    }

    /// Reset all stateful IIR/delay filters cleanly if a non-finite (`NaN`/`Inf`) sample ever occurs.
    fn reset_filters(&mut self) {
        self.gate.reset();
        self.wah.reset();
        self.comp.reset();
        self.amp.reset();
        self.mark_eq.reset();
        self.cab.reset();
        self.cab_b.reset();
        self.foh_polish.reset();
        self.foh_polish_r.reset();
        self.iem_polish.reset();
        self.iem_polish_r.reset();
        self.foh_fx.reset();
        self.iem_fx.reset();
        self.foh_lim_env = 0.0;
        self.iem_lim_env = 0.0;
        self.prev_pf = [0.0; 2];
        self.prev_pi = [0.0; 2];
        self.switch_hold_pf = [0.0; 2];
        self.switch_hold_pi = [0.0; 2];
        self.switch_fade_pos = 0;
    }

    /// Process `mono_in` into interleaved `out` (`out_channels`: 2 = stereo, 4+ = FOH 1-2 & IEM 3-4).
    pub fn process_block(
        &mut self,
        mono_in: &[f32],
        out: &mut [f32],
        out_channels: usize,
        p: &RackParams,
        shared: &RackShared,
    ) {
        let frames = mono_in.len();
        if frames == 0 || out_channels == 0 {
            return;
        }
        let t0 = Instant::now();

        if self.block_buf.len() < frames {
            self.block_buf.resize(frames, 0.0);
            self.block_buf_b.resize(frames, 0.0);
            self.raw_in_buf.resize(frames, 0.0);
            self.pre_cab_buf.resize(frames, 0.0);
            self.post_cab_buf.resize(frames, 0.0);
        }

        let in_gain = db_to_gain(p.input_db);
        let out_gain = db_to_gain(p.output_db);
        let foh_gain = if p.foh_mute {
            0.0
        } else {
            out_gain * db_to_gain(p.foh_trim_db)
        };
        let iem_gain = if p.iem_mute {
            0.0
        } else {
            out_gain * db_to_gain(p.iem_trim_db)
        };

        let ch = p.amp_channel();
        if let Some(prev_ch) = self.last_channel
            && prev_ch != ch
        {
            // Smooth 6 ms raised-cosine crossfade from held pre-switch sample (zero click/pop)
            self.trigger_switch_fade();
        }
        self.last_channel = Some(ch);

        let ctrl = AmpControl {
            channel: ch,
            gain: p.gain,
            tight_hz: p.tight_hz,
            boost: p.boost,
            boost_mode: p.boost_mode_enum(),
            bass: p.bass,
            mid: p.mid,
            treble: p.treble,
            depth: p.depth,
            presence: p.presence,
            oversample: p.oversample_4x,
            dual_amp: p.dual_amp_enabled,
            dual_voice: p.dual_voice_enum(),
            dual_blend: p.dual_amp_blend,
        };
        let geq = [
            p.mark_eq_80,
            p.mark_eq_240,
            p.mark_eq_750,
            p.mark_eq_2200,
            p.mark_eq_6600,
        ];

        let mut in_pk = 0.0_f32;
        let mut pre_cab_pk = 0.0_f32;
        let mut post_cab_pk = 0.0_f32;
        let mut foh_pk = 0.0_f32;
        let mut iem_pk = 0.0_f32;
        let mut last_gate = 1.0_f32;
        let mut max_comp_gr = 0.0_f32;
        let mut max_chug = 0.0_f32;
        let mut max_duck = 0.0_f32;
        let mut max_lim_gr = 0.0_f32;
        let mut any_wah = false;
        let mut last_harm_midi = -1_i32;
        let mut last_harm_st = 0.0_f32;
        let fx_params = StereoFxParams {
            harm_enabled: p.harm_enabled,
            harm_key: p.harm_key,
            harm_scale: p.harm_scale_enum(),
            harm_interval: p.harm_interval_enum(),
            harm_mix: p.harm_mix,
            phaser_enabled: p.phaser_enabled,
            phaser_rate_hz: p.phaser_rate_hz,
            phaser_depth: p.phaser_depth,
            phaser_feedback: p.phaser_feedback,
            phaser_mix: p.phaser_mix,
            trem_enabled: p.trem_enabled,
            trem_rate_hz: p.trem_rate_hz,
            trem_depth: p.trem_depth,
            trem_stereo: p.trem_stereo,
            doubler_enabled: p.doubler_enabled,
            doubler_spread_ms: p.doubler_spread_ms,
            chorus_enabled: p.chorus_enabled,
            chorus_rate_hz: p.chorus_rate_hz,
            chorus_depth: p.chorus_depth,
            chorus_mix: p.chorus_mix,
            delay_enabled: p.delay_enabled,
            delay_time_ms: p.effective_delay_ms(),
            delay_feedback: p.delay_feedback,
            delay_mix: p.delay_mix,
            delay_duck: p.delay_duck,
            reverb_enabled: p.reverb_enabled,
            reverb_decay: p.reverb_decay,
            reverb_tone_hz: p.reverb_tone_hz,
            reverb_mix: p.reverb_mix,
            reverb_shimmer: p.reverb_shimmer,
        };

        // Stage A: Gate -> Auto-Engage Wah -> Pre-Amp Comp -> 4x Amp (+ Dual Amp) -> Mark V 5-Band EQ
        // Non-blocking read of captured DI for hands-free live re-amping (zero RT allocations/locks)
        let reamp_guard = if p.reamp_captured_di {
            shared.captured_di.try_read().ok()
        } else {
            None
        };
        let reamp_slice: &[f32] = reamp_guard
            .as_deref()
            .map(|arc| arc.as_slice())
            .unwrap_or(&[]);

        for (i, &in_sample) in mono_in.iter().take(frames).enumerate() {
            let src = if p.reamp_captured_di && !reamp_slice.is_empty() {
                if self.reamp_pos >= reamp_slice.len() {
                    self.reamp_pos = 0;
                }
                let s = reamp_slice[self.reamp_pos];
                self.reamp_pos += 1;
                if self.reamp_pos >= reamp_slice.len() {
                    self.reamp_pos = 0;
                }
                s
            } else if p.demo_loop && !self.demo_buf.is_empty() {
                let s = self.demo_buf[self.demo_pos];
                self.demo_pos += 1;
                if self.demo_pos >= self.demo_buf.len() {
                    self.demo_pos = 0;
                }
                s
            } else {
                in_sample
            };
            self.raw_in_buf[i] = src;

            let dry_raw = src * in_gain;
            let dry = if dry_raw.is_finite() { dry_raw } else { 0.0 };
            in_pk = in_pk.max(dry.abs());
            if p.tuner_enabled {
                self.tuner.process_sample(dry, true);
            }

            let (gated, gg) = self.gate.process(dry, p.gate_thresh_db, p.gate_release_ms);
            last_gate = gg;
            if p.harm_enabled {
                self.foh_fx.analyze_di(gated);
                if out_channels >= 4 {
                    self.iem_fx.analyze_di(gated);
                }
            }

            let (wahed, w_act) = self.wah.process(
                gated,
                p.wah_enabled,
                p.wah_auto_engage,
                p.wah_pos,
                p.wah_q,
            );
            any_wah |= w_act;

            let (comped, c_gr) = self
                .comp
                .process(wahed, p.comp_enabled, p.comp_amount, p.comp_mix);
            max_comp_gr = max_comp_gr.max(c_gr);

            let amped = self.amp.process(comped, &ctrl);
            let pre_cab = self.mark_eq.process(amped, p.mark_eq_enabled, geq);
            self.block_buf[i] = pre_cab;
            self.pre_cab_buf[i] = pre_cab;
            pre_cab_pk = pre_cab_pk.max(pre_cab.abs());
        }
        drop(reamp_guard);

        // Stage B: Partitioned FFT Cab Convolver (Cab B skipped when disabled -> 0% extra CPU)
        let dual_cab = p.cab_enabled && p.dual_cab_enabled;
        if p.cab_enabled {
            if dual_cab {
                self.block_buf_b[..frames].copy_from_slice(&self.block_buf[..frames]);
                self.cab.process_block_in_place(&mut self.block_buf[..frames]);
                self.cab_b
                    .process_block_in_place(&mut self.block_buf_b[..frames]);
            } else {
                self.cab.process_block_in_place(&mut self.block_buf[..frames]);
            }
        }

        // Stage C: Independent FOH (1-2) and IEM (3-4) post-cab + stereo FX buses
        let swell_alpha = 1.0 / (0.015 * self.sr).max(1.0);
        let tuner_alpha = 1.0 / (0.010 * self.sr).max(1.0);
        let lim_rel = (-1.0 / (0.045 * self.sr)).exp(); // 45 ms transparent envelope release
        let tuner_target = if p.tuner_enabled && p.tuner_mute {
            0.0
        } else {
            1.0
        };
        let run_split_iem = out_channels >= 4;
        let click_meter = p.click_meter_enum();
        let rec_enabled = shared.recorder.is_enabled();
        let mut rec_dropped: u64 = 0;
        let mut last_click_beat: u8 = 0;
        let mut last_click_bpb: u8 = click_meter.beats_per_bar();
        let mut nan_detected = false;

        for i in 0..frames {
            self.swell_smooth += (p.swell_pedal - self.swell_smooth) * swell_alpha;
            let swell = self.swell_smooth * self.swell_smooth;
            self.cab_blend_smooth += (p.cab_blend - self.cab_blend_smooth) * swell_alpha;
            self.cab_spread_smooth += (p.cab_spread - self.cab_spread_smooth) * swell_alpha;
            self.tuner_mute_smooth += (tuner_target - self.tuner_mute_smooth) * tuner_alpha;
            let mute_g = self.tuner_mute_smooth;
            // Smooth 6 ms raised-cosine crossfade from held pre-switch sample (0.0 -> 1.0)
            let switch_env = if self.switch_fade_pos < self.switch_fade_len {
                self.switch_fade_pos += 1;
                let frac = self.switch_fade_pos as f32 / self.switch_fade_len.max(1) as f32;
                0.5 * (1.0 - (PI * frac).cos())
            } else {
                1.0
            };

            let cab_a_raw = self.block_buf[i];
            let cab_a = if cab_a_raw.is_finite() {
                cab_a_raw
            } else {
                nan_detected = true;
                0.0
            };

            let (cab_l, cab_r, stereo_cab) = if dual_cab {
                let cab_b_raw = self.block_buf_b[i];
                let cab_b = if cab_b_raw.is_finite() {
                    cab_b_raw
                } else {
                    nan_detected = true;
                    0.0
                };
                let (l, r) = mix_dual_cab_stereo(
                    cab_a,
                    cab_b,
                    self.cab_blend_smooth,
                    self.cab_spread_smooth,
                );
                (l, r, self.cab_spread_smooth > 1e-4)
            } else {
                (cab_a, cab_a, false)
            };

            // Primary stereo bus (FOH on 4-ch, or clean click-free wet bus on 2-ch)
            let primary_room = if run_split_iem {
                p.foh_room_thump
            } else {
                p.iem_room_thump
            };
            let (pol_f_l, gr_f) =
                self.foh_polish
                    .process(cab_l, p.chug_tamer, p.cab_enabled, primary_room);
            let pol_f_r = if stereo_cab {
                let (pr, gr_r) =
                    self.foh_polish_r
                        .process(cab_r, p.chug_tamer, p.cab_enabled, primary_room);
                max_chug = max_chug.max(gr_r);
                pr
            } else {
                pol_f_l
            };
            max_chug = max_chug.max(gr_f);
            let post_mono = 0.5 * (pol_f_l + pol_f_r);
            self.post_cab_buf[i] = post_mono;
            post_cab_pk = post_cab_pk.max(pol_f_l.abs().max(pol_f_r.abs()));
            let raw_pf_l = pol_f_l * swell;
            let raw_pf_r = pol_f_r * swell;
            let pf_l = self.switch_hold_pf[0] * (1.0 - switch_env) + raw_pf_l * switch_env;
            let pf_r = self.switch_hold_pf[1] * (1.0 - switch_env) + raw_pf_r * switch_env;
            self.prev_pf = [pf_l, pf_r];

            let foh_out = self.foh_fx.process(pf_l, pf_r, &fx_params);
            last_harm_midi = foh_out.harm_detected_midi;
            last_harm_st = foh_out.harm_shift_st;
            max_duck = max_duck.max(foh_out.delay_duck_db);

            // Clean, click-free post-FX/limited stereo output (FOH 1-2 & WAV recorder feed)
            let (out_f_l, out_f_r, lim_gr_f, nf) = envelope_safety_limit_stereo(
                foh_out.left * foh_gain * mute_g,
                foh_out.right * foh_gain * mute_g,
                &mut self.foh_lim_env,
                lim_rel,
            );
            nan_detected |= nf;
            max_lim_gr = max_lim_gr.max(lim_gr_f);
            foh_pk = foh_pk.max(out_f_l.abs().max(out_f_r.abs()));

            // Always-on zero-alloc recorder feed: clean click-free wet stereo + input DI dry
            if rec_enabled
                && let Some(tx) = self.rec_tx.as_mut()
            {
                let dry_s = self.raw_in_buf[i] * in_gain;
                let dry = if dry_s.is_finite() { dry_s } else { 0.0 };
                if tx
                    .push(RecorderFrame {
                        wet_l: out_f_l,
                        wet_r: out_f_r,
                        dry,
                    })
                    .is_err()
                {
                    rec_dropped += 1;
                }
            }

            // Sample-accurate IEM click / metronome (never routed to FOH 1-2 or WAV recorder!)
            let tick = self.metronome.process_sample(
                p.click_enabled,
                p.bpm,
                click_meter,
                p.click_level_db,
            );
            last_click_beat = tick.beat;
            last_click_bpb = tick.beats_per_bar;
            // Respect IEM mute, but stay audible during tuner_mute so player can tune on the click.
            let click_iem = if p.iem_mute { 0.0 } else { tick.sample };

            let base = i * out_channels;
            if run_split_iem {
                // Dedicated IEM bus (Outs 3-4) with its own Room Thump / Mix Cut, trim, and IEM click!
                let (pol_i_l, _) = self.iem_polish.process(
                    cab_l,
                    p.chug_tamer,
                    p.cab_enabled,
                    p.iem_room_thump,
                );
                let pol_i_r = if stereo_cab {
                    self.iem_polish_r
                        .process(cab_r, p.chug_tamer, p.cab_enabled, p.iem_room_thump)
                        .0
                } else {
                    pol_i_l
                };
                let raw_pi_l = pol_i_l * swell;
                let raw_pi_r = pol_i_r * swell;
                let pi_l = self.switch_hold_pi[0] * (1.0 - switch_env) + raw_pi_l * switch_env;
                let pi_r = self.switch_hold_pi[1] * (1.0 - switch_env) + raw_pi_r * switch_env;
                self.prev_pi = [pi_l, pi_r];
                let iem_out = self.iem_fx.process(pi_l, pi_r, &fx_params);
                let (out_i_l, out_i_r, lim_gr_i, ni) = envelope_safety_limit_stereo(
                    iem_out.left * iem_gain * mute_g + click_iem,
                    iem_out.right * iem_gain * mute_g + click_iem,
                    &mut self.iem_lim_env,
                    lim_rel,
                );
                nan_detected |= ni;
                max_lim_gr = max_lim_gr.max(lim_gr_i);
                iem_pk = iem_pk.max(out_i_l.abs().max(out_i_r.abs()));

                out[base] = out_f_l;
                out[base + 1] = out_f_r;
                out[base + 2] = out_i_l;
                out[base + 3] = out_i_r;
                for c in 4..out_channels {
                    out[base + c] = 0.0;
                }
            } else {
                // 2-channel stereo fallback (MacBook / stereo interface testing):
                // mix click into local monitor output post-FX/pre-limiter (excluded from recorder!).
                let mon_gain = if p.iem_mute {
                    0.0
                } else {
                    out_gain * db_to_gain(p.iem_trim_db)
                };
                let (ml, mr, lim_gr_m, nm) = envelope_safety_limit_stereo(
                    foh_out.left * mon_gain * mute_g + click_iem,
                    foh_out.right * mon_gain * mute_g + click_iem,
                    &mut self.iem_lim_env,
                    lim_rel,
                );
                nan_detected |= nm;
                max_lim_gr = max_lim_gr.max(lim_gr_m);
                iem_pk = iem_pk.max(ml.abs().max(mr.abs()));
                out[base] = ml;
                if out_channels >= 2 {
                    out[base + 1] = mr;
                }
            }
        }

        if rec_dropped > 0 {
            shared.recorder.note_dropped(rec_dropped);
        }

        if nan_detected {
            self.reset_filters();
            shared
                .telemetry
                .nan_recoveries
                .fetch_add(1, Ordering::Relaxed);
        }

        // Optional zero-alloc 4-tap live capture (`POST /api/capture`) for tone debugging:
        // records aligned `[raw_di, pre_cab, post_cab, out_l, out_r]` frames into pre-allocated capacity.
        let rem = shared.capture_remaining.load(Ordering::Acquire);
        if rem > 0
            && let Ok(mut buf) = shared.capture_buf.try_lock()
        {
            let take = frames.min(rem);
            for i in 0..take {
                let base = i * out_channels;
                let ol = out[base];
                let or_ = if out_channels >= 2 { out[base + 1] } else { ol };
                if buf.len() < buf.capacity() {
                    buf.push([
                        self.raw_in_buf[i],
                        self.pre_cab_buf[i],
                        self.post_cab_buf[i],
                        ol,
                        or_,
                    ]);
                }
            }
            shared.capture_remaining.store(rem - take, Ordering::Release);
        }

        // Update lock-free telemetry
        let elapsed_us = t0.elapsed().as_secs_f32() * 1e6;
        let budget_us = (frames as f32 / self.sr) * 1e6;
        let cpu = (elapsed_us / budget_us.max(1.0)) * 100.0;

        let t = &shared.telemetry;
        t.in_peak
            .store(in_pk.max(t.in_peak.load(Ordering::Relaxed) * 0.85), Ordering::Relaxed);
        let cur_hold = t.in_peak_hold.load(Ordering::Relaxed);
        if in_pk >= cur_hold {
            t.in_peak_hold.store(in_pk, Ordering::Relaxed);
            self.in_hold_samples = (self.sr * 2.5) as u32;
        } else if self.in_hold_samples > frames as u32 {
            self.in_hold_samples -= frames as u32;
        } else {
            self.in_hold_samples = 0;
            let decayed = cur_hold * 0.96;
            t.in_peak_hold
                .store(if decayed < 1e-4 { 0.0 } else { decayed }, Ordering::Relaxed);
        }
        t.foh_peak
            .store(foh_pk.max(t.foh_peak.load(Ordering::Relaxed) * 0.85), Ordering::Relaxed);
        t.iem_peak
            .store(iem_pk.max(t.iem_peak.load(Ordering::Relaxed) * 0.85), Ordering::Relaxed);
        t.pre_cab_peak.store(
            pre_cab_pk.max(t.pre_cab_peak.load(Ordering::Relaxed) * 0.85),
            Ordering::Relaxed,
        );
        t.post_cab_peak.store(
            post_cab_pk.max(t.post_cab_peak.load(Ordering::Relaxed) * 0.85),
            Ordering::Relaxed,
        );
        let prev_lim = t.limiter_gr_db.load(Ordering::Relaxed);
        let next_lim = max_lim_gr.max(prev_lim * 0.90);
        t.limiter_gr_db.store(
            if next_lim < 0.02 { 0.0 } else { next_lim },
            Ordering::Relaxed,
        );
        t.gate_gain.store(last_gate, Ordering::Relaxed);
        t.comp_gr_db.store(max_comp_gr, Ordering::Relaxed);
        t.chug_gr_db.store(max_chug, Ordering::Relaxed);
        t.delay_duck_db.store(max_duck, Ordering::Relaxed);
        t.wah_active.store(any_wah, Ordering::Relaxed);
        t.harm_detected_midi
            .store(if p.harm_enabled { last_harm_midi } else { -1 }, Ordering::Relaxed);
        t.harm_shift_st
            .store(if p.harm_enabled { last_harm_st } else { 0.0 }, Ordering::Relaxed);
        if p.tuner_enabled {
            let r = self.tuner.reading();
            t.tuner_freq_hz
                .store(if r.detected { r.freq_hz } else { 0.0 }, Ordering::Relaxed);
            t.tuner_midi
                .store(if r.detected { r.midi_note } else { -1 }, Ordering::Relaxed);
            t.tuner_cents
                .store(if r.detected { r.cents } else { 0.0 }, Ordering::Relaxed);
        } else {
            t.tuner_freq_hz.store(0.0, Ordering::Relaxed);
            t.tuner_midi.store(-1, Ordering::Relaxed);
            t.tuner_cents.store(0.0, Ordering::Relaxed);
        }
        t.click_beat.store(last_click_beat, Ordering::Relaxed);
        t.click_beats_per_bar.store(last_click_bpb, Ordering::Relaxed);
        t.cpu_pct
            .store(t.cpu_pct.load(Ordering::Relaxed) * 0.985 + cpu * 0.015, Ordering::Relaxed);

        // Opt-in RT-safe buffered telemetry logging: single Relaxed atomic branch when off (0% cost).
        if shared.telemetry_log.is_enabled() {
            let xruns = t.xrun_count.load(Ordering::Relaxed);
            let nans = t.nan_recoveries.load(Ordering::Relaxed);
            if let Some(win) = self.tlog_accum.record_block(
                &self.raw_in_buf,
                &self.pre_cab_buf,
                &self.post_cab_buf,
                out,
                out_channels,
                frames,
                cpu,
                max_comp_gr,
                max_chug,
                max_lim_gr,
                xruns,
                nans,
                ch,
                p.boost,
                p.comp_enabled,
                p.input_db,
                p.gain,
                p.output_db,
            ) && let Some(ref mut tx) = self.tlog_tx
                && tx.push(win).is_err()
            {
                shared
                    .telemetry_log
                    .dropped_windows
                    .fetch_add(1, Ordering::Relaxed);
            }
        } else if self.tlog_accum.has_pending() {
            self.tlog_accum.reset();
        }
    }
}

/// Active audio + MIDI runtime supervisor (keeps watchdog, telemetry drain & recorder alive).
pub struct RackHardwareHandles {
    stop: Arc<AtomicBool>,
    watchdog: Option<std::thread::JoinHandle<()>>,
    tlog_drain: Option<std::thread::JoinHandle<()>>,
    rec_drain: Option<std::thread::JoinHandle<()>>,
}

impl Drop for RackHardwareHandles {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.watchdog.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.tlog_drain.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.rec_drain.take() {
            let _ = handle.join();
        }
    }
}

const PRO_AUDIO_KEYWORDS: &[&str] = &[
    "motu",
    "m4",
    "m2",
    "umc",
    "scarlett",
    "focusrite",
    "audient",
    "evo",
    "ssl",
    "pisound",
    "usb audio",
    "usb-audio",
    "presonus",
    "steinberg",
    "rme",
    "apollo",
    "universal audio",
    "roland",
    "boss",
    "helix",
    "axe-fx",
    "fractal",
    "kemper",
    "quad cortex",
    "neural",
    "behringer",
    "hi-z",
    "interface",
    "hw:",
];

fn is_pro_audio_name(name: &str) -> bool {
    let l = name.to_lowercase();
    !l.contains("hdmi") && PRO_AUDIO_KEYWORDS.iter().any(|kw| l.contains(kw))
}

/// Decide whether an input capture device is safe to open automatically:
/// - Never opens any capture stream when `--no-input` is set.
/// - Always allows explicit `--audio-device <hint>` matches.
/// - Always allows pro USB audio interfaces (MOTU M4, Scarlett, UMC, etc.).
/// - Blocks built-in laptop/webcam/Continuity mics and Bluetooth headsets (e.g., AirPods,
///   Blue Moon) so macOS testing never creates speaker feedback or forces Bluetooth HFP voice mode.
pub fn is_safe_auto_input_device(
    in_name: &str,
    out_name: &str,
    device_hint: Option<&str>,
    no_input: bool,
) -> bool {
    if no_input {
        return false;
    }
    if let Some(hint) = device_hint {
        let needle = hint.to_lowercase();
        if in_name.to_lowercase().contains(&needle) {
            return true;
        }
    }
    if is_pro_audio_name(in_name) {
        return true;
    }

    let in_l = in_name.to_lowercase();
    let out_l = out_name.to_lowercase();

    const UNSAFE_MICS: &[&str] = &[
        "macbook",
        "built-in",
        "internal",
        "microphone",
        "iphone",
        "continuity",
        "webcam",
        "facetime",
        "brio",
        "airpods",
        "bluetooth",
        "hands-free",
        "headset",
        "headphone",
        "earbuds",
        "buds",
        "bose",
        "jabra",
        "beats",
        "wh-1000",
        "wf-1000",
    ];
    if UNSAFE_MICS.iter().any(|kw| in_l.contains(kw)) {
        return false;
    }

    // Same non-interface name for both input and output (typical Bluetooth headset like "Blue Moon")
    if !in_l.is_empty() && in_l == out_l {
        return false;
    }

    true
}

/// Pick the best audio device:
/// 1. Explicit `--audio-device <substring>` if provided (returns `(device, matched_hint)`)
/// 2. Auto-prefer USB pro-audio interfaces (MOTU M4/M2, UMC404HD, Scarlett, Audient, SSL) over HDMI/built-in
/// 3. OS default device fallback (skipped when `require_hint` is true so we keep watching for `M4`)
fn pick_device<I: Iterator<Item = cpal::Device>>(
    devices: Option<I>,
    default_dev: Option<cpal::Device>,
    hint: Option<&str>,
    require_hint: bool,
) -> Option<(cpal::Device, bool)> {
    let list: Vec<cpal::Device> = devices.map(|it| it.collect()).unwrap_or_default();
    if let Some(h) = hint {
        let needle = h.to_lowercase();
        if let Some(d) = list.iter().find(|d| {
            d.name()
                .map(|n| n.to_lowercase().contains(&needle))
                .unwrap_or(false)
        }) {
            return Some((d.clone(), true));
        }
        if require_hint {
            return None;
        }
    }

    for kw in PRO_AUDIO_KEYWORDS {
        if let Some(d) = list.iter().find(|d| {
            d.name()
                .map(|n| {
                    let l = n.to_lowercase();
                    l.contains(kw) && !l.contains("hdmi")
                })
                .unwrap_or(false)
        }) {
            return Some((d.clone(), false));
        }
    }
    default_dev
        .or_else(|| list.into_iter().next())
        .map(|d| (d, false))
}

/// Build a low-latency `cpal::StreamConfig` pinned to `target_sr` (48 kHz) and `Fixed(buf_size)` when supported.
fn build_low_latency_config(
    supported: &[cpal::SupportedStreamConfigRange],
    fallback: &cpal::SupportedStreamConfig,
    target_sr: u32,
    target_buf: u32,
) -> (cpal::StreamConfig, u32, usize) {
    // Prefer the highest channel count (e.g., 4 ch on MOTU M4) that supports `target_sr`
    let best_range = supported
        .iter()
        .filter(|r| {
            r.sample_format() == cpal::SampleFormat::F32
                && r.min_sample_rate().0 <= target_sr
                && r.max_sample_rate().0 >= target_sr
        })
        .max_by_key(|r| r.channels());

    let (channels, sr, buffer_size) = if let Some(r) = best_range {
        let bs = match r.buffer_size() {
            cpal::SupportedBufferSize::Range { min, max } => {
                cpal::BufferSize::Fixed(target_buf.clamp(*min, *max))
            }
            cpal::SupportedBufferSize::Unknown => cpal::BufferSize::Default,
        };
        (r.channels(), cpal::SampleRate(target_sr), bs)
    } else {
        let bs = match fallback.buffer_size() {
            cpal::SupportedBufferSize::Range { min, max } => {
                cpal::BufferSize::Fixed(target_buf.clamp(*min, *max))
            }
            cpal::SupportedBufferSize::Unknown => cpal::BufferSize::Default,
        };
        (fallback.channels(), fallback.sample_rate(), bs)
    };

    let cfg = cpal::StreamConfig {
        channels,
        sample_rate: sr,
        buffer_size,
    };
    (cfg, sr.0, channels as usize)
}

struct ActiveAudioSession {
    _in_stream: Option<cpal::Stream>,
    _out_stream: cpal::Stream,
    device_name: String,
    is_pro: bool,
    matched_hint: bool,
    broken: Arc<AtomicBool>,
    callbacks: Arc<AtomicU64>,
    last_callbacks: u64,
    stall_ticks: u32,
}

struct HeadlessSimHandle {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for HeadlessSimHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Start live `cpal` audio I/O + `midir` FCB1010 MIDI under a stage-grade hot-plug watchdog.
///
/// - Handles late-booted USB audio interfaces (e.g., MOTU M4 enumerating after Pi 5 boot).
/// - Automatically recovers if a USB audio or MIDI cable is unplugged and replugged mid-soundcheck.
/// - Detects stalled audio callbacks and silently vanished USB devices every ~1.5 s.
pub fn start_hardware(
    shared: Arc<RackShared>,
    initial_ir_rx: rtrb::Consumer<IrSwapPacket>,
    initial_ir_recycle_tx: rtrb::Producer<IrSwapPacket>,
    opts: AudioOptions,
) -> RackHardwareHandles {
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = stop.clone();
    let tlog_drain = spawn_telemetry_log_drain(shared.clone(), stop.clone());
    let rec_drain = Some(spawn_recorder_drain(shared.recorder.clone(), stop.clone()));
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<()>();

    let watchdog = std::thread::spawn(move || {
        // Take ownership of initial IR queues so first attach reuses them directly;
        // subsequent hot-plug reconnects cleanly rotate via `shared.swap_ir_channel()`.
        let mut pending_ir = Some((initial_ir_rx, initial_ir_recycle_tx));
        let mut next_ir_pair = |shared: &Arc<RackShared>| -> (rtrb::Consumer<IrSwapPacket>, rtrb::Producer<IrSwapPacket>) {
            pending_ir
                .take()
                .unwrap_or_else(|| shared.swap_ir_channel())
        };

        let mut audio: Option<ActiveAudioSession> = None;
        let mut headless_sim: Option<HeadlessSimHandle> = None;
        let mut midi: Option<(String, midir::MidiInputConnection<()>)> = None;
        let mut first_pass = true;

        loop {
            // --- 0. Poll Pi 5 system health & ping systemd deadlock watchdog ---
            poll_system_health(&shared);
            sd_notify("WATCHDOG=1");

            // --- 1. MIDI hot-plug monitor ---
            if midi_subsystem_available() {
                let ports = list_midi_port_names();
                if let Some((ref active_name, _)) = midi
                    && !ports.iter().any(|p| p == active_name)
                {
                    let lost = active_name.clone();
                    midi = None;
                    if let Ok(mut n) = shared.midi_device_name.write() {
                        *n = "No MIDI controller (watching...)".to_string();
                    }
                    eprintln!("MIDI disconnected: {lost} — watching for reconnect");
                    shared.telemetry_log.emit_event("midi_disconnected", serde_json::json!({"device": lost}));
                    shared.broadcast_notice("warn", format!("MIDI disconnected: {lost}"));
                }
                if midi.is_none()
                    && !ports.is_empty()
                    && let Some((name, conn)) = start_midi_listener(shared.clone())
                {
                    midi = Some((name.clone(), conn));
                    if !first_pass {
                        eprintln!("MIDI reconnected: {name}");
                        shared.telemetry_log.emit_event("midi_connected", serde_json::json!({"device": name}));
                        shared.broadcast_notice("ok", format!("MIDI connected: {name}"));
                    }
                }
            }

            // --- 2. Audio health & hot-plug monitor ---
            if opts.headless {
                if headless_sim.is_none() {
                    if let Ok(mut name) = shared.audio_device_name.write() {
                        *name = format!(
                            "Headless Sim ({} Hz • {} smp • 4-Out FOH+IEM)",
                            opts.sample_rate, opts.buffer_size
                        );
                    }
                    shared
                        .telemetry
                        .sample_rate
                        .store(opts.sample_rate as f32, Ordering::Relaxed);
                    shared.telemetry.output_channels.store(4.0, Ordering::Relaxed);
                    let (rx, rec_tx) = next_ir_pair(&shared);
                    headless_sim = Some(spawn_headless_dsp_thread(shared.clone(), rx, rec_tx));
                }
            } else {
                // Check whether an active audio stream failed, vanished, or stalled
                let mut drop_audio_reason: Option<String> = None;
                if let Some(ref mut sess) = audio {
                    let cur_cb = sess.callbacks.load(Ordering::Relaxed);
                    if cur_cb == sess.last_callbacks {
                        sess.stall_ticks = sess.stall_ticks.saturating_add(1);
                    } else {
                        sess.last_callbacks = cur_cb;
                        sess.stall_ticks = 0;
                    }

                    let host = cpal::default_host();
                    let still_present = device_name_present(host.output_devices().ok(), &sess.device_name);

                    if sess.broken.load(Ordering::Acquire) {
                        drop_audio_reason = Some(format!("Audio stream error on {}", sess.device_name));
                    } else if !still_present {
                        drop_audio_reason = Some(format!("Audio unplugged: {}", sess.device_name));
                    } else if sess.stall_ticks >= 3 {
                        drop_audio_reason = Some(format!("Audio stream stalled on {}", sess.device_name));
                    } else if !sess.matched_hint {
                        if let Some(ref hint) = opts.device_hint {
                            if any_device_matches(host.output_devices().ok(), hint) {
                                drop_audio_reason = Some(format!("Preferred audio '{hint}' appeared"));
                            }
                        } else if !sess.is_pro && any_pro_device_present(host.output_devices().ok()) {
                            drop_audio_reason = Some("USB audio interface plugged in".to_string());
                        }
                    }
                }

                if let Some(reason) = drop_audio_reason {
                    eprintln!("Audio watchdog: {reason} — reconnecting...");
                    shared.telemetry.xrun_count.fetch_add(1, Ordering::Relaxed);
                    shared.telemetry_log.emit_event("audio_reconnect", serde_json::json!({"reason": reason}));
                    audio = None; // Drops old streams cleanly before re-opening
                    if let Ok(mut name) = shared.audio_device_name.write() {
                        *name = "Audio Reconnecting...".to_string();
                    }
                    shared.broadcast_notice("warn", reason);
                }

                // Attempt to open audio device if none is active
                if audio.is_none() {
                    let (rx, rec_tx) = next_ir_pair(&shared);
                    match open_audio_session(shared.clone(), rx, rec_tx, &opts) {
                        Ok(sess) => {
                            // Stop headless fallback cleanly once real hardware takes over
                            headless_sim = None;
                            let dev_label = shared
                                .audio_device_name
                                .read()
                                .map(|s| s.clone())
                                .unwrap_or_else(|_| sess.device_name.clone());
                            audio = Some(sess);
                            if !first_pass {
                                eprintln!("Audio connected: {dev_label}");
                                shared.telemetry_log.emit_event("audio_connected", serde_json::json!({"device": dev_label}));
                                shared.broadcast_notice("ok", format!("Audio connected: {dev_label}"));
                            }
                        }
                        Err(status_msg) => {
                            if let Ok(mut name) = shared.audio_device_name.write() {
                                *name = status_msg;
                            }
                            if headless_sim.is_none() {
                                shared
                                    .telemetry
                                    .sample_rate
                                    .store(opts.sample_rate as f32, Ordering::Relaxed);
                                shared.telemetry.output_channels.store(4.0, Ordering::Relaxed);
                                let (hrx, hrec_tx) = shared.swap_ir_channel();
                                headless_sim =
                                    Some(spawn_headless_dsp_thread(shared.clone(), hrx, hrec_tx));
                            }
                        }
                    }
                }
            }

            if first_pass {
                first_pass = false;
                let _ = ready_tx.send(());
            }

            // Sleep ~1.5 s in responsive 150 ms increments so Ctrl-C shutdown is instant
            for _ in 0..10 {
                if stop_bg.load(Ordering::Relaxed) {
                    drop(audio);
                    drop(headless_sim);
                    drop(midi);
                    return;
                }
                std::thread::sleep(Duration::from_millis(150));
            }
        }
    });

    // Wait briefly for initial device attach so the CLI startup banner prints accurate device names
    let _ = ready_rx.recv_timeout(Duration::from_secs(2));

    RackHardwareHandles {
        stop,
        watchdog: Some(watchdog),
        tlog_drain,
        rec_drain,
    }
}

fn device_name_present<I: Iterator<Item = cpal::Device>>(devices: Option<I>, target: &str) -> bool {
    devices
        .map(|it| {
            it.into_iter()
                .any(|d| d.name().map(|n| n == target).unwrap_or(false))
        })
        .unwrap_or(false)
}

fn any_device_matches<I: Iterator<Item = cpal::Device>>(devices: Option<I>, hint: &str) -> bool {
    let needle = hint.to_lowercase();
    devices
        .map(|it| {
            it.into_iter().any(|d| {
                d.name()
                    .map(|n| n.to_lowercase().contains(&needle))
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false)
}

fn any_pro_device_present<I: Iterator<Item = cpal::Device>>(devices: Option<I>) -> bool {
    devices
        .map(|it| {
            it.into_iter()
                .any(|d| d.name().map(|n| is_pro_audio_name(&n)).unwrap_or(false))
        })
        .unwrap_or(false)
}

fn open_audio_session(
    shared: Arc<RackShared>,
    mut ir_rx: rtrb::Consumer<IrSwapPacket>,
    mut ir_recycle_tx: rtrb::Producer<IrSwapPacket>,
    opts: &AudioOptions,
) -> Result<ActiveAudioSession, String> {
    // On Linux, pre-check `/proc/asound/cards` before invoking libasound enumeration
    // so waiting for a late-booted or unplugged USB interface produces zero ALSA stderr spam.
    #[cfg(target_os = "linux")]
    if !linux_sound_card_ready(opts.device_hint.as_deref()) {
        return Err(match opts.device_hint {
            Some(ref h) => format!("Waiting for Audio ({h}) • Headless Sim"),
            None => "No Audio Device (Headless Sim)".to_string(),
        });
    }

    let host = cpal::default_host();
    // When an explicit `--audio-device` (e.g. M4) is requested, wait for it instead of locking onto HDMI!
    let require_hint = opts.device_hint.is_some();
    let (out_dev, matched_hint) = pick_device(
        host.output_devices().ok(),
        host.default_output_device(),
        opts.device_hint.as_deref(),
        require_hint,
    )
    .ok_or_else(|| match opts.device_hint {
        Some(ref h) => format!("Waiting for Audio ({h}) • Headless Sim"),
        None => "No Audio Device (Headless Sim)".to_string(),
    })?;

    let dev_name = out_dev.name().unwrap_or_else(|_| "Default Audio".to_string());
    let is_pro = is_pro_audio_name(&dev_name);
    let out_default = out_dev
        .default_output_config()
        .map_err(|_| "Headless Sim (Audio Stream Unavailable)".to_string())?;

    let out_ranges: Vec<_> = out_dev
        .supported_output_configs()
        .map(|it| it.collect())
        .unwrap_or_default();
    let (stream_cfg, actual_sr, out_ch) =
        build_low_latency_config(&out_ranges, &out_default, opts.sample_rate, opts.buffer_size);

    let sr = actual_sr as f32;
    let buf_label = match stream_cfg.buffer_size {
        cpal::BufferSize::Fixed(n) => format!("{n} smp"),
        cpal::BufferSize::Default => "auto".to_string(),
    };

    let broken = Arc::new(AtomicBool::new(false));
    let callbacks = Arc::new(AtomicU64::new(0));

    // Lock-free ring buffer bridging input callback -> output callback
    let (mut in_tx, mut in_rx) = rtrb::RingBuffer::<f32>::new(8192);
    let in_dev = if opts.no_input {
        None
    } else {
        pick_device(
            host.input_devices().ok(),
            host.default_input_device(),
            opts.device_hint.as_deref(),
            require_hint,
        )
        .map(|(d, _)| d)
        .filter(|d| {
            let in_name = d.name().unwrap_or_default();
            is_safe_auto_input_device(
                &in_name,
                &dev_name,
                opts.device_hint.as_deref(),
                opts.no_input,
            )
        })
    };

    let broken_in = broken.clone();
    let shared_in = shared.clone();
    let audio_core = opts.audio_core;
    let out_started = Arc::new(AtomicBool::new(false));
    let out_started_in = out_started.clone();
    // Build input stream now, but start it AFTER `RackDspProcessor` + `out_stream.play()`
    // so the ring buffer never overflows during initial IR synthesis / FFT plan startup.
    let in_stream = in_dev.and_then(|in_dev| {
        let in_default = in_dev.default_input_config().ok()?;
        let in_ranges: Vec<_> = in_dev
            .supported_input_configs()
            .map(|it| it.collect())
            .unwrap_or_default();
        let (in_cfg, _, in_ch) =
            build_low_latency_config(&in_ranges, &in_default, actual_sr, opts.buffer_size);
        let in_ch = in_ch.max(1);
        let mut rt_promoted = false;
        in_dev
            .build_input_stream(
                &in_cfg,
                move |data: &[f32], _| {
                    if !rt_promoted {
                        rt_promoted = true;
                        promote_current_thread_realtime(80, audio_core);
                    }
                    // Channel 1 = Hi-Z guitar input on MOTU M4 / interface
                    let mut dropped = false;
                    for frame in data.chunks(in_ch) {
                        if in_tx.push(frame[0]).is_err() {
                            dropped = true;
                        }
                    }
                    if dropped && out_started_in.load(Ordering::Acquire) {
                        shared_in.telemetry.xrun_count.fetch_add(1, Ordering::Relaxed);
                    }
                },
                move |err| {
                    eprintln!("Audio input stream error: {err}");
                    broken_in.store(true, Ordering::Release);
                },
                None,
            )
            .ok()
    });

    let init_ir = shared.build_initial_ir(sr as f64);
    let init_ir_b = shared.build_initial_ir_b(sr as f64);
    let mut dsp = RackDspProcessor::new(sr, &init_ir);
    dsp.set_ir_b_realtime(&init_ir_b);
    dsp.attach_telemetry_log(&shared);
    dsp.attach_recorder(&shared);
    let shared_out = shared.clone();
    let mut mono_in = vec![0.0_f32; 2048];
    let broken_out = broken.clone();
    let cb_out = callbacks.clone();
    let out_started_out = out_started.clone();
    let mut out_rt_promoted = false;

    let out_stream = out_dev
        .build_output_stream(
            &stream_cfg,
            move |data: &mut [f32], _| {
                if !out_rt_promoted {
                    out_rt_promoted = true;
                    promote_current_thread_realtime(80, audio_core);
                    out_started_out.store(true, Ordering::Release);
                }
                cb_out.fetch_add(1, Ordering::Relaxed);
                // Check lock-free IR hot-swap queue (Cab A & Cab B)
                while let Ok(pkt) = ir_rx.pop() {
                    dsp.apply_ir_packet(&pkt);
                    let _ = ir_recycle_tx.push(pkt);
                }

                let frames = data.len() / out_ch.max(1);
                if mono_in.len() < frames {
                    mono_in.resize(frames, 0.0);
                }
                for s in &mut mono_in[..frames] {
                    *s = in_rx.pop().unwrap_or(0.0);
                }

                let snap = shared_out
                    .params
                    .try_read()
                    .map(|p| p.clone())
                    .unwrap_or_default();

                dsp.process_block(&mono_in[..frames], data, out_ch, &snap, &shared_out);
            },
            move |err| {
                eprintln!("Audio output stream error: {err}");
                broken_out.store(true, Ordering::Release);
            },
            None,
        )
        .map_err(|_| "Headless Sim (Audio Stream Unavailable)".to_string())?;

    out_stream
        .play()
        .map_err(|_| "Headless Sim (Audio Stream Unavailable)".to_string())?;

    let in_stream = in_stream.and_then(|stream| {
        stream.play().ok()?;
        Some(stream)
    });

    shared.telemetry.sample_rate.store(sr, Ordering::Relaxed);
    shared
        .telemetry
        .output_channels
        .store(out_ch as f32, Ordering::Relaxed);
    if let Ok(mut name) = shared.audio_device_name.write() {
        if in_stream.is_some() {
            *name = format!("{dev_name} ({out_ch} ch @ {actual_sr} Hz, {buf_label})");
        } else {
            *name = format!("{dev_name} ({out_ch} ch @ {actual_sr} Hz, {buf_label} • mic muted)");
        }
    }

    Ok(ActiveAudioSession {
        _in_stream: in_stream,
        _out_stream: out_stream,
        device_name: dev_name,
        is_pro,
        matched_hint,
        broken,
        callbacks,
        last_callbacks: 0,
        stall_ticks: 0,
    })
}

/// Runs the real DSP processor at 48 kHz in a background thread when no audio hardware is open.
fn spawn_headless_dsp_thread(
    shared: Arc<RackShared>,
    mut ir_rx: rtrb::Consumer<IrSwapPacket>,
    mut ir_recycle_tx: rtrb::Producer<IrSwapPacket>,
) -> HeadlessSimHandle {
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = stop.clone();
    let thread = std::thread::spawn(move || {
        let sr = 48_000.0_f32;
        let block = 256usize;
        let init_ir = shared.build_initial_ir(sr as f64);
        let init_ir_b = shared.build_initial_ir_b(sr as f64);
        let mut dsp = RackDspProcessor::new(sr, &init_ir);
        dsp.set_ir_b_realtime(&init_ir_b);
        dsp.attach_telemetry_log(&shared);
        dsp.attach_recorder(&shared);
        let silence = vec![0.0_f32; block];
        let mut out = vec![0.0_f32; block * 4];
        let period = Duration::from_micros(((block as f64 / sr as f64) * 1e6) as u64);

        while !stop_bg.load(Ordering::Relaxed) {
            let t0 = Instant::now();
            while let Ok(pkt) = ir_rx.pop() {
                dsp.apply_ir_packet(&pkt);
                let _ = ir_recycle_tx.push(pkt);
            }
            let snap = shared.params.read().map(|p| p.clone()).unwrap_or_default();
            dsp.process_block(&silence, &mut out, 4, &snap, &shared);
            if let Some(rem) = period.checked_sub(t0.elapsed()) {
                std::thread::sleep(rem);
            }
        }
    });
    HeadlessSimHandle {
        stop,
        thread: Some(thread),
    }
}

#[cfg(target_os = "linux")]
fn linux_sound_card_ready(hint: Option<&str>) -> bool {
    let Ok(cards) = std::fs::read_to_string("/proc/asound/cards") else {
        return false;
    };
    if cards.contains("--- no soundcards ---") || cards.trim().is_empty() {
        return false;
    }
    if let Some(h) = hint {
        let needle = h.to_lowercase();
        cards.to_lowercase().contains(&needle)
    } else {
        true
    }
}

fn midi_subsystem_available() -> bool {
    #[cfg(target_os = "linux")]
    {
        Path::new("/dev/snd/seq").exists()
    }
    #[cfg(not(target_os = "linux"))]
    {
        true
    }
}

fn list_midi_port_names() -> Vec<String> {
    let Ok(midi_in) = midir::MidiInput::new("Obsidian-7 MIDI Probe") else {
        return Vec::new();
    };
    midi_in
        .ports()
        .iter()
        .filter_map(|p| midi_in.port_name(p).ok())
        .collect()
}

/// Listen for incoming MIDI Program Changes & Control Changes using the live
/// JSON-configurable `midi_map.json` (`CompiledMidiMap` O(1) lookup), syncing all PWA clients!
fn start_midi_listener(shared: Arc<RackShared>) -> Option<(String, midir::MidiInputConnection<()>)> {
    let midi_in = midir::MidiInput::new("Obsidian-7 Rack MIDI").ok()?;
    let ports = midi_in.ports();
    if ports.is_empty() {
        return None;
    }

    // Prefer ports mentioning MOTU, FCB, MIDI, or USB; otherwise take first port
    let port = ports
        .iter()
        .find(|p| {
            midi_in
                .port_name(p)
                .map(|n| {
                    let l = n.to_lowercase();
                    l.contains("motu") || l.contains("fcb") || l.contains("midi") || l.contains("usb")
                })
                .unwrap_or(false)
        })
        .unwrap_or(&ports[0]);

    let port_name = midi_in
        .port_name(port)
        .unwrap_or_else(|_| "MIDI In".to_string());
    if let Ok(mut n) = shared.midi_device_name.write() {
        *n = port_name.clone();
    }

    let shared_cb = shared.clone();
    let conn = midi_in
        .connect(
            port,
            "obsidian-7-fcb1010",
            move |_ts, msg, _| {
                shared_cb.handle_midi_message(msg);
            },
            (),
        )
        .ok()?;
    Some((port_name, conn))
}

/// Transparent `-0.5 dBFS` (`0.944`) stereo **gain-envelope** brickwall safety limiter.
///
/// Unlike a static post-cab waveshaper (which creates harsh unfiltered HF fizz whenever peaks
/// touch the ceiling), this applies a smooth linked stereo gain multiplier (`ceiling / env`)
/// with instant attack and 45 ms release — keeping FOH & IEMs strictly bounded `<= -0.5 dBFS`
/// with **zero post-cabinet harmonic distortion**!
#[inline(always)]
fn envelope_safety_limit_stereo(
    l: f32,
    r: f32,
    env: &mut f32,
    rel_coeff: f32,
) -> (f32, f32, f32, bool) {
    if !l.is_finite() || !r.is_finite() {
        *env = 0.0;
        return (0.0, 0.0, 0.0, true);
    }
    let pk = l.abs().max(r.abs());
    if pk > *env {
        *env = pk;
    } else {
        *env = *env * rel_coeff + pk * (1.0 - rel_coeff);
    }
    const CEILING: f32 = 0.944; // -0.5 dBFS
    if *env > CEILING {
        let g = CEILING / *env;
        let gr_db = 20.0 * (*env / CEILING).log10();
        (l * g, r * g, gr_db, false)
    } else {
        (l, r, 0.0, false)
    }
}

/// Pure scalar safety limiter kept for single-sample boundary checks & unit tests.
#[inline(always)]
pub fn safety_limit(x: f32) -> (f32, bool) {
    if !x.is_finite() {
        return (0.0, true);
    }
    let abs = x.abs();
    if abs <= 0.85 {
        return (x, false);
    }
    let over = (abs - 0.85) / 0.094;
    let limited = 0.85 + 0.094 * (over / (1.0 + over));
    (x.signum() * limited, false)
}

/// Pin process memory pages into RAM on Linux (`mlockall`) so paging can never stall audio.
pub fn pin_process_memory() {
    #[cfg(target_os = "linux")]
    unsafe {
        let _ = libc::mlockall(libc::MCL_CURRENT | libc::MCL_FUTURE);
    }
}

/// Promote ONLY the calling real-time audio I/O thread to `SCHED_FIFO` priority on Linux,
/// and optionally pin it to an isolated CPU core (e.g. Core 3 on Raspberry Pi 5),
/// leaving HTTP/WebSocket/PWA/Watchdog threads on the remaining general-purpose cores.
fn promote_current_thread_realtime(priority: i32, audio_core: Option<usize>) {
    #[cfg(target_os = "linux")]
    unsafe {
        if let Some(core) = audio_core
            && core < libc::CPU_SETSIZE as usize
        {
            let mut set: libc::cpu_set_t = std::mem::zeroed();
            libc::CPU_ZERO(&mut set);
            libc::CPU_SET(core, &mut set);
            let rc = libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &set);
            if rc != 0 {
                eprintln!("Note: could not pin audio thread to CPU core {core} (rc={rc})");
            }
        }
        let param = libc::sched_param {
            sched_priority: priority,
        };
        let _ = libc::pthread_setschedparam(libc::pthread_self(), libc::SCHED_FIFO, &param);
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (priority, audio_core);
}

/// Zero-dependency systemd notification (`READY=1`, `WATCHDOG=1`) via `$NOTIFY_SOCKET`.
pub fn sd_notify(state: &str) {
    #[cfg(unix)]
    {
        if let Some(sock_path) = std::env::var_os("NOTIFY_SOCKET") {
            let path_str = sock_path.to_string_lossy();
            // Standard filesystem socket path (systemd sets `/run/systemd/notify`)
            if !path_str.is_empty()
                && !path_str.starts_with('@')
                && let Ok(sock) = std::os::unix::net::UnixDatagram::unbound()
            {
                let _ = sock.send_to(state.as_bytes(), path_str.as_ref());
            }
        }
    }
    #[cfg(not(unix))]
    let _ = state;
}

/// Poll Pi 5 / Linux system health on the non-RT watchdog thread:
/// CPU temperature (`°C`), Pi undervoltage/thermal throttle flag, and OverlayFS Read-Only mode.
fn poll_system_health(shared: &RackShared) {
    #[cfg(target_os = "linux")]
    {
        // 1. CPU temperature in degrees C
        if let Ok(raw) = std::fs::read_to_string("/sys/class/thermal/thermal_zone0/temp")
            && let Ok(milli_c) = raw.trim().parse::<f32>()
        {
            shared
                .telemetry
                .cpu_temp_c
                .store(milli_c / 1000.0, Ordering::Relaxed);
        }

        // 2. OverlayFS Read-Only Gig Mode detection (`/` mounted as overlay)
        if let Ok(mounts) = std::fs::read_to_string("/proc/mounts") {
            let is_ro = mounts
                .lines()
                .any(|l| l.contains(" / overlay ") || l.starts_with("overlay / "));
            shared.telemetry.readonly_fs.store(is_ro, Ordering::Relaxed);
        }

        // 3. Raspberry Pi firmware undervoltage / thermal throttling check
        // Bits 0x1 (under-voltage now), 0x2 (freq capped), 0x4 (throttled now),
        // 0x10000 (under-voltage occurred), 0x40000 (throttling occurred)
        let mut throttled = false;
        let sysfs_thr = "/sys/devices/platform/soc/soc:firmware/get_throttled";
        if let Ok(raw) = std::fs::read_to_string(sysfs_thr) {
            let hex = raw.trim().trim_start_matches("0x").trim_start_matches("0X");
            if let Ok(bits) = u32::from_str_radix(hex, 16) {
                throttled = (bits & 0x5_0007) != 0;
            }
        }
        shared
            .telemetry
            .throttled_or_undervolt
            .store(throttled, Ordering::Relaxed);
    }
    #[cfg(not(target_os = "linux"))]
    let _ = shared;
}

fn db_to_gain(db: f32) -> f32 {
    10.0_f32.powf(db / 20.0)
}

/// Load a real local guitar DI if available, or synthesize a 2-second 7-string test riff loop,
/// peak-normalized cleanly to -9.0 dBFS (dead-center in the -12..-6 dBFS calibration sweet spot).
pub(crate) fn build_demo_riff(sr: f32) -> Vec<f32> {
    let mut buf: Option<Vec<f32>> = None;
    if let Ok(demo_path) = std::env::var("OBSIDIAN_DEMO_WAV") {
        let candidate = Path::new(&demo_path);
        if candidate.exists()
            && let Ok(mut reader) = hound::WavReader::open(candidate)
        {
            let spec = reader.spec();
            let ch = spec.channels.max(1) as usize;
            let raw: Vec<f32> = match spec.sample_format {
                hound::SampleFormat::Float => {
                    reader.samples::<f32>().filter_map(Result::ok).collect()
                }
                hound::SampleFormat::Int => {
                    let max = (1_i64 << (spec.bits_per_sample - 1)) as f32;
                    reader
                        .samples::<i32>()
                        .filter_map(Result::ok)
                        .map(|s| s as f32 / max)
                        .collect()
                }
            };
            let frames = raw.len() / ch;
            if frames > 1000 {
                buf = Some((0..frames).map(|i| raw[i * ch]).collect());
            }
        }
    }

    // Fallback: synthesized 7-string low-B palm-mute chug pattern
    let mut samples = buf.unwrap_or_else(|| {
        let len = (sr * 2.0) as usize;
        (0..len)
            .map(|n| {
                let t = n as f32 / sr;
                let beat = (t * 4.0) % 1.0;
                let env = (-beat * 9.0).exp();
                let b1 = (2.0 * PI * 61.74 * t).sin();
                let f2 = 0.6 * (2.0 * PI * 92.50 * t).sin();
                let h3 = 0.35 * (2.0 * PI * 185.0 * t).sin();
                let pick = 0.25 * (2.0 * PI * 1650.0 * t).sin() * (-beat * 35.0).exp();
                (b1 + f2 + h3 + pick) * 0.35 * env
            })
            .collect()
    });

    // Peak-normalize to -9.0 dBFS (0.3548) so DEMO RIFF lands right in the SWEET SPOT
    let peak = samples.iter().map(|s| s.abs()).fold(0.0_f32, f32::max);
    if peak > 1e-6 {
        let scale = 0.3548 / peak;
        for s in &mut samples {
            *s *= scale;
        }
    }
    samples
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_input_guard_blocks_laptop_and_bluetooth_mics_but_allows_usb_interfaces() {
        // Pro USB audio interfaces always allowed unless --no-input is set
        assert!(is_safe_auto_input_device("M4", "M4", None, false));
        assert!(is_safe_auto_input_device("MOTU M4", "MOTU M4", Some("M4"), false));
        assert!(is_safe_auto_input_device(
            "Scarlett 2i2 USB",
            "MacBook Pro Speakers",
            None,
            false
        ));
        assert!(!is_safe_auto_input_device("MOTU M4", "MOTU M4", Some("M4"), true));

        // Built-in MacBook mics & Bluetooth headsets blocked automatically
        assert!(!is_safe_auto_input_device(
            "MacBook Pro Microphone",
            "MacBook Pro Speakers",
            None,
            false
        ));
        assert!(!is_safe_auto_input_device(
            "Blue Moon",
            "Blue Moon",
            None,
            false
        ));
        assert!(!is_safe_auto_input_device(
            "AirPods Pro",
            "AirPods Pro",
            None,
            false
        ));
    }

    #[test]
    fn ir_channel_hot_swap_survives_audio_reconnect() {
        let (shared, _rx0, _rec0) = RackShared::new();
        let (mut rx1, _rec1) = shared.swap_ir_channel();
        shared.push_ir(vec![0.5, 0.25]);
        assert_eq!(rx1.pop().unwrap().samples, vec![0.5, 0.25]);

        // Simulate disconnect + reconnect rotating to a fresh IR channel
        let (mut rx2, _rec2) = shared.swap_ir_channel();
        shared.push_ir(vec![0.9, 0.1]);
        assert_eq!(rx2.pop().unwrap().samples, vec![0.9, 0.1]);
    }

    #[test]
    fn safety_limiter_bounds_spikes_and_heals_nans() {
        // Linear passthrough below 0.85 (-1.4 dBFS)
        let (y, nan) = safety_limit(0.5);
        assert!(!nan && (y - 0.5).abs() < 1e-6);

        // Massive +40 dB spike strictly bounded below -0.5 dBFS (0.944)
        let (hi, nan_hi) = safety_limit(100.0);
        assert!(!nan_hi && hi > 0.90 && hi < 0.9441);
        let (lo, nan_lo) = safety_limit(-100.0);
        assert!(!nan_lo && lo < -0.90 && lo > -0.9441);

        // NaN & Inf sanitized cleanly
        assert_eq!(safety_limit(f32::NAN), (0.0, true));
        assert_eq!(safety_limit(f32::INFINITY), (0.0, true));
    }

    #[test]
    fn dsp_processor_recovers_from_nan_input_and_ramps_on_channel_switch() {
        let (shared, _rx, _rec) = RackShared::new();
        let ir = shared.build_initial_ir(48_000.0);
        let mut dsp = RackDspProcessor::new(48_000.0, &ir);
        let mut params = RackParams {
            tone: crate::preset::ObsidianPreset {
                gate_thresh_db: -80.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let bad_in = vec![f32::NAN, f32::INFINITY, 0.2, -0.2];
        let mut out = vec![0.0_f32; 16];
        dsp.process_block(&bad_in, &mut out, 4, &params, &shared);
        assert!(out.iter().all(|s| s.is_finite() && s.abs() < 0.95));

        // Channel switch triggers 6 ms micro-fade starting from 0.0 (click-free!)
        params.apply_channel_defaults("acoustic");
        let clean_in = vec![0.3_f32; 64];
        let mut out2 = vec![0.0_f32; 256];
        dsp.process_block(&clean_in, &mut out2, 4, &params, &shared);
        assert!(out2.iter().all(|s| s.is_finite() && s.abs() < 0.95));
        assert!(out2[0].abs() < 1e-4, "first sample after switch should ramp from 0");
    }

    #[test]
    fn tuner_tracks_pre_gate_di_while_silently_muting_outputs() {
        let (shared, _rx, _rec) = RackShared::new();
        let sr = 48_000.0_f32;
        let ir = shared.build_initial_ir(sr as f64);
        let mut dsp = RackDspProcessor::new(sr, &ir);
        let params = RackParams {
            tuner_enabled: true,
            tuner_mute: true,
            tone: crate::preset::ObsidianPreset {
                gate_thresh_db: -20.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut out = vec![0.0_f32; 512 * 4];
        for blk in 0..16 {
            let di: Vec<f32> = (0..512)
                .map(|i| {
                    let t = (blk * 512 + i) as f32 / sr;
                    0.05 * (2.0 * PI * 61.7354 * t).sin()
                })
                .collect();
            dsp.process_block(&di, &mut out, 4, &params, &shared);
        }

        // Tuner locked accurately to 7-string Low B1 (MIDI 35, <1 cent error)
        assert_eq!(shared.telemetry.tuner_midi.load(Ordering::Relaxed), 35);
        assert!(shared.telemetry.tuner_cents.load(Ordering::Relaxed).abs() < 1.0);
        // Output bus is dead silent after 10 ms mute ramp
        let max_out = out.iter().map(|s| s.abs()).fold(0.0_f32, f32::max);
        assert!(max_out < 1e-4, "expected silent output while tuning, got {max_out}");
    }

    #[test]
    fn four_tap_capture_and_reamp_loop_and_limiter_gr_work() {
        let (shared, _rx, _rec) = RackShared::new();
        let sr = 48_000.0_f32;
        let ir = shared.build_initial_ir(sr as f64);
        let mut dsp = RackDspProcessor::new(sr, &ir);
        let mut params = RackParams {
            tone: crate::preset::ObsidianPreset {
                gate_thresh_db: -80.0,
                ..Default::default()
            },
            ..Default::default()
        };
        params.output_db = 9.0; // Push into -0.5 dBFS limiter to verify limiter_gr_db telemetry

        let di: Vec<f32> = (0..1024)
            .map(|i| 0.35 * (2.0 * PI * 110.0 * i as f32 / sr).sin())
            .collect();
        if let Ok(mut b) = shared.capture_buf.lock() {
            b.clear();
            b.reserve_exact(1024);
        }
        shared.capture_remaining.store(1024, Ordering::Release);

        let mut out = vec![0.0_f32; 1024 * 4];
        dsp.process_block(&di, &mut out, 4, &params, &shared);

        let captured = shared.capture_buf.lock().unwrap().clone();
        assert_eq!(captured.len(), 1024);
        // Every tap (raw DI, pre-cab, post-cab, stereo out) must contain non-zero finite audio
        for tap in 0..5 {
            let pk = captured.iter().map(|f| f[tap].abs()).fold(0.0_f32, f32::max);
            assert!(pk > 1e-3 && pk.is_finite(), "tap {tap} peak invalid: {pk}");
        }
        assert!(shared.telemetry.limiter_gr_db.load(Ordering::Relaxed) > 0.1);

        // Now load captured DI into `shared.captured_di` and verify `reamp_captured_di` loops it
        // even when hardware input `mono_in` is complete silence!
        *shared.captured_di.write().unwrap() = Arc::new(di);
        params.reamp_captured_di = true;
        params.output_db = 0.0;
        let silence = vec![0.0_f32; 512];
        let mut out_reamp = vec![0.0_f32; 512 * 4];
        dsp.process_block(&silence, &mut out_reamp, 4, &params, &shared);
        let pk_reamp = out_reamp.iter().map(|s| s.abs()).fold(0.0_f32, f32::max);
        assert!(pk_reamp > 0.05, "reamp_captured_di should drive amp from captured_di, got {pk_reamp}");
    }

    #[test]
    fn channel_and_ir_switch_is_click_free() {
        let (shared, _rx, _rec) = RackShared::new();
        let sr = 48_000.0_f32;
        let ir_ac = synthesize_builtin_ir(BuiltinCab::AcousticDread, sr as f64);
        let ir_ld = synthesize_builtin_ir(BuiltinCab::ShadowDark, sr as f64);
        let mut dsp = RackDspProcessor::new(sr, &ir_ac);
        let mut params = RackParams::default();
        params.apply_channel_defaults("acoustic");
        params.tone.gate_thresh_db = -80.0;
        params.tone.delay_enabled = true;
        params.tone.reverb_enabled = true;

        let di_pre: Vec<f32> = (0..8192)
            .map(|i| 0.25 * (2.0 * PI * 110.0 * i as f32 / sr).sin())
            .collect();
        let mut out_pre = vec![0.0_f32; di_pre.len() * 4];
        for (ci, chunk) in di_pre.chunks(128).enumerate() {
            dsp.process_block(chunk, &mut out_pre[ci * 512..(ci + 1) * 512], 4, &params, &shared);
        }

        // Abruptly switch from Acoustic -> Lead + swap cab IR mid-chord
        params.apply_channel_defaults("lead");
        params.tone.gate_thresh_db = -80.0;
        params.tone.delay_enabled = true;
        params.tone.reverb_enabled = true;
        dsp.set_ir_realtime(&ir_ld);

        let di_post: Vec<f32> = (8192..8192 + 1024)
            .map(|i| 0.25 * (2.0 * PI * 110.0 * i as f32 / sr).sin())
            .collect();
        let mut out_post = vec![0.0_f32; di_post.len() * 4];
        for (ci, chunk) in di_post.chunks(128).enumerate() {
            dsp.process_block(chunk, &mut out_post[ci * 512..(ci + 1) * 512], 4, &params, &shared);
        }

        // Measure max sample-to-sample step across the switch seam on both FOH & IEM
        let mut seam_foh = Vec::with_capacity(520);
        for i in (di_pre.len() - 8)..di_pre.len() {
            seam_foh.push(out_pre[i * 4]);
        }
        for i in 0..512 {
            seam_foh.push(out_post[i * 4]);
        }
        let max_jump = seam_foh
            .windows(2)
            .fold(0.0_f32, |m, w| m.max((w[1] - w[0]).abs()));
        assert!(
            max_jump < 0.16,
            "channel+IR switch produced audible discontinuity: |Δx| = {max_jump:.3}"
        );
    }

    #[test]
    fn metronome_routes_to_iem_only_on_4ch_and_stays_out_of_foh_and_recorder() {
        let dir = std::env::temp_dir().join(format!(
            "obsidian7_metro_4ch_test_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);

        let (shared, _rx, _rec) = RackShared::new_in_dir(dir.clone());
        shared.recorder.set_enabled(true).unwrap();

        let sr = 48_000.0_f32;
        let ir = shared.build_initial_ir(sr as f64);
        let mut dsp = RackDspProcessor::new(sr, &ir);
        dsp.attach_recorder(&shared);
        // Tap the exact ring buffer pushed by `process_block` to verify bit-exact zero click leak.
        let (rec_tx, mut rec_rx) = rtrb::RingBuffer::<RecorderFrame>::new(8192);
        dsp.rec_tx = Some(rec_tx);

        let params = RackParams {
            bpm: 120.0,
            click_enabled: true,
            click_meter: "4/4".to_string(),
            click_level_db: -6.0,
            ..Default::default()
        };

        let silence = vec![0.0_f32; 512];
        let mut out = vec![0.0_f32; 512 * 4];
        dsp.process_block(&silence, &mut out, 4, &params, &shared);

        let mut iem_peak = 0.0_f32;
        for frame in out.as_chunks::<4>().0 {
            // FOH Outs 1-2 MUST NEVER receive click (bit-exact 0.0 on silent input)
            assert_eq!(frame[0].to_bits(), 0.0_f32.to_bits(), "FOH L leaked click");
            assert_eq!(frame[1].to_bits(), 0.0_f32.to_bits(), "FOH R leaked click");
            iem_peak = iem_peak.max(frame[2].abs()).max(frame[3].abs());
        }
        assert!(
            iem_peak > 0.2,
            "IEM Outs 3-4 should carry audible click on Beat 1, got peak {iem_peak}"
        );
        assert_eq!(shared.telemetry.click_beat.load(Ordering::Relaxed), 1);
        assert_eq!(shared.telemetry.click_beats_per_bar.load(Ordering::Relaxed), 4);

        // Recorded wet_l / wet_r and dry MUST be bit-exact 0.0 (zero click bleed into recordings!)
        let mut popped = 0usize;
        while let Ok(frame) = rec_rx.pop() {
            assert_eq!(frame.wet_l.to_bits(), 0.0_f32.to_bits(), "recorder wet_l leaked click");
            assert_eq!(frame.wet_r.to_bits(), 0.0_f32.to_bits(), "recorder wet_r leaked click");
            assert_eq!(frame.dry.to_bits(), 0.0_f32.to_bits(), "recorder dry leaked click");
            popped += 1;
        }
        assert_eq!(popped, 512, "expected every frame pushed to recorder when enabled");

        // Muting IEMs silences click in IEM Outs 3-4 too
        let mut muted_params = params.clone();
        muted_params.iem_mute = true;
        dsp.process_block(&silence, &mut out, 4, &muted_params, &shared);
        assert!(
            out.iter().all(|s| s.to_bits() == 0.0_f32.to_bits()),
            "iem_mute must silence IEM click as well"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn metronome_audible_on_2ch_monitor_but_excluded_from_recorder() {
        let dir = std::env::temp_dir().join(format!(
            "obsidian7_metro_2ch_test_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);

        let (shared, _rx, _rec) = RackShared::new_in_dir(dir.clone());
        shared.recorder.set_enabled(true).unwrap();

        let sr = 48_000.0_f32;
        let ir = shared.build_initial_ir(sr as f64);
        let mut dsp = RackDspProcessor::new(sr, &ir);
        let (rec_tx, mut rec_rx) = rtrb::RingBuffer::<RecorderFrame>::new(8192);
        dsp.rec_tx = Some(rec_tx);

        let params = RackParams {
            bpm: 120.0,
            click_enabled: true,
            click_meter: "7/8".to_string(),
            click_level_db: -6.0,
            ..Default::default()
        };

        let silence = vec![0.0_f32; 512];
        let mut out = vec![0.0_f32; 512 * 2];
        dsp.process_block(&silence, &mut out, 2, &params, &shared);

        let mon_peak = out.iter().map(|s| s.abs()).fold(0.0_f32, f32::max);
        assert!(
            mon_peak > 0.2,
            "2-ch stereo monitor out should play audible click, got peak {mon_peak}"
        );
        assert_eq!(shared.telemetry.click_beat.load(Ordering::Relaxed), 1);
        assert_eq!(shared.telemetry.click_beats_per_bar.load(Ordering::Relaxed), 7);

        let mut popped = 0usize;
        while let Ok(frame) = rec_rx.pop() {
            assert_eq!(
                frame.wet_l.to_bits(),
                0.0_f32.to_bits(),
                "2-ch recorder wet_l must exclude monitor click"
            );
            assert_eq!(
                frame.wet_r.to_bits(),
                0.0_f32.to_bits(),
                "2-ch recorder wet_r must exclude monitor click"
            );
            assert_eq!(frame.dry.to_bits(), 0.0_f32.to_bits());
            popped += 1;
        }
        assert_eq!(popped, 512);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
