//! Custom dark-metal boutique amplifier head & 2-tab rack GUI built with `egui` and `nice-plug-egui`.

use crate::dsp::cab::{
    BuiltinCab, load_wav_ir, synthesize_builtin_ir, synthesize_builtin_stereo_ir,
};
use crate::dsp::delay::DelaySubdivision;
use crate::params::{
    BoostModeParam, CabPresetParam, ChannelParam, ChorusModeParam, DelaySyncParam, DualVoiceParam,
    HarmIntervalParam, HarmScaleParam, IrSwapGuiHandle, KEY_NAMES, ObsidianParams, ReverbModeParam,
    SharedTelemetry, TremModeParam, midi_note_name,
};
use crate::preset::ObsidianPreset;
use egui::{
    Align, Color32, CornerRadius, FontId, Layout, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, Vec2,
    pos2, vec2,
};
use nice_plug::context::gui::GuiContext;
use nice_plug::prelude::*;
use nice_plug_egui::{Frame, NiceEguiApp};
use std::f32::consts::PI;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, TryRecvError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RackTab {
    EqCab,
    PedalsFx,
    HarmPhaser,
}

enum DialogResult {
    LoadIrA(Option<PathBuf>),
    LoadIrB(Option<PathBuf>),
    LoadPreset(Option<PathBuf>),
    SavePresetStatus(Option<String>),
}

pub struct ObsidianEguiApp {
    params: Arc<ObsidianParams>,
    telemetry: Arc<SharedTelemetry>,
    ir_bridge: Arc<IrSwapGuiHandle>,
    gui_ctx: Option<GuiContext>,
    last_ui_channel: ChannelParam,
    last_cab_preset: CabPresetParam,
    last_cab_b_preset: CabPresetParam,
    last_cab_auto_align: bool,
    dragging_cab_blend: bool,
    dragging_cab_spread: bool,
    dialog_rx: Option<Receiver<DialogResult>>,
    active_tab: RackTab,
}

impl ObsidianEguiApp {
    pub fn new(
        params: Arc<ObsidianParams>,
        telemetry: Arc<SharedTelemetry>,
        ir_bridge: Arc<IrSwapGuiHandle>,
    ) -> Self {
        let last_ui_channel = params.channel.value();
        let last_cab_preset = params.builtin_cab.value();
        let last_cab_b_preset = params.builtin_cab_b.value();
        let last_cab_auto_align = params.cab_auto_align.value();
        Self {
            params,
            telemetry,
            ir_bridge,
            gui_ctx: None,
            last_ui_channel,
            last_cab_preset,
            last_cab_b_preset,
            last_cab_auto_align,
            dragging_cab_blend: false,
            dragging_cab_spread: false,
            dialog_rx: None,
            active_tab: RackTab::EqCab,
        }
    }

    fn set_param<P: Param>(&self, setter: &ParamSetter, param: &P, val: P::Plain) {
        setter.begin_set_parameter(param);
        setter.set_parameter(param, val);
        setter.end_set_parameter(param);
    }

    fn set_geq_curve(&self, setter: &ParamSetter, enable: bool, gains: [f32; 5]) {
        self.set_param(setter, &self.params.mark_eq_enabled, enable);
        self.set_param(setter, &self.params.mark_eq_80, gains[0]);
        self.set_param(setter, &self.params.mark_eq_240, gains[1]);
        self.set_param(setter, &self.params.mark_eq_750, gains[2]);
        self.set_param(setter, &self.params.mark_eq_2200, gains[3]);
        self.set_param(setter, &self.params.mark_eq_6600, gains[4]);
    }

    fn channel_id(ch: ChannelParam) -> &'static str {
        match ch {
            ChannelParam::Acoustic => "acoustic",
            ChannelParam::Clean => "clean",
            ChannelParam::Crunch => "crunch",
            ChannelParam::Rhythm => "rhythm",
            ChannelParam::Lead => "lead",
        }
    }

    fn read_ir_labels(&self) -> (String, String) {
        let ir_a = self
            .telemetry
            .active_ir_label
            .lock()
            .map(|s| s.clone())
            .unwrap_or_else(|_| BuiltinCab::from(self.params.builtin_cab.value()).name().to_string());
        let ir_b = self
            .telemetry
            .active_ir_b_label
            .lock()
            .map(|s| s.clone())
            .unwrap_or_else(|_| {
                BuiltinCab::from(self.params.builtin_cab_b.value())
                    .name()
                    .to_string()
            });
        (ir_a, ir_b)
    }

    fn update_loaded_meta(&self) {
        let sr_hz = self
            .telemetry
            .sample_rate
            .load(Ordering::Relaxed)
            .max(8000.0)
            .round() as u32;
        let cab_a: BuiltinCab = self.params.builtin_cab.value().into();
        let cab_b: BuiltinCab = self.params.builtin_cab_b.value().into();
        let custom_a = self
            .params
            .custom_ir_path
            .lock()
            .ok()
            .and_then(|p| p.clone());
        let custom_b = self
            .params
            .custom_ir_b_path
            .lock()
            .ok()
            .and_then(|p| p.clone());
        let auto_align = self.params.cab_auto_align.value();
        if let Ok(mut meta) = self.ir_bridge.loaded_meta.lock() {
            meta.sample_rate_hz = sr_hz;
            meta.cab_a_preset = Some(cab_a);
            meta.cab_a_custom = custom_a;
            meta.cab_b_preset = Some(cab_b);
            meta.cab_b_custom = custom_b;
            meta.auto_align = auto_align;
            meta.initialized = true;
        }
    }

    fn snapshot_current_channel_into_bank(&self, channel_override: Option<ChannelParam>) {
        let ch = channel_override.unwrap_or_else(|| self.params.channel.value());
        let ch_id = Self::channel_id(ch);
        let (ir_label, ir_b_label) = self.read_ir_labels();
        let strip = ObsidianPreset::from_vst_params(&self.params, &ir_label, &ir_b_label, None)
            .capture_channel_strip();
        if let Ok(mut bank) = self.params.channel_bank.lock() {
            *bank.get_mut(ch_id) = strip;
        }
    }

    /// Switch amp channel with per-channel Amp + EQ & Cab memory:
    /// saves the outgoing channel's strip into `channel_bank`, recalls the target channel's
    /// strip, preserves shared rig switches & all FX pedals, and hot-swaps only changed cab IRs.
    fn switch_channel(&mut self, setter: &ParamSetter, target_ch: ChannelParam) {
        let prev_ch = self.params.channel.value();
        if prev_ch == target_ch {
            self.last_ui_channel = target_ch;
            return;
        }
        self.apply_channel_transition(setter, prev_ch, target_ch, true);
    }

    fn apply_channel_transition(
        &mut self,
        setter: &ParamSetter,
        prev_ch: ChannelParam,
        target_ch: ChannelParam,
        write_channel_param: bool,
    ) {
        let prev_id = Self::channel_id(prev_ch);
        let next_id = Self::channel_id(target_ch);

        let (ir_label, ir_b_label) = self.read_ir_labels();
        let prev_strip =
            ObsidianPreset::from_vst_params(&self.params, &ir_label, &ir_b_label, None)
                .capture_channel_strip();

        let next_strip = {
            let Ok(mut bank) = self.params.channel_bank.lock() else {
                return;
            };
            *bank.get_mut(prev_id) = prev_strip.clone();
            bank.get(next_id).clone()
        };

        if write_channel_param {
            self.set_param(setter, &self.params.channel, target_ch);
        }
        self.last_ui_channel = target_ch;
        next_strip.apply_to_vst_params(&self.params, setter);

        let cab_preset = next_strip.cab_preset_param();
        let cab_b_preset = next_strip.cab_b_preset_param();
        self.last_cab_preset = cab_preset;
        self.last_cab_b_preset = cab_b_preset;
        self.last_cab_auto_align = next_strip.cab_auto_align;

        let cab_a_changed = next_strip.builtin_cab != prev_strip.builtin_cab
            || next_strip.custom_ir_path != prev_strip.custom_ir_path;
        let cab_b_changed = next_strip.builtin_cab_b != prev_strip.builtin_cab_b
            || next_strip.custom_ir_b_path != prev_strip.custom_ir_b_path;

        if cab_a_changed && cab_b_changed {
            self.load_or_fallback_both_cabs(
                cab_preset,
                next_strip.custom_ir_path,
                cab_b_preset,
                next_strip.custom_ir_b_path,
                next_strip.cab_auto_align,
            );
        } else {
            if cab_a_changed {
                let loaded_custom = next_strip
                    .custom_ir_path
                    .as_ref()
                    .filter(|p| PathBuf::from(p).is_file())
                    .map(|ir_p| self.load_ir_from_path(PathBuf::from(ir_p)))
                    .unwrap_or(false);
                if !loaded_custom {
                    self.apply_builtin_cab(cab_preset);
                }
            }

            if cab_b_changed {
                let loaded_custom_b = next_strip
                    .custom_ir_b_path
                    .as_ref()
                    .filter(|p| PathBuf::from(p).is_file())
                    .map(|ir_p| self.load_ir_b_from_path(PathBuf::from(ir_p)))
                    .unwrap_or(false);
                if !loaded_custom_b {
                    self.apply_builtin_cab_b(cab_b_preset);
                }
            } else if next_strip.cab_auto_align != prev_strip.cab_auto_align {
                self.ir_bridge.realign_b(next_strip.cab_auto_align);
                self.update_loaded_meta();
            }
        }
    }

    fn load_or_fallback_both_cabs(
        &self,
        cab_a_preset: CabPresetParam,
        custom_a_path: Option<String>,
        cab_b_preset: CabPresetParam,
        custom_b_path: Option<String>,
        auto_align: bool,
    ) {
        let sr = self.telemetry.sample_rate.load(Ordering::Relaxed).max(8000.0) as f64;
        let mut err_note: Option<String> = None;

        let ir_a = if let Some(ref p) = custom_a_path
            && PathBuf::from(p).is_file()
        {
            match load_wav_ir(&PathBuf::from(p), sr) {
                Ok(loaded) => {
                    if let Ok(mut saved) = self.params.custom_ir_path.lock() {
                        *saved = loaded.path;
                    }
                    if let Ok(mut label) = self.telemetry.active_ir_label.lock() {
                        *label = loaded.name;
                    }
                    Some(loaded.samples)
                }
                Err(err) => {
                    err_note = Some(format!("Cab A fallback: {err}"));
                    None
                }
            }
        } else {
            if custom_a_path.is_some() {
                err_note = Some("Cab A custom IR missing; using built-in".to_string());
            }
            None
        };
        let (ir_a_l, ir_a_r) = ir_a.map(|s| (s, None)).unwrap_or_else(|| {
            let cab: BuiltinCab = cab_a_preset.into();
            if let Ok(mut path) = self.params.custom_ir_path.lock() {
                *path = None;
            }
            if let Ok(mut label) = self.telemetry.active_ir_label.lock() {
                *label = cab.name().to_string();
            }
            if let Some((l, r)) = synthesize_builtin_stereo_ir(cab, sr) {
                (l, Some(r))
            } else {
                (synthesize_builtin_ir(cab, sr), None)
            }
        });

        let ir_b = if let Some(ref p) = custom_b_path
            && PathBuf::from(p).is_file()
        {
            match load_wav_ir(&PathBuf::from(p), sr) {
                Ok(loaded) => {
                    if let Ok(mut saved) = self.params.custom_ir_b_path.lock() {
                        *saved = loaded.path;
                    }
                    if let Ok(mut label) = self.telemetry.active_ir_b_label.lock() {
                        *label = loaded.name;
                    }
                    Some(loaded.samples)
                }
                Err(err) => {
                    err_note = Some(format!("Cab B fallback: {err}"));
                    None
                }
            }
        } else {
            if custom_b_path.is_some() && err_note.is_none() {
                err_note = Some("Cab B custom IR missing; using built-in".to_string());
            }
            None
        };
        let ir_b = ir_b.unwrap_or_else(|| {
            let cab: BuiltinCab = cab_b_preset.into();
            if let Ok(mut path) = self.params.custom_ir_b_path.lock() {
                *path = None;
            }
            if let Ok(mut label) = self.telemetry.active_ir_b_label.lock() {
                *label = cab.name().to_string();
            }
            synthesize_builtin_ir(cab, sr)
        });

        self.ir_bridge
            .send_both_stereo_irs(ir_a_l, ir_a_r, ir_b, auto_align);
        self.update_loaded_meta();
        if let Some(msg) = err_note
            && let Ok(mut status) = self.telemetry.ir_status_msg.lock()
        {
            *status = msg;
        }
    }

    fn channel_accent(&self) -> Color32 {
        match self.params.channel.value() {
            ChannelParam::Acoustic => Color32::from_rgb(216, 163, 84), // Burnished Spruce Bronze
            ChannelParam::Clean => Color32::from_rgb(56, 201, 224),    // Cold Ice-Steel
            ChannelParam::Crunch => Color32::from_rgb(142, 212, 76),   // Acid Overdrive
            ChannelParam::Rhythm => Color32::from_rgb(232, 36, 54),    // Molten Blood-Crimson
            ChannelParam::Lead => Color32::from_rgb(245, 147, 38),     // Volcanic Amber
        }
    }

    fn apply_builtin_cab(&self, preset: CabPresetParam) {
        let sr = self.telemetry.sample_rate.load(Ordering::Relaxed).max(8000.0) as f64;
        let cab: BuiltinCab = preset.into();
        let align = self.params.cab_auto_align.value();
        if let Some((ir_l, ir_r)) = synthesize_builtin_stereo_ir(cab, sr) {
            self.ir_bridge.send_stereo_ir(ir_l, ir_r, align);
        } else {
            let ir = synthesize_builtin_ir(cab, sr);
            self.ir_bridge.send_ir(ir, align);
        }

        if let Ok(mut path) = self.params.custom_ir_path.lock() {
            *path = None;
        }
        if let Ok(mut label) = self.telemetry.active_ir_label.lock() {
            *label = cab.name().to_string();
        }
        if let Ok(mut status) = self.telemetry.ir_status_msg.lock() {
            *status = "Built-in studio cab A active".to_string();
        }
        self.update_loaded_meta();
    }

    fn apply_builtin_cab_b(&self, preset: CabPresetParam) {
        let sr = self.telemetry.sample_rate.load(Ordering::Relaxed).max(8000.0) as f64;
        let cab: BuiltinCab = preset.into();
        let ir = synthesize_builtin_ir(cab, sr);
        self.ir_bridge
            .send_ir_b(ir, self.params.cab_auto_align.value());

        if let Ok(mut path) = self.params.custom_ir_b_path.lock() {
            *path = None;
        }
        if let Ok(mut label) = self.telemetry.active_ir_b_label.lock() {
            *label = cab.name().to_string();
        }
        if let Ok(mut status) = self.telemetry.ir_status_msg.lock() {
            *status = "Built-in studio cab B active".to_string();
        }
        self.update_loaded_meta();
    }

    fn browse_and_load_wav_ir(&mut self) {
        if self.dialog_rx.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.dialog_rx = Some(rx);
        std::thread::spawn(move || {
            let picked = rfd::FileDialog::new()
                .set_title("Load Cab A Impulse Response (.wav)")
                .add_filter("WAV Impulse Response", &["wav", "WAV"])
                .pick_file();
            let _ = tx.send(DialogResult::LoadIrA(picked));
        });
    }

    fn browse_and_load_wav_ir_b(&mut self) {
        if self.dialog_rx.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.dialog_rx = Some(rx);
        std::thread::spawn(move || {
            let picked = rfd::FileDialog::new()
                .set_title("Load Cab B Impulse Response (.wav)")
                .add_filter("WAV Impulse Response", &["wav", "WAV"])
                .pick_file();
            let _ = tx.send(DialogResult::LoadIrB(picked));
        });
    }

    fn load_ir_from_path(&self, path: PathBuf) -> bool {
        let sr = self.telemetry.sample_rate.load(Ordering::Relaxed).max(8000.0) as f64;
        match load_wav_ir(&path, sr) {
            Ok(loaded) => {
                self.ir_bridge
                    .send_ir(loaded.samples, self.params.cab_auto_align.value());
                if let Ok(mut saved) = self.params.custom_ir_path.lock() {
                    *saved = loaded.path;
                }
                if let Ok(mut label) = self.telemetry.active_ir_label.lock() {
                    *label = loaded.name;
                }
                if let Ok(mut status) = self.telemetry.ir_status_msg.lock() {
                    *status = "Custom Cab A .WAV IR loaded".to_string();
                }
                self.update_loaded_meta();
                true
            }
            Err(err) => {
                if let Ok(mut status) = self.telemetry.ir_status_msg.lock() {
                    *status = err;
                }
                false
            }
        }
    }

    fn load_ir_b_from_path(&self, path: PathBuf) -> bool {
        let sr = self.telemetry.sample_rate.load(Ordering::Relaxed).max(8000.0) as f64;
        match load_wav_ir(&path, sr) {
            Ok(loaded) => {
                self.ir_bridge
                    .send_ir_b(loaded.samples, self.params.cab_auto_align.value());
                if let Ok(mut saved) = self.params.custom_ir_b_path.lock() {
                    *saved = loaded.path;
                }
                if let Ok(mut label) = self.telemetry.active_ir_b_label.lock() {
                    *label = loaded.name;
                }
                if let Ok(mut status) = self.telemetry.ir_status_msg.lock() {
                    *status = "Custom Cab B .WAV IR loaded".to_string();
                }
                self.update_loaded_meta();
                true
            }
            Err(err) => {
                if let Ok(mut status) = self.telemetry.ir_status_msg.lock() {
                    *status = err;
                }
                false
            }
        }
    }

    fn save_preset_dialog(&mut self) {
        if self.dialog_rx.is_some() {
            return;
        }
        let ch_name = match self.params.channel.value() {
            ChannelParam::Acoustic => "Acoustic",
            ChannelParam::Clean => "Clean",
            ChannelParam::Crunch => "Crunch",
            ChannelParam::Rhythm => "Rhythm",
            ChannelParam::Lead => "Lead",
        };
        let default_file = format!("Obsidian7_{ch_name}.json");
        let (ir_label, ir_b_label) = self.read_ir_labels();
        let snapshot = ObsidianPreset::from_vst_params(&self.params, &ir_label, &ir_b_label, None);
        let (tx, rx) = mpsc::channel();
        self.dialog_rx = Some(rx);

        std::thread::spawn(move || {
            let picked = rfd::FileDialog::new()
                .set_title("Save Obsidian-7 Preset (.json — compatible with Pi 5 Rack PWA)")
                .add_filter("Obsidian-7 Preset JSON", &["json", "JSON"])
                .set_file_name(&default_file)
                .save_file();
            let status_msg = picked.map(|path| {
                let preset_name = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .map(|s| s.to_string());
                let mut preset = snapshot;
                preset.name = preset_name.clone();
                match preset.to_json_pretty() {
                    Ok(json) => match std::fs::write(&path, json) {
                        Ok(()) => format!(
                            "Saved preset: {}",
                            preset_name.as_deref().unwrap_or("preset")
                        ),
                        Err(e) => format!("Preset save failed: {e}"),
                    },
                    Err(e) => e,
                }
            });
            let _ = tx.send(DialogResult::SavePresetStatus(status_msg));
        });
    }

    fn load_preset_dialog(&mut self) {
        if self.dialog_rx.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.dialog_rx = Some(rx);
        std::thread::spawn(move || {
            let picked = rfd::FileDialog::new()
                .set_title("Load Obsidian-7 Preset (.json from VST or Pi 5 Rack PWA)")
                .add_filter("Obsidian-7 Preset JSON", &["json", "JSON"])
                .pick_file();
            let _ = tx.send(DialogResult::LoadPreset(picked));
        });
    }

    fn apply_loaded_preset(&mut self, setter: &ParamSetter, preset: ObsidianPreset, status_label: String) {
        // Save outgoing channel's unsaved edits before switching to another channel via preset
        let prev_ch = self.params.channel.value();
        if Self::channel_id(prev_ch) != preset.channel {
            self.snapshot_current_channel_into_bank(Some(prev_ch));
        }

        preset.apply_to_vst_params(&self.params, setter);
        self.telemetry
            .preset_load_epoch
            .fetch_add(1, Ordering::Release);

        let target_ch = preset.channel_param();
        self.last_ui_channel = target_ch;
        let cab_preset = preset.cab_preset_param();
        self.last_cab_preset = cab_preset;
        let cab_b_preset = preset.cab_b_preset_param();
        self.last_cab_b_preset = cab_b_preset;
        self.last_cab_auto_align = preset.cab_auto_align;

        // Restore custom .wav IRs if valid locally; otherwise fall back cleanly to built-in cabs
        self.load_or_fallback_both_cabs(
            cab_preset,
            preset.custom_ir_path.clone(),
            cab_b_preset,
            preset.custom_ir_b_path.clone(),
            preset.cab_auto_align,
        );

        // Persist into channel_bank AFTER resolving any missing custom IR fallback so no dangling paths remain
        self.snapshot_current_channel_into_bank(Some(target_ch));

        if let Ok(mut status) = self.telemetry.ir_status_msg.lock()
            && !status.contains("fallback")
            && !status.contains("missing")
        {
            *status = status_label;
        }
    }

    fn poll_file_dialog(&mut self, setter: &ParamSetter) {
        let Some(rx) = self.dialog_rx.as_ref() else {
            return;
        };
        match rx.try_recv() {
            Ok(result) => {
                self.dialog_rx = None;
                match result {
                    DialogResult::LoadIrA(Some(path)) => {
                        let _ = self.load_ir_from_path(path);
                    }
                    DialogResult::LoadIrB(Some(path)) => {
                        if self.load_ir_b_from_path(path) {
                            self.set_param(setter, &self.params.dual_cab_enabled, true);
                        }
                    }
                    DialogResult::LoadPreset(Some(path)) => {
                        let file_stem = path
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .unwrap_or("preset")
                            .to_string();
                        match std::fs::read_to_string(&path) {
                            Ok(txt) => match ObsidianPreset::from_json(&txt) {
                                Ok(preset) => {
                                    let label = preset.name.clone().unwrap_or(file_stem);
                                    self.apply_loaded_preset(
                                        setter,
                                        preset,
                                        format!("Loaded preset: {label}"),
                                    );
                                }
                                Err(e) => {
                                    if let Ok(mut status) = self.telemetry.ir_status_msg.lock() {
                                        *status = e;
                                    }
                                }
                            },
                            Err(e) => {
                                if let Ok(mut status) = self.telemetry.ir_status_msg.lock() {
                                    *status = format!("Could not read preset: {e}");
                                }
                            }
                        }
                    }
                    DialogResult::SavePresetStatus(Some(msg)) => {
                        if let Ok(mut status) = self.telemetry.ir_status_msg.lock() {
                            *status = msg;
                        }
                    }
                    DialogResult::LoadIrA(None)
                    | DialogResult::LoadIrB(None)
                    | DialogResult::LoadPreset(None)
                    | DialogResult::SavePresetStatus(None) => {}
                }
            }
            Err(TryRecvError::Disconnected) => {
                self.dialog_rx = None;
            }
            Err(TryRecvError::Empty) => {}
        }
    }
}

impl ObsidianEguiApp {
    fn apply_visuals(egui_ctx: &egui::Context) {
        let mut visuals = egui::Visuals::dark();
        visuals.panel_fill = Color32::from_rgb(9, 9, 12);
        visuals.window_fill = Color32::from_rgb(9, 9, 12);
        visuals.override_text_color = Some(Color32::from_rgb(236, 238, 244));
        // Disable egui's default +1px button hover expansion so buttons never jump on hover
        visuals.widgets.noninteractive.expansion = 0.0;
        visuals.widgets.inactive.expansion = 0.0;
        visuals.widgets.hovered.expansion = 0.0;
        visuals.widgets.active.expansion = 0.0;
        visuals.widgets.open.expansion = 0.0;
        visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, Color32::from_rgb(104, 108, 124));
        visuals.widgets.active.bg_stroke = Stroke::new(1.0, Color32::from_rgb(152, 156, 174));
        egui_ctx.set_visuals(visuals);
    }

    fn draw_ui(&mut self, ui: &mut Ui) {
        self.ir_bridge.drain_recycled();

        let Some(gui_ctx) = self.gui_ctx.clone() else {
            return;
        };
        let setter = gui_ctx.param_setter();

        // Poll any completed background file dialog without blocking UI painting
        self.poll_file_dialog(&setter);

        // Sync FCB1010 top-row Stompbox CCs BEFORE MIDI Program Change scene switches so
        // pre-PC FX toggles are captured on the outgoing channel rather than clobbering the new one.
        let fx_params: [&BoolParam; 11] = [
            &self.params.boost,
            &self.params.mark_eq_enabled,
            &self.params.doubler_enabled,
            &self.params.chorus_enabled,
            &self.params.delay_enabled,
            &self.params.reverb_enabled,
            &self.params.room_thump,
            &self.params.harm_enabled,
            &self.params.phaser_enabled,
            &self.params.trem_enabled,
            &self.params.comp_enabled,
        ];
        for (i, p) in fx_params.iter().enumerate() {
            let v = self.telemetry.pending_midi_fx[i].swap(-1, Ordering::Relaxed);
            if v == 0 || v == 1 {
                self.set_param(&setter, *p, v == 1);
            }
        }

        // Sync MIDI Program Change scene requests (PC 0-4) from the audio thread
        let midi_scene = self.telemetry.pending_midi_scene.swap(-1, Ordering::Relaxed);
        if (0..=4).contains(&midi_scene) {
            let ch = match midi_scene {
                0 => ChannelParam::Acoustic,
                1 => ChannelParam::Clean,
                2 => ChannelParam::Crunch,
                3 => ChannelParam::Rhythm,
                _ => ChannelParam::Lead,
            };
            self.switch_channel(&setter, ch);
        }

        // Detect external DAW automation changing `params.channel` and recall per-channel memory cleanly
        let current_ch = self.params.channel.value();
        if current_ch != self.last_ui_channel {
            let prev_ch = self.last_ui_channel;
            self.apply_channel_transition(&setter, prev_ch, current_ch, false);
        }

        let accent = self.channel_accent();

        // Detect DAW automation changing the built-in cab presets or auto-align
        let current_preset = self.params.builtin_cab.value();
        if current_preset != self.last_cab_preset {
            self.last_cab_preset = current_preset;
            let has_custom = self
                .params
                .custom_ir_path
                .lock()
                .ok()
                .and_then(|p| p.clone())
                .is_some();
            if !has_custom {
                self.apply_builtin_cab(current_preset);
            }
        }
        let current_b = self.params.builtin_cab_b.value();
        if current_b != self.last_cab_b_preset {
            self.last_cab_b_preset = current_b;
            let has_custom_b = self
                .params
                .custom_ir_b_path
                .lock()
                .ok()
                .and_then(|p| p.clone())
                .is_some();
            if !has_custom_b {
                self.apply_builtin_cab_b(current_b);
            }
        }
        let current_align = self.params.cab_auto_align.value();
        if current_align != self.last_cab_auto_align {
            self.last_cab_auto_align = current_align;
            self.ir_bridge.realign_b(current_align);
            self.update_loaded_meta();
        }

        let bg_rect = ui.max_rect();
        paint_obsidian_chassis(ui.painter(), bg_rect, accent);

        ui.add_space(9.0);

        egui::Frame::NONE
            .inner_margin(egui::Margin::symmetric(16, 4))
            .show(ui, |ui| {
                // === ROW 1: HEADER + CHANNEL FOOTSWITCHES + METERS (848 px inner) ===
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 5.0;
                    draw_obsidian_crest(ui, accent);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        ui.label(
                            egui::RichText::new("OBSIDIAN-7")
                                .font(FontId::proportional(20.0))
                                .strong()
                                .color(Color32::from_rgb(245, 246, 250)),
                        );
                        ui.label(
                            egui::RichText::new("7-STRING TUBE RACK")
                                .font(FontId::proportional(8.5))
                                .strong()
                                .color(Color32::from_rgb(122, 126, 140)),
                        );
                    });

                    ui.add_space(3.0);
                    draw_pilot_jewel(ui, accent);
                    let active_ch = self.params.channel.value();
                    let ch_heat = match active_ch {
                        ChannelParam::Lead => 1.0,
                        ChannelParam::Rhythm => 0.95,
                        ChannelParam::Crunch => 0.72,
                        ChannelParam::Clean | ChannelParam::Acoustic => 0.42,
                    };
                    let tube_glow = (0.25 + self.params.gain.value() * 0.75 * ch_heat).clamp(0.25, 1.0);
                    let tube_tint = match active_ch {
                        ChannelParam::Rhythm | ChannelParam::Lead => Color32::from_rgb(255, 76, 26),
                        _ => Color32::from_rgb(255, 152, 56),
                    };
                    draw_tube_bank(ui, tube_glow, tube_tint);

                    ui.add_space(6.0);

                    for (ch, label, color) in [
                        (
                            ChannelParam::Acoustic,
                            "ACOUST",
                            Color32::from_rgb(216, 163, 84),
                        ),
                        (ChannelParam::Clean, "CLEAN", Color32::from_rgb(56, 201, 224)),
                        (
                            ChannelParam::Crunch,
                            "CRUNCH",
                            Color32::from_rgb(142, 212, 76),
                        ),
                        (ChannelParam::Rhythm, "RHYTHM", Color32::from_rgb(232, 36, 54)),
                        (ChannelParam::Lead, "LEAD", Color32::from_rgb(245, 147, 38)),
                    ] {
                        if channel_switch(ui, label, active_ch == ch, color) {
                            self.switch_channel(&setter, ch);
                        }
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let os_on = self.params.oversample_4x.value();
                        if pill_toggle(ui, "4x OS", os_on, Color32::from_rgb(76, 201, 240)) {
                            self.set_param(&setter, &self.params.oversample_4x, !os_on);
                        }

                        ui.add_space(8.0);
                        let in_pk = self.telemetry.input_peak.load(Ordering::Relaxed);
                        let in_hold = self.telemetry.input_peak_hold.load(Ordering::Relaxed);
                        let out_pk = self.telemetry.output_peak.load(Ordering::Relaxed);
                        draw_level_meter(ui, "OUT", out_pk, accent);
                        ui.add_space(8.0);
                        if draw_input_cal_meter(ui, in_pk, in_hold) {
                            self.telemetry.input_peak_hold.store(0.0, Ordering::Relaxed);
                        }
                    });
                });

                ui.add_space(8.0);

                // === ROW 2: MAIN AMP FACEPLATE (184 + 8 + 226 + 8 + 422 = 848 px exact, 200 px equal height) ===
                let io_steel = Color32::from_rgb(176, 186, 204);
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    // --- PANEL A: GLOBAL DI INPUT + PER-CHANNEL DI GATE (184 x 200, inner 160 x 164) ---
                    section_panel(ui, "GLOBAL IN / DI GATE", 184.0, 200.0, accent, |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;

                        // Recessed GLOBAL INPUT sub-frame (neutral brushed steel: rig-level I/O trim, not per-channel)
                        egui::Frame::NONE
                            .fill(Color32::from_rgb(13, 14, 18))
                            .stroke(Stroke::new(1.0, Color32::from_rgb(54, 60, 74)))
                            .corner_radius(CornerRadius::same(3))
                            .inner_margin(egui::Margin::symmetric(8, 6))
                            .show(ui, |ui| {
                                ui.set_min_width(142.0);
                                ui.set_max_width(142.0);
                                ui.horizontal_top(|ui| {
                                    ui.spacing_mut().item_spacing.x = 0.0;
                                    ui.vertical(|ui| {
                                        ui.add_space(3.0);
                                        draw_knob(
                                            ui,
                                            &self.params.input_db,
                                            &setter,
                                            "INPUT",
                                            35.0,
                                            io_steel,
                                        );
                                    });
                                    ui.add_space(10.0);
                                    ui.vertical(|ui| {
                                        ui.add_space(4.0);
                                        ui.label(
                                            egui::RichText::new("GLOBAL DI")
                                                .font(FontId::proportional(8.5))
                                                .strong()
                                                .color(io_steel),
                                        );
                                        ui.add_space(5.0);
                                        let in_hold =
                                            self.telemetry.input_peak_hold.load(Ordering::Relaxed);
                                        let (cal_db_txt, cal_status, cal_col) =
                                            input_cal_status(in_hold);
                                        let (badge_rect, badge_resp) = ui.allocate_exact_size(
                                            vec2(84.0, 32.0),
                                            Sense::click(),
                                        );
                                        let badge_bg = if badge_resp.hovered() {
                                            Color32::from_rgb(28, 33, 44)
                                        } else {
                                            Color32::from_rgb(15, 18, 24)
                                        };
                                        ui.painter().rect(
                                            badge_rect,
                                            CornerRadius::same(4),
                                            badge_bg,
                                            Stroke::new(1.0, cal_col.linear_multiply(0.65)),
                                            StrokeKind::Inside,
                                        );
                                        ui.painter().text(
                                            pos2(badge_rect.center().x, badge_rect.top() + 10.0),
                                            egui::Align2::CENTER_CENTER,
                                            cal_db_txt,
                                            FontId::proportional(9.5),
                                            Color32::from_rgb(232, 238, 248),
                                        );
                                        ui.painter().text(
                                            pos2(
                                                badge_rect.center().x,
                                                badge_rect.bottom() - 9.0,
                                            ),
                                            egui::Align2::CENTER_CENTER,
                                            cal_status,
                                            FontId::proportional(8.8),
                                            cal_col,
                                        );
                                        if badge_resp
                                            .on_hover_text(
                                                "Global DI peak-hold (shared across all channels; target: -12 to -6 dBFS).\nClick to reset peak hold.",
                                            )
                                            .clicked()
                                        {
                                            self.telemetry
                                                .input_peak_hold
                                                .store(0.0, Ordering::Relaxed);
                                        }
                                    });
                                });
                            });

                        ui.add_space(16.0);

                        // Per-channel DI Noise Gate controls + compact live green/red status LED next to GATE
                        ui.horizontal_top(|ui| {
                            ui.spacing_mut().item_spacing.x = 0.0;
                            ui.add_space(6.0);
                            ui.vertical(|ui| {
                                ui.add_space(17.0);
                                let gate_gain = self.telemetry.gate_gain.load(Ordering::Relaxed);
                                let open = gate_gain > 0.5;
                                let led_col = if open {
                                    Color32::from_rgb(76, 220, 130)
                                } else {
                                    Color32::from_rgb(230, 70, 75)
                                };
                                let (r, resp) =
                                    ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
                                ui.painter().circle_filled(
                                    r.center(),
                                    5.5,
                                    Color32::from_rgba_unmultiplied(
                                        led_col.r(),
                                        led_col.g(),
                                        led_col.b(),
                                        55,
                                    ),
                                );
                                ui.painter().circle_filled(r.center(), 3.6, led_col);
                                resp.on_hover_text(if open {
                                    "DI Gate: OPEN"
                                } else {
                                    "DI Gate: CLAMPED"
                                });
                            });
                            ui.add_space(4.0);
                            draw_knob(
                                ui,
                                &self.params.gate_thresh_db,
                                &setter,
                                "GATE",
                                44.0,
                                accent,
                            );
                            ui.add_space(24.0);
                            draw_knob(
                                ui,
                                &self.params.gate_release_ms,
                                &setter,
                                "RELEASE",
                                44.0,
                                accent,
                            );
                        });
                    });

                    // --- PANEL B: PREAMP & SWITCHABLE BOOST (226 x 200, inner 202 x 164) ---
                    section_panel(ui, "PREAMP / BOOST", 226.0, 200.0, accent, |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;

                        // Top row: 3-row Boost stack on left + TIGHT & GAIN knobs on right
                        ui.horizontal_top(|ui| {
                            ui.spacing_mut().item_spacing.x = 0.0;
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 4.0;
                                let boost_on = self.params.boost.value();
                                if sized_pill(
                                    ui,
                                    "BOOST",
                                    70.0,
                                    boost_on,
                                    Color32::from_rgb(80, 225, 120),
                                ) {
                                    self.set_param(&setter, &self.params.boost, !boost_on);
                                }
                                let bm = self.params.boost_mode.value();
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 4.0;
                                    for (mode, label) in [
                                        (BoostModeParam::Od808, "808"),
                                        (BoostModeParam::Grind33, "33"),
                                    ] {
                                        if sized_pill(
                                            ui,
                                            label,
                                            33.0,
                                            bm == mode,
                                            Color32::from_rgb(110, 225, 150),
                                        ) {
                                            self.set_param(&setter, &self.params.boost_mode, mode);
                                        }
                                    }
                                });
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 4.0;
                                    for (mode, label) in [
                                        (BoostModeParam::TcPre, "TC"),
                                        (BoostModeParam::RatFuzz, "RAT"),
                                    ] {
                                        if sized_pill(
                                            ui,
                                            label,
                                            33.0,
                                            bm == mode,
                                            Color32::from_rgb(110, 225, 150),
                                        ) {
                                            self.set_param(&setter, &self.params.boost_mode, mode);
                                        }
                                    }
                                });
                            });

                            ui.add_space(16.0);
                            ui.vertical(|ui| {
                                ui.add_space(4.0);
                                draw_knob(
                                    ui,
                                    &self.params.tight_hz,
                                    &setter,
                                    "TIGHT",
                                    42.0,
                                    accent,
                                );
                            });
                            ui.add_space(14.0);
                            ui.vertical(|ui| {
                                ui.add_space(3.0);
                                draw_knob(ui, &self.params.gain, &setter, "GAIN", 44.0, accent);
                            });
                        });

                        ui.add_space(12.0);

                        // Framed Pre-Amp Parallel Compressor module (generous internal padding, flush with Preamp Blend)
                        let comp_col = Color32::from_rgb(56, 201, 224);
                        egui::Frame::NONE
                            .fill(Color32::from_rgb(13, 14, 18))
                            .stroke(Stroke::new(1.0, Color32::from_rgb(44, 46, 56)))
                            .corner_radius(CornerRadius::same(3))
                            .inner_margin(egui::Margin::symmetric(8, 6))
                            .show(ui, |ui| {
                                ui.set_min_width(184.0);
                                ui.set_max_width(184.0);
                                ui.set_min_height(62.0);
                                ui.horizontal_top(|ui| {
                                    ui.spacing_mut().item_spacing.x = 0.0;
                                    ui.vertical(|ui| {
                                        ui.add_space(6.0);
                                        let comp_on = self.params.comp_enabled.value();
                                        if sized_pill(
                                            ui,
                                            if comp_on { "COMP ON" } else { "COMP" },
                                            68.0,
                                            comp_on,
                                            comp_col,
                                        ) {
                                            self.set_param(
                                                &setter,
                                                &self.params.comp_enabled,
                                                !comp_on,
                                            );
                                        }
                                        ui.add_space(5.0);
                                        let cgr =
                                            self.telemetry.comp_gr_db.load(Ordering::Relaxed);
                                        ui.label(
                                            egui::RichText::new(format!("GR -{cgr:.1} dB"))
                                                .font(FontId::monospace(8.5))
                                                .color(if comp_on && cgr > 0.2 {
                                                    comp_col
                                                } else {
                                                    Color32::from_rgb(118, 124, 138)
                                                }),
                                        );
                                        ui.add_space(2.0);
                                        let (gr_rect, _) = ui.allocate_exact_size(
                                            vec2(68.0, 5.0),
                                            Sense::hover(),
                                        );
                                        ui.painter().rect_filled(
                                            gr_rect,
                                            CornerRadius::same(2),
                                            Color32::from_rgb(20, 22, 28),
                                        );
                                        let frac = (cgr / 16.0).clamp(0.0, 1.0);
                                        if frac > 0.01 {
                                            let fill_r = egui::Rect::from_min_size(
                                                gr_rect.min,
                                                vec2(gr_rect.width() * frac, gr_rect.height()),
                                            );
                                            ui.painter().rect_filled(
                                                fill_r,
                                                CornerRadius::same(2),
                                                comp_col,
                                            );
                                        }
                                    });
                                    ui.add_space(16.0);
                                    ui.vertical(|ui| {
                                        ui.add_space(3.0);
                                        draw_knob(
                                            ui,
                                            &self.params.comp_amount,
                                            &setter,
                                            "COMP",
                                            32.0,
                                            comp_col,
                                        );
                                    });
                                    ui.add_space(14.0);
                                    ui.vertical(|ui| {
                                        ui.add_space(3.0);
                                        draw_knob(
                                            ui,
                                            &self.params.comp_mix,
                                            &setter,
                                            "BLEND",
                                            32.0,
                                            comp_col,
                                        );
                                    });
                                });
                            });
                    });

                    // --- PANEL C: TONE STACK, POWER AMP & PREAMP BLEND (422 x 200, inner 398 x 164) ---
                    section_panel(ui, "TONE STACK / POWER & BLEND", 422.0, 200.0, accent, |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 0.0;
                            ui.add_space(15.0);
                            draw_knob(ui, &self.params.bass, &setter, "BASS", 46.0, accent);
                            ui.add_space(27.0);
                            draw_knob(ui, &self.params.mid, &setter, "MID", 46.0, accent);
                            ui.add_space(27.0);
                            draw_knob(ui, &self.params.treble, &setter, "TREBLE", 46.0, accent);
                            ui.add_space(27.0);
                            draw_knob(ui, &self.params.depth, &setter, "DEPTH", 46.0, accent);
                            ui.add_space(27.0);
                            draw_knob(
                                ui,
                                &self.params.presence,
                                &setter,
                                "PRESENCE",
                                46.0,
                                accent,
                            );
                        });

                        ui.add_space(14.0);

                        // Bottom sub-row: MASTER aligned under BASS + Preamp Blend aligned MID..PRESENCE
                        let dual_col = Color32::from_rgb(245, 158, 86);
                        let blend_supported = !matches!(
                            self.params.channel.value(),
                            ChannelParam::Acoustic | ChannelParam::Clean
                        );
                        ui.horizontal_top(|ui| {
                            ui.spacing_mut().item_spacing.x = 0.0;
                            ui.add_space(16.0);
                            ui.vertical(|ui| {
                                ui.add_space(3.0);
                                draw_knob(
                                    ui,
                                    &self.params.output_db,
                                    &setter,
                                    "MASTER",
                                    42.0,
                                    io_steel,
                                );
                            });
                            ui.add_space(28.0);

                            // Subtle framed Preamp Blend module (296 px wide, aligned flush with COMP box in Panel B)
                            egui::Frame::NONE
                                .fill(Color32::from_rgb(13, 14, 18))
                                .stroke(Stroke::new(1.0, Color32::from_rgb(44, 46, 56)))
                                .corner_radius(CornerRadius::same(3))
                                .inner_margin(egui::Margin::symmetric(12, 6))
                                .show(ui, |ui| {
                                    ui.set_min_width(272.0);
                                    ui.set_max_width(272.0);
                                    ui.set_min_height(62.0);
                                    if blend_supported {
                                        ui.horizontal_top(|ui| {
                                            ui.spacing_mut().item_spacing.x = 0.0;
                                            ui.vertical(|ui| {
                                                ui.add_space(6.0);
                                                ui.horizontal(|ui| {
                                                    let dual_on =
                                                        self.params.dual_amp_enabled.value();
                                                    if pill_toggle(
                                                        ui,
                                                        if dual_on {
                                                            "PREAMP BLEND ON"
                                                        } else {
                                                            "PREAMP BLEND"
                                                        },
                                                        dual_on,
                                                        dual_col,
                                                    ) {
                                                        self.set_param(
                                                            &setter,
                                                            &self.params.dual_amp_enabled,
                                                            !dual_on,
                                                        );
                                                    }
                                                });
                                                ui.add_space(6.0);
                                                ui.horizontal(|ui| {
                                                    ui.spacing_mut().item_spacing.x = 5.0;
                                                    let dv = self.params.dual_amp_voice.value();
                                                    for (v, lbl) in [
                                                        (DualVoiceParam::Grind5150, "5150"),
                                                        (DualVoiceParam::RectoModern, "RECTO"),
                                                        (DualVoiceParam::CleanClarity, "CLEAN"),
                                                        (DualVoiceParam::Valvestate8100, "8100"),
                                                    ] {
                                                        if sized_pill(
                                                            ui,
                                                            lbl,
                                                            46.0,
                                                            dv == v,
                                                            dual_col,
                                                        ) {
                                                            self.set_param(
                                                                &setter,
                                                                &self.params.dual_amp_voice,
                                                                v,
                                                            );
                                                        }
                                                    }
                                                });
                                            });
                                            ui.add_space(26.0);
                                            ui.vertical(|ui| {
                                                ui.add_space(3.0);
                                                draw_knob(
                                                    ui,
                                                    &self.params.dual_amp_blend,
                                                    &setter,
                                                    "BLEND",
                                                    34.0,
                                                    dual_col,
                                                );
                                            });
                                        });
                                    } else {
                                        ui.vertical_centered(|ui| {
                                            ui.add_space(16.0);
                                            ui.label(
                                                egui::RichText::new("PREAMP BLEND")
                                                    .font(FontId::proportional(9.5))
                                                    .strong()
                                                    .color(Color32::from_rgb(108, 114, 130)),
                                            );
                                            ui.add_space(2.0);
                                            ui.label(
                                                egui::RichText::new(
                                                    "Available on Crunch, Rhythm & Lead",
                                                )
                                                .font(FontId::proportional(9.5))
                                                .color(Color32::from_rgb(86, 92, 108)),
                                            );
                                        });
                                    }
                                });
                        });
                    });
                });

                ui.add_space(8.0);

                // === ROW 3: LOWER RACK DECK TAB BAR ===
                let fx_any_on = self.params.wah_enabled.value()
                    || self.telemetry.wah_active.load(Ordering::Relaxed)
                    || self.params.doubler_enabled.value()
                    || self.params.chorus_enabled.value()
                    || self.params.delay_enabled.value()
                    || self.params.reverb_enabled.value();

                let harm_phaser_on = self.params.harm_enabled.value()
                    || self.params.phaser_enabled.value()
                    || self.params.trem_enabled.value();

                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if rack_tab_button(
                        ui,
                        "EQ • CAB • CHUG",
                        180.0,
                        self.active_tab == RackTab::EqCab,
                        self.params.mark_eq_enabled.value(),
                        accent,
                    ) {
                        self.active_tab = RackTab::EqCab;
                    }
                    if rack_tab_button(
                        ui,
                        "WAH • STEREO FX",
                        180.0,
                        self.active_tab == RackTab::PedalsFx,
                        fx_any_on,
                        Color32::from_rgb(86, 196, 232),
                    ) {
                        self.active_tab = RackTab::PedalsFx;
                    }
                    if rack_tab_button(
                        ui,
                        "HARM • PHASER • TREM",
                        180.0,
                        self.active_tab == RackTab::HarmPhaser,
                        harm_phaser_on,
                        Color32::from_rgb(245, 118, 178),
                    ) {
                        self.active_tab = RackTab::HarmPhaser;
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 5.0;
                        let tuner_on = self.telemetry.tuner_enabled.load(Ordering::Relaxed);
                        if mini_pill(
                            ui,
                            if tuner_on { "TUNER ON" } else { "TUNER" },
                            tuner_on,
                            Color32::from_rgb(76, 217, 130),
                        ) {
                            self.telemetry
                                .tuner_enabled
                                .store(!tuner_on, Ordering::Relaxed);
                        }
                        if mini_pill(ui, "LOAD", false, Color32::from_rgb(120, 185, 255)) {
                            self.load_preset_dialog();
                        }
                        if mini_pill(ui, "SAVE", false, Color32::from_rgb(90, 220, 145)) {
                            self.save_preset_dialog();
                        }
                        egui::ComboBox::from_id_salt("factory_preset_combo")
                            .selected_text(
                                egui::RichText::new("FACTORY")
                                    .font(FontId::proportional(9.5))
                                    .strong()
                                    .color(Color32::from_rgb(244, 184, 76)),
                            )
                            .width(96.0)
                            .show_ui(ui, |ui| {
                                for &(id, label) in ObsidianPreset::factory_preset_catalog() {
                                    if ui.selectable_label(false, label).clicked()
                                        && let Some(preset) = ObsidianPreset::factory_preset(id)
                                    {
                                        self.apply_loaded_preset(
                                            &setter,
                                            preset,
                                            format!("Factory preset: {label}"),
                                        );
                                    }
                                }
                            });
                    });
                });

                ui.add_space(6.0);

                // === ROW 4: ACTIVE LOWER RACK DECK (848 x 262 px flush across all 3 tabs) ===
                match self.active_tab {
                    RackTab::EqCab => self.ui_tab_eq_cab(ui, &setter, accent),
                    RackTab::PedalsFx => self.ui_tab_pedals_fx(ui, &setter, accent),
                    RackTab::HarmPhaser => self.ui_tab_harm_phaser(ui, &setter),
                }
            });

        // === CHROMATIC TUNER OVERLAY (GUI button or MIDI CC 65) ===
        if self.telemetry.tuner_enabled.load(Ordering::Relaxed) {
            self.ui_tuner_overlay(ui.ctx());
        }
    }
}

impl NiceEguiApp for ObsidianEguiApp {
    fn build(
        &mut self,
        egui_ctx: egui::Context,
        nice_gui_ctx: GuiContext,
        _frame: &mut Frame,
    ) -> Result<(), nice_plug_egui::baseview::HandlerError> {
        Self::apply_visuals(&egui_ctx);
        self.gui_ctx = Some(nice_gui_ctx);
        Ok(())
    }

    fn editor_closed(&mut self) {
        self.gui_ctx = None;
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut Frame) {
        self.draw_ui(ui);
    }
}

impl ObsidianEguiApp {
    fn ui_tuner_overlay(&self, ctx: &egui::Context) {
        let midi = self.telemetry.tuner_midi.load(Ordering::Relaxed);
        let freq = self.telemetry.tuner_freq_hz.load(Ordering::Relaxed);
        let cents = self.telemetry.tuner_cents.load(Ordering::Relaxed);
        let mute_on = self.telemetry.tuner_mute.load(Ordering::Relaxed);
        let locked = midi >= 0 && freq > 0.0;
        let in_tune = locked && cents.abs() <= 3.0;
        let close = locked && cents.abs() <= 12.0;

        let status_col = if !locked {
            Color32::from_rgb(120, 130, 150)
        } else if in_tune {
            Color32::from_rgb(76, 217, 130)
        } else if close {
            Color32::from_rgb(244, 184, 76)
        } else {
            Color32::from_rgb(239, 68, 68)
        };

        egui::Area::new(egui::Id::unique("obsidian7_tuner_overlay"))
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                egui::Frame::NONE
                    .fill(Color32::from_rgb(10, 10, 13))
                    .stroke(Stroke::new(2.0, status_col))
                    .corner_radius(CornerRadius::same(4))
                    .inner_margin(egui::Margin::symmetric(22, 16))
                    .show(ui, |ui| {
                        ui.set_min_width(420.0);
                        ui.horizontal(|ui| {
                            ui.label(
                                egui::RichText::new("TUNER  •  440 Hz")
                                    .font(FontId::proportional(11.0))
                                    .strong()
                                    .color(Color32::from_rgb(165, 176, 198)),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if mini_pill(ui, "CLOSE", false, Color32::from_rgb(239, 68, 68)) {
                                    self.telemetry
                                        .tuner_enabled
                                        .store(false, Ordering::Relaxed);
                                }
                                ui.add_space(4.0);
                                if mini_pill(
                                    ui,
                                    if mute_on { "MUTED" } else { "LIVE OUT" },
                                    mute_on,
                                    Color32::from_rgb(245, 145, 72),
                                ) {
                                    self.telemetry
                                        .tuner_mute
                                        .store(!mute_on, Ordering::Relaxed);
                                }
                            });
                        });

                        ui.add_space(10.0);
                        ui.vertical_centered(|ui| {
                            let note_txt = if locked {
                                crate::dsp::tuner::midi_note_name(midi)
                            } else {
                                "--".to_string()
                            };
                            ui.label(
                                egui::RichText::new(note_txt)
                                    .font(FontId::proportional(54.0))
                                    .strong()
                                    .color(status_col),
                            );
                            let sub_txt = if locked {
                                let dir = if in_tune {
                                    "IN TUNE"
                                } else if cents < 0.0 {
                                    "FLAT  ▲"
                                } else {
                                    "▼  SHARP"
                                };
                                format!("{freq:.1} Hz   •   {:+.1} ¢   •   {dir}", cents)
                            } else {
                                "Listening...".to_string()
                            };
                            ui.label(
                                egui::RichText::new(sub_txt)
                                    .font(FontId::monospace(12.0))
                                    .color(Color32::from_rgb(200, 210, 228)),
                            );
                        });

                        ui.add_space(12.0);
                        // High-precision ±50 cent needle bar
                        let (bar_rect, _) =
                            ui.allocate_exact_size(vec2(390.0, 28.0), Sense::hover());
                        let p = ui.painter();
                        p.rect(
                            bar_rect,
                            CornerRadius::same(6),
                            Color32::from_rgb(9, 11, 16),
                            Stroke::new(1.0, Color32::from_rgb(44, 52, 68)),
                            StrokeKind::Inside,
                        );
                        // Green ±3 cent center target zone
                        let cx = bar_rect.center().x;
                        let zone_half = bar_rect.width() * (3.0 / 100.0);
                        p.rect_filled(
                            Rect::from_min_max(
                                pos2(cx - zone_half, bar_rect.top() + 2.0),
                                pos2(cx + zone_half, bar_rect.bottom() - 2.0),
                            ),
                            2.0,
                            Color32::from_rgba_unmultiplied(76, 217, 130, 55),
                        );
                        // Tick marks at -50, -25, -10, 0, +10, +25, +50
                        for tick in [-50.0_f32, -25.0, -10.0, 0.0, 10.0, 25.0, 50.0] {
                            let tx = cx + (tick / 50.0) * (bar_rect.width() * 0.46);
                            let col = if tick == 0.0 {
                                Color32::from_rgb(76, 217, 130)
                            } else {
                                Color32::from_rgb(70, 80, 98)
                            };
                            p.line_segment(
                                [pos2(tx, bar_rect.top() + 3.0), pos2(tx, bar_rect.bottom() - 3.0)],
                                Stroke::new(if tick == 0.0 { 2.0 } else { 1.0 }, col),
                            );
                        }
                        if locked {
                            let nx = cx + (cents.clamp(-50.0, 50.0) / 50.0) * (bar_rect.width() * 0.46);
                            p.rect_filled(
                                Rect::from_center_size(pos2(nx, bar_rect.center().y), vec2(7.0, 22.0)),
                                3.0,
                                status_col,
                            );
                        }
                    });
            });
    }

    /// Tab 1: Mesa Mark V 5-Band Graphic EQ | Cab IR Convolver | Chug & Room Thump (848 x 256 exact)
    fn ui_tab_eq_cab(&mut self, ui: &mut Ui, setter: &ParamSetter, accent: Color32) {
        let eq_col = Color32::from_rgb(244, 184, 76);

        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            // --- LEFT (368 x 262): MESA MARK V 5-BAND GRAPHIC EQ ---
            section_panel(ui, "5-BAND GRAPHIC EQ", 368.0, 262.0, eq_col, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 5.0;
                    let geq_on = self.params.mark_eq_enabled.value();
                    if pill_toggle(ui, if geq_on { "EQ ON" } else { "EQ OFF" }, geq_on, eq_col) {
                        self.set_param(setter, &self.params.mark_eq_enabled, !geq_on);
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 5.0;
                        if sized_pill(ui, "LEAD", 48.0, false, eq_col) {
                            self.set_geq_curve(setter, true, ObsidianPreset::mark_eq_preset_gains("lead"));
                        }
                        if sized_pill(ui, "LOOMIS", 56.0, false, eq_col) {
                            self.set_geq_curve(setter, true, ObsidianPreset::mark_eq_preset_gains("loomis"));
                        }
                        if sized_pill(ui, "V-SCOOP", 62.0, false, eq_col) {
                            self.set_geq_curve(setter, true, ObsidianPreset::mark_eq_preset_gains("v_scoop"));
                        }
                        if sized_pill(ui, "FLAT", 44.0, false, eq_col) {
                            self.set_geq_curve(setter, true, [0.0, 0.0, 0.0, 0.0, 0.0]);
                        }
                    });
                });

                ui.add_space(10.0);

                // 5 iconic Mesa Mark V vertical faders (centered across 344 px inner width)
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    ui.add_space(11.0);
                    draw_geq_fader(ui, &self.params.mark_eq_80, setter, "80 Hz", eq_col);
                    ui.add_space(18.0);
                    draw_geq_fader(ui, &self.params.mark_eq_240, setter, "240 Hz", eq_col);
                    ui.add_space(18.0);
                    draw_geq_fader(ui, &self.params.mark_eq_750, setter, "750 Hz", eq_col);
                    ui.add_space(18.0);
                    draw_geq_fader(ui, &self.params.mark_eq_2200, setter, "2.2 kHz", eq_col);
                    ui.add_space(18.0);
                    draw_geq_fader(ui, &self.params.mark_eq_6600, setter, "6.6 kHz", eq_col);
                });
            });

            // --- RIGHT STACK (472 px wide = 848 - 368 - 8; 146 + 8 + 106 = 260 + 2 frame borders = 262 flush) ---
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                // DUAL CABINET IR CONVOLVER (472 x 146)
                section_panel(ui, "CABINET IR", 472.0, 146.0, accent, |ui| {
                    ui.spacing_mut().item_spacing.y = 3.0;
                    // Row 1: Cab A
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        let cab_on = self.params.cab_enabled.value();
                        if pill_toggle(
                            ui,
                            if cab_on { "CAB A" } else { "BYP" },
                            cab_on,
                            accent,
                        ) {
                            self.set_param(setter, &self.params.cab_enabled, !cab_on);
                        }

                        ui.add_space(4.0);
                        let has_custom = self
                            .params
                            .custom_ir_path
                            .lock()
                            .ok()
                            .and_then(|p| p.clone())
                            .is_some();

                        for (preset, short_name) in [
                            (CabPresetParam::ObsidianV30, "V30"),
                            (CabPresetParam::ShadowDark, "Dark"),
                            (CabPresetParam::GlassOpen, "Glass"),
                            (CabPresetParam::AlnicoBlue, "Alnico"),
                            (CabPresetParam::GreenbackVintage, "Greenback"),
                            (CabPresetParam::AcousticDread, "Dread"),
                            (CabPresetParam::AcousticConcert, "Concert"),
                        ] {
                            let selected =
                                !has_custom && self.params.builtin_cab.value() == preset;
                            if mini_pill(
                                ui,
                                short_name,
                                selected,
                                Color32::from_rgb(145, 165, 210),
                            ) {
                                self.set_param(setter, &self.params.builtin_cab, preset);
                                self.last_cab_preset = preset;
                                self.apply_builtin_cab(preset);
                            }
                        }

                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if sized_pill(ui, "Load IR A...", 76.0, false, Color32::from_rgb(130, 155, 210)) {
                                self.browse_and_load_wav_ir();
                            }
                        });
                    });

                    // Row 2: Cab B
                    let dual_cab_on = self.params.dual_cab_enabled.value();
                    let cab_b_accent = Color32::from_rgb(112, 198, 255);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        if pill_toggle(
                            ui,
                            if dual_cab_on { "CAB B" } else { "B OFF" },
                            dual_cab_on,
                            cab_b_accent,
                        ) {
                            self.set_param(setter, &self.params.dual_cab_enabled, !dual_cab_on);
                        }

                        ui.add_space(4.0);
                        let has_custom_b = self
                            .params
                            .custom_ir_b_path
                            .lock()
                            .ok()
                            .and_then(|p| p.clone())
                            .is_some();

                        for (preset, short_name) in [
                            (CabPresetParam::ObsidianV30, "V30"),
                            (CabPresetParam::ShadowDark, "Dark"),
                            (CabPresetParam::GlassOpen, "Glass"),
                            (CabPresetParam::AlnicoBlue, "Alnico"),
                            (CabPresetParam::GreenbackVintage, "Greenback"),
                            (CabPresetParam::AcousticDread, "Dread"),
                            (CabPresetParam::AcousticConcert, "Concert"),
                        ] {
                            let selected = dual_cab_on
                                && !has_custom_b
                                && self.params.builtin_cab_b.value() == preset;
                            if mini_pill(ui, short_name, selected, cab_b_accent) {
                                self.set_param(setter, &self.params.dual_cab_enabled, true);
                                self.set_param(setter, &self.params.builtin_cab_b, preset);
                                self.last_cab_b_preset = preset;
                                self.apply_builtin_cab_b(preset);
                            }
                        }

                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if sized_pill(ui, "Load IR B...", 76.0, false, cab_b_accent) {
                                self.browse_and_load_wav_ir_b();
                            }
                        });
                    });

                    // Row 3: Dual-Cab Blend, Stereo Spread & Auto Phase Align
                    ui.horizontal(|ui| {
                        let mut blend = self.params.cab_blend.value();
                        ui.label(
                            egui::RichText::new(format!("BLEND {:>3}%", (blend * 100.0).round() as i32))
                                .font(FontId::proportional(9.5))
                                .strong()
                                .color(if dual_cab_on {
                                    Color32::from_rgb(205, 215, 232)
                                } else {
                                    Color32::from_rgb(96, 102, 118)
                                }),
                        );
                        ui.spacing_mut().slider_width = 128.0;
                        let blend_resp = ui.add_enabled(
                            dual_cab_on,
                            egui::Slider::new(&mut blend, 0.0..=1.0).show_value(false),
                        );
                        if blend_resp.drag_started() {
                            self.dragging_cab_blend = true;
                            setter.begin_set_parameter(&self.params.cab_blend);
                        }
                        if blend_resp.changed() {
                            if self.dragging_cab_blend {
                                setter.set_parameter(&self.params.cab_blend, blend);
                            } else {
                                self.set_param(setter, &self.params.cab_blend, blend);
                            }
                        }
                        if blend_resp.drag_stopped() && self.dragging_cab_blend {
                            self.dragging_cab_blend = false;
                            setter.end_set_parameter(&self.params.cab_blend);
                        }
                        if blend_resp.double_clicked()
                            || (blend_resp.clicked()
                                && ui.input(|i| i.modifiers.command || i.modifiers.ctrl))
                        {
                            setter.begin_set_parameter(&self.params.cab_blend);
                            setter.set_parameter_normalized(
                                &self.params.cab_blend,
                                self.params.cab_blend.default_normalized_value(),
                            );
                            setter.end_set_parameter(&self.params.cab_blend);
                        }

                        ui.add_space(12.0);
                        let mut spread = self.params.cab_spread.value();
                        ui.label(
                            egui::RichText::new(format!("PAN {:>3}%", (spread * 100.0).round() as i32))
                                .font(FontId::proportional(9.5))
                                .strong()
                                .color(if dual_cab_on {
                                    Color32::from_rgb(205, 215, 232)
                                } else {
                                    Color32::from_rgb(96, 102, 118)
                                }),
                        );
                        let spread_resp = ui.add_enabled(
                            dual_cab_on,
                            egui::Slider::new(&mut spread, 0.0..=1.0).show_value(false),
                        );
                        if spread_resp.drag_started() {
                            self.dragging_cab_spread = true;
                            setter.begin_set_parameter(&self.params.cab_spread);
                        }
                        if spread_resp.changed() {
                            if self.dragging_cab_spread {
                                setter.set_parameter(&self.params.cab_spread, spread);
                            } else {
                                self.set_param(setter, &self.params.cab_spread, spread);
                            }
                        }
                        if spread_resp.drag_stopped() && self.dragging_cab_spread {
                            self.dragging_cab_spread = false;
                            setter.end_set_parameter(&self.params.cab_spread);
                        }
                        if spread_resp.double_clicked()
                            || (spread_resp.clicked()
                                && ui.input(|i| i.modifiers.command || i.modifiers.ctrl))
                        {
                            setter.begin_set_parameter(&self.params.cab_spread);
                            setter.set_parameter_normalized(
                                &self.params.cab_spread,
                                self.params.cab_spread.default_normalized_value(),
                            );
                            setter.end_set_parameter(&self.params.cab_spread);
                        }

                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let align_on = self.params.cab_auto_align.value();
                            ui.add_enabled_ui(dual_cab_on, |ui| {
                                if sized_pill(
                                    ui,
                                    "ALIGN",
                                    46.0,
                                    align_on && dual_cab_on,
                                    Color32::from_rgb(100, 215, 145),
                                ) && dual_cab_on
                                {
                                    self.set_param(
                                        setter,
                                        &self.params.cab_auto_align,
                                        !align_on,
                                    );
                                    self.last_cab_auto_align = !align_on;
                                    self.ir_bridge.realign_b(!align_on);
                                    self.update_loaded_meta();
                                }
                            });
                        });
                    });

                    let ir_label = self
                        .telemetry
                        .active_ir_label
                        .lock()
                        .map(|s| s.clone())
                        .unwrap_or_default();
                    let ir_b_label = self
                        .telemetry
                        .active_ir_b_label
                        .lock()
                        .map(|s| s.clone())
                        .unwrap_or_default();
                    let status_msg = self
                        .telemetry
                        .ir_status_msg
                        .lock()
                        .map(|s| s.clone())
                        .unwrap_or_default();
                    let status_is_err = {
                        let lo = status_msg.to_ascii_lowercase();
                        lo.contains("could not")
                            || lo.contains("failed")
                            || lo.contains("invalid")
                            || lo.contains("error")
                            || lo.contains("fallback")
                            || lo.contains("missing")
                    };

                    egui::Frame::NONE
                        .fill(Color32::from_rgb(10, 11, 15))
                        .stroke(Stroke::new(
                            1.0,
                            if status_is_err {
                                Color32::from_rgb(220, 120, 62)
                            } else {
                                Color32::from_rgb(40, 42, 52)
                            },
                        ))
                        .corner_radius(CornerRadius::same(3))
                        .inner_margin(egui::Margin::symmetric(8, 3))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new("A:")
                                        .font(FontId::proportional(9.5))
                                        .strong()
                                        .color(accent),
                                );
                                ui.label(
                                    egui::RichText::new(ir_label)
                                        .font(FontId::proportional(10.0))
                                        .strong()
                                        .color(Color32::from_rgb(235, 240, 248)),
                                );
                                if dual_cab_on {
                                    ui.add_space(6.0);
                                    ui.label(
                                        egui::RichText::new("B:")
                                            .font(FontId::proportional(9.5))
                                            .strong()
                                            .color(cab_b_accent),
                                    );
                                    ui.label(
                                        egui::RichText::new(ir_b_label)
                                            .font(FontId::proportional(10.0))
                                            .strong()
                                            .color(Color32::from_rgb(205, 228, 248)),
                                    );
                                }
                                if !status_msg.is_empty() {
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        let short_status = if status_msg.chars().count() > 28 {
                                            let mut s: String =
                                                status_msg.chars().take(26).collect();
                                            s.push_str("..");
                                            s
                                        } else {
                                            status_msg.clone()
                                        };
                                        let lbl = ui.label(
                                            egui::RichText::new(short_status)
                                                .font(FontId::proportional(8.8))
                                                .color(if status_is_err {
                                                    Color32::from_rgb(255, 148, 86)
                                                } else {
                                                    Color32::from_rgb(134, 142, 160)
                                                }),
                                        );
                                        lbl.on_hover_text(status_msg);
                                    });
                                }
                            });
                        });
                });

                // CHUG CONTROL & ROOM THUMP / MIX CUT (472 x 106, inner 448 x 71)
                section_panel(ui, "CHUG CONTROL", 472.0, 106.0, accent, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        ui.add_space(8.0);
                        draw_knob(ui, &self.params.chug_tamer, setter, "TAMER", 36.0, accent);
                        ui.add_space(22.0);
                        ui.vertical(|ui| {
                            ui.add_space(10.0);
                            let gr_db = self.telemetry.chug_gr_db.load(Ordering::Relaxed);
                            ui.label(
                                egui::RichText::new(format!("PALM-MUTE GR: -{gr_db:.1} dB"))
                                    .font(FontId::proportional(10.0))
                                    .strong()
                                    .color(accent),
                            );
                            ui.add_space(5.0);
                            let (rect, _) =
                                ui.allocate_exact_size(vec2(246.0, 10.0), Sense::hover());
                            ui.painter().rect(
                                rect,
                                CornerRadius::same(2),
                                Color32::from_rgb(10, 11, 15),
                                Stroke::new(1.0, Color32::from_rgb(38, 40, 50)),
                                StrokeKind::Inside,
                            );
                            let frac = (gr_db / 8.5).clamp(0.0, 1.0);
                            if frac > 0.01 {
                                let fill = Rect::from_min_size(
                                    pos2(rect.left() + 1.0, rect.top() + 1.0),
                                    vec2((rect.width() - 2.0) * frac, rect.height() - 2.0),
                                );
                                ui.painter().rect_filled(fill, 1.5, accent);
                            }
                        });
                        ui.add_space(22.0);
                        ui.vertical(|ui| {
                            ui.add_space(17.0);
                            let thump_on = self.params.room_thump.value();
                            if pill_toggle(
                                ui,
                                if thump_on { "ROOM THUMP" } else { "MIX CUT" },
                                thump_on,
                                Color32::from_rgb(245, 145, 72),
                            ) {
                                self.set_param(setter, &self.params.room_thump, !thump_on);
                            }
                        });
                    });
                });
            });
        });
    }

    /// Tab 2: Balanced 3+2 Stompbox & Stereo Post-FX Rack (848 x 256 exact)
    /// Row 1 (126 px): WAH (400) + DOUBLER (176) + CHORUS (256)
    /// Row 2 (126 px): DELAY (460) + REVERB (380)
    fn ui_tab_pedals_fx(&mut self, ui: &mut Ui, setter: &ParamSetter, _accent: Color32) {
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 8.0;

            // --- TOP ROW: 3 MODULES (400 + 8 + 176 + 8 + 256 = 848 px exact, 126 px tall) ---
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;

                let wah_col = Color32::from_rgb(255, 198, 72);
                section_panel(ui, "WAH", 400.0, 126.0, wah_col, |ui| {
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        ui.add_space(16.0);
                        ui.vertical(|ui| {
                            ui.add_space(14.0);
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                let w_on = self.params.wah_enabled.value();
                                if pill_toggle(ui, if w_on { "WAH ON" } else { "MANUAL" }, w_on, wah_col) {
                                    self.set_param(setter, &self.params.wah_enabled, !w_on);
                                }
                                let auto_on = self.params.wah_auto_engage.value();
                                if pill_toggle(
                                    ui,
                                    "AUTO",
                                    auto_on,
                                    Color32::from_rgb(110, 225, 150),
                                ) {
                                    self.set_param(setter, &self.params.wah_auto_engage, !auto_on);
                                }
                            });
                            ui.add_space(10.0);
                            let active = self.telemetry.wah_active.load(Ordering::Relaxed);
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                let (r, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
                                ui.painter().circle_filled(
                                    r.center(),
                                    4.5,
                                    if active {
                                        wah_col
                                    } else {
                                        Color32::from_rgb(55, 60, 72)
                                    },
                                );
                                ui.label(
                                    egui::RichText::new(if active { "ENGAGED" } else { "BYPASSED" })
                                        .font(FontId::proportional(10.0))
                                        .strong()
                                        .color(if active {
                                            wah_col
                                        } else {
                                            Color32::from_rgb(130, 138, 154)
                                        }),
                                );
                            });
                        });
                        ui.add_space(56.0);
                        draw_knob(ui, &self.params.wah_pos, setter, "PEDAL", 48.0, wah_col);
                        ui.add_space(34.0);
                        draw_knob(ui, &self.params.wah_q, setter, "Q PEAK", 48.0, wah_col);
                    });
                });

                // LIVE DOUBLER (176 x 126, inner 156 x 86)
                let dbl_col = Color32::from_rgb(176, 120, 255);
                let dbl_on = self.params.doubler_enabled.value();
                if fx_panel_with_toggle(ui, "DOUBLER", 176.0, 126.0, dbl_on, dbl_col, |ui| {
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        ui.add_space(50.0);
                        draw_knob(
                            ui,
                            &self.params.doubler_spread_ms,
                            setter,
                            "SPREAD",
                            48.0,
                            dbl_col,
                        );
                    });
                }) {
                    self.set_param(setter, &self.params.doubler_enabled, !dbl_on);
                }

                // ANALOG BBD CHORUS (256 x 126, inner 236 x 86)
                let ch_col = Color32::from_rgb(72, 224, 185);
                let ch_on = self.params.chorus_enabled.value();
                let ch_mode = self.params.chorus_mode.value();
                if fx_panel_with_toggle(ui, "CHORUS", 256.0, 126.0, ch_on, ch_col, |ui| {
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        ui.add_space(6.0);
                        ui.vertical(|ui| {
                            ui.add_space(8.0);
                            ui.spacing_mut().item_spacing.y = 4.0;
                            if sized_pill(ui, "STEREO", 52.0, ch_mode == ChorusModeParam::Stereo, ch_col) {
                                self.set_param(setter, &self.params.chorus_mode, ChorusModeParam::Stereo);
                            }
                            if sized_pill(ui, "JC-120", 52.0, ch_mode == ChorusModeParam::Jc120, ch_col) {
                                self.set_param(setter, &self.params.chorus_mode, ChorusModeParam::Jc120);
                            }
                        });
                        ui.add_space(10.0);
                        draw_knob(ui, &self.params.chorus_rate_hz, setter, "RATE", 42.0, ch_col);
                        ui.add_space(14.0);
                        draw_knob(ui, &self.params.chorus_depth, setter, "DEPTH", 42.0, ch_col);
                        ui.add_space(14.0);
                        draw_knob(ui, &self.params.chorus_mix, setter, "MIX", 42.0, ch_col);
                    });
                }) {
                    self.set_param(setter, &self.params.chorus_enabled, !ch_on);
                }
            });

            // --- BOTTOM ROW: 2 STEREO TIME-FX CARDS (460 + 8 + 380 = 848 px exact, 126 px flush) ---
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;

                // 1. DUCKING STEREO DELAY w/ TRAILS + DAW BPM SYNC (460 x 126, inner 440 x 86)
                let dly_col = Color32::from_rgb(86, 196, 232);
                let dly_on = self.params.delay_enabled.value();
                let dly_sync = self.params.delay_sync.value();
                let host_bpm = self.telemetry.host_bpm.load(Ordering::Relaxed);
                let dly_title = if dly_sync == DelaySyncParam::Free {
                    "DELAY".to_string()
                } else {
                    format!("DELAY • {:.0} BPM", host_bpm)
                };
                if fx_panel_with_toggle(ui, &dly_title, 460.0, 126.0, dly_on, dly_col, |ui| {
                    ui.add_space(5.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        ui.add_space(12.0);
                        ui.vertical(|ui| {
                            ui.add_space(4.0);
                            ui.spacing_mut().item_spacing.y = 4.0;
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 3.0;
                                if sized_pill(ui, "FREE", 37.0, dly_sync == DelaySyncParam::Free, dly_col) {
                                    self.set_param(setter, &self.params.delay_sync, DelaySyncParam::Free);
                                }
                                if sized_pill(ui, "1/4", 34.0, dly_sync == DelaySyncParam::Quarter, dly_col) {
                                    self.set_param(setter, &self.params.delay_sync, DelaySyncParam::Quarter);
                                }
                            });
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 3.0;
                                if sized_pill(ui, "1/8D", 37.0, dly_sync == DelaySyncParam::DottedEighth, dly_col) {
                                    self.set_param(setter, &self.params.delay_sync, DelaySyncParam::DottedEighth);
                                }
                                if sized_pill(ui, "1/8", 34.0, dly_sync == DelaySyncParam::Eighth, dly_col) {
                                    self.set_param(setter, &self.params.delay_sync, DelaySyncParam::Eighth);
                                }
                            });
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 3.0;
                                if sized_pill(ui, "1/4T", 74.0, dly_sync == DelaySyncParam::QuarterTriplet, dly_col) {
                                    self.set_param(setter, &self.params.delay_sync, DelaySyncParam::QuarterTriplet);
                                }
                            });
                        });
                        ui.add_space(34.0);
                        if dly_sync == DelaySyncParam::Free {
                            draw_knob(ui, &self.params.delay_time_ms, setter, "TIME", 46.0, dly_col);
                        } else {
                            let synced_ms = DelaySubdivision::from(dly_sync)
                                .delay_ms(host_bpm, self.params.delay_time_ms.value());
                            let synced_norm = self
                                .params
                                .delay_time_ms
                                .preview_normalized(synced_ms.clamp(80.0, 900.0));
                            draw_dimmed_display_knob(
                                ui,
                                "SYNC",
                                &format!("{synced_ms:.0} ms"),
                                synced_norm,
                                46.0,
                                dly_col,
                            );
                        }
                        ui.add_space(26.0);
                        draw_knob(ui, &self.params.delay_feedback, setter, "FDBK", 46.0, dly_col);
                        ui.add_space(26.0);
                        draw_knob(ui, &self.params.delay_mix, setter, "MIX", 46.0, dly_col);
                        ui.add_space(26.0);
                        draw_knob(ui, &self.params.delay_duck, setter, "DUCK", 46.0, dly_col);
                    });
                }) {
                    self.set_param(setter, &self.params.delay_enabled, !dly_on);
                }

                // 2. DATTORRO STUDIO + SHIMMER + TWIN SPRING REVERB w/ TRAILS (380 x 126, inner 360 x 86)
                let rev_col = Color32::from_rgb(138, 168, 255);
                let rev_on = self.params.reverb_enabled.value();
                let rev_mode = self.params.reverb_mode.value();
                if fx_panel_with_toggle(ui, "REVERB", 380.0, 126.0, rev_on, rev_col, |ui| {
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        ui.add_space(8.0);
                        ui.vertical(|ui| {
                            ui.add_space(8.0);
                            ui.spacing_mut().item_spacing.y = 4.0;
                            if sized_pill(ui, "HALL", 52.0, rev_mode == ReverbModeParam::Hall, rev_col) {
                                self.set_param(setter, &self.params.reverb_mode, ReverbModeParam::Hall);
                            }
                            if sized_pill(ui, "SPRING", 52.0, rev_mode == ReverbModeParam::Spring, rev_col) {
                                self.set_param(setter, &self.params.reverb_mode, ReverbModeParam::Spring);
                            }
                        });
                        ui.add_space(16.0);
                        draw_knob(ui, &self.params.reverb_decay, setter, "DECAY", 44.0, rev_col);
                        ui.add_space(24.0);
                        draw_knob(ui, &self.params.reverb_tone_hz, setter, "TONE", 44.0, rev_col);
                        ui.add_space(24.0);
                        draw_knob(ui, &self.params.reverb_shimmer, setter, "SHIM", 44.0, Color32::from_rgb(186, 146, 255));
                        ui.add_space(24.0);
                        draw_knob(ui, &self.params.reverb_mix, setter, "MIX", 44.0, rev_col);
                    });
                }) {
                    self.set_param(setter, &self.params.reverb_enabled, !rev_on);
                }
            });
        });
    }

    /// Tab 3: Diatonic Harmonizer (472x256) + Right Stack: Analog Phaser (368x124) & Tremolo (368x124) = 848x256 exact
    fn ui_tab_harm_phaser(&mut self, ui: &mut Ui, setter: &ParamSetter) {
        let harm_col = Color32::from_rgb(245, 118, 178);
        let ph_col = Color32::from_rgb(255, 148, 66);
        let tr_col = Color32::from_rgb(92, 232, 168);

        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;

            // --- LEFT (472 x 262, inner 448 x 227): INTELLIGENT DIATONIC HARMONIZER ---
            section_panel(
                ui,
                "HARMONIZER",
                472.0,
                262.0,
                harm_col,
                |ui| {
                    let h_on = self.params.harm_enabled.value();
                    let det_midi = self.telemetry.harm_detected_midi.load(Ordering::Relaxed);
                    let det_st = self.telemetry.harm_shift_st.load(Ordering::Relaxed);
                    let cur_key = self.params.harm_key.value();
                    let cur_scale = self.params.harm_scale.value();
                    let cur_int = self.params.harm_interval.value();

                    // Top bar: ON/OFF toggle + recessed harmony/pitch-tracking readout strip
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if pill_toggle(
                            ui,
                            if h_on { "ON" } else { "OFF" },
                            h_on,
                            harm_col,
                        ) {
                            self.set_param(setter, &self.params.harm_enabled, !h_on);
                        }

                        let cur_twin = self.params.harm_twin_rig.value();
                        if sized_pill(ui, "TWIN RIG", 62.0, cur_twin, harm_col) {
                            self.set_param(setter, &self.params.harm_twin_rig, !cur_twin);
                        }

                        let key_lbl = KEY_NAMES[(cur_key.rem_euclid(12)) as usize];
                        let scale_lbl = match cur_scale {
                            HarmScaleParam::NaturalMinor => "Nat Min",
                            HarmScaleParam::HarmonicMinor => "Harm Min",
                            HarmScaleParam::Phrygian => "Phrygian",
                            HarmScaleParam::PhrygianDom => "Phryg Dom",
                            HarmScaleParam::Dorian => "Dorian",
                            HarmScaleParam::Major => "Major",
                        };
                        let int_lbl = match cur_int {
                            HarmIntervalParam::OctDown => "-Oct",
                            HarmIntervalParam::FifthDown => "-5th",
                            HarmIntervalParam::ThirdDown => "-3rd",
                            HarmIntervalParam::ThirdUp => "+3rd",
                            HarmIntervalParam::FifthUp => "+5th",
                            HarmIntervalParam::SixthUp => "+6th",
                            HarmIntervalParam::OctUp => "+Oct",
                        };
                        let track_txt = if !h_on {
                            format!("BYPASSED   •   {key_lbl} {scale_lbl}  ({int_lbl})")
                        } else if det_midi >= 0 {
                            let root_name = midi_note_name(det_midi);
                            let dst_name = midi_note_name(det_midi + det_st.round() as i32);
                            format!("{root_name}  ->  {det_st:+.0} st ({dst_name})   •   {key_lbl} {scale_lbl}")
                        } else {
                            format!("READY   •   {key_lbl} {scale_lbl}  ({int_lbl})")
                        };
                        egui::Frame::NONE
                            .fill(Color32::from_rgb(10, 11, 15))
                            .stroke(Stroke::new(1.0, Color32::from_rgb(40, 42, 52)))
                            .corner_radius(CornerRadius::same(3))
                            .inner_margin(egui::Margin::symmetric(10, 3))
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.label(
                                    egui::RichText::new(track_txt)
                                        .font(FontId::proportional(9.8))
                                        .strong()
                                        .color(if !h_on {
                                            Color32::from_rgb(112, 118, 134)
                                        } else if det_midi >= 0 {
                                            harm_col
                                        } else {
                                            Color32::from_rgb(206, 212, 226)
                                        }),
                                );
                            });
                    });

                    ui.add_space(14.0);

                    // 12-Key selector row — spans full 448 px width cleanly (12 * 34.5 + 11 * 3 = 447 px)
                    ui.label(
                        egui::RichText::new("KEY")
                            .font(FontId::proportional(9.0))
                            .strong()
                            .color(Color32::from_rgb(138, 146, 164)),
                    );
                    ui.add_space(3.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 3.0;
                        for (idx, &kname) in KEY_NAMES.iter().enumerate() {
                            if sized_pill(ui, kname, 34.5, cur_key == idx as i32, harm_col) {
                                self.set_param(setter, &self.params.harm_key, idx as i32);
                            }
                        }
                    });

                    ui.add_space(16.0);

                    // Scale + Interval (346 px left) + MIX knob (102 px right, dead-centered, zero overlap)
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        ui.vertical(|ui| {
                            ui.label(
                                egui::RichText::new("SCALE")
                                    .font(FontId::proportional(9.0))
                                    .strong()
                                    .color(Color32::from_rgb(138, 146, 164)),
                            );
                            ui.add_space(3.0);
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                for (sc, lbl, w) in [
                                    (HarmScaleParam::NaturalMinor, "Nat Min", 52.0),
                                    (HarmScaleParam::HarmonicMinor, "Harm Min", 60.0),
                                    (HarmScaleParam::Phrygian, "Phrygian", 56.0),
                                    (HarmScaleParam::PhrygianDom, "Phryg Dom", 64.0),
                                    (HarmScaleParam::Dorian, "Dorian", 44.0),
                                    (HarmScaleParam::Major, "Major", 38.0),
                                ] {
                                    if sized_pill(ui, lbl, w, cur_scale == sc, harm_col) {
                                        self.set_param(setter, &self.params.harm_scale, sc);
                                    }
                                }
                            });

                            ui.add_space(15.0);

                            ui.label(
                                egui::RichText::new("INTERVAL")
                                    .font(FontId::proportional(9.0))
                                    .strong()
                                    .color(Color32::from_rgb(138, 146, 164)),
                            );
                            ui.add_space(3.0);
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                for (iv, lbl) in [
                                    (HarmIntervalParam::OctDown, "-Oct"),
                                    (HarmIntervalParam::FifthDown, "-5th"),
                                    (HarmIntervalParam::ThirdDown, "-3rd"),
                                    (HarmIntervalParam::ThirdUp, "+3rd"),
                                    (HarmIntervalParam::FifthUp, "+5th"),
                                    (HarmIntervalParam::SixthUp, "+6th"),
                                    (HarmIntervalParam::OctUp, "+Oct"),
                                ] {
                                    if sized_pill(ui, lbl, 44.0, cur_int == iv, harm_col) {
                                        self.set_param(setter, &self.params.harm_interval, iv);
                                    }
                                }
                            });
                        });

                        ui.add_space(8.0);
                        ui.vertical(|ui| {
                            ui.add_space(12.0);
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                draw_knob(ui, &self.params.harm_mix, setter, "MIX", 44.0, harm_col);
                                draw_knob(
                                    ui,
                                    &self.params.harm_spread,
                                    setter,
                                    "SPREAD",
                                    44.0,
                                    harm_col,
                                );
                            });
                        });
                    });
                },
            );

            // --- RIGHT STACK (368 px wide; 124 + 8 + 124 = 256 px tall exact) ---
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 8.0;

                // TOP RIGHT: 4-STAGE ANALOG PHASER (368 x 126, inner 348 x 86)
                let ph_on = self.params.phaser_enabled.value();
                if fx_panel_with_toggle(ui, "PHASER", 368.0, 126.0, ph_on, ph_col, |ui| {
                    ui.add_space(5.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        ui.add_space(4.0);
                        ui.vertical(|ui| {
                            ui.add_space(4.0);
                            ui.spacing_mut().item_spacing.y = 4.0;
                            if sized_pill(ui, "SCRIPT", 56.0, false, ph_col) {
                                self.set_param(setter, &self.params.phaser_enabled, true);
                                self.set_param(setter, &self.params.phaser_rate_hz, 0.42);
                                self.set_param(setter, &self.params.phaser_depth, 0.65);
                                self.set_param(setter, &self.params.phaser_feedback, 0.35);
                                self.set_param(setter, &self.params.phaser_mix, 0.50);
                            }
                            if sized_pill(ui, "JET", 56.0, false, ph_col) {
                                self.set_param(setter, &self.params.phaser_enabled, true);
                                self.set_param(setter, &self.params.phaser_rate_hz, 0.28);
                                self.set_param(setter, &self.params.phaser_depth, 0.88);
                                self.set_param(setter, &self.params.phaser_feedback, 0.72);
                                self.set_param(setter, &self.params.phaser_mix, 0.60);
                            }
                            if sized_pill(ui, "CLEAN", 56.0, false, ph_col) {
                                self.set_param(setter, &self.params.phaser_enabled, true);
                                self.set_param(setter, &self.params.phaser_rate_hz, 0.22);
                                self.set_param(setter, &self.params.phaser_depth, 0.55);
                                self.set_param(setter, &self.params.phaser_feedback, 0.25);
                                self.set_param(setter, &self.params.phaser_mix, 0.40);
                            }
                        });
                        ui.add_space(20.0);
                        draw_knob(ui, &self.params.phaser_rate_hz, setter, "RATE", 44.0, ph_col);
                        ui.add_space(18.0);
                        draw_knob(ui, &self.params.phaser_depth, setter, "DEPTH", 44.0, ph_col);
                        ui.add_space(18.0);
                        draw_knob(ui, &self.params.phaser_feedback, setter, "RESON", 44.0, ph_col);
                        ui.add_space(18.0);
                        draw_knob(ui, &self.params.phaser_mix, setter, "MIX", 44.0, ph_col);
                    });
                }) {
                    self.set_param(setter, &self.params.phaser_enabled, !ph_on);
                }

                // BOTTOM RIGHT: 3-MODE OPTICAL / HARMONIC / CHOP TREMOLO (368 x 126, inner 348 x 86)
                let tr_on = self.params.trem_enabled.value();
                let cur_trem_mode = self.params.trem_mode.value();
                if fx_panel_with_toggle(ui, "TREMOLO", 368.0, 126.0, tr_on, tr_col, |ui| {
                    ui.add_space(5.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        ui.add_space(4.0);
                        ui.vertical(|ui| {
                            ui.add_space(4.0);
                            ui.spacing_mut().item_spacing.y = 4.0;
                            for (label, mode) in [
                                ("OPTICAL", TremModeParam::Optical),
                                ("HARMONIC", TremModeParam::Harmonic),
                                ("CHOP", TremModeParam::Chop),
                            ] {
                                if sized_pill(ui, label, 68.0, cur_trem_mode == mode, tr_col) {
                                    self.set_param(setter, &self.params.trem_enabled, true);
                                    self.set_param(setter, &self.params.trem_mode, mode);
                                }
                            }
                        });
                        ui.add_space(32.0);
                        draw_knob(ui, &self.params.trem_rate_hz, setter, "RATE", 44.0, tr_col);
                        ui.add_space(34.0);
                        draw_knob(ui, &self.params.trem_depth, setter, "DEPTH", 44.0, tr_col);
                        ui.add_space(34.0);
                        draw_knob(ui, &self.params.trem_stereo, setter, "STEREO", 44.0, tr_col);
                    });
                }) {
                    self.set_param(setter, &self.params.trem_enabled, !tr_on);
                }
            });
        });
    }
}

/// Paint the volcanic obsidian chassis, brushed dark-steel striations,
/// perforated amp-grille header strip, top laser accent, and outer corner hex bolts.
fn paint_obsidian_chassis(painter: &egui::Painter, bg: Rect, accent: Color32) {
    // Deep volcanic obsidian base
    painter.rect_filled(bg, 0.0, Color32::from_rgb(8, 8, 11));

    // Subtle horizontal brushed-metal micro-grain across the chassis
    let grain = Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 4));
    let mut y = bg.top() + 58.0;
    while y < bg.bottom() {
        painter.line_segment([pos2(bg.left(), y), pos2(bg.right(), y)], grain);
        y += 4.0;
    }

    // Header amp-grille faceplate band
    let header_rect = Rect::from_min_max(pos2(bg.left(), bg.top() + 3.0), pos2(bg.right(), bg.top() + 54.0));
    painter.rect_filled(header_rect, 0.0, Color32::from_rgb(14, 15, 19));

    // Perforated diamond steel mesh across header
    let mesh_col = Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 7));
    let step = 8.0;
    let h = header_rect.height();
    let mut x = header_rect.left() - h;
    while x < header_rect.right() + h {
        let p0 = pos2(x.clamp(header_rect.left(), header_rect.right()), header_rect.top());
        let p1 = pos2((x + h).clamp(header_rect.left(), header_rect.right()), header_rect.bottom());
        painter.line_segment([p0, p1], mesh_col);
        let q0 = pos2((x + h).clamp(header_rect.left(), header_rect.right()), header_rect.top());
        let q1 = pos2(x.clamp(header_rect.left(), header_rect.right()), header_rect.bottom());
        painter.line_segment([q0, q1], mesh_col);
        x += step;
    }

    // Metallic bevel divider below header
    painter.line_segment(
        [pos2(bg.left(), header_rect.bottom()), pos2(bg.right(), header_rect.bottom())],
        Stroke::new(1.0, Color32::from_rgb(54, 57, 70)),
    );
    painter.line_segment(
        [
            pos2(bg.left(), header_rect.bottom() + 1.0),
            pos2(bg.right(), header_rect.bottom() + 1.0),
        ],
        Stroke::new(1.0, Color32::from_rgb(4, 4, 6)),
    );

    // Glowing channel top accent bar + soft downward bleed
    let top_bar = Rect::from_min_size(bg.min, vec2(bg.width(), 3.0));
    painter.rect_filled(top_bar, 0.0, accent);
    let glow_bar = Rect::from_min_size(pos2(bg.left(), bg.top() + 3.0), vec2(bg.width(), 4.0));
    painter.rect_filled(
        glow_bar,
        0.0,
        Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 34),
    );

    // 4 machined rack-mount corner hex bolts
    let inset = 8.0;
    for pt in [
        pos2(bg.left() + inset, bg.top() + 11.0),
        pos2(bg.right() - inset, bg.top() + 11.0),
        pos2(bg.left() + inset, bg.bottom() - inset),
        pos2(bg.right() - inset, bg.bottom() - inset),
    ] {
        draw_hex_bolt(painter, pt, 3.2);
    }
}

/// Tiny machined steel hex chassis bolt.
fn draw_hex_bolt(painter: &egui::Painter, center: Pos2, radius: f32) {
    painter.circle_filled(center, radius, Color32::from_rgb(38, 40, 48));
    painter.circle_stroke(center, radius, Stroke::new(0.8, Color32::from_rgb(76, 80, 94)));
    painter.circle_filled(center, radius * 0.48, Color32::from_rgb(14, 15, 19));
}

/// Angular hexagonal Obsidian-7 forged crest.
fn draw_obsidian_crest(ui: &mut Ui, accent: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::hover());
    let p = ui.painter();
    let c = rect.center();
    let hex = |r: f32| -> Vec<Pos2> {
        (0..6)
            .map(|i| {
                let a = (i as f32) * (PI / 3.0) - PI * 0.5;
                pos2(c.x + r * a.cos(), c.y + r * a.sin())
            })
            .collect()
    };
    p.add(egui::Shape::convex_polygon(
        hex(12.2),
        Color32::from_rgb(10, 11, 14),
        Stroke::new(1.3, Color32::from_rgb(70, 74, 88)),
    ));
    p.add(egui::Shape::convex_polygon(
        hex(9.0),
        Color32::TRANSPARENT,
        Stroke::new(1.1, accent),
    ));
    // Faceted inner obsidian shard diamond
    let shard = vec![
        pos2(c.x, c.y - 6.0),
        pos2(c.x + 4.2, c.y),
        pos2(c.x, c.y + 6.0),
        pos2(c.x - 4.2, c.y),
    ];
    p.add(egui::Shape::convex_polygon(shard, accent, Stroke::NONE));
}

/// Faceted glass amplifier pilot jewel lamp illuminated in the active channel color.
fn draw_pilot_jewel(ui: &mut Ui, accent: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
    let p = ui.painter();
    let c = rect.center();
    // Soft bloom halo
    p.circle_filled(
        c,
        7.0,
        Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 44),
    );
    // Steel bezel ring
    p.circle_filled(c, 5.4, Color32::from_rgb(38, 40, 48));
    // Faceted jewel body
    p.circle_filled(c, 4.2, accent);
    // Crisp specular glass glint
    p.circle_filled(
        pos2(c.x - 1.3, c.y - 1.3),
        1.5,
        Color32::from_rgba_unmultiplied(255, 255, 255, 210),
    );
}

/// Compact 4-tube EL34/6L6 glowing filament window whose ember intensity scales with gain.
fn draw_tube_bank(ui: &mut Ui, glow: f32, tint: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(44.0, 22.0), Sense::hover());
    let p = ui.painter();
    p.rect(
        rect,
        CornerRadius::same(2),
        Color32::from_rgb(5, 5, 7),
        Stroke::new(1.0, Color32::from_rgb(42, 44, 54)),
        StrokeKind::Inside,
    );
    let glow_a = (glow * 215.0).clamp(40.0, 235.0) as u8;
    let halo_a = (glow * 70.0).clamp(15.0, 90.0) as u8;
    for i in 0..4 {
        let tx = rect.left() + 4.0 + i as f32 * 9.5;
        let t_rect = Rect::from_min_size(pos2(tx, rect.top() + 3.0), vec2(7.0, 16.0));
        // Glass envelope
        p.rect(
            t_rect,
            CornerRadius::same(2),
            Color32::from_rgb(18, 19, 24),
            Stroke::new(0.8, Color32::from_rgb(46, 48, 60)),
            StrokeKind::Inside,
        );
        // Outer warm tube halo
        p.circle_filled(
            pos2(t_rect.center().x, t_rect.center().y + 1.5),
            4.5,
            Color32::from_rgba_unmultiplied(tint.r(), tint.g(), tint.b(), halo_a),
        );
        // Glowing heater filament core
        let fil = Rect::from_center_size(
            pos2(t_rect.center().x, t_rect.center().y + 1.0),
            vec2(3.2, 8.5),
        );
        p.rect_filled(
            fil,
            1.0,
            Color32::from_rgba_unmultiplied(tint.r(), tint.g(), tint.b(), glow_a),
        );
        p.line_segment(
            [
                pos2(t_rect.center().x, fil.top() + 1.5),
                pos2(t_rect.center().x, fil.bottom() - 1.5),
            ],
            Stroke::new(
                1.1,
                Color32::from_rgba_unmultiplied(255, 240, 200, (glow * 200.0) as u8),
            ),
        );
    }
}

/// Framed brushed dark-gunmetal hardware section panel with top specular bevel & corner bolts.
fn section_panel(
    ui: &mut Ui,
    title: &str,
    width: f32,
    height: f32,
    accent: Color32,
    add_contents: impl FnOnce(&mut Ui),
) {
    let resp = egui::Frame::NONE
        .fill(Color32::from_rgb(18, 19, 24))
        .stroke(Stroke::new(1.0, Color32::from_rgb(44, 46, 56)))
        .corner_radius(CornerRadius::same(3))
        .inner_margin(egui::Margin::symmetric(12, 7))
        .show(ui, |ui| {
            ui.set_min_size(vec2(width - 24.0, height - 14.0));
            ui.set_max_size(vec2(width - 24.0, height - 14.0));
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    let (dot_rect, _) = ui.allocate_exact_size(vec2(4.0, 11.0), Sense::hover());
                    ui.painter().rect_filled(
                        dot_rect.expand(1.2),
                        1.5,
                        Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 42),
                    );
                    ui.painter().rect_filled(dot_rect, 1.0, accent);
                    ui.label(
                        egui::RichText::new(title)
                            .font(FontId::proportional(9.8))
                            .strong()
                            .color(Color32::from_rgb(198, 202, 214)),
                    );
                });
                ui.add_space(5.0);
                add_contents(ui);
            });
        });

    let r = resp.response.rect;
    let p = ui.painter();
    // Metallic top bevel highlight + etched header rule
    p.line_segment(
        [pos2(r.left() + 2.0, r.top() + 1.0), pos2(r.right() - 2.0, r.top() + 1.0)],
        Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 18)),
    );
    p.line_segment(
        [pos2(r.left() + 10.0, r.top() + 24.0), pos2(r.right() - 10.0, r.top() + 24.0)],
        Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 12)),
    );
    draw_hex_bolt(p, pos2(r.right() - 7.0, r.top() + 7.0), 2.1);
}

/// Compact FX rack module with an illuminated ON/OFF switch right in its header bar.
fn fx_panel_with_toggle(
    ui: &mut Ui,
    title: &str,
    width: f32,
    height: f32,
    active: bool,
    accent: Color32,
    add_contents: impl FnOnce(&mut Ui),
) -> bool {
    let mut toggled = false;
    let border_col = if active {
        Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 140)
    } else {
        Color32::from_rgb(44, 46, 56)
    };
    let resp = egui::Frame::NONE
        .fill(Color32::from_rgb(18, 19, 24))
        .stroke(Stroke::new(1.0, border_col))
        .corner_radius(CornerRadius::same(3))
        .inner_margin(egui::Margin::symmetric(10, 7))
        .show(ui, |ui| {
            ui.set_min_size(vec2(width - 20.0, height - 14.0));
            ui.set_max_size(vec2(width - 20.0, height - 14.0));
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    let (dot_rect, _) = ui.allocate_exact_size(vec2(4.0, 11.0), Sense::hover());
                    if active {
                        ui.painter().rect_filled(
                            dot_rect.expand(1.2),
                            1.5,
                            Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 50),
                        );
                    }
                    ui.painter().rect_filled(
                        dot_rect,
                        1.0,
                        if active {
                            accent
                        } else {
                            Color32::from_rgb(64, 67, 78)
                        },
                    );
                    ui.label(
                        egui::RichText::new(title)
                            .font(FontId::proportional(9.5))
                            .strong()
                            .color(Color32::from_rgb(196, 200, 212)),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if mini_pill(ui, if active { "ON" } else { "OFF" }, active, accent) {
                            toggled = true;
                        }
                    });
                });
                ui.add_space(5.0);
                add_contents(ui);
            });
        });
    let r = resp.response.rect;
    ui.painter().line_segment(
        [pos2(r.left() + 2.0, r.top() + 1.0), pos2(r.right() - 2.0, r.top() + 1.0)],
        Stroke::new(
            1.0,
            if active {
                Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 90)
            } else {
                Color32::from_rgba_unmultiplied(255, 255, 255, 16)
            },
        ),
    );
    toggled
}

/// Industrial metal rack tab selector button with glowing top bar & live activity LED.
fn rack_tab_button(
    ui: &mut Ui,
    label: &str,
    width: f32,
    selected: bool,
    has_active: bool,
    accent: Color32,
) -> bool {
    let desired = vec2(width, 26.0);
    let (rect, response) = ui.allocate_exact_size(desired, Sense::click());
    let bg = if selected {
        Color32::from_rgb(26, 28, 35)
    } else if response.hovered() {
        Color32::from_rgb(21, 22, 28)
    } else {
        Color32::from_rgb(14, 15, 19)
    };
    let border = if selected {
        Stroke::new(1.2, accent)
    } else {
        Stroke::new(1.0, Color32::from_rgb(44, 46, 56))
    };
    let p = ui.painter();
    p.rect(rect, CornerRadius::same(3), bg, border, StrokeKind::Inside);

    if selected {
        p.rect_filled(
            Rect::from_min_size(rect.min, vec2(rect.width(), 2.5)),
            0.0,
            accent,
        );
    }

    if has_active {
        let led = pos2(rect.left() + 12.0, rect.center().y);
        p.circle_filled(
            led,
            5.0,
            Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 52),
        );
        p.circle_filled(led, 2.8, accent);
    }

    p.text(
        pos2(rect.center().x + 4.0, rect.center().y + 0.5),
        egui::Align2::CENTER_CENTER,
        label,
        FontId::proportional(9.8),
        if selected {
            Color32::WHITE
        } else {
            Color32::from_rgb(146, 150, 164)
        },
    );
    response.clicked()
}

/// Authentic Mesa Boogie Mark V vertical graphic EQ fader (`-12 dB .. +12 dB`)
/// with engraved faceplate calibration ticks and 3D beveled Mesa fader cap.
fn draw_geq_fader(
    ui: &mut Ui,
    param: &FloatParam,
    setter: &ParamSetter,
    label: &str,
    accent: Color32,
) {
    ui.vertical(|ui| {
        ui.set_width(50.0);
        ui.spacing_mut().item_spacing.y = 2.0;
        let track_h = 152.0;
        let track_w = 28.0;

        ui.vertical_centered(|ui| {
            let (rect, response) =
                ui.allocate_exact_size(vec2(track_w, track_h), Sense::click_and_drag());

            if response.drag_started() {
                setter.begin_set_parameter(param);
            }
            if response.dragged() {
                let fine = ui.input(|i| i.modifiers.shift);
                let sens = if fine { 0.002 } else { 1.0 / (track_h - 14.0) };
                let delta = -response.drag_delta().y * sens;
                let new_norm = (param.unmodulated_normalized_value() + delta).clamp(0.0, 1.0);
                setter.set_parameter_normalized(param, new_norm);
            }
            if response.drag_stopped() {
                setter.end_set_parameter(param);
            }
            if response.double_clicked()
                || (response.clicked() && ui.input(|i| i.modifiers.command || i.modifiers.ctrl))
            {
                setter.begin_set_parameter(param);
                setter.set_parameter_normalized(param, param.default_normalized_value());
                setter.end_set_parameter(param);
            }

            let painter = ui.painter();
            let cx = rect.center().x;
            let top = rect.top() + 8.0;
            let bot = rect.bottom() - 8.0;
            let mid_y = 0.5 * (top + bot);

            // Recessed dark faceplate channel housing
            painter.rect(
                rect,
                CornerRadius::same(2),
                Color32::from_rgb(9, 10, 13),
                Stroke::new(1.0, Color32::from_rgb(34, 36, 44)),
                StrokeKind::Inside,
            );

            // Engraved scale calibration ticks (+12, +6, 0, -6, -12)
            for (frac, major) in [(0.0, false), (0.25, false), (0.5, true), (0.75, false), (1.0, false)] {
                let ty = top + frac * (bot - top);
                let col = if major {
                    Color32::from_rgb(104, 108, 124)
                } else {
                    Color32::from_rgb(56, 58, 70)
                };
                let span = if major { 11.5 } else { 9.0 };
                painter.line_segment([pos2(cx - span, ty), pos2(cx - 4.5, ty)], Stroke::new(1.0, col));
                painter.line_segment([pos2(cx + 4.5, ty), pos2(cx + span, ty)], Stroke::new(1.0, col));
            }

            // Deep fader slot
            let slot = Rect::from_min_max(pos2(cx - 3.0, top), pos2(cx + 3.0, bot));
            painter.rect_filled(slot, 1.5, Color32::from_rgb(3, 3, 5));

            let norm = param.modulated_normalized_value();
            let thumb_y = bot - norm * (bot - top);

            // Glowing amber-gold fill from 0 dB center to fader position
            let fill_min = thumb_y.min(mid_y);
            let fill_max = thumb_y.max(mid_y);
            if (fill_max - fill_min) > 1.0 {
                let halo = Rect::from_min_max(pos2(cx - 4.0, fill_min), pos2(cx + 4.0, fill_max));
                painter.rect_filled(
                    halo,
                    2.0,
                    Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 44),
                );
                let fill = Rect::from_min_max(pos2(cx - 2.2, fill_min), pos2(cx + 2.2, fill_max));
                painter.rect_filled(fill, 1.0, accent);
            }

            // Machined 3D beveled Mesa fader cap
            let cap = Rect::from_center_size(pos2(cx, thumb_y), vec2(22.0, 13.0));
            let cap_col = if response.dragged() || response.hovered() {
                Color32::from_rgb(62, 65, 78)
            } else {
                Color32::from_rgb(40, 42, 52)
            };
            painter.rect(
                cap,
                CornerRadius::same(2),
                cap_col,
                Stroke::new(1.0, Color32::from_rgb(108, 112, 128)),
                StrokeKind::Inside,
            );
            painter.line_segment(
                [pos2(cap.left() + 2.0, cap.top() + 1.5), pos2(cap.right() - 2.0, cap.top() + 1.5)],
                Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 45)),
            );
            painter.line_segment(
                [pos2(cap.left() + 3.0, thumb_y), pos2(cap.right() - 3.0, thumb_y)],
                Stroke::new(2.0, Color32::from_rgb(248, 250, 255)),
            );

            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(label)
                    .font(FontId::proportional(9.5))
                    .strong()
                    .color(Color32::from_rgb(206, 210, 222)),
            );
            ui.label(
                egui::RichText::new(param.to_string())
                    .font(FontId::proportional(9.0))
                    .color(accent),
            );
        });
    });
}

/// Industrial metal channel selector footswitch blade with illuminated top LED bar.
fn channel_switch(ui: &mut Ui, label: &str, active: bool, color: Color32) -> bool {
    let desired = vec2(61.0, 28.0);
    let (rect, response) = ui.allocate_exact_size(desired, Sense::click());
    let bg = if active {
        Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 36)
    } else if response.hovered() {
        Color32::from_rgb(30, 32, 40)
    } else {
        Color32::from_rgb(18, 19, 25)
    };
    let border = if active {
        Stroke::new(1.3, color)
    } else {
        Stroke::new(1.0, Color32::from_rgb(48, 50, 62))
    };

    let p = ui.painter();
    p.rect(rect, CornerRadius::same(3), bg, border, StrokeKind::Inside);

    // Top illuminated amp-channel LED bar
    let bar = Rect::from_min_size(pos2(rect.left() + 1.0, rect.top() + 1.0), vec2(rect.width() - 2.0, 3.0));
    p.rect_filled(
        bar,
        0.0,
        if active {
            color
        } else {
            Color32::from_rgb(38, 40, 50)
        },
    );

    let led_center = pos2(rect.left() + 10.0, rect.center().y + 1.5);
    if active {
        p.circle_filled(
            led_center,
            5.0,
            Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 64),
        );
    }
    p.circle_filled(
        led_center,
        2.6,
        if active {
            color
        } else {
            Color32::from_rgb(52, 55, 66)
        },
    );

    p.text(
        pos2(rect.center().x + 5.0, rect.center().y + 1.5),
        egui::Align2::CENTER_CENTER,
        label,
        FontId::proportional(10.0),
        if active {
            Color32::WHITE
        } else {
            Color32::from_rgb(154, 158, 172)
        },
    );

    response.clicked()
}

/// Beveled stamped-steel toggle switch (custom-painted so hover never shifts layout).
fn pill_toggle(ui: &mut Ui, label: &str, active: bool, color: Color32) -> bool {
    let font = FontId::proportional(9.8);
    let galley = ui.painter().layout_no_wrap(label.to_string(), font, Color32::WHITE);
    let desired = vec2((galley.size().x + 14.0).max(40.0), 21.0);
    let (rect, response) = ui.allocate_exact_size(desired, Sense::click());

    let hovered = response.hovered();
    let bg = if active {
        if hovered {
            Color32::from_rgb(
                color.r().saturating_add(16),
                color.g().saturating_add(16),
                color.b().saturating_add(16),
            )
        } else {
            color
        }
    } else if hovered {
        Color32::from_rgb(38, 40, 50)
    } else {
        Color32::from_rgb(24, 26, 33)
    };
    let border_col = if active {
        color
    } else if hovered {
        Color32::from_rgb(94, 98, 114)
    } else {
        Color32::from_rgb(52, 55, 66)
    };
    let text_col = if active {
        Color32::from_rgb(10, 10, 14)
    } else {
        Color32::from_rgb(186, 190, 204)
    };

    let p = ui.painter();
    p.rect(
        rect,
        CornerRadius::same(3),
        bg,
        Stroke::new(1.0, border_col),
        StrokeKind::Inside,
    );
    p.line_segment(
        [pos2(rect.left() + 2.0, rect.top() + 1.0), pos2(rect.right() - 2.0, rect.top() + 1.0)],
        Stroke::new(
            1.0,
            Color32::from_rgba_unmultiplied(255, 255, 255, if active { 64 } else { 20 }),
        ),
    );
    p.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        label,
        FontId::proportional(9.8),
        text_col,
    );
    response.clicked()
}

/// Ultra-compact machined selector switch (custom-painted with zero hover expansion/jump).
fn mini_pill(ui: &mut Ui, label: &str, active: bool, color: Color32) -> bool {
    let font = FontId::proportional(9.2);
    let galley = ui.painter().layout_no_wrap(label.to_string(), font, Color32::WHITE);
    let w = (galley.size().x + 10.0).max(26.0);
    sized_pill(ui, label, w, active, color)
}

/// Fixed-width machined selector switch for pixel-flush grids and aligned button banks.
fn sized_pill(ui: &mut Ui, label: &str, width: f32, active: bool, color: Color32) -> bool {
    let desired = vec2(width, 18.0);
    let (rect, response) = ui.allocate_exact_size(desired, Sense::click());

    let hovered = response.hovered();
    let bg = if active {
        if hovered {
            Color32::from_rgb(
                color.r().saturating_add(16),
                color.g().saturating_add(16),
                color.b().saturating_add(16),
            )
        } else {
            color
        }
    } else if hovered {
        Color32::from_rgb(36, 38, 48)
    } else {
        Color32::from_rgb(22, 23, 30)
    };
    let border_col = if active {
        color
    } else if hovered {
        Color32::from_rgb(88, 92, 108)
    } else {
        Color32::from_rgb(48, 50, 62)
    };
    let text_col = if active {
        Color32::from_rgb(10, 10, 14)
    } else {
        Color32::from_rgb(176, 180, 194)
    };

    let p = ui.painter();
    p.rect(
        rect,
        CornerRadius::same(2),
        bg,
        Stroke::new(1.0, border_col),
        StrokeKind::Inside,
    );
    p.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        label,
        FontId::proportional(9.2),
        text_col,
    );
    response.clicked()
}

/// Classify input peak-hold level against the optimal `-12 to -6 dBFS` DI calibration zone.
fn input_cal_status(hold_linear: f32) -> (String, &'static str, Color32) {
    if hold_linear < 0.0056 {
        // Below -45 dBFS: idle
        return (
            "PK  -- dB".to_string(),
            "AIM -12..-6",
            Color32::from_rgb(124, 128, 142),
        );
    }
    let db = 20.0 * hold_linear.max(1e-5).log10();
    let db_str = format!("PK {db:+.1} dB");
    if db >= -1.0 {
        (db_str, "CLIP! -GAIN", Color32::from_rgb(255, 56, 64))
    } else if db > -6.0 {
        (db_str, "HOT  (-TRIM)", Color32::from_rgb(245, 147, 38))
    } else if db >= -12.0 {
        (db_str, "SWEET SPOT", Color32::from_rgb(60, 212, 126))
    } else if db >= -18.0 {
        (db_str, "SOFT (+GAIN)", Color32::from_rgb(242, 182, 61))
    } else {
        (db_str, "LOW  (+GAIN)", Color32::from_rgb(76, 201, 240))
    }
}

/// Calibrated input LED bargraph meter with `-12..-6 dBFS` sweet-spot zone & peak-hold tick.
/// Returns `true` if clicked to reset peak-hold.
fn draw_input_cal_meter(ui: &mut Ui, peak_linear: f32, hold_linear: f32) -> bool {
    let db = 20.0 * peak_linear.max(1e-5).log10();
    let hold_db = 20.0 * hold_linear.max(1e-5).log10();
    let norm = ((db + 48.0) / 48.0).clamp(0.0, 1.0);
    let hold_norm = ((hold_db + 48.0) / 48.0).clamp(0.0, 1.0);
    let (_, _, zone_col) = input_cal_status(hold_linear.max(peak_linear));

    let mut reset_clicked = false;
    ui.allocate_ui_with_layout(vec2(76.0, 26.0), Layout::top_down(Align::LEFT), |ui| {
        ui.spacing_mut().item_spacing.y = 3.0;
        let lbl = if hold_linear >= 0.0056 {
            format!("IN {hold_db:.0}dB")
        } else {
            "IN (-12..-6)".to_string()
        };
        ui.label(
            egui::RichText::new(lbl)
                .font(FontId::proportional(9.0))
                .strong()
                .color(if hold_linear >= 0.0056 {
                    zone_col
                } else {
                    Color32::from_rgb(144, 148, 162)
                }),
        );
        let (rect, resp) = ui.allocate_exact_size(vec2(74.0, 8.0), Sense::click());
        if resp
            .on_hover_text("Input DI Meter — green zone is -12 to -6 dBFS. Click to reset peak hold.")
            .clicked()
        {
            reset_clicked = true;
        }
        let p = ui.painter();
        p.rect(
            rect,
            CornerRadius::same(2),
            Color32::from_rgb(6, 6, 9),
            Stroke::new(1.0, Color32::from_rgb(40, 42, 52)),
            StrokeKind::Inside,
        );

        // Subtle green target window (-12 dB = 75%, -6 dB = 87.5% on -48..0 scale)
        let z0 = rect.left() + rect.width() * 0.75;
        let z1 = rect.left() + rect.width() * 0.875;
        let zone_rect = Rect::from_min_max(pos2(z0, rect.top() + 1.0), pos2(z1, rect.bottom() - 1.0));
        p.rect_filled(
            zone_rect,
            0.0,
            Color32::from_rgba_unmultiplied(60, 212, 126, 48),
        );

        if norm > 0.01 {
            let fill = Rect::from_min_size(
                pos2(rect.left() + 1.0, rect.top() + 1.0),
                vec2((rect.width() - 2.0) * norm, rect.height() - 2.0),
            );
            p.rect_filled(fill, 1.0, zone_col);
        }

        // LED segment dividers
        let mut sx = rect.left() + 6.0;
        while sx < rect.right() - 2.0 {
            p.line_segment(
                [pos2(sx, rect.top() + 1.0), pos2(sx, rect.bottom() - 1.0)],
                Stroke::new(1.0, Color32::from_rgba_unmultiplied(6, 6, 9, 175)),
            );
            sx += 6.0;
        }

        // Peak-hold tick needle
        if hold_linear >= 0.0056 {
            let hx = rect.left() + rect.width() * hold_norm;
            p.line_segment(
                [pos2(hx, rect.top()), pos2(hx, rect.bottom())],
                Stroke::new(1.8, Color32::WHITE),
            );
        }

        // Top/bottom bracket ticks marking -12 dB and -6 dB
        for x in [z0, z1] {
            p.line_segment(
                [pos2(x, rect.top()), pos2(x, rect.bottom())],
                Stroke::new(1.0, Color32::from_rgba_unmultiplied(120, 240, 165, 130)),
            );
        }
    });
    reset_clicked
}

/// Compact segmented LED peak level meter bar.
fn draw_level_meter(ui: &mut Ui, label: &str, peak_linear: f32, color: Color32) {
    let db = 20.0 * peak_linear.max(1e-5).log10();
    let norm = ((db + 48.0) / 48.0).clamp(0.0, 1.0);
    let meter_col = if db > -0.5 {
        Color32::from_rgb(255, 56, 64)
    } else {
        color
    };

    ui.allocate_ui_with_layout(vec2(66.0, 26.0), Layout::top_down(Align::LEFT), |ui| {
        ui.spacing_mut().item_spacing.y = 3.0;
        ui.label(
            egui::RichText::new(label)
                .font(FontId::proportional(9.2))
                .strong()
                .color(Color32::from_rgb(144, 148, 162)),
        );
        let (rect, _) = ui.allocate_exact_size(vec2(64.0, 8.0), Sense::hover());
        let p = ui.painter();
        p.rect(
            rect,
            CornerRadius::same(2),
            Color32::from_rgb(6, 6, 9),
            Stroke::new(1.0, Color32::from_rgb(40, 42, 52)),
            StrokeKind::Inside,
        );
        if norm > 0.01 {
            let fill = Rect::from_min_size(
                pos2(rect.left() + 1.0, rect.top() + 1.0),
                vec2((rect.width() - 2.0) * norm, rect.height() - 2.0),
            );
            p.rect_filled(fill, 1.0, meter_col);
        }
        let mut sx = rect.left() + 6.0;
        while sx < rect.right() - 2.0 {
            p.line_segment(
                [pos2(sx, rect.top() + 1.0), pos2(sx, rect.bottom() - 1.0)],
                Stroke::new(1.0, Color32::from_rgba_unmultiplied(6, 6, 9, 175)),
            );
            sx += 6.0;
        }
    });
}

/// 3D machined knurled black-anodized metal amplifier knob bound to a `nice-plug` parameter.
fn draw_knob<P: Param>(
    ui: &mut Ui,
    param: &P,
    setter: &ParamSetter,
    label: &str,
    diameter: f32,
    accent: Color32,
) {
    ui.vertical(|ui| {
        ui.set_width(diameter + 6.0);
        ui.spacing_mut().item_spacing.y = 1.5;
        let (rect, response) = ui
            .vertical_centered(|ui| {
                ui.allocate_exact_size(Vec2::splat(diameter), Sense::click_and_drag())
            })
            .inner;

        if response.drag_started() {
            setter.begin_set_parameter(param);
        }
        if response.dragged() {
            let fine = ui.input(|i| i.modifiers.shift);
            let sensitivity = if fine { 0.0012 } else { 0.0045 };
            let delta = -response.drag_delta().y * sensitivity;
            let new_norm = (param.unmodulated_normalized_value() + delta).clamp(0.0, 1.0);
            setter.set_parameter_normalized(param, new_norm);
        }
        if response.drag_stopped() {
            setter.end_set_parameter(param);
        }
        if response.double_clicked()
            || (response.clicked() && ui.input(|i| i.modifiers.command || i.modifiers.ctrl))
        {
            setter.begin_set_parameter(param);
            setter.set_parameter_normalized(param, param.default_normalized_value());
            setter.end_set_parameter(param);
        }

        let painter = ui.painter();
        let center = rect.center();
        let radius = diameter * 0.40;
        let norm = param.modulated_normalized_value();

        let start_angle = 1.25 * PI;
        let sweep = -1.5 * PI;
        let current_angle = start_angle + sweep * norm;

        // 11 engraved radial dial scale ticks around the 270° sweep
        for i in 0..=10 {
            let t = i as f32 / 10.0;
            let a = start_angle + sweep * t;
            let d = vec2(a.cos(), -a.sin());
            let major = i == 0 || i == 5 || i == 10;
            let r0 = radius + 4.5;
            let r1 = radius + if major { 7.2 } else { 6.0 };
            let tick_col = if t <= norm + 0.01 {
                Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 190)
            } else {
                Color32::from_rgb(66, 69, 82)
            };
            painter.line_segment([center + d * r0, center + d * r1], Stroke::new(1.0, tick_col));
        }

        // Recessed LED collar track + glowing accent arc
        paint_arc(
            painter,
            center,
            radius + 3.2,
            start_angle,
            start_angle + sweep,
            Stroke::new(2.6, Color32::from_rgb(28, 30, 38)),
        );
        if norm > 0.005 {
            paint_arc(
                painter,
                center,
                radius + 3.2,
                start_angle,
                current_angle,
                Stroke::new(
                    5.0,
                    Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 42),
                ),
            );
            paint_arc(
                painter,
                center,
                radius + 3.2,
                start_angle,
                current_angle,
                Stroke::new(2.6, accent),
            );
        }

        // Subtle recessed drop shadow beneath machined aluminum skirt
        painter.circle_filled(
            pos2(center.x, center.y + 1.8),
            radius + 0.5,
            Color32::from_rgba_unmultiplied(0, 0, 0, 155),
        );

        // Outer machined gunmetal skirt + radial knurl grooves
        let skirt_col = if response.dragged() || response.hovered() {
            Color32::from_rgb(46, 49, 59)
        } else {
            Color32::from_rgb(33, 35, 43)
        };
        painter.circle_filled(center, radius, skirt_col);
        for k in 0..16 {
            let ka = (k as f32) * (2.0 * PI / 16.0);
            let kd = vec2(ka.cos(), -ka.sin());
            painter.line_segment(
                [center + kd * (radius * 0.78), center + kd * (radius - 0.5)],
                Stroke::new(1.0, Color32::from_rgba_unmultiplied(0, 0, 0, 115)),
            );
        }
        painter.circle_stroke(
            center,
            radius,
            Stroke::new(1.1, Color32::from_rgb(84, 88, 102)),
        );

        // Anodized dark-obsidian inner top cap + metallic bevel ring
        let cap_r = radius * 0.78;
        let cap_col = if response.dragged() || response.hovered() {
            Color32::from_rgb(30, 32, 39)
        } else {
            Color32::from_rgb(20, 21, 27)
        };
        painter.circle_filled(center, cap_r, cap_col);
        painter.circle_stroke(
            center,
            cap_r,
            Stroke::new(0.9, Color32::from_rgb(66, 69, 82)),
        );
        // Top-left specular highlight arc on cap edge
        paint_arc(
            painter,
            center,
            cap_r - 0.8,
            0.35 * PI,
            1.15 * PI,
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 42)),
        );

        // Razor-sharp machined pointer needle + glowing tip dot
        let dir = vec2(current_angle.cos(), -current_angle.sin());
        let p0 = center + dir * (radius * 0.20);
        let p1 = center + dir * (radius * 0.84);
        painter.line_segment([p0, p1], Stroke::new(2.2, Color32::from_rgb(245, 247, 252)));
        painter.circle_filled(p1, 1.5, accent);

        ui.vertical_centered(|ui| {
            ui.label(
                egui::RichText::new(label)
                    .font(FontId::proportional(9.3))
                    .strong()
                    .color(Color32::from_rgb(194, 198, 212)),
            );
            ui.label(
                egui::RichText::new(param.to_string())
                    .font(FontId::proportional(8.8))
                    .color(Color32::from_rgb(134, 138, 152)),
            );
        });
    });
}

fn paint_arc(
    painter: &egui::Painter,
    center: Pos2,
    radius: f32,
    start_angle: f32,
    end_angle: f32,
    stroke: Stroke,
) {
    let segments = 28;
    let points: Vec<Pos2> = (0..=segments)
        .map(|i| {
            let t = i as f32 / segments as f32;
            let a = start_angle + (end_angle - start_angle) * t;
            pos2(center.x + radius * a.cos(), center.y - radius * a.sin())
        })
        .collect();
    painter.add(egui::Shape::line(points, stroke));
}

/// Dimmed read-only knob used when BPM Sync overrides manual Delay Time.
fn draw_dimmed_display_knob(
    ui: &mut Ui,
    label: &str,
    value_text: &str,
    norm: f32,
    diameter: f32,
    accent: Color32,
) {
    ui.vertical(|ui| {
        ui.set_width(diameter + 6.0);
        ui.spacing_mut().item_spacing.y = 1.5;
        let (rect, resp) = ui
            .vertical_centered(|ui| ui.allocate_exact_size(Vec2::splat(diameter), Sense::hover()))
            .inner;
        resp.on_hover_text("Synced to host BPM (switch Delay Sync to FREE to edit ms manually)");

        let painter = ui.painter();
        let center = rect.center();
        let radius = diameter * 0.40;
        let n = norm.clamp(0.0, 1.0);
        let start_angle = 1.25 * PI;
        let sweep = -1.5 * PI;
        let current_angle = start_angle + sweep * n;
        let dim_accent = Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 95);

        paint_arc(
            painter,
            center,
            radius + 3.2,
            start_angle,
            start_angle + sweep,
            Stroke::new(2.4, Color32::from_rgb(24, 26, 33)),
        );
        if n > 0.005 {
            paint_arc(
                painter,
                center,
                radius + 3.2,
                start_angle,
                current_angle,
                Stroke::new(2.4, dim_accent),
            );
        }

        painter.circle_filled(center, radius, Color32::from_rgb(25, 27, 34));
        painter.circle_stroke(center, radius, Stroke::new(1.0, Color32::from_rgb(56, 60, 72)));
        painter.circle_filled(center, radius * 0.78, Color32::from_rgb(16, 17, 22));

        let dir = vec2(current_angle.cos(), -current_angle.sin());
        let p0 = center + dir * (radius * 0.20);
        let p1 = center + dir * (radius * 0.82);
        painter.line_segment([p0, p1], Stroke::new(2.0, Color32::from_rgb(138, 146, 162)));
        painter.circle_filled(p1, 1.4, dim_accent);

        ui.vertical_centered(|ui| {
            ui.label(
                egui::RichText::new(label)
                    .font(FontId::proportional(9.3))
                    .strong()
                    .color(Color32::from_rgb(118, 124, 140)),
            );
            ui.label(
                egui::RichText::new(value_text)
                    .font(FontId::proportional(8.8))
                    .color(dim_accent),
            );
        });
    });
}

#[cfg(test)]
mod preview_render {
    use super::*;
    use nice_plug::context::PluginApi;
    use nice_plug::context::gui::GuiContextInner;
    use nice_plug::params::internals::ParamPtr;
    use nice_plug::plugin::PluginState;
    use std::collections::HashMap;

    struct MockGuiContext;
    impl GuiContextInner for MockGuiContext {
        fn plugin_api(&self) -> PluginApi {
            PluginApi::Vst3
        }
        unsafe fn raw_begin_set_parameter(&self, _param: ParamPtr) {}
        unsafe fn raw_set_parameter_normalized(&self, param: ParamPtr, normalized: f32) {
            unsafe {
                param._internal_set_normalized_value(normalized);
            }
        }
        unsafe fn raw_end_set_parameter(&self, _param: ParamPtr) {}
        fn get_state(&self) -> PluginState {
            unreachable!("unused in headless screenshot render")
        }
        fn set_state(&self, _state: PluginState) {}
        fn request_restart(&self) {}
    }

    fn apply_textures(
        textures: &mut HashMap<egui::TextureId, egui::ColorImage>,
        delta: &egui::TexturesDelta,
    ) {
        for (id, deltas) in &delta.set {
            for img_delta in deltas {
                let egui::ImageData::Color(src) = &img_delta.image;
                if let Some([ox, oy]) = img_delta.pos {
                    if let Some(dst) = textures.get_mut(id) {
                        let dw = dst.size[0];
                        let sw = src.size[0];
                        let sh = src.size[1];
                        for y in 0..sh {
                            for x in 0..sw {
                                let dx = ox + x;
                                let dy = oy + y;
                                if dx < dw && dy < dst.size[1] {
                                    dst.pixels[dy * dw + dx] = src.pixels[y * sw + x];
                                }
                            }
                        }
                    }
                } else {
                    textures.insert(*id, src.as_ref().clone());
                }
            }
        }
        for id in &delta.free {
            textures.remove(id);
        }
    }

    fn sample_tex(img: &egui::ColorImage, u: f32, v: f32) -> [f32; 4] {
        let w = img.size[0] as f32;
        let h = img.size[1] as f32;
        let fx = (u.clamp(0.0, 1.0) * w - 0.5).clamp(0.0, (w - 1.0).max(0.0));
        let fy = (v.clamp(0.0, 1.0) * h - 0.5).clamp(0.0, (h - 1.0).max(0.0));
        let x0 = fx.floor() as usize;
        let y0 = fy.floor() as usize;
        let x1 = (x0 + 1).min(img.size[0] - 1);
        let y1 = (y0 + 1).min(img.size[1] - 1);
        let tx = fx - x0 as f32;
        let ty = fy - y0 as f32;
        let p = |x: usize, y: usize| -> [f32; 4] {
            let c = img.pixels[y * img.size[0] + x];
            [
                c.r() as f32 / 255.0,
                c.g() as f32 / 255.0,
                c.b() as f32 / 255.0,
                c.a() as f32 / 255.0,
            ]
        };
        let c00 = p(x0, y0);
        let c10 = p(x1, y0);
        let c01 = p(x0, y1);
        let c11 = p(x1, y1);
        let mut out = [0.0_f32; 4];
        for i in 0..4 {
            let top = c00[i] * (1.0 - tx) + c10[i] * tx;
            let bot = c01[i] * (1.0 - tx) + c11[i] * tx;
            out[i] = top * (1.0 - ty) + bot * ty;
        }
        out
    }

    fn render_frame_ppm(app: &mut ObsidianEguiApp, out_path: &std::path::Path) {
        let logical_w = 880.0_f32;
        let logical_h = 586.0_f32;
        let ppp = 2.0_f32;
        let w = (logical_w * ppp) as usize;
        let h = (logical_h * ppp) as usize;

        let ctx = egui::Context::default();
        ObsidianEguiApp::apply_visuals(&ctx);
        ctx.set_pixels_per_point(ppp);

        let mut textures: HashMap<egui::TextureId, egui::ColorImage> = HashMap::new();
        let mut last_output = None;

        for _ in 0..3 {
            let raw_input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(logical_w, logical_h))),
                ..Default::default()
            };
            let mut full_output = ctx.run_ui(raw_input, |ui| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ui, |ui| {
                        app.draw_ui(ui);
                    });
            });
            apply_textures(&mut textures, &full_output.textures_delta);
            full_output.textures_delta.clear();
            last_output = Some(full_output);
        }

        let full_output = last_output.expect("frame rendered");
        let clipped = ctx.tessellate(full_output.shapes, ppp);

        let mut fb = vec![[8.0_f32 / 255.0, 8.0 / 255.0, 11.0 / 255.0]; w * h];

        for egui::ClippedPrimitive {
            clip_rect,
            primitive,
        } in clipped
        {
            let egui::epaint::Primitive::Mesh(mesh) = primitive else {
                continue;
            };
            let tex = textures.get(&mesh.texture_id);
            let clip_x0 = (clip_rect.min.x * ppp).floor().max(0.0) as i32;
            let clip_y0 = (clip_rect.min.y * ppp).floor().max(0.0) as i32;
            let clip_x1 = (clip_rect.max.x * ppp).ceil().min(w as f32) as i32;
            let clip_y1 = (clip_rect.max.y * ppp).ceil().min(h as f32) as i32;

            for tri in mesh.indices.as_chunks::<3>().0 {
                let v0 = mesh.vertices[tri[0] as usize];
                let v1 = mesh.vertices[tri[1] as usize];
                let v2 = mesh.vertices[tri[2] as usize];
                let x0 = v0.pos.x * ppp;
                let y0 = v0.pos.y * ppp;
                let x1 = v1.pos.x * ppp;
                let y1 = v1.pos.y * ppp;
                let x2 = v2.pos.x * ppp;
                let y2 = v2.pos.y * ppp;

                let area = (x1 - x0) * (y2 - y0) - (x2 - x0) * (y1 - y0);
                if area.abs() < 1e-5 {
                    continue;
                }
                let inv_area = 1.0 / area;

                let min_x = x0.min(x1).min(x2).floor() as i32;
                let max_x = x0.max(x1).max(x2).ceil() as i32;
                let min_y = y0.min(y1).min(y2).floor() as i32;
                let max_y = y0.max(y1).max(y2).ceil() as i32;

                let rx0 = min_x.max(clip_x0);
                let rx1 = max_x.min(clip_x1 - 1);
                let ry0 = min_y.max(clip_y0);
                let ry1 = max_y.min(clip_y1 - 1);
                if rx0 > rx1 || ry0 > ry1 {
                    continue;
                }

                let c0 = [
                    v0.color.r() as f32 / 255.0,
                    v0.color.g() as f32 / 255.0,
                    v0.color.b() as f32 / 255.0,
                    v0.color.a() as f32 / 255.0,
                ];
                let c1 = [
                    v1.color.r() as f32 / 255.0,
                    v1.color.g() as f32 / 255.0,
                    v1.color.b() as f32 / 255.0,
                    v1.color.a() as f32 / 255.0,
                ];
                let c2 = [
                    v2.color.r() as f32 / 255.0,
                    v2.color.g() as f32 / 255.0,
                    v2.color.b() as f32 / 255.0,
                    v2.color.a() as f32 / 255.0,
                ];

                for py in ry0..=ry1 {
                    let y = py as f32 + 0.5;
                    for px in rx0..=rx1 {
                        let x = px as f32 + 0.5;
                        let w0 = ((x1 - x) * (y2 - y) - (x2 - x) * (y1 - y)) * inv_area;
                        let w1 = ((x2 - x) * (y0 - y) - (x0 - x) * (y2 - y)) * inv_area;
                        let w2 = 1.0 - w0 - w1;
                        if w0 < -1e-4 || w1 < -1e-4 || w2 < -1e-4 {
                            continue;
                        }
                        let mut sr = c0[0] * w0 + c1[0] * w1 + c2[0] * w2;
                        let mut sg = c0[1] * w0 + c1[1] * w1 + c2[1] * w2;
                        let mut sb = c0[2] * w0 + c1[2] * w1 + c2[2] * w2;
                        let mut sa = c0[3] * w0 + c1[3] * w1 + c2[3] * w2;

                        if let Some(img) = tex {
                            let u = v0.uv.x * w0 + v1.uv.x * w1 + v2.uv.x * w2;
                            let v = v0.uv.y * w0 + v1.uv.y * w1 + v2.uv.y * w2;
                            let t = sample_tex(img, u, v);
                            sr *= t[0];
                            sg *= t[1];
                            sb *= t[2];
                            sa *= t[3];
                        }

                        if sa <= 0.0 {
                            continue;
                        }
                        let dst = &mut fb[py as usize * w + px as usize];
                        let inv_a = 1.0 - sa.clamp(0.0, 1.0);
                        dst[0] = (sr + dst[0] * inv_a).clamp(0.0, 1.0);
                        dst[1] = (sg + dst[1] * inv_a).clamp(0.0, 1.0);
                        dst[2] = (sb + dst[2] * inv_a).clamp(0.0, 1.0);
                    }
                }
            }
        }

        let mut bytes = Vec::with_capacity(32 + w * h * 3);
        bytes.extend_from_slice(format!("P6\n{w} {h}\n255\n").as_bytes());
        for px in &fb {
            bytes.push((px[0] * 255.0 + 0.5) as u8);
            bytes.push((px[1] * 255.0 + 0.5) as u8);
            bytes.push((px[2] * 255.0 + 0.5) as u8);
        }
        std::fs::write(out_path, bytes).expect("write ppm");
    }

    #[test]
    #[ignore = "Manual headless VST3/CLAP screenshot renderer (run with --ignored)"]
    fn render_vst_screenshots() {
        let out_dir = std::env::var("OBSIDIAN_VST_SHOT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("/tmp"));
        let params = Arc::new(ObsidianParams::default());
        let telemetry = Arc::new(SharedTelemetry::default());
        telemetry.input_peak.store(0.32, Ordering::Relaxed);
        telemetry.input_peak_hold.store(0.36, Ordering::Relaxed);
        telemetry.output_peak.store(0.55, Ordering::Relaxed);
        telemetry.gate_gain.store(1.0, Ordering::Relaxed);
        telemetry.chug_gr_db.store(2.8, Ordering::Relaxed);

        let (ir_bridge, _recycle_tx) = IrSwapGuiHandle::new_pair();

        let gui_ctx = GuiContext::new(Arc::new(MockGuiContext));
        let setter = gui_ctx.param_setter();

        let mut app = ObsidianEguiApp::new(params.clone(), telemetry, ir_bridge);
        app.gui_ctx = Some(gui_ctx.clone());

        // Shot 1: RHYTHM channel + Mark V V-SCOOP + Dual-Cab active (Tab 1)
        app.set_param(&setter, &params.channel, ChannelParam::Rhythm);
        app.set_param(&setter, &params.dual_cab_enabled, true);
        app.set_geq_curve(
            &setter,
            true,
            ObsidianPreset::mark_eq_preset_gains("v_scoop"),
        );
        app.active_tab = RackTab::EqCab;
        render_frame_ppm(&mut app, &out_dir.join("vst_tab1_eq_cab_rhythm.ppm"));

        // Shot 2: LEAD channel + Pedals & Stereo FX (Tab 2)
        app.set_param(&setter, &params.channel, ChannelParam::Lead);
        app.set_param(&setter, &params.delay_enabled, true);
        app.set_param(&setter, &params.reverb_enabled, true);
        app.active_tab = RackTab::PedalsFx;
        render_frame_ppm(&mut app, &out_dir.join("vst_tab2_pedals_fx_lead.ppm"));

        // Shot 3: CLEAN channel + Harmonizer / Phaser / Tremolo (Tab 3)
        app.set_param(&setter, &params.channel, ChannelParam::Clean);
        app.set_param(&setter, &params.harm_enabled, true);
        app.set_param(&setter, &params.phaser_enabled, true);
        app.active_tab = RackTab::HarmPhaser;
        render_frame_ppm(&mut app, &out_dir.join("vst_tab3_harm_phaser_clean.ppm"));
    }
}
