//! **Obsidian-7** — 3-Channel 7-String Metal Guitar Amplifier & Rack (VST3 & CLAP).
//!
//! Full zero-allocation real-time signal chain:
//! `Input -> DI Noise Gate -> Drop-Tune Pitch Shifter -> Auto-Engage Inductor Wah ->`
//! `Switchable Boost (OD808 / Grind 33 / TC Pre) -> 4x Oversampled 3-Channel Amp`
//! `(+ Parallel Dual-Amp Blend) -> Mesa Mark V 5-Band Graphic EQ -> Partitioned FFT`
//! `Cab IR Convolver -> 170 Hz Dynamic Chug Tamer + Room Thump / Mix Cut ->`
//! `Live Stereo Doubler -> Analog BBD Chorus -> Ducking Stereo Delay (Trails) ->`
//! `Dattorro Studio Reverb (Trails) -> Master Output`
//!
//! Includes real-time MIDI input (`Program Change 0/1/2` = Clean/Rhythm/Lead,
//! `CC 4 / CC 11` = Auto-Engage Expression Wah).

pub mod dsp;
#[cfg(feature = "plugin")]
pub mod editor;
pub mod midi_map;
#[cfg(feature = "plugin")]
pub mod params;
pub mod preset;
#[cfg(feature = "rack")]
pub mod rack;

#[cfg(feature = "plugin")]
mod plugin_host {
use crate::dsp::amp::{AmpChannel, AmpControl, MetalAmp};
use crate::dsp::cab::{
    BuiltinCab, CabConvolver, IrSwapPacket, align_ir_to_reference, load_wav_ir,
    mix_dual_cab_stereo, synthesize_builtin_ir,
};
use crate::dsp::compressor::PreAmpCompressor;
use crate::dsp::delay::DelaySubdivision;
use crate::dsp::drop_tune::DropTuner;
use crate::dsp::fx_chain::{StereoFxChain, StereoFxParams};
use crate::dsp::gate::NoiseGate;
use crate::dsp::harmonizer::{HarmInterval, HarmScale};
use crate::dsp::mark_eq::MarkGraphicEq;
use crate::dsp::sneap_eq::PostCabPolish;
use crate::dsp::tuner::ChromaticTuner;
use crate::dsp::wah::InductorWah;
use crate::editor::ObsidianEguiApp;
use crate::midi_map::{
    CompiledMidiMap, MidiCcAction, MidiMap, channel_plugin_scene_index, default_midi_map_path,
};
use crate::params::{IrSwapGuiHandle, ObsidianParams, SharedTelemetry};
use nice_plug::prelude::*;
use nice_plug_egui::{EguiEditor, EguiNiceSettings, RepaintNotifier, create_egui_editor};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

pub struct Obsidian7 {
    params: Arc<ObsidianParams>,
    telemetry: Arc<SharedTelemetry>,
    repaint_notifier: RepaintNotifier,

    // Lock-free IR hot-swap queues (GUI -> Audio and Audio -> GUI for zero-RT-dealloc)
    ir_gui_handle: Arc<IrSwapGuiHandle>,
    ir_rx: rtrb::Consumer<IrSwapPacket>,
    ir_recycle_tx: rtrb::Producer<IrSwapPacket>,

    // Dual-channel pre-cab DSP instances (supports mono-to-stereo & stereo tracking)
    gates: [NoiseGate; 2],
    drop_tuners: [DropTuner; 2],
    wahs: [InductorWah; 2],
    comps: [PreAmpCompressor; 2],
    amps: [MetalAmp; 2],
    mark_eqs: [MarkGraphicEq; 2],
    cabs: [CabConvolver; 2],
    cabs_b: [CabConvolver; 2],
    post_eqs: [PostCabPolish; 2],

    // Unified Stereo Post-FX Rack (identical to `obsidian-rack`)
    fx: StereoFxChain,

    // Pre-gate Chromatic Tuner + click-free 10 ms Mute-to-Tune
    tuner: ChromaticTuner,
    tuner_mute_smooth: f32,

    // Real-time JSON-configurable MIDI map & overrides (O(1) zero-allocation lookup table)
    midi_map: CompiledMidiMap,
    midi_wah_pos: Option<f32>,
    last_param_wah_pos: f32,
    midi_swell_target: f32,
    midi_swell_smooth: f32,
    midi_channel_override: Option<AmpChannel>,
    last_param_channel: AmpChannel,
    last_active_channel: Option<AmpChannel>,
    switch_fade_pos: u32,
    switch_fade_len: u32,
    prev_pre_fx: [f32; 2],
    switch_hold_pre_fx: [f32; 2],
    midi_fx_override: [Option<bool>; 11],
    last_param_fx: [bool; 11],

    // Pre-allocated audio-thread work buffers
    block_buf: [Vec<f32>; 2],
    block_buf_b: [Vec<f32>; 2],
    sample_rate: f32,
    last_cab_preset: BuiltinCab,
    input_hold_samples: u32,
}

impl Default for Obsidian7 {
    fn default() -> Self {
        let (to_audio, ir_rx) = rtrb::RingBuffer::new(16);
        let (ir_recycle_tx, from_audio) = rtrb::RingBuffer::new(16);

        let sr = 48_000.0;
        Self {
            params: Arc::new(ObsidianParams::default()),
            telemetry: Arc::new(SharedTelemetry::default()),
            repaint_notifier: RepaintNotifier::new(),
            ir_gui_handle: Arc::new(IrSwapGuiHandle {
                to_audio: Mutex::new(to_audio),
                from_audio: Mutex::new(from_audio),
                last_ir_a: Mutex::new(Vec::new()),
                last_ir_b_raw: Mutex::new(Vec::new()),
            }),
            ir_rx,
            ir_recycle_tx,
            gates: [NoiseGate::new(sr), NoiseGate::new(sr)],
            drop_tuners: [DropTuner::new(sr), DropTuner::new(sr)],
            wahs: [InductorWah::new(sr), InductorWah::new(sr)],
            comps: [PreAmpCompressor::new(sr), PreAmpCompressor::new(sr)],
            amps: [MetalAmp::new(sr as f64), MetalAmp::new(sr as f64)],
            mark_eqs: [MarkGraphicEq::new(sr as f64), MarkGraphicEq::new(sr as f64)],
            cabs: [CabConvolver::new(), CabConvolver::new()],
            cabs_b: [CabConvolver::new(), CabConvolver::new()],
            post_eqs: [PostCabPolish::new(sr), PostCabPolish::new(sr)],
            fx: StereoFxChain::new(sr),
            tuner: ChromaticTuner::new(sr),
            tuner_mute_smooth: 1.0,
            midi_map: MidiMap::load_or_default(&default_midi_map_path()).compile(),
            midi_wah_pos: None,
            last_param_wah_pos: 0.0,
            midi_swell_target: 1.0,
            midi_swell_smooth: 1.0,
            midi_channel_override: None,
            last_param_channel: AmpChannel::Rhythm,
            last_active_channel: None,
            switch_fade_pos: (sr * 0.006).round().max(1.0) as u32,
            switch_fade_len: (sr * 0.006).round().max(1.0) as u32,
            prev_pre_fx: [0.0; 2],
            switch_hold_pre_fx: [0.0; 2],
            midi_fx_override: [None; 11],
            last_param_fx: [
                true, false, false, false, false, false, true, false, false, false, false,
            ],
            block_buf: [Vec::new(), Vec::new()],
            block_buf_b: [Vec::new(), Vec::new()],
            sample_rate: sr,
            last_cab_preset: BuiltinCab::ObsidianV30,
            input_hold_samples: 0,
        }
    }
}

impl Obsidian7 {
    /// Load either the persisted custom `.wav` IR or the selected built-in studio cab IR.
    fn build_initial_ir(&self, sample_rate: f64) -> Vec<f32> {
        let saved_path = self
            .params
            .custom_ir_path
            .lock()
            .ok()
            .and_then(|p| p.clone());

        if let Some(path_str) = saved_path
            && let Ok(loaded) = load_wav_ir(Path::new(&path_str), sample_rate)
        {
            if let Ok(mut label) = self.telemetry.active_ir_label.lock() {
                *label = loaded.name;
            }
            if let Ok(mut status) = self.telemetry.ir_status_msg.lock() {
                *status = "Custom .WAV IR restored".to_string();
            }
            return loaded.samples;
        }

        let preset: BuiltinCab = self.params.builtin_cab.value().into();
        if let Ok(mut label) = self.telemetry.active_ir_label.lock() {
            *label = preset.name().to_string();
        }
        synthesize_builtin_ir(preset, sample_rate)
    }

    fn build_initial_ir_b(&self, sample_rate: f64, ref_ir_a: &[f32]) -> Vec<f32> {
        let saved_path = self
            .params
            .custom_ir_b_path
            .lock()
            .ok()
            .and_then(|p| p.clone());

        let raw_b = if let Some(path_str) = saved_path {
            if let Ok(loaded) = load_wav_ir(Path::new(&path_str), sample_rate) {
                if let Ok(mut label) = self.telemetry.active_ir_b_label.lock() {
                    *label = loaded.name;
                }
                loaded.samples
            } else {
                let preset: BuiltinCab = self.params.builtin_cab_b.value().into();
                if let Ok(mut label) = self.telemetry.active_ir_b_label.lock() {
                    *label = preset.name().to_string();
                }
                synthesize_builtin_ir(preset, sample_rate)
            }
        } else {
            let preset: BuiltinCab = self.params.builtin_cab_b.value().into();
            if let Ok(mut label) = self.telemetry.active_ir_b_label.lock() {
                *label = preset.name().to_string();
            }
            synthesize_builtin_ir(preset, sample_rate)
        };

        if let Ok(mut b) = self.ir_gui_handle.last_ir_b_raw.lock() {
            *b = raw_b.clone();
        }
        if self.params.cab_auto_align.value() && !ref_ir_a.is_empty() {
            align_ir_to_reference(ref_ir_a, &raw_b)
        } else {
            raw_b
        }
    }
}

impl Plugin for Obsidian7 {
    const NAME: &'static str = "Obsidian-7";
    const VENDOR: &'static str = "Obsidian Audio";
    const URL: &'static str = "https://github.com/obsidian-audio/obsidian-7";
    const EMAIL: &'static str = "dev@obsidianaudio.local";
    const VERSION: &'static str = env!("CARGO_PKG_VERSION");

    // Support stereo (default for DAW tracks), mono-in/stereo-out, and mono
    const AUDIO_IO_LAYOUTS: &'static [AudioIOLayout] = &[
        AudioIOLayout {
            main_input_channels: NonZeroU32::new(2),
            main_output_channels: NonZeroU32::new(2),
            ..AudioIOLayout::const_default()
        },
        AudioIOLayout {
            main_input_channels: NonZeroU32::new(1),
            main_output_channels: NonZeroU32::new(2),
            ..AudioIOLayout::const_default()
        },
        AudioIOLayout {
            main_input_channels: NonZeroU32::new(1),
            main_output_channels: NonZeroU32::new(1),
            ..AudioIOLayout::const_default()
        },
    ];

    const MIDI_INPUT: MidiConfig = MidiConfig::MidiCCs;
    const SAMPLE_ACCURATE_AUTOMATION: bool = false;

    type Editor = EguiEditor<ObsidianEguiApp>;
    type SysExMessage = ();
    type BackgroundTask = ();

    fn params(&self) -> Arc<dyn Params> {
        self.params.clone()
    }

    fn editor(&mut self, _async_executor: AsyncExecutor<Self>) -> Option<Self::Editor> {
        let app = ObsidianEguiApp::new(
            self.params.clone(),
            self.telemetry.clone(),
            self.ir_gui_handle.clone(),
        );
        create_egui_editor(
            self.params.editor_state.clone(),
            self.repaint_notifier.clone(),
            EguiNiceSettings::new().with_tile("Obsidian-7 — 7-String Metal Amplifier"),
            app,
        )
    }

    fn activate(
        &mut self,
        _audio_io_layout: &AudioIOLayout,
        buffer_config: &BufferConfig,
        _context: &mut impl ActivateContext<Self>,
    ) -> bool {
        self.sample_rate = buffer_config.sample_rate.max(8000.0);
        self.switch_fade_len = (self.sample_rate * 0.006).round().max(1.0) as u32;
        self.switch_fade_pos = self.switch_fade_len;
        self.prev_pre_fx = [0.0; 2];
        self.switch_hold_pre_fx = [0.0; 2];
        self.telemetry
            .sample_rate
            .store(self.sample_rate, Ordering::Relaxed);

        let max_len = (buffer_config.max_buffer_size as usize).max(256);
        let initial_ir = self.build_initial_ir(self.sample_rate as f64);
        if let Ok(mut a) = self.ir_gui_handle.last_ir_a.lock() {
            *a = initial_ir.clone();
        }
        let initial_ir_b = self.build_initial_ir_b(self.sample_rate as f64, &initial_ir);
        self.last_cab_preset = self.params.builtin_cab.value().into();

        for ch in 0..2 {
            self.gates[ch].set_sample_rate(self.sample_rate);
            self.drop_tuners[ch].set_sample_rate(self.sample_rate);
            self.wahs[ch].set_sample_rate(self.sample_rate);
            self.comps[ch].set_sample_rate(self.sample_rate);
            self.amps[ch].set_sample_rate(self.sample_rate as f64);
            self.mark_eqs[ch].set_sample_rate(self.sample_rate as f64);
            self.cabs[ch].prepare(max_len, &initial_ir);
            self.cabs_b[ch].prepare(max_len, &initial_ir_b);
            self.post_eqs[ch].set_sample_rate(self.sample_rate);
            self.block_buf[ch].resize(max_len, 0.0);
            self.block_buf_b[ch].resize(max_len, 0.0);
        }
        self.fx.set_sample_rate(self.sample_rate);
        self.tuner.set_sample_rate(self.sample_rate);

        true
    }

    fn reset(&mut self) {
        for ch in 0..2 {
            self.gates[ch].reset();
            self.drop_tuners[ch].reset();
            self.wahs[ch].reset();
            self.comps[ch].reset();
            self.amps[ch].reset();
            self.mark_eqs[ch].reset();
            self.cabs[ch].reset();
            self.cabs_b[ch].reset();
            self.post_eqs[ch].reset();
        }
        self.fx.reset();
        self.tuner.reset();
        self.tuner_mute_smooth = 1.0;
    }

    fn process(
        &mut self,
        buffer: &mut Buffer,
        _aux: &mut AuxiliaryBuffers,
        context: &mut impl ProcessContext<Self>,
    ) -> ProcessStatus {
        // 0. Handle incoming MIDI footswitch & expression pedal events via zero-alloc CompiledMidiMap
        while let Some(event) = context.next_event() {
            match event {
                NoteEvent::MidiCC {
                    channel, cc, value, ..
                } => {
                    if !self.midi_map.accepts_channel(channel) {
                        continue;
                    }
                    if let Some(action) = self.midi_map.cc_action(cc) {
                        match action {
                            MidiCcAction::Wah => {
                                self.midi_wah_pos = Some(self.midi_map.map_wah_norm(value));
                            }
                            MidiCcAction::VolumeSwell => {
                                self.midi_swell_target = self.midi_map.map_swell_norm(value);
                            }
                            MidiCcAction::Tuner => {
                                let state = self.midi_map.is_toggle_on_norm(value);
                                self.telemetry.tuner_enabled.store(state, Ordering::Relaxed);
                            }
                            _ => {
                                if let Some(idx) = action.fx_slot_index() {
                                    let state = self.midi_map.is_toggle_on_norm(value);
                                    self.midi_fx_override[idx] = Some(state);
                                    self.telemetry.pending_midi_fx[idx]
                                        .store(if state { 1 } else { 0 }, Ordering::Relaxed);
                                }
                            }
                        }
                    }
                }
                NoteEvent::MidiProgramChange {
                    channel, program, ..
                } => {
                    if !self.midi_map.accepts_channel(channel) {
                        continue;
                    }
                    if let Some(ch) = self.midi_map.program_channel(program) {
                        self.midi_channel_override = Some(ch);
                        self.telemetry
                            .pending_midi_scene
                            .store(channel_plugin_scene_index(ch), Ordering::Relaxed);
                    }
                }
                _ => {}
            }
        }

        // Read DAW host transport BPM (falls back to 120 BPM when standalone/stopped)
        let host_bpm = context
            .transport()
            .tempo
            .map(|t| (t as f32).clamp(40.0, 260.0))
            .unwrap_or(120.0);
        self.telemetry.host_bpm.store(host_bpm, Ordering::Relaxed);
        let delay_subdiv: DelaySubdivision = self.params.delay_sync.value().into();

        // 1. Check lock-free IR hot-swap queue (Cab A & Cab B; zero alloc/dealloc)
        while let Ok(pkt) = self.ir_rx.pop() {
            if pkt.slot == 0 {
                self.cabs[0].set_ir_realtime(&pkt.samples);
                self.cabs[1].set_ir_realtime(&pkt.samples);
            } else {
                self.cabs_b[0].set_ir_realtime(&pkt.samples);
                self.cabs_b[1].set_ir_realtime(&pkt.samples);
            }
            self.switch_hold_pre_fx = self.prev_pre_fx;
            self.switch_fade_pos = 0;
            let _ = self.ir_recycle_tx.push(pkt);
        }

        let num_samples = buffer.samples();
        let num_channels = buffer.channels().min(2);
        if num_samples == 0 || num_channels == 0 {
            return ProcessStatus::Normal;
        }

        // Resolve channel (GUI/DAW param wins if user moved it after MIDI PC)
        let param_channel: AmpChannel = self.params.channel.value().into();
        if param_channel != self.last_param_channel {
            self.last_param_channel = param_channel;
            self.midi_channel_override = None;
        }
        let channel = self.midi_channel_override.unwrap_or(param_channel);
        if let Some(prev_ch) = self.last_active_channel
            && prev_ch != channel
        {
            self.switch_hold_pre_fx = self.prev_pre_fx;
            self.switch_fade_pos = 0;
        }
        self.last_active_channel = Some(channel);

        // Snapshot discrete switches (GUI/DAW param change clears any prior MIDI CC override)
        let param_fx = [
            self.params.boost.value(),
            self.params.mark_eq_enabled.value(),
            self.params.doubler_enabled.value(),
            self.params.chorus_enabled.value(),
            self.params.delay_enabled.value(),
            self.params.reverb_enabled.value(),
            self.params.room_thump.value(),
            self.params.harm_enabled.value(),
            self.params.phaser_enabled.value(),
            self.params.trem_enabled.value(),
            self.params.comp_enabled.value(),
        ];
        for (idx, &val) in param_fx.iter().enumerate() {
            if val != self.last_param_fx[idx] {
                self.last_param_fx[idx] = val;
                self.midi_fx_override[idx] = None;
            }
        }
        let boost = self.midi_fx_override[0].unwrap_or(param_fx[0]);
        let mark_eq_on = self.midi_fx_override[1].unwrap_or(param_fx[1]);
        let doubler_on = self.midi_fx_override[2].unwrap_or(param_fx[2]);
        let chorus_on = self.midi_fx_override[3].unwrap_or(param_fx[3]);
        let delay_on = self.midi_fx_override[4].unwrap_or(param_fx[4]);
        let reverb_on = self.midi_fx_override[5].unwrap_or(param_fx[5]);
        let room_thump = self.midi_fx_override[6].unwrap_or(param_fx[6]);
        let harm_on = self.midi_fx_override[7].unwrap_or(param_fx[7]);
        let phaser_on = self.midi_fx_override[8].unwrap_or(param_fx[8]);
        let trem_on = self.midi_fx_override[9].unwrap_or(param_fx[9]);
        let comp_on = self.midi_fx_override[10].unwrap_or(param_fx[10]);

        let harm_key = self.params.harm_key.value();
        let harm_scale: HarmScale = self.params.harm_scale.value().into();
        let harm_interval: HarmInterval = self.params.harm_interval.value().into();

        let boost_mode = self.params.boost_mode.value().into();
        let dual_amp = self.params.dual_amp_enabled.value();
        let dual_voice = self.params.dual_amp_voice.value().into();
        let drop_semi = self.params.drop_semitones.value();
        let wah_on = self.params.wah_enabled.value();
        let wah_auto = self.params.wah_auto_engage.value();
        let cab_enabled = self.params.cab_enabled.value();
        let dual_cab = cab_enabled && self.params.dual_cab_enabled.value();
        let oversample = self.params.oversample_4x.value();
        let tuner_on = self.telemetry.tuner_enabled.load(Ordering::Relaxed);
        let tuner_mute = self.telemetry.tuner_mute.load(Ordering::Relaxed);

        let channel_slices = buffer.as_slice();
        let max_chunk = self.block_buf[0].len().max(1);
        let mut offset = 0;

        let mut in_peak = 0.0_f32;
        let mut out_peak = 0.0_f32;
        let mut last_gate_gain = 1.0_f32;
        let mut max_comp_gr = 0.0_f32;
        let mut max_chug_gr = 0.0_f32;
        let mut max_delay_duck = 0.0_f32;
        let mut any_wah_active = false;
        let mut last_harm_midi = -1_i32;
        let mut last_harm_st = 0.0_f32;

        while offset < num_samples {
            let chunk = (num_samples - offset).min(max_chunk);

            // Step A: Gate -> Drop-Tune -> Auto-Engage Wah -> 4x Amp (+ Dual Amp) -> Mark V 5-Band EQ
            for i in 0..chunk {
                let in_gain = util::db_to_gain(self.params.input_db.smoothed.next());
                let gate_thresh = self.params.gate_thresh_db.smoothed.next();
                let gate_rel = self.params.gate_release_ms.smoothed.next();
                let drop_mix = self.params.drop_mix.smoothed.next();
                let param_wah_pos = self.params.wah_pos.smoothed.next();
                if (param_wah_pos - self.last_param_wah_pos).abs() > 0.002 {
                    self.last_param_wah_pos = param_wah_pos;
                    self.midi_wah_pos = None;
                }
                let wah_pos = self.midi_wah_pos.unwrap_or(param_wah_pos);
                let wah_q = self.params.wah_q.smoothed.next();
                let comp_amount = self.params.comp_amount.smoothed.next();
                let comp_mix = self.params.comp_mix.smoothed.next();

                let tight_hz = self.params.tight_hz.smoothed.next();
                let gain = self.params.gain.smoothed.next();
                let dual_blend = self.params.dual_amp_blend.smoothed.next();
                let bass = self.params.bass.smoothed.next();
                let mid = self.params.mid.smoothed.next();
                let treble = self.params.treble.smoothed.next();
                let depth = self.params.depth.smoothed.next();
                let presence = self.params.presence.smoothed.next();

                let geq_gains = [
                    self.params.mark_eq_80.smoothed.next(),
                    self.params.mark_eq_240.smoothed.next(),
                    self.params.mark_eq_750.smoothed.next(),
                    self.params.mark_eq_2200.smoothed.next(),
                    self.params.mark_eq_6600.smoothed.next(),
                ];

                let ctrl = AmpControl {
                    channel,
                    gain,
                    tight_hz,
                    boost,
                    boost_mode,
                    bass,
                    mid,
                    treble,
                    depth,
                    presence,
                    oversample,
                    dual_amp,
                    dual_voice,
                    dual_blend,
                };

                for (ch, ch_slice) in channel_slices.iter().take(num_channels).enumerate() {
                    let dry = ch_slice[offset + i] * in_gain;
                    in_peak = in_peak.max(dry.abs());
                    if ch == 0 && tuner_on {
                        // Tap raw clean DI pre-gate and pre-mute for sub-cent tuning precision
                        self.tuner.process_sample(dry, true);
                    }

                    let (gated, g_gain) = self.gates[ch].process(dry, gate_thresh, gate_rel);
                    if ch == 0 {
                        last_gate_gain = g_gain;
                        if harm_on {
                            // Feed clean DI into Harmonizer's pitch detector before amp distortion!
                            self.fx.analyze_di(gated);
                        }
                    }

                    let pitched = self.drop_tuners[ch].process(gated, drop_semi, drop_mix);
                    let (wahed, w_act) =
                        self.wahs[ch].process(pitched, wah_on, wah_auto, wah_pos, wah_q);
                    if ch == 0 {
                        any_wah_active |= w_act;
                    }

                    let (comped, c_gr) =
                        self.comps[ch].process(wahed, comp_on, comp_amount, comp_mix);
                    if ch == 0 {
                        max_comp_gr = max_comp_gr.max(c_gr);
                    }

                    let amped = self.amps[ch].process(comped, &ctrl);
                    self.block_buf[ch][i] = self.mark_eqs[ch].process(amped, mark_eq_on, geq_gains);
                }
            }

            // Step B: Zero-latency Partitioned FFT Cabinet Convolution (Cab B skipped when off!)
            if cab_enabled {
                for ch in 0..num_channels {
                    if dual_cab {
                        self.block_buf_b[ch][..chunk].copy_from_slice(&self.block_buf[ch][..chunk]);
                        self.cabs[ch].process_block_in_place(&mut self.block_buf[ch][..chunk]);
                        self.cabs_b[ch].process_block_in_place(&mut self.block_buf_b[ch][..chunk]);
                    } else {
                        self.cabs[ch].process_block_in_place(&mut self.block_buf[ch][..chunk]);
                    }
                }
            }

            // Step C: Dual-Cab Blend/Spread -> Chug/Room-Thump -> Live Doubler -> Stereo FX
            for i in 0..chunk {
                let cab_blend = self.params.cab_blend.smoothed.next();
                let cab_spread = self.params.cab_spread.smoothed.next();
                let chug_amt = self.params.chug_tamer.smoothed.next();
                let spread_ms = self.params.doubler_spread_ms.smoothed.next();
                let chorus_rate = self.params.chorus_rate_hz.smoothed.next();
                let chorus_depth = self.params.chorus_depth.smoothed.next();
                let chorus_mix = self.params.chorus_mix.smoothed.next();
                let delay_ms = delay_subdiv.delay_ms(host_bpm, self.params.delay_time_ms.smoothed.next());
                let delay_fb = self.params.delay_feedback.smoothed.next();
                let delay_mix = self.params.delay_mix.smoothed.next();
                let delay_duck = self.params.delay_duck.smoothed.next();
                let rev_decay = self.params.reverb_decay.smoothed.next();
                let rev_tone = self.params.reverb_tone_hz.smoothed.next();
                let rev_mix = self.params.reverb_mix.smoothed.next();
                let rev_shimmer = self.params.reverb_shimmer.smoothed.next();
                let harm_mix = self.params.harm_mix.smoothed.next();
                let phaser_rate = self.params.phaser_rate_hz.smoothed.next();
                let phaser_depth = self.params.phaser_depth.smoothed.next();
                let phaser_fb = self.params.phaser_feedback.smoothed.next();
                let phaser_mix = self.params.phaser_mix.smoothed.next();
                let trem_rate = self.params.trem_rate_hz.smoothed.next();
                let trem_depth = self.params.trem_depth.smoothed.next();
                let trem_stereo = self.params.trem_stereo.smoothed.next();
                let out_gain = util::db_to_gain(self.params.output_db.smoothed.next());

                // Smooth ~15 ms Pre-FX Volume Swell (FCB1010 Pedal B / CC 7):
                // Fading down lets Delay & Reverb trails ring out naturally!
                let swell_alpha = 1.0 / (0.015 * self.sample_rate).max(1.0);
                self.midi_swell_smooth += (self.midi_swell_target - self.midi_swell_smooth) * swell_alpha;
                // Audio-taper volume curve (`x^2`) feels natural under your foot
                let swell_gain = self.midi_swell_smooth * self.midi_swell_smooth;

                let mut ch_out = [0.0_f32; 2];
                let cab_samples = if dual_cab {
                    if num_channels >= 2 {
                        let (l, _) = mix_dual_cab_stereo(
                            self.block_buf[0][i],
                            self.block_buf_b[0][i],
                            cab_blend,
                            cab_spread,
                        );
                        let (_, r) = mix_dual_cab_stereo(
                            self.block_buf[1][i],
                            self.block_buf_b[1][i],
                            cab_blend,
                            cab_spread,
                        );
                        [l, r]
                    } else {
                        let (m, _) = mix_dual_cab_stereo(
                            self.block_buf[0][i],
                            self.block_buf_b[0][i],
                            cab_blend,
                            0.0,
                        );
                        [m, m]
                    }
                } else {
                    [self.block_buf[0][i], self.block_buf[1][i]]
                };

                for ch in 0..num_channels {
                    let (polished, gr_db) = self.post_eqs[ch].process(
                        cab_samples[ch],
                        chug_amt,
                        cab_enabled,
                        room_thump,
                    );
                    if ch == 0 {
                        max_chug_gr = max_chug_gr.max(gr_db);
                    }
                    ch_out[ch] = polished * swell_gain;
                }

                let fx_params = StereoFxParams {
                    harm_enabled: harm_on,
                    harm_key,
                    harm_scale,
                    harm_interval,
                    harm_mix,
                    phaser_enabled: phaser_on,
                    phaser_rate_hz: phaser_rate,
                    phaser_depth,
                    phaser_feedback: phaser_fb,
                    phaser_mix,
                    trem_enabled: trem_on,
                    trem_rate_hz: trem_rate,
                    trem_depth,
                    trem_stereo,
                    doubler_enabled: doubler_on && num_channels >= 2,
                    doubler_spread_ms: spread_ms,
                    chorus_enabled: chorus_on,
                    chorus_rate_hz: chorus_rate,
                    chorus_depth,
                    chorus_mix,
                    delay_enabled: delay_on,
                    delay_time_ms: delay_ms,
                    delay_feedback: delay_fb,
                    delay_mix,
                    delay_duck,
                    reverb_enabled: reverb_on,
                    reverb_decay: rev_decay,
                    reverb_tone_hz: rev_tone,
                    reverb_mix: rev_mix,
                    reverb_shimmer: rev_shimmer,
                };
                let (raw_in_l, raw_in_r) = if num_channels >= 2 {
                    (ch_out[0], ch_out[1])
                } else {
                    (ch_out[0], ch_out[0])
                };
                let switch_env = if self.switch_fade_pos < self.switch_fade_len {
                    self.switch_fade_pos += 1;
                    let frac = self.switch_fade_pos as f32 / self.switch_fade_len.max(1) as f32;
                    0.5 * (1.0 - (std::f32::consts::PI * frac).cos())
                } else {
                    1.0
                };
                let in_l =
                    self.switch_hold_pre_fx[0] * (1.0 - switch_env) + raw_in_l * switch_env;
                let in_r =
                    self.switch_hold_pre_fx[1] * (1.0 - switch_env) + raw_in_r * switch_env;
                self.prev_pre_fx = [in_l, in_r];
                let fx_out = self.fx.process(in_l, in_r, &fx_params);
                last_harm_midi = fx_out.harm_detected_midi;
                last_harm_st = fx_out.harm_shift_st;
                max_delay_duck = max_delay_duck.max(fx_out.delay_duck_db);
                ch_out[0] = fx_out.left;
                if num_channels >= 2 {
                    ch_out[1] = fx_out.right;
                }

                // Smooth 10 ms Silent Mute-to-Tune ramp (zero click when engaging/disengaging CC 65)
                let tuner_target = if tuner_on && tuner_mute { 0.0 } else { 1.0 };
                let tuner_alpha = 1.0 / (0.010 * self.sample_rate).max(1.0);
                self.tuner_mute_smooth += (tuner_target - self.tuner_mute_smooth) * tuner_alpha;

                for ch in 0..num_channels {
                    let y = (ch_out[ch] * out_gain * self.tuner_mute_smooth).clamp(-2.0, 2.0);
                    out_peak = out_peak.max(y.abs());
                    channel_slices[ch][offset + i] = y;
                }
            }

            offset += chunk;
        }

        // Update UI telemetry with smooth decay + 2.5 s peak-hold for input calibration
        let prev_in = self.telemetry.input_peak.load(Ordering::Relaxed);
        let prev_out = self.telemetry.output_peak.load(Ordering::Relaxed);
        self.telemetry
            .input_peak
            .store(in_peak.max(prev_in * 0.85), Ordering::Relaxed);
        self.telemetry
            .output_peak
            .store(out_peak.max(prev_out * 0.85), Ordering::Relaxed);

        let cur_hold = self.telemetry.input_peak_hold.load(Ordering::Relaxed);
        if in_peak >= cur_hold {
            self.telemetry
                .input_peak_hold
                .store(in_peak, Ordering::Relaxed);
            self.input_hold_samples = (self.sample_rate * 2.5) as u32;
        } else if self.input_hold_samples > num_samples as u32 {
            self.input_hold_samples -= num_samples as u32;
        } else {
            self.input_hold_samples = 0;
            let decayed = cur_hold * 0.96;
            self.telemetry
                .input_peak_hold
                .store(if decayed < 1e-4 { 0.0 } else { decayed }, Ordering::Relaxed);
        }
        self.telemetry
            .gate_gain
            .store(last_gate_gain, Ordering::Relaxed);
        self.telemetry
            .comp_gr_db
            .store(max_comp_gr, Ordering::Relaxed);
        self.telemetry
            .chug_gr_db
            .store(max_chug_gr, Ordering::Relaxed);
        self.telemetry
            .delay_duck_db
            .store(max_delay_duck, Ordering::Relaxed);
        self.telemetry
            .wah_active
            .store(any_wah_active, Ordering::Relaxed);
        self.telemetry
            .harm_detected_midi
            .store(if harm_on { last_harm_midi } else { -1 }, Ordering::Relaxed);
        self.telemetry
            .harm_shift_st
            .store(if harm_on { last_harm_st } else { 0.0 }, Ordering::Relaxed);
        if tuner_on {
            let r = self.tuner.reading();
            self.telemetry
                .tuner_freq_hz
                .store(if r.detected { r.freq_hz } else { 0.0 }, Ordering::Relaxed);
            self.telemetry
                .tuner_midi
                .store(if r.detected { r.midi_note } else { -1 }, Ordering::Relaxed);
            self.telemetry
                .tuner_cents
                .store(if r.detected { r.cents } else { 0.0 }, Ordering::Relaxed);
        } else {
            self.telemetry.tuner_freq_hz.store(0.0, Ordering::Relaxed);
            self.telemetry.tuner_midi.store(-1, Ordering::Relaxed);
            self.telemetry.tuner_cents.store(0.0, Ordering::Relaxed);
        }

        if self.params.editor_state.is_open() {
            self.repaint_notifier.request_repaint();
        }

        ProcessStatus::Normal
    }
}

impl ClapPlugin for Obsidian7 {
    const CLAP_ID: &'static str = "com.obsidian-audio.obsidian-7";
    const CLAP_DESCRIPTION: Option<&'static str> = Some(
        "5-channel 7-string metal guitar amp with Dual-Cab IR, Mark V 5-band EQ, Wah, Drop-Tune & stereo FX",
    );
    const CLAP_MANUAL_URL: Option<&'static str> = Some(Self::URL);
    const CLAP_SUPPORT_URL: Option<&'static str> = None;
    const CLAP_FEATURES: &'static [ClapFeature] = &[
        ClapFeature::AudioEffect,
        ClapFeature::Distortion,
        ClapFeature::Stereo,
        ClapFeature::Mono,
    ];
}

impl Vst3Plugin for Obsidian7 {
    const VST3_CLASS_ID: [u8; 16] = *b"Obsidian7MtlAmp!";
    const VST3_SUBCATEGORIES: &'static [Vst3SubCategory] = &[
        Vst3SubCategory::Fx,
        Vst3SubCategory::Distortion,
        Vst3SubCategory::Custom("Guitar"),
    ];
}

nice_export_clap!(Obsidian7);
nice_export_vst3!(Obsidian7);
} // mod plugin_host

#[cfg(feature = "plugin")]
pub use plugin_host::Obsidian7;

#[cfg(test)]
mod tests {
    use crate::dsp::amp::{AmpChannel, AmpControl, BoostMode, DualAmpVoice, MetalAmp};
    use crate::dsp::cab::{
        BuiltinCab, CabConvolver, align_ir_to_reference, load_wav_ir, mix_dual_cab_stereo,
        synthesize_builtin_ir,
    };
    use crate::dsp::chorus::StereoChorus;
    use crate::dsp::delay::DuckingStereoDelay;
    use crate::dsp::doubler::StereoDoubler;
    use crate::dsp::drop_tune::DropTuner;
    use crate::dsp::gate::NoiseGate;
    use crate::dsp::harmonizer::{DiatonicHarmonizer, HarmInterval, HarmScale};
    use crate::dsp::mark_eq::MarkGraphicEq;
    use crate::dsp::phaser::StereoPhaser;
    use crate::dsp::reverb::StudioReverb;
    use crate::dsp::sneap_eq::PostCabPolish;
    use crate::dsp::tremolo::StereoTremolo;
    use crate::dsp::wah::InductorWah;
    use std::f32::consts::PI;

    fn synthetic_7string_di(sr: f32, num_samples: usize) -> Vec<f32> {
        (0..num_samples)
            .map(|n| {
                let t = n as f32 / sr;
                let env = (-t * 2.2).exp();
                let b1 = (2.0 * PI * 61.74 * t).sin();
                let fsharp2 = 0.65 * (2.0 * PI * 92.50 * t).sin();
                let pick = 0.35 * (2.0 * PI * 1450.0 * t).sin() * (-t * 40.0).exp();
                (b1 + fsharp2 + pick) * 0.25 * env
            })
            .collect()
    }

    #[test]
    fn all_three_channels_produce_finite_non_silent_audio() {
        let sr = 48_000.0;
        let di = synthetic_7string_di(sr, 4096);
        let ir = synthesize_builtin_ir(BuiltinCab::ObsidianV30, sr as f64);

        for channel in [
            AmpChannel::Acoustic,
            AmpChannel::Clean,
            AmpChannel::Crunch,
            AmpChannel::Rhythm,
            AmpChannel::Lead,
        ] {
            let mut amp = MetalAmp::new(sr as f64);
            let mut cab = CabConvolver::new();
            let cab_ir = match channel {
                AmpChannel::Acoustic => synthesize_builtin_ir(BuiltinCab::AcousticDread, sr as f64),
                AmpChannel::Crunch => synthesize_builtin_ir(BuiltinCab::GreenbackVintage, sr as f64),
                _ => ir.clone(),
            };
            cab.prepare(512, &cab_ir);
            let mut polish = PostCabPolish::new(sr);

            let ctrl = AmpControl {
                channel,
                gain: 0.65,
                boost: !matches!(
                    channel,
                    AmpChannel::Clean | AmpChannel::Acoustic | AmpChannel::Crunch
                ),
                ..AmpControl::default()
            };

            let mut out: Vec<f32> = di.iter().map(|&s| amp.process(s, &ctrl)).collect();
            cab.process_block_in_place(&mut out);
            for s in &mut out {
                let (y, _) = polish.process(*s, 0.5, true, false);
                assert!(y.is_finite(), "Channel {channel:?} emitted NaN/Inf");
                *s = y;
            }

            let rms = (out.iter().map(|s| s * s).sum::<f32>() / out.len() as f32).sqrt();
            assert!(rms > 0.01 && rms < 1.5, "Channel {channel:?} RMS out of range: {rms}");
        }
    }

    #[test]
    fn noise_gate_clamps_silence_and_opens_on_pick_attack() {
        let sr = 48_000.0;
        let mut gate = NoiseGate::new(sr);

        let mut hum_out = 0.0_f32;
        for n in 0..4800 {
            let hum = 0.0004 * (2.0 * PI * 60.0 * n as f32 / sr).sin();
            let (y, _) = gate.process(hum, -50.0, 40.0);
            hum_out = y.abs();
        }
        assert!(hum_out < 1e-5, "Gate failed to clamp hum: {hum_out}");

        let mut peak_gain = 0.0_f32;
        for n in 0..200 {
            let hit = 0.25 * (2.0 * PI * 440.0 * n as f32 / sr).sin();
            let (_, g) = gate.process(hit, -50.0, 40.0);
            peak_gain = peak_gain.max(g);
        }
        assert!(peak_gain > 0.9, "Gate failed to open fast on attack: {peak_gain}");
    }

    #[test]
    fn oversampler_preserves_passband_and_attenuates_aliasing() {
        let sr = 48_000.0;

        for freq in [100.0_f32, 1000.0, 5000.0, 12000.0, 18000.0] {
            let mut os = crate::dsp::oversampler::Oversampler4x::new();
            let mut sum_sq = 0.0_f64;
            let mut count = 0usize;
            for n in 0..8192 {
                let x = (2.0 * PI * freq * n as f32 / sr).sin();
                let y = os.process_sample(x, |s| s);
                if n >= 1024 {
                    sum_sq += (y as f64) * (y as f64);
                    count += 1;
                }
            }
            let amp = ((sum_sq / count as f64).sqrt() * std::f64::consts::SQRT_2) as f32;
            assert!((amp - 1.0).abs() < 0.015, "Passband drift at {freq} Hz: {amp}");
        }

        let mut os = crate::dsp::oversampler::Oversampler4x::new();
        let n_len = 4096usize;
        let mut out_1x = Vec::with_capacity(n_len);
        let mut out_4x = Vec::with_capacity(n_len);
        for n in 0..n_len {
            let x = (2.0 * PI * 10_000.0 * n as f32 / sr).sin();
            out_1x.push((x * 6.0).tanh());
            out_4x.push(os.process_sample(x, |s| (s * 6.0).tanh()));
        }
        let dft_mag = |buf: &[f32], target_hz: f32| -> f32 {
            let mut re = 0.0_f64;
            let mut im = 0.0_f64;
            let slice = &buf[1024..];
            for (i, &s) in slice.iter().enumerate() {
                let ph = 2.0 * std::f64::consts::PI * (target_hz as f64) * (i as f64) / (sr as f64);
                re += (s as f64) * ph.cos();
                im -= (s as f64) * ph.sin();
            }
            ((re * re + im * im).sqrt() / slice.len() as f64) as f32
        };
        let suppression_db =
            20.0 * (dft_mag(&out_1x, 18_000.0) / dft_mag(&out_4x, 18_000.0).max(1e-9)).log10();
        assert!(suppression_db > 28.0, "Aliasing suppression too low: {suppression_db:.1} dB");
    }

    #[test]
    fn tone_stack_knobs_measurably_shape_bass_mid_and_treble() {
        let sr = 48_000.0_f64;
        let measure_band_rms = |freq: f32, bass: f32, mid: f32, treble: f32| -> f32 {
            let mut amp = MetalAmp::new(sr);
            let ctrl = AmpControl {
                gain: 0.52,
                tight_hz: 160.0,
                bass,
                mid,
                treble,
                depth: 0.5,
                presence: 0.5,
                ..AmpControl::default()
            };
            let n_len = 4096;
            let mut buf = Vec::with_capacity(n_len);
            for n in 0..n_len {
                let t = n as f32 / sr as f32;
                let x =
                    0.15 * (2.0 * PI * freq * t).sin() + 0.08 * (2.0 * PI * 82.4 * t).sin();
                buf.push(amp.process(x, &ctrl));
            }
            let mut re = 0.0_f64;
            let mut im = 0.0_f64;
            for (i, &s) in buf[1024..].iter().enumerate() {
                let ph = 2.0 * std::f64::consts::PI * (freq as f64) * (i as f64) / sr;
                re += (s as f64) * ph.cos();
                im -= (s as f64) * ph.sin();
            }
            ((re * re + im * im).sqrt() / (n_len - 1024) as f64) as f32
        };

        let bass_delta_db = 20.0
            * (measure_band_rms(85.0, 1.0, 0.5, 0.5)
                / measure_band_rms(85.0, 0.0, 0.5, 0.5).max(1e-9))
            .log10();
        let mid_delta_db = 20.0
            * (measure_band_rms(680.0, 0.5, 1.0, 0.5)
                / measure_band_rms(680.0, 0.5, 0.0, 0.5).max(1e-9))
            .log10();
        let treb_delta_db = 20.0
            * (measure_band_rms(3200.0, 0.5, 0.5, 1.0)
                / measure_band_rms(3200.0, 0.5, 0.5, 0.0).max(1e-9))
            .log10();

        assert!(bass_delta_db > 14.0);
        assert!(mid_delta_db > 20.0);
        assert!(treb_delta_db > 14.0);
    }

    #[test]
    fn builtin_cabs_and_wav_roundtrip_work() {
        let sr = 48_000.0;
        for cab in [
            BuiltinCab::ObsidianV30,
            BuiltinCab::ShadowDark,
            BuiltinCab::GlassOpen,
            BuiltinCab::GreenbackVintage,
            BuiltinCab::AcousticDread,
        ] {
            let ir = synthesize_builtin_ir(cab, sr);
            let expected_len = if cab == BuiltinCab::AcousticDread {
                4096
            } else {
                2048
            };
            assert_eq!(ir.len(), expected_len);
            assert!(ir.iter().all(|s| s.is_finite()));
            let energy: f32 = ir.iter().map(|s| s * s).sum();
            assert!((energy.sqrt() - 0.45).abs() < 0.05);
        }

        let tmp_path = std::env::temp_dir().join("obsidian7_test_ir.wav");
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 44_100,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let ir_44k = synthesize_builtin_ir(BuiltinCab::ObsidianV30, 44_100.0);
        {
            let mut writer = hound::WavWriter::create(&tmp_path, spec).unwrap();
            for s in &ir_44k {
                writer.write_sample(*s).unwrap();
            }
            writer.finalize().unwrap();
        }
        let loaded = load_wav_ir(&tmp_path, 48_000.0).expect("WAV IR should load cleanly");
        let _ = std::fs::remove_file(&tmp_path);
        assert!(loaded.samples.len() > ir_44k.len());
        assert!(loaded.samples.iter().all(|s| s.is_finite()));
    }

    #[test]
    fn live_doubler_widens_mono_signal_and_bypasses_cleanly() {
        let sr = 48_000.0;
        let mut doubler = StereoDoubler::new(sr);
        assert_eq!(doubler.process(0.5, 0.5, false, 15.0), (0.5, 0.5));

        let mut diff_energy = 0.0_f32;
        let mut sum_energy = 0.0_f32;
        for n in 0..4096 {
            let x = 0.3 * (2.0 * PI * 220.0 * n as f32 / sr).sin()
                + 0.2 * (2.0 * PI * 1320.0 * n as f32 / sr).sin();
            let (dl, dr) = doubler.process(x, x, true, 16.0);
            assert!(dl.is_finite() && dr.is_finite());
            if n > 1500 {
                diff_energy += (dl - dr) * (dl - dr);
                sum_energy += (dl + dr) * (dl + dr);
            }
        }
        assert!(diff_energy > 10.0 && sum_energy > 10.0);
    }

    #[test]
    fn ducking_delay_ducks_and_preserves_trails_on_bypass() {
        let sr = 48_000.0;
        let mut delay = DuckingStereoDelay::new(sr);

        let mut max_duck = 0.0_f32;
        let mut trails_after_bypass = 0.0_f32;
        for n in 0..36_000 {
            let dry = if n < 4800 {
                0.35 * (2.0 * PI * 440.0 * n as f32 / sr).sin()
            } else {
                0.0
            };
            // Turn delay OFF right at n=4800 -> repeats MUST still spill over cleanly!
            let enabled = n < 4800;
            let ((yl, yr), duck_db) = delay.process(dry, dry, enabled, 300.0, 0.45, 0.40, 0.75);
            assert!(yl.is_finite() && yr.is_finite());
            if n > 1000 && n < 4800 {
                max_duck = max_duck.max(duck_db);
            }
            if n > 12_000 {
                trails_after_bypass += yl * yl + yr * yr;
            }
        }
        assert!(max_duck > 4.0, "Delay ducking too weak: {max_duck:.1} dB");
        assert!(
            trails_after_bypass > 0.5,
            "Delay trails cut off on bypass: {trails_after_bypass}"
        );
    }

    #[test]
    fn stereo_chorus_creates_wide_shimmer_and_bypasses_cleanly() {
        let sr = 48_000.0;
        let mut chorus = StereoChorus::new(sr);
        assert_eq!(chorus.process(0.4, 0.4, false, 0.65, 0.55, 0.45), (0.4, 0.4));

        let mut diff_energy = 0.0_f32;
        let mut sum_energy = 0.0_f32;
        for n in 0..8192 {
            let t = n as f32 / sr;
            let x = 0.22 * (2.0 * PI * 330.0 * t).sin() + 0.18 * (2.0 * PI * 659.25 * t).sin();
            let (cl, cr) = chorus.process(x, x, true, 0.70, 0.60, 0.50);
            assert!(cl.is_finite() && cr.is_finite());
            if n > 2000 {
                diff_energy += (cl - cr) * (cl - cr);
                sum_energy += (cl + cr) * (cl + cr);
            }
        }
        assert!(diff_energy > 2.0 && sum_energy > 20.0);
    }

    #[test]
    fn room_thump_boosts_low_b_weight_over_mix_cut() {
        let sr = 48_000.0;
        let mut eq_mix = PostCabPolish::new(sr);
        let mut eq_room = PostCabPolish::new(sr);
        let mut mix_sq = 0.0_f64;
        let mut room_sq = 0.0_f64;
        for n in 0..4800 {
            let t = n as f32 / sr;
            let x = 0.25 * (2.0 * PI * 61.74 * t).sin() + 0.20 * (2.0 * PI * 92.5 * t).sin();
            let (ym, _) = eq_mix.process(x, 0.0, true, false);
            let (yr, _) = eq_room.process(x, 0.0, true, true);
            if n >= 1600 {
                mix_sq += (ym as f64) * (ym as f64);
                room_sq += (yr as f64) * (yr as f64);
            }
        }
        let delta_db = 10.0 * (room_sq / mix_sq.max(1e-12)).log10();
        assert!(delta_db > 5.0, "Room Thump delta too small: {delta_db:.1} dB");
    }

    #[test]
    fn mark_v_graphic_eq_carves_750hz_and_boosts_2200hz() {
        let sr = 48_000.0;
        let mut eq = MarkGraphicEq::new(sr);
        let scoop = [6.0_f32, 0.0, -10.0, 8.0, 3.0];

        let measure = |eq: &mut MarkGraphicEq, freq: f32| -> f32 {
            eq.reset();
            let mut sum = 0.0_f64;
            for n in 0..4096 {
                let x = (2.0 * PI * freq * n as f32 / sr as f32).sin();
                let y = eq.process(x, true, scoop);
                if n >= 1500 {
                    sum += (y as f64) * (y as f64);
                }
            }
            ((sum / (4096 - 1500) as f64).sqrt() * std::f64::consts::SQRT_2) as f32
        };

        let m750 = 20.0 * measure(&mut eq, 750.0).log10();
        let m2200 = 20.0 * measure(&mut eq, 2200.0).log10();
        assert!(m750 < -7.5, "750 Hz Mark V scoop too weak: {m750:.1} dB");
        assert!(m2200 > 5.5, "2200 Hz Mark V bite too weak: {m2200:.1} dB");
    }

    #[test]
    fn wah_auto_engages_and_sweeps_resonant_peak() {
        let sr = 48_000.0;
        let mut wah = InductorWah::new(sr);

        // Heel-down -> auto-bypassed cleanly
        let (y, act) = wah.process(0.5, false, true, 0.0, 0.5);
        assert!(!act && (y - 0.5).abs() < 1e-5);

        // Toe-down -> engages and boosts ~1.9 kHz over 400 Hz
        let mut hi_sq = 0.0_f64;
        let mut lo_sq = 0.0_f64;
        for n in 0..4096 {
            let x = (2.0 * PI * 1900.0 * n as f32 / sr).sin();
            let (y, act) = wah.process(x, false, true, 0.92, 0.6);
            assert!(act);
            if n >= 1500 {
                hi_sq += (y as f64) * (y as f64);
            }
        }
        wah.reset();
        for n in 0..4096 {
            let x = (2.0 * PI * 400.0 * n as f32 / sr).sin();
            let (y, _) = wah.process(x, false, true, 0.92, 0.6);
            if n >= 1500 {
                lo_sq += (y as f64) * (y as f64);
            }
        }
        let ratio_db = 10.0 * (hi_sq / lo_sq.max(1e-12)).log10();
        assert!(ratio_db > 8.0, "Wah toe resonance too weak: {ratio_db:.1} dB");
    }

    #[test]
    fn drop_tuner_bypasses_at_zero_and_shifts_down_cleanly() {
        let sr = 48_000.0;
        let mut dt = DropTuner::new(sr);
        assert_eq!(dt.process(0.42, 0, 1.0), 0.42);

        // Drop 440 Hz down -12 semitones -> should produce strong 220 Hz energy!
        let mut out = Vec::with_capacity(8192);
        for n in 0..8192 {
            let x = 0.5 * (2.0 * PI * 440.0 * n as f32 / sr).sin();
            out.push(dt.process(x, -12, 1.0));
        }
        let dft = |f: f32| -> f32 {
            let (mut re, mut im) = (0.0_f64, 0.0_f64);
            for (i, &s) in out[3000..].iter().enumerate() {
                let ph = 2.0 * std::f64::consts::PI * (f as f64) * (i as f64) / (sr as f64);
                re += (s as f64) * ph.cos();
                im -= (s as f64) * ph.sin();
            }
            ((re * re + im * im).sqrt() / (out.len() - 3000) as f64) as f32
        };
        assert!(dft(220.0) > dft(440.0) * 3.0, "Drop-tune -12 st did not shift to 220 Hz");
    }

    #[test]
    fn studio_reverb_creates_stereo_tails_and_preserves_trails_on_bypass() {
        let sr = 48_000.0;
        let mut rev = StudioReverb::new(sr);
        let mut tail_l = 0.0_f32;
        let mut tail_r = 0.0_f32;
        for n in 0..32_000 {
            let dry = if n < 4000 {
                0.35 * (2.0 * PI * 523.25 * n as f32 / sr).sin()
            } else {
                0.0
            };
            let enabled = n < 4000;
            let (yl, yr) = rev.process(dry, dry, enabled, 0.72, 4500.0, 0.35, 0.0);
            assert!(yl.is_finite() && yr.is_finite());
            if n > 8000 {
                tail_l += yl * yl;
                tail_r += yr * yr;
            }
        }
        assert!(tail_l > 0.5 && tail_r > 0.5, "Reverb trails missing: L={tail_l} R={tail_r}");
    }

    #[test]
    fn boost_modes_and_dual_amp_voices_all_work_cleanly() {
        let sr = 48_000.0;
        let di = synthetic_7string_di(sr, 2048);
        for bm in [
            BoostMode::Od808,
            BoostMode::Grind33,
            BoostMode::TcPre,
            BoostMode::RatFuzz,
        ] {
            for dv in [
                DualAmpVoice::Grind5150,
                DualAmpVoice::RectoModern,
                DualAmpVoice::CleanClarity,
                DualAmpVoice::Valvestate8100,
            ] {
                let mut amp = MetalAmp::new(sr as f64);
                let ctrl = AmpControl {
                    boost: true,
                    boost_mode: bm,
                    dual_amp: true,
                    dual_voice: dv,
                    dual_blend: 0.40,
                    ..AmpControl::default()
                };
                let mut sq = 0.0_f32;
                for &s in &di {
                    let y = amp.process(s, &ctrl);
                    assert!(y.is_finite());
                    sq += y * y;
                }
                assert!(sq > 0.1, "Silent output for {bm:?} + {dv:?}");
            }
        }
    }

    #[test]
    fn dual_amp_blend_preserves_presence_and_low_aliasing() {
        let sr = 48_000.0_f64;
        // 1. Verify phase-coherent presence preservation across 0% -> 50% -> 100% on Rhythm
        let di = synthetic_7string_di(sr as f32, 8192);
        let measure_hi_ratio = |dual_amp: bool, voice: DualAmpVoice, blend: f32| -> (f32, f32) {
            let mut amp = MetalAmp::new(sr);
            let ctrl = AmpControl {
                channel: AmpChannel::Rhythm,
                gain: 0.58,
                boost: true,
                boost_mode: BoostMode::Od808,
                dual_amp,
                dual_voice: voice,
                dual_blend: blend,
                ..AmpControl::default()
            };
            let out: Vec<f32> = di.iter().map(|&s| amp.process(s, &ctrl)).collect();
            let s = &out[2048..];
            let rms = (s.iter().map(|&v| v * v).sum::<f32>() / s.len() as f32).sqrt();
            // Simple 1-pole high-pass @ 2.4 kHz energy ratio (presence/bite proxy)
            let mut hp = crate::dsp::svf::OnePoleHp::new(sr, 2400.0);
            let hi_sq: f32 = s.iter().map(|&v| { let h = hp.process(v); h * h }).sum::<f32>() / s.len() as f32;
            let hi_ratio_db = 10.0 * (hi_sq / (rms * rms).max(1e-12)).max(1e-12).log10();
            (20.0 * rms.max(1e-12).log10(), hi_ratio_db)
        };

        let (base_rms, base_hi) = measure_hi_ratio(false, DualAmpVoice::Grind5150, 0.0);
        for dv in [
            DualAmpVoice::Grind5150,
            DualAmpVoice::RectoModern,
            DualAmpVoice::Valvestate8100,
        ] {
            for blend in [0.50_f32, 1.00] {
                let (rms, hi) = measure_hi_ratio(true, dv, blend);
                assert!(
                    (rms - base_rms).abs() < 2.0,
                    "{dv:?} @ {blend}: RMS drift {:.2} dB vs base {:.2} dB",
                    rms - base_rms,
                    base_rms
                );
                assert!(
                    hi >= base_hi - 1.5,
                    "{dv:?} @ {blend}: presence collapsed ({hi:.2} dB vs base {base_hi:.2} dB)"
                );
            }
        }

        // CleanClarity @ 35% must stay near unity loudness without darkening presence
        let (cln_rms, cln_hi) = measure_hi_ratio(true, DualAmpVoice::CleanClarity, 0.35);
        assert!(
            cln_rms >= base_rms - 3.0,
            "CleanClarity @ 35% dropped too much volume: {cln_rms:.2} dB vs {base_rms:.2} dB"
        );
        assert!(
            cln_hi >= base_hi - 1.5,
            "CleanClarity @ 35% darkened presence: {cln_hi:.2} dB vs {base_hi:.2} dB"
        );

        // 2. Verify ADAA1 antialiasing on Amp B (3713 Hz @ gain=0.80 stays < -60 dB)
        let f0 = 3713.0_f64;
        for dv in [
            DualAmpVoice::Grind5150,
            DualAmpVoice::RectoModern,
            DualAmpVoice::CleanClarity,
            DualAmpVoice::Valvestate8100,
        ] {
            let mut amp = MetalAmp::new(sr);
            let ctrl = AmpControl {
                channel: AmpChannel::Rhythm,
                gain: 0.80,
                boost: true,
                dual_amp: true,
                dual_voice: dv,
                dual_blend: 1.0,
                ..AmpControl::default()
            };
            let mut out = Vec::with_capacity(8192);
            for i in 0..8192 {
                let x = 0.35 * (std::f64::consts::TAU * f0 * i as f64 / sr).sin() as f32;
                out.push(amp.process(x, &ctrl));
            }
            let slice = &out[4096..];
            let n = 4096usize;
            let mut re = vec![0.0_f32; n];
            let mut im = vec![0.0_f32; n];
            for i in 0..n {
                let ph = std::f32::consts::TAU * i as f32 / n as f32;
                let w = 0.35875 - 0.48829 * ph.cos() + 0.14128 * (2.0 * ph).cos() - 0.01168 * (3.0 * ph).cos();
                re[i] = slice[i] * w;
            }
            // In-place radix-2 DFT via simple Goertzel-free FFT check using harmonics vs non-harmonics
            let mut j = 0usize;
            for i in 1..n {
                let mut bit = n >> 1;
                while j & bit != 0 { j ^= bit; bit >>= 1; }
                j ^= bit;
                if i < j { re.swap(i, j); im.swap(i, j); }
            }
            let mut len = 2usize;
            while len <= n {
                let ang = -std::f32::consts::TAU / len as f32;
                let (wr, wi) = (ang.cos(), ang.sin());
                for i in (0..n).step_by(len) {
                    let (mut cr, mut ci) = (1.0_f32, 0.0_f32);
                    for k in 0..(len / 2) {
                        let (ur, ui) = (re[i + k], im[i + k]);
                        let vr = re[i + k + len / 2] * cr - im[i + k + len / 2] * ci;
                        let vi = re[i + k + len / 2] * ci + im[i + k + len / 2] * cr;
                        re[i + k] = ur + vr;
                        im[i + k] = ui + vi;
                        re[i + k + len / 2] = ur - vr;
                        im[i + k + len / 2] = ui - vi;
                        let ncr = cr * wr - ci * wi;
                        let nci = cr * wi + ci * wr;
                        cr = ncr;
                        ci = nci;
                    }
                }
                len <<= 1;
            }
            let bin_hz = sr as f32 / n as f32;
            let (mut harm, mut alias) = (0.0_f64, 0.0_f64);
            for k in 4..(n / 2 - 4) {
                let freq = k as f32 * bin_hz;
                if !(80.0..=23_800.0).contains(&freq) { continue; }
                let p = (re[k] as f64).powi(2) + (im[k] as f64).powi(2);
                let nearest = (freq / f0 as f32).round().max(1.0) * f0 as f32;
                if (freq - nearest).abs() <= 60.0 { harm += p; } else { alias += p; }
            }
            let alias_db = 10.0 * (alias / harm.max(1e-24)).max(1e-12).log10();
            assert!(
                alias_db < -60.0,
                "{dv:?} @ 100% aliasing too high: {alias_db:.1} dB (expected < -60 dB)"
            );
        }
    }

    #[test]
    fn diatonic_harmonizer_computes_exact_scale_thirds_and_tracks_pitch() {
        use crate::dsp::harmonizer::diatonic_shift_semitones;
        // E Natural Minor (key=4: E, F#, G, A, B, C, D):
        assert_eq!(diatonic_shift_semitones(64, 4, HarmScale::NaturalMinor, HarmInterval::ThirdUp), 3.0);
        assert_eq!(diatonic_shift_semitones(67, 4, HarmScale::NaturalMinor, HarmInterval::ThirdUp), 4.0);
        assert_eq!(diatonic_shift_semitones(71, 4, HarmScale::NaturalMinor, HarmInterval::FifthUp), 7.0);
        assert_eq!(diatonic_shift_semitones(66, 4, HarmScale::NaturalMinor, HarmInterval::FifthUp), 6.0);

        // E Harmonic Minor (raised 7th D#): B4 (71) +3rd -> D#5 (+4 st vs +3 st in Nat Minor!)
        assert_eq!(diatonic_shift_semitones(71, 4, HarmScale::NaturalMinor, HarmInterval::ThirdUp), 3.0);
        assert_eq!(diatonic_shift_semitones(71, 4, HarmScale::HarmonicMinor, HarmInterval::ThirdUp), 4.0);

        // Live pitch tracking on clean 440 Hz (A4 = MIDI 69) in A Natural Minor (key=9) -> +3rd = +3 st (C5)
        let sr = 48_000.0;
        let mut h = DiatonicHarmonizer::new(sr);
        let mut last_midi = -1;
        let mut last_st = 0.0;
        for n in 0..8000 {
            let s = 0.35 * (2.0 * PI * 440.0 * n as f32 / sr).sin();
            h.analyze_di(s);
            let ((yl, yr), m, st) = h.process(s, s, true, 9, HarmScale::NaturalMinor, HarmInterval::ThirdUp, 0.5);
            assert!(yl.is_finite() && yr.is_finite());
            last_midi = m;
            last_st = st;
        }
        assert_eq!(last_midi, 69, "Expected A4 (69), got {last_midi}");
        assert_eq!(last_st, 3.0, "Expected +3 st in A minor, got {last_st}");
    }

    #[test]
    fn stereo_phaser_modulates_cleanly_and_bypasses() {
        let sr = 48_000.0;
        let mut ph = StereoPhaser::new(sr);
        let mut diff = 0.0_f32;
        for n in 0..16_000 {
            let x = 0.3 * (2.0 * PI * 330.0 * n as f32 / sr).sin()
                + 0.2 * (2.0 * PI * 990.0 * n as f32 / sr).sin();
            let (yl, yr) = ph.process(x, x, true, 0.8, 0.75, 0.50, 0.50);
            assert!(yl.is_finite() && yr.is_finite());
            if n > 2000 {
                diff += (yl - yr).abs();
            }
        }
        assert!(diff > 50.0, "Phaser stereo sweep too weak: {diff}");
    }

    #[test]
    fn shimmer_reverb_and_tremolo_modulate_cleanly() {
        let sr = 48_000.0;
        let mut rev_plain = StudioReverb::new(sr);
        let mut rev_shim = StudioReverb::new(sr);
        let mut shim_diff = 0.0_f32;
        for n in 0..24_000 {
            let x = if n < 4000 {
                0.35 * (2.0 * PI * 440.0 * n as f32 / sr).sin()
            } else {
                0.0
            };
            let (pl, _) = rev_plain.process(x, x, true, 0.78, 5000.0, 0.40, 0.0);
            let (sl, sr_o) = rev_shim.process(x, x, true, 0.78, 5000.0, 0.40, 0.70);
            assert!(sl.is_finite() && sr_o.is_finite());
            if n > 4000 {
                shim_diff += (sl - pl).abs();
            }
        }
        assert!(shim_diff > 10.0, "Shimmer octave tail missing: {shim_diff}");

        // Tremolo optical depth + stereo auto-pan separation verification
        let mut trem = StereoTremolo::new(sr);
        let mut min_env = 10.0_f32;
        let mut max_env = 0.0_f32;
        let mut stereo_diff = 0.0_f32;
        for n in 0..16_000 {
            let (yl, yr) = trem.process(0.5, 0.5, true, 4.0, 0.85, 1.0);
            assert!(yl.is_finite() && yr.is_finite());
            if n > 2000 {
                min_env = min_env.min(yl.abs());
                max_env = max_env.max(yl.abs());
                stereo_diff += (yl - yr).abs();
            }
        }
        assert!(max_env > min_env * 3.0, "Tremolo modulation too shallow: min={min_env} max={max_env}");
        assert!(stereo_diff > 500.0, "Tremolo stereo pan separation too small: {stereo_diff}");
    }

    #[test]
    fn dual_cab_align_and_mix_and_stereo_doubler_work_cleanly() {
        let sr = 48_000.0_f64;
        let ir_a = synthesize_builtin_ir(BuiltinCab::ObsidianV30, sr);
        // Simulate a delayed (+11 samples) and polarity-inverted secondary mic IR
        let mut shifted_inv = vec![0.0_f32; ir_a.len()];
        for i in 11..ir_a.len() {
            shifted_inv[i] = -ir_a[i - 11];
        }
        let aligned = align_ir_to_reference(&ir_a, &shifted_inv);
        let dot: f64 = ir_a
            .iter()
            .zip(&aligned)
            .map(|(&x, &y)| (x as f64) * (y as f64))
            .sum();
        let norm_a: f64 = ir_a.iter().map(|&x| (x as f64) * (x as f64)).sum::<f64>().sqrt();
        let norm_b: f64 = aligned.iter().map(|&x| (x as f64) * (x as f64)).sum::<f64>().sqrt();
        let corr = dot / (norm_a * norm_b).max(1e-12);
        assert!(corr > 0.99, "Auto phase-align failed to recover delay+polarity: corr={corr:.4}");

        // Verify mix_dual_cab_stereo preserves unity and never silences either ear
        let (ml, mr) = mix_dual_cab_stereo(1.0, 0.5, 0.5, 0.0);
        assert!((ml - 0.75).abs() < 1e-6 && (mr - 0.75).abs() < 1e-6);
        let (pl, pr) = mix_dual_cab_stereo(1.0, 0.5, 0.5, 1.0);
        assert!((pl - 1.0).abs() < 1e-6 && (pr - 0.5).abs() < 1e-6);
        let (al, ar) = mix_dual_cab_stereo(1.0, 0.0, 0.0, 1.0);
        assert!((al - 1.0).abs() < 1e-6 && (ar - 1.0).abs() < 1e-6);
        let (bl, br) = mix_dual_cab_stereo(0.0, 1.0, 1.0, 1.0);
        assert!((bl - 1.0).abs() < 1e-6 && (br - 1.0).abs() < 1e-6);

        // Verify true-stereo Doubler keeps distinct Cab A (L) vs Cab B (R) signals separated
        let mut d_same = StereoDoubler::new(sr as f32);
        let mut d_dual = StereoDoubler::new(sr as f32);
        let mut r_diff = 0.0_f32;
        for n in 0..4096 {
            let sig_a = (2.0 * PI * 220.0 * n as f32 / sr as f32).sin() * 0.5;
            let sig_b = (2.0 * PI * 660.0 * n as f32 / sr as f32).sin() * 0.5;
            let (_, sr_same) = d_same.process(sig_a, sig_a, true, 14.0);
            let (_, sr_dual) = d_dual.process(sig_a, sig_b, true, 14.0);
            if n > 1500 {
                r_diff += (sr_dual - sr_same).abs();
            }
        }
        assert!(r_diff > 100.0, "Doubler collapsed stereo Dual-Cab R back to mono: {r_diff}");
    }

    #[test]
    fn acoustic_channel_stays_clean_without_waveshaper_clipping() {
        let sr = 48_000.0_f64;
        let dft_mag = |slice: &[f32], freq: f64| -> f64 {
            let (mut re, mut im) = (0.0_f64, 0.0_f64);
            for (i, &s) in slice.iter().enumerate() {
                let ph = 2.0 * std::f64::consts::PI * freq * i as f64 / sr;
                re += s as f64 * ph.cos();
                im -= s as f64 * ph.sin();
            }
            (re * re + im * im).sqrt() / slice.len() as f64
        };

        let n_total = 16_384usize;
        let skip = 8_192usize;

        // 1. Single-tone odd-harmonic sweep across full Gain range (0.0..=1.0) and hot DI
        //    levels (-6 dBFS and -2 dBFS). Previously, `thresh = 2.5` clipped heavily and
        //    generated strong 3rd/5th-harmonic fuzz.
        let f0 = 300.0_f64;
        for &gain in &[0.0_f32, 0.50, 1.0] {
            for &amp_pk in &[0.50_f32, 0.79] {
                let mut amp = MetalAmp::new(sr);
                let ctrl = AmpControl {
                    channel: AmpChannel::Acoustic,
                    gain,
                    tight_hz: 80.0,
                    boost: false,
                    bass: 0.52,
                    mid: 0.48,
                    treble: 0.52,
                    depth: 0.50,
                    presence: 0.52,
                    oversample: true,
                    ..AmpControl::default()
                };
                let mut out = Vec::with_capacity(n_total);
                for n in 0..n_total {
                    let x = amp_pk * (2.0 * std::f64::consts::PI * f0 * n as f64 / sr).sin() as f32;
                    out.push(amp.process(x, &ctrl));
                }
                let slice = &out[skip..];
                let h1 = dft_mag(slice, f0);
                let h3 = dft_mag(slice, 3.0 * f0);
                let h5 = dft_mag(slice, 5.0 * f0);
                let thd_odd_db =
                    20.0 * ((h3 * h3 + h5 * h5).sqrt() / h1.max(1e-12)).max(1e-12).log10();
                assert!(
                    h1 > 0.08,
                    "Acoustic output collapsed (gain={gain}, amp={amp_pk}): h1={h1:.4}"
                );
                assert!(
                    thd_odd_db < -40.0,
                    "Acoustic clipped (gain={gain}, amp={amp_pk}): odd-THD = {thd_odd_db:.1} dB"
                );
            }
        }

        // 2. Two-tone chord intermodulation (IMD3) check at -6 dBFS combined peak
        //    (E4 330 Hz + C#5 554.37 Hz: beat period ~4.5 ms avoids optical envelope ripple
        //     while immediately exposing any waveshaper clipping at 105.6 Hz & 778.7 Hz).
        let f1 = 330.0_f64;
        let f2 = 554.37_f64;
        for &gain in &[0.50_f32, 1.0] {
            let mut amp = MetalAmp::new(sr);
            let ctrl = AmpControl {
                channel: AmpChannel::Acoustic,
                gain,
                tight_hz: 80.0,
                boost: false,
                bass: 0.52,
                mid: 0.48,
                treble: 0.52,
                depth: 0.50,
                presence: 0.52,
                oversample: true,
                ..AmpControl::default()
            };
            let mut out = Vec::with_capacity(n_total);
            for n in 0..n_total {
                let t = 2.0 * std::f64::consts::PI * n as f64 / sr;
                let x = 0.25 * ((f1 * t).sin() + (f2 * t).sin()) as f32;
                out.push(amp.process(x, &ctrl));
            }
            let slice = &out[skip..];
            let fund = (dft_mag(slice, f1).powi(2) + dft_mag(slice, f2).powi(2)).sqrt();
            let imd_lo = dft_mag(slice, 2.0 * f1 - f2);
            let imd_hi = dft_mag(slice, 2.0 * f2 - f1);
            let imd3_db =
                20.0 * ((imd_lo.powi(2) + imd_hi.powi(2)).sqrt() / fund.max(1e-12)).max(1e-12).log10();
            assert!(
                imd3_db < -36.0,
                "Acoustic chord IMD3 too high (gain={gain}): {imd3_db:.1} dB"
            );
        }
    }

    #[test]
    fn clean_channel_preserves_headroom_on_hot_strums() {
        let sr = 48_000.0_f64;
        let dft_mag = |slice: &[f32], freq: f64| -> f64 {
            let (mut re, mut im) = (0.0_f64, 0.0_f64);
            for (i, &s) in slice.iter().enumerate() {
                let ph = 2.0 * std::f64::consts::PI * freq * i as f64 / sr;
                re += s as f64 * ph.cos();
                im -= s as f64 * ph.sin();
            }
            (re * re + im * im).sqrt() / slice.len() as f64
        };

        let n_total = 16_384usize;
        let skip = 8_192usize;
        let ctrl = AmpControl {
            channel: AmpChannel::Clean,
            gain: 0.38,
            tight_hz: 95.0,
            boost: false,
            bass: 0.54,
            mid: 0.46,
            treble: 0.62,
            depth: 0.52,
            presence: 0.58,
            oversample: true,
            ..AmpControl::default()
        };

        // 1. Hot -6 dBFS single tone: subtle 6L6/Twin tube warmth is intentional,
        //    but hard power-stage clipping must never engage.
        let f0 = 300.0_f64;
        let mut amp = MetalAmp::new(sr);
        let mut out = Vec::with_capacity(n_total);
        for n in 0..n_total {
            let x = 0.50 * (2.0 * std::f64::consts::PI * f0 * n as f64 / sr).sin() as f32;
            out.push(amp.process(x, &ctrl));
        }
        let slice = &out[skip..];
        let h1 = dft_mag(slice, f0);
        let h3 = dft_mag(slice, 3.0 * f0);
        let h5 = dft_mag(slice, 5.0 * f0);
        let thd_odd_db = 20.0 * ((h3 * h3 + h5 * h5).sqrt() / h1.max(1e-12)).max(1e-12).log10();
        assert!(h1 > 0.08, "Clean output collapsed unexpectedly: h1={h1:.4}");
        assert!(
            thd_odd_db < -36.0,
            "Clean channel broke up excessively on -6 dBFS input: odd-THD = {thd_odd_db:.1} dB"
        );

        // 2. Two-tone chord IMD3 check at -6 dBFS peak (E4 330 Hz + C#5 554.37 Hz)
        let f1 = 330.0_f64;
        let f2 = 554.37_f64;
        let mut amp2 = MetalAmp::new(sr);
        let mut out2 = Vec::with_capacity(n_total);
        for n in 0..n_total {
            let t = 2.0 * std::f64::consts::PI * n as f64 / sr;
            let x = 0.25 * ((f1 * t).sin() + (f2 * t).sin()) as f32;
            out2.push(amp2.process(x, &ctrl));
        }
        let slice2 = &out2[skip..];
        let fund = (dft_mag(slice2, f1).powi(2) + dft_mag(slice2, f2).powi(2)).sqrt();
        let imd_lo = dft_mag(slice2, 2.0 * f1 - f2);
        let imd_hi = dft_mag(slice2, 2.0 * f2 - f1);
        let imd3_db =
            20.0 * ((imd_lo.powi(2) + imd_hi.powi(2)).sqrt() / fund.max(1e-12)).max(1e-12).log10();
        assert!(
            imd3_db < -32.0,
            "Clean channel chord IMD3 too high on -6 dBFS input: {imd3_db:.1} dB"
        );
    }

    #[test]
    fn lead_channel_produces_rich_even_singing_overtones_compared_to_rhythm() {
        let sr = 48_000.0_f64;
        let f0 = 659.25_f64; // High-register E5 lead bend
        let n_total = 32_768usize;
        let skip = 16_384usize;
        // Realistic -28 dBFS high-fret lead DI level with -3 dB input trim
        let amp_lin = 10.0_f64.powf(-31.0 / 20.0) * std::f64::consts::SQRT_2;

        let dft_mag = |slice: &[f32], freq: f64| -> f64 {
            let (mut re, mut im) = (0.0_f64, 0.0_f64);
            for (i, &s) in slice.iter().enumerate() {
                let ph = 2.0 * std::f64::consts::PI * freq * i as f64 / sr;
                re += s as f64 * ph.cos();
                im -= s as f64 * ph.sin();
            }
            (re * re + im * im).sqrt() / slice.len() as f64
        };

        let measure = |ch: AmpChannel, cab_preset: BuiltinCab, ch_str: &str| -> (f64, f64, f64) {
            let strip = crate::preset::ChannelStrip::default_for(ch_str);
            let ctrl = AmpControl {
                channel: ch,
                gain: strip.gain,
                tight_hz: strip.tight_hz,
                boost: strip.boost,
                bass: strip.bass,
                mid: strip.mid,
                treble: strip.treble,
                depth: strip.depth,
                presence: strip.presence,
                oversample: true,
                ..AmpControl::default()
            };
            let mut amp = MetalAmp::new(sr);
            let mut cab = CabConvolver::new();
            let ir = synthesize_builtin_ir(cab_preset, sr);
            cab.prepare(512, &ir);

            let mut buf = Vec::with_capacity(n_total);
            for n in 0..n_total {
                let x = (amp_lin * (2.0 * std::f64::consts::PI * f0 * n as f64 / sr).sin()) as f32;
                buf.push(amp.process(x, &ctrl));
            }
            cab.process_block_in_place(&mut buf);
            let slice = &buf[skip..];
            let h1 = dft_mag(slice, f0).max(1e-12);
            let h2 = dft_mag(slice, 2.0 * f0);
            let h3 = dft_mag(slice, 3.0 * f0);
            let h4 = dft_mag(slice, 4.0 * f0);
            let h5 = dft_mag(slice, 5.0 * f0);
            let ov_db = 20.0 * ((h2 * h2 + h3 * h3 + h4 * h4 + h5 * h5).sqrt() / h1).max(1e-12).log10();
            let eo_db = 20.0
                * ((h2 * h2 + h4 * h4).sqrt() / (h3 * h3 + h5 * h5).sqrt().max(1e-12))
                    .max(1e-12)
                    .log10();
            let h2_db = 20.0 * (h2 / h1).max(1e-12).log10();
            (ov_db, eo_db, h2_db)
        };

        let (lead_ov, lead_eo, lead_h2) = measure(AmpChannel::Lead, BuiltinCab::ShadowDark, "lead");
        let (_rhy_ov, rhy_eo, rhy_h2) =
            measure(AmpChannel::Rhythm, BuiltinCab::ObsidianV30, "rhythm");

        assert!(
            lead_ov > -9.0,
            "Lead high-register overtone richness too sterile: Ov/H1 = {lead_ov:.1} dB"
        );
        assert!(
            lead_eo > rhy_eo + 6.0,
            "Lead must be substantially richer in singing even-order harmonics than Rhythm: Lead E/O = {lead_eo:.1} dB vs Rhythm {rhy_eo:.1} dB"
        );
        assert!(
            lead_h2 > rhy_h2 + 6.0,
            "Lead 2nd-harmonic singing octave too weak: Lead H2 = {lead_h2:.1} dB vs Rhythm {rhy_h2:.1} dB"
        );
    }
}
