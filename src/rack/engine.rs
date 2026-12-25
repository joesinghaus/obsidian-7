//! Real-time standalone DSP engine (`cpal` 2-ch / 4-ch audio + `midir` FCB1010 MIDI).
//!
//! Runs the exact Obsidian-7 DSP chain with dual independent output buses:
//! - **Outs 1–2 (FOH PA):** Cab Sim ON + independent `MIX CUT` / `ROOM THUMP`, trim & mute
//! - **Outs 3–4 (Band IEMs):** Cab Sim ON + independent `ROOM THUMP` / `MIX CUT`, trim & mute
//! On a 2-channel stereo device (e.g., MacBook speakers), routes the IEM/monitor bus cleanly.

use crate::dsp::amp::{AmpControl, MetalAmp};
use crate::dsp::cab::CabConvolver;
use crate::dsp::chorus::StereoChorus;
use crate::dsp::delay::DuckingStereoDelay;
use crate::dsp::doubler::StereoDoubler;
use crate::dsp::drop_tune::DropTuner;
use crate::dsp::gate::NoiseGate;
use crate::dsp::harmonizer::DiatonicHarmonizer;
use crate::dsp::mark_eq::MarkGraphicEq;
use crate::dsp::phaser::StereoPhaser;
use crate::dsp::reverb::StudioReverb;
use crate::dsp::sneap_eq::PostCabPolish;
use crate::dsp::tremolo::StereoTremolo;
use crate::dsp::wah::InductorWah;
use crate::rack::state::{RackParams, RackShared};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::f32::consts::PI;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

/// Real-time 1-in -> 4-out (FOH L/R + IEM L/R) Obsidian-7 rack processor.
pub struct RackDspProcessor {
    sr: f32,
    gate: NoiseGate,
    drop_tuner: DropTuner,
    wah: InductorWah,
    amp: MetalAmp,
    mark_eq: MarkGraphicEq,
    cab: CabConvolver,
    // Independent FOH (Mix Cut) and IEM (Room Thump) post-cab chains
    foh_polish: PostCabPolish,
    iem_polish: PostCabPolish,
    foh_harm: DiatonicHarmonizer,
    iem_harm: DiatonicHarmonizer,
    foh_phaser: StereoPhaser,
    iem_phaser: StereoPhaser,
    foh_trem: StereoTremolo,
    iem_trem: StereoTremolo,
    foh_doubler: StereoDoubler,
    iem_doubler: StereoDoubler,
    foh_chorus: StereoChorus,
    iem_chorus: StereoChorus,
    foh_delay: DuckingStereoDelay,
    iem_delay: DuckingStereoDelay,
    foh_reverb: StudioReverb,
    iem_reverb: StudioReverb,
    swell_smooth: f32,
    block_buf: Vec<f32>,
    // Optional built-in demo riff buffer for testing without a guitar plugged in
    demo_buf: Vec<f32>,
    demo_pos: usize,
    in_hold_samples: u32,
}

#[derive(Debug, Clone)]
pub struct AudioOptions {
    pub device_hint: Option<String>,
    pub buffer_size: u32,
    pub sample_rate: u32,
    pub headless: bool,
}

impl Default for AudioOptions {
    fn default() -> Self {
        Self {
            device_hint: None,
            buffer_size: 128,
            sample_rate: 48_000,
            headless: false,
        }
    }
}

impl RackDspProcessor {
    pub fn new(sample_rate: f32, initial_ir: &[f32]) -> Self {
        let sr = sample_rate.max(8000.0);
        let mut cab = CabConvolver::new();
        cab.prepare(1024, initial_ir);

        let demo_buf = build_demo_riff(sr);

        Self {
            sr,
            gate: NoiseGate::new(sr),
            drop_tuner: DropTuner::new(sr),
            wah: InductorWah::new(sr),
            amp: MetalAmp::new(sr as f64),
            mark_eq: MarkGraphicEq::new(sr as f64),
            cab,
            foh_polish: PostCabPolish::new(sr),
            iem_polish: PostCabPolish::new(sr),
            foh_harm: DiatonicHarmonizer::new(sr),
            iem_harm: DiatonicHarmonizer::new(sr),
            foh_phaser: StereoPhaser::new(sr),
            iem_phaser: StereoPhaser::new(sr),
            foh_trem: StereoTremolo::new(sr),
            iem_trem: StereoTremolo::new(sr),
            foh_doubler: StereoDoubler::new(sr),
            iem_doubler: StereoDoubler::new(sr),
            foh_chorus: StereoChorus::new(sr),
            iem_chorus: StereoChorus::new(sr),
            foh_delay: DuckingStereoDelay::new(sr),
            iem_delay: DuckingStereoDelay::new(sr),
            foh_reverb: StudioReverb::new(sr),
            iem_reverb: StudioReverb::new(sr),
            swell_smooth: 1.0,
            block_buf: vec![0.0; 2048],
            demo_buf,
            demo_pos: 0,
            in_hold_samples: 0,
        }
    }

    pub fn set_ir_realtime(&mut self, ir: &[f32]) {
        self.cab.set_ir_realtime(ir);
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

        let ctrl = AmpControl {
            channel: p.amp_channel(),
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
        let mut foh_pk = 0.0_f32;
        let mut iem_pk = 0.0_f32;
        let mut last_gate = 1.0_f32;
        let mut max_chug = 0.0_f32;
        let mut max_duck = 0.0_f32;
        let mut any_wah = false;
        let mut last_harm_midi = -1_i32;
        let mut last_harm_st = 0.0_f32;
        let harm_scale = p.harm_scale_enum();
        let harm_interval = p.harm_interval_enum();
        let effective_delay_ms = p.effective_delay_ms();

        // Stage A: Gate -> Drop-Tune -> Auto-Engage Wah -> 4x Amp (+ Dual Amp) -> Mark V 5-Band EQ
        for i in 0..frames {
            let src = if p.demo_loop && !self.demo_buf.is_empty() {
                let s = self.demo_buf[self.demo_pos];
                self.demo_pos += 1;
                if self.demo_pos >= self.demo_buf.len() {
                    self.demo_pos = 0;
                }
                s
            } else {
                mono_in[i]
            };

            let dry = src * in_gain;
            in_pk = in_pk.max(dry.abs());

            let (gated, gg) = self.gate.process(dry, p.gate_thresh_db, p.gate_release_ms);
            last_gate = gg;
            if p.harm_enabled {
                self.foh_harm.analyze_di(gated);
                if out_channels >= 4 {
                    self.iem_harm.analyze_di(gated);
                }
            }

            let pitched = self.drop_tuner.process(gated, p.drop_semitones, p.drop_mix);
            let (wahed, w_act) = self.wah.process(
                pitched,
                p.wah_enabled,
                p.wah_auto_engage,
                p.wah_pos,
                p.wah_q,
            );
            any_wah |= w_act;

            let amped = self.amp.process(wahed, &ctrl);
            self.block_buf[i] = self.mark_eq.process(amped, p.mark_eq_enabled, geq);
        }

        // Stage B: Partitioned FFT Cab Convolver
        if p.cab_enabled {
            self.cab.process_block_in_place(&mut self.block_buf[..frames]);
        }

        // Stage C: Independent FOH (1-2) and IEM (3-4) post-cab + stereo FX buses
        let swell_alpha = 1.0 / (0.015 * self.sr).max(1.0);
        let run_split_iem = out_channels >= 4;

        for i in 0..frames {
            self.swell_smooth += (p.swell_pedal - self.swell_smooth) * swell_alpha;
            let swell = self.swell_smooth * self.swell_smooth;
            let cab_s = self.block_buf[i];

            // Primary stereo bus (FOH on 4-ch, or Monitor out on 2-ch MacBook testing)
            let primary_room = if run_split_iem {
                p.foh_room_thump
            } else {
                p.iem_room_thump
            };
            let (pol_f, gr_f) =
                self.foh_polish
                    .process(cab_s, p.chug_tamer, p.cab_enabled, primary_room);
            max_chug = max_chug.max(gr_f);
            let pf = pol_f * swell;

            let ((hl, hr), h_midi, h_st) = self.foh_harm.process(
                pf,
                pf,
                p.harm_enabled,
                p.harm_key,
                harm_scale,
                harm_interval,
                p.harm_mix,
            );
            last_harm_midi = h_midi;
            last_harm_st = h_st;
            let (phl, phr) = self.foh_phaser.process(
                hl,
                hr,
                p.phaser_enabled,
                p.phaser_rate_hz,
                p.phaser_depth,
                p.phaser_feedback,
                p.phaser_mix,
            );
            let (trl, trr) = self.foh_trem.process(
                phl,
                phr,
                p.trem_enabled,
                p.trem_rate_hz,
                p.trem_depth,
                p.trem_stereo,
            );
            let (dl, dr) =
                self.foh_doubler
                    .process(trl, trr, p.doubler_enabled, p.doubler_spread_ms);
            let (cl, cr) = self.foh_chorus.process(
                dl,
                dr,
                p.chorus_enabled,
                p.chorus_rate_hz,
                p.chorus_depth,
                p.chorus_mix,
            );
            let ((tl, tr), duck) = self.foh_delay.process(
                cl,
                cr,
                p.delay_enabled,
                effective_delay_ms,
                p.delay_feedback,
                p.delay_mix,
                p.delay_duck,
            );
            max_duck = max_duck.max(duck);
            let (fl, fr) = self.foh_reverb.process_with_shimmer(
                tl,
                tr,
                p.reverb_enabled,
                p.reverb_decay,
                p.reverb_tone_hz,
                p.reverb_mix,
                p.reverb_shimmer,
            );

            let out_f_l = (fl * foh_gain).clamp(-1.0, 1.0);
            let out_f_r = (fr * foh_gain).clamp(-1.0, 1.0);
            foh_pk = foh_pk.max(out_f_l.abs().max(out_f_r.abs()));

            let base = i * out_channels;
            if run_split_iem {
                // Dedicated IEM bus (Outs 3-4) with its own Room Thump / Mix Cut & trim!
                let (pol_i, _) = self.iem_polish.process(
                    cab_s,
                    p.chug_tamer,
                    p.cab_enabled,
                    p.iem_room_thump,
                );
                let pi = pol_i * swell;
                let ((ihl, ihr), _, _) = self.iem_harm.process(
                    pi,
                    pi,
                    p.harm_enabled,
                    p.harm_key,
                    harm_scale,
                    harm_interval,
                    p.harm_mix,
                );
                let (iphl, iphr) = self.iem_phaser.process(
                    ihl,
                    ihr,
                    p.phaser_enabled,
                    p.phaser_rate_hz,
                    p.phaser_depth,
                    p.phaser_feedback,
                    p.phaser_mix,
                );
                let (itrl, itrr) = self.iem_trem.process(
                    iphl,
                    iphr,
                    p.trem_enabled,
                    p.trem_rate_hz,
                    p.trem_depth,
                    p.trem_stereo,
                );
                let (idl, idr) =
                    self.iem_doubler
                        .process(itrl, itrr, p.doubler_enabled, p.doubler_spread_ms);
                let (icl, icr) = self.iem_chorus.process(
                    idl,
                    idr,
                    p.chorus_enabled,
                    p.chorus_rate_hz,
                    p.chorus_depth,
                    p.chorus_mix,
                );
                let ((itl, itr), _) = self.iem_delay.process(
                    icl,
                    icr,
                    p.delay_enabled,
                    effective_delay_ms,
                    p.delay_feedback,
                    p.delay_mix,
                    p.delay_duck,
                );
                let (il, ir) = self.iem_reverb.process_with_shimmer(
                    itl,
                    itr,
                    p.reverb_enabled,
                    p.reverb_decay,
                    p.reverb_tone_hz,
                    p.reverb_mix,
                    p.reverb_shimmer,
                );
                let out_i_l = (il * iem_gain).clamp(-1.0, 1.0);
                let out_i_r = (ir * iem_gain).clamp(-1.0, 1.0);
                iem_pk = iem_pk.max(out_i_l.abs().max(out_i_r.abs()));

                out[base] = out_f_l;
                out[base + 1] = out_f_r;
                out[base + 2] = out_i_l;
                out[base + 3] = out_i_r;
                for c in 4..out_channels {
                    out[base + c] = 0.0;
                }
            } else {
                // 2-channel stereo fallback (MacBook / stereo interface testing)
                let mon_gain = if p.iem_mute {
                    0.0
                } else {
                    out_gain * db_to_gain(p.iem_trim_db)
                };
                let ml = (fl * mon_gain).clamp(-1.0, 1.0);
                let mr = (fr * mon_gain).clamp(-1.0, 1.0);
                iem_pk = iem_pk.max(ml.abs().max(mr.abs()));
                out[base] = ml;
                if out_channels >= 2 {
                    out[base + 1] = mr;
                }
            }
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
        t.gate_gain.store(last_gate, Ordering::Relaxed);
        t.chug_gr_db.store(max_chug, Ordering::Relaxed);
        t.delay_duck_db.store(max_duck, Ordering::Relaxed);
        t.wah_active.store(any_wah, Ordering::Relaxed);
        t.harm_detected_midi
            .store(if p.harm_enabled { last_harm_midi } else { -1 }, Ordering::Relaxed);
        t.harm_shift_st
            .store(if p.harm_enabled { last_harm_st } else { 0.0 }, Ordering::Relaxed);
        t.cpu_pct
            .store(t.cpu_pct.load(Ordering::Relaxed) * 0.985 + cpu * 0.015, Ordering::Relaxed);
    }
}

/// Active audio + MIDI runtime handles (keep alive for duration of server).
pub struct RackHardwareHandles {
    _in_stream: Option<cpal::Stream>,
    _out_stream: Option<cpal::Stream>,
    _midi_conn: Option<midir::MidiInputConnection<()>>,
}

/// Pick the best audio device:
/// 1. Explicit `--audio-device <substring>` if provided
/// 2. Auto-prefer USB pro-audio interfaces (MOTU M4/M2, UMC404HD, Scarlett, Audient, SSL) over HDMI/built-in
/// 3. OS default device fallback
fn pick_device<I: Iterator<Item = cpal::Device>>(
    devices: Option<I>,
    default_dev: Option<cpal::Device>,
    hint: Option<&str>,
) -> Option<cpal::Device> {
    let list: Vec<cpal::Device> = devices.map(|it| it.collect()).unwrap_or_default();
    if let Some(h) = hint {
        let needle = h.to_lowercase();
        if let Some(d) = list.iter().find(|d| {
            d.name()
                .map(|n| n.to_lowercase().contains(&needle))
                .unwrap_or(false)
        }) {
            return Some(d.clone());
        }
    }

    const PREFERRED: &[&str] = &[
        "motu", "m4", "m2", "umc", "scarlett", "focusrite", "audient", "evo", "ssl", "pisound",
        "usb audio",
    ];
    for kw in PREFERRED {
        if let Some(d) = list.iter().find(|d| {
            d.name()
                .map(|n| {
                    let l = n.to_lowercase();
                    l.contains(kw) && !l.contains("hdmi")
                })
                .unwrap_or(false)
        }) {
            return Some(d.clone());
        }
    }
    default_dev.or_else(|| list.into_iter().next())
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

/// Start live `cpal` audio I/O (auto-selecting MOTU M4 / USB audio at fixed low latency) + `midir` FCB1010 MIDI.
pub fn start_hardware(
    shared: Arc<RackShared>,
    mut ir_rx: rtrb::Consumer<Vec<f32>>,
    mut ir_recycle_tx: rtrb::Producer<Vec<f32>>,
    opts: AudioOptions,
) -> RackHardwareHandles {
    // 1. Start MIDI listener for FCB1010 (or any attached MIDI controller)
    let midi_conn = start_midi_listener(shared.clone());

    if opts.headless {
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
        spawn_headless_dsp_thread(shared, ir_rx, ir_recycle_tx);
        return RackHardwareHandles {
            _in_stream: None,
            _out_stream: None,
            _midi_conn: midi_conn,
        };
    }

    // 2. Start live CPAL audio I/O (preferring MOTU M4 / USB audio over HDMI)
    let host = cpal::default_host();
    let out_dev = match pick_device(
        host.output_devices().ok(),
        host.default_output_device(),
        opts.device_hint.as_deref(),
    ) {
        Some(d) => d,
        None => {
            if let Ok(mut name) = shared.audio_device_name.write() {
                *name = "No Audio Device (Headless Sim)".to_string();
            }
            spawn_headless_dsp_thread(shared, ir_rx, ir_recycle_tx);
            return RackHardwareHandles {
                _in_stream: None,
                _out_stream: None,
                _midi_conn: midi_conn,
            };
        }
    };

    let dev_name = out_dev.name().unwrap_or_else(|_| "Default Audio".to_string());
    let out_default = match out_dev.default_output_config() {
        Ok(c) => c,
        Err(_) => {
            if let Ok(mut name) = shared.audio_device_name.write() {
                *name = "Headless Sim (48 kHz • 4-Out FOH+IEM)".to_string();
            }
            shared.telemetry.sample_rate.store(48_000.0, Ordering::Relaxed);
            shared.telemetry.output_channels.store(4.0, Ordering::Relaxed);
            spawn_headless_dsp_thread(shared, ir_rx, ir_recycle_tx);
            return RackHardwareHandles {
                _in_stream: None,
                _out_stream: None,
                _midi_conn: midi_conn,
            };
        }
    };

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
    shared.telemetry.sample_rate.store(sr, Ordering::Relaxed);
    shared
        .telemetry
        .output_channels
        .store(out_ch as f32, Ordering::Relaxed);
    if let Ok(mut name) = shared.audio_device_name.write() {
        *name = format!("{dev_name} ({out_ch} ch @ {actual_sr} Hz, {buf_label})");
    }

    // Lock-free ring buffer bridging input callback -> output callback
    let (mut in_tx, mut in_rx) = rtrb::RingBuffer::<f32>::new(8192);
    let in_dev = pick_device(
        host.input_devices().ok(),
        host.default_input_device(),
        opts.device_hint.as_deref(),
    );
    // Safety guard: never auto-open a built-in laptop microphone into built-in speakers
    // (causes instant acoustic feedback through a high-gain guitar amp!).
    let out_lower = dev_name.to_lowercase();
    let in_dev = in_dev.filter(|d| {
        if opts.device_hint.is_some() {
            return true;
        }
        let in_name = d.name().unwrap_or_default().to_lowercase();
        let is_builtin_mic = in_name.contains("macbook")
            || in_name.contains("built-in")
            || in_name.contains("microphone")
            || in_name.contains("mic");
        let is_builtin_spk = out_lower.contains("macbook")
            || out_lower.contains("built-in")
            || out_lower.contains("speakers");
        !(is_builtin_mic && is_builtin_spk)
    });
    let in_stream = in_dev.and_then(|in_dev| {
        let in_default = in_dev.default_input_config().ok()?;
        let in_ranges: Vec<_> = in_dev
            .supported_input_configs()
            .map(|it| it.collect())
            .unwrap_or_default();
        let (in_cfg, _, in_ch) =
            build_low_latency_config(&in_ranges, &in_default, actual_sr, opts.buffer_size);
        let in_ch = in_ch.max(1);
        let stream = in_dev
            .build_input_stream(
                &in_cfg,
                move |data: &[f32], _| {
                    // Channel 1 = Hi-Z guitar input on MOTU M4 / interface
                    for frame in data.chunks(in_ch) {
                        let _ = in_tx.push(frame[0]);
                    }
                },
                |err| eprintln!("Audio input stream error: {err}"),
                None,
            )
            .ok()?;
        let _ = stream.play();
        Some(stream)
    });
    if in_stream.is_none() {
        if let Ok(mut name) = shared.audio_device_name.write() {
            *name = format!("{dev_name} ({out_ch} ch @ {actual_sr} Hz, {buf_label} • mic muted)");
        }
    }

    let init_ir = shared.build_initial_ir(sr as f64);
    let mut dsp = RackDspProcessor::new(sr, &init_ir);
    let shared_out = shared.clone();
    let mut mono_in = vec![0.0_f32; 2048];

    let out_stream = out_dev
        .build_output_stream(
            &stream_cfg,
            move |data: &mut [f32], _| {
                // Check lock-free IR hot-swap queue
                while let Ok(new_ir) = ir_rx.pop() {
                    dsp.set_ir_realtime(&new_ir);
                    let _ = ir_recycle_tx.push(new_ir);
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
            |err| eprintln!("Audio output stream error: {err}"),
            None,
        )
        .ok();

    if let Some(ref s) = out_stream {
        let _ = s.play();
    } else {
        if let Ok(mut name) = shared.audio_device_name.write() {
            *name = "Headless Sim (Audio Stream Unavailable)".to_string();
        }
    }

    RackHardwareHandles {
        _in_stream: in_stream,
        _out_stream: out_stream,
        _midi_conn: midi_conn,
    }
}

/// Runs the real DSP processor at 48 kHz in a background thread when no audio hardware is open.
fn spawn_headless_dsp_thread(
    shared: Arc<RackShared>,
    mut ir_rx: rtrb::Consumer<Vec<f32>>,
    mut ir_recycle_tx: rtrb::Producer<Vec<f32>>,
) {
    std::thread::spawn(move || {
        let sr = 48_000.0_f32;
        let block = 256usize;
        let init_ir = shared.build_initial_ir(sr as f64);
        let mut dsp = RackDspProcessor::new(sr, &init_ir);
        let silence = vec![0.0_f32; block];
        let mut out = vec![0.0_f32; block * 4];
        let period = std::time::Duration::from_micros(((block as f64 / sr as f64) * 1e6) as u64);

        loop {
            let t0 = Instant::now();
            while let Ok(new_ir) = ir_rx.pop() {
                dsp.set_ir_realtime(&new_ir);
                let _ = ir_recycle_tx.push(new_ir);
            }
            let snap = shared.params.read().map(|p| p.clone()).unwrap_or_default();
            dsp.process_block(&silence, &mut out, 4, &snap, &shared);
            if let Some(rem) = period.checked_sub(t0.elapsed()) {
                std::thread::sleep(rem);
            }
        }
    });
}

/// Listen for FCB1010 MIDI Program Changes (`PC 0–3`), Expression Pedals (`CC 4/11/27` Wah, `CC 7` Swell),
/// and Stompbox Toggles (`CC 20–26`), immediately syncing all connected Android PWA clients!
fn start_midi_listener(shared: Arc<RackShared>) -> Option<midir::MidiInputConnection<()>> {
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
    midi_in
        .connect(
            port,
            "obsidian-7-fcb1010",
            move |_ts, msg, _| {
                if msg.is_empty() {
                    return;
                }
                let status = msg[0] & 0xF0;
                match status {
                    // Program Change: Song Mode (Bank×4 or Scenes 0-3) or Classic Channels (PC 0-3)
                    0xC0 if msg.len() >= 2 => {
                        shared_cb.handle_midi_pc(msg[1]);
                    }
                    // Control Change (CC)
                    0xB0 if msg.len() >= 3 => {
                        let cc = msg[1];
                        let val = (msg[2] as f32 / 127.0).clamp(0.0, 1.0);
                        let on = msg[2] >= 64;
                        match cc {
                            31 if on => {
                                let _ = shared_cb.step_song(-1);
                            }
                            32 if on => {
                                let _ = shared_cb.step_song(1);
                            }
                            64 if on => {
                                let _ = shared_cb.trigger_tap_tempo();
                            }
                            _ => {
                                let mut changed = true;
                                if let Ok(mut p) = shared_cb.params.write() {
                                    match cc {
                                        4 | 11 | 27 => p.wah_pos = val,
                                        7 => p.swell_pedal = val,
                                        20 => p.boost = on,
                                        21 => p.mark_eq_enabled = on,
                                        22 => p.doubler_enabled = on,
                                        23 => p.chorus_enabled = on,
                                        24 => p.delay_enabled = on,
                                        25 => p.reverb_enabled = on,
                                        26 => p.iem_room_thump = on,
                                        28 => p.harm_enabled = on,
                                        29 => p.phaser_enabled = on,
                                        30 => p.trem_enabled = on,
                                        _ => changed = false,
                                    }
                                }
                                if changed {
                                    shared_cb.broadcast_state();
                                }
                            }
                        }
                    }
                    _ => {}
                }
            },
            (),
        )
        .ok()
}

fn db_to_gain(db: f32) -> f32 {
    10.0_f32.powf(db / 20.0)
}

/// Load a real local guitar DI if available, or synthesize a 2-second 7-string test riff loop,
/// peak-normalized cleanly to -9.0 dBFS (dead-center in the -12..-6 dBFS calibration sweet spot).
fn build_demo_riff(sr: f32) -> Vec<f32> {
    let mut buf: Option<Vec<f32>> = None;
    let candidate = Path::new("/Users/jakobo/guit sample/131 Record-1.wav");
    if candidate.exists() {
        if let Ok(mut reader) = hound::WavReader::open(candidate) {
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
