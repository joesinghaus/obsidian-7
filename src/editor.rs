//! Custom dark-metal boutique amplifier head & 2-tab rack GUI built with `egui` and `nice-plug-egui`.

use crate::dsp::cab::{BuiltinCab, load_wav_ir, synthesize_builtin_ir};
use crate::params::{
    BoostModeParam, CabPresetParam, ChannelParam, DelaySyncParam, DualVoiceParam,
    HarmIntervalParam, HarmScaleParam, IrSwapGuiHandle, KEY_NAMES, ObsidianParams, SharedTelemetry,
    midi_note_name,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RackTab {
    EqCab,
    PedalsFx,
    HarmPhaser,
}

pub struct ObsidianEguiApp {
    params: Arc<ObsidianParams>,
    telemetry: Arc<SharedTelemetry>,
    ir_bridge: Arc<IrSwapGuiHandle>,
    gui_ctx: Option<GuiContext>,
    last_cab_preset: CabPresetParam,
    last_cab_b_preset: CabPresetParam,
    last_cab_auto_align: bool,
    /// When enabled, clicking CLEAN / RHYTHM / LEAD (or MIDI PC 0/1/2) loads curated defaults.
    link_channel_presets: bool,
    active_tab: RackTab,
}

impl ObsidianEguiApp {
    pub fn new(
        params: Arc<ObsidianParams>,
        telemetry: Arc<SharedTelemetry>,
        ir_bridge: Arc<IrSwapGuiHandle>,
    ) -> Self {
        let last_cab_preset = params.builtin_cab.value();
        let last_cab_b_preset = params.builtin_cab_b.value();
        let last_cab_auto_align = params.cab_auto_align.value();
        Self {
            params,
            telemetry,
            ir_bridge,
            gui_ctx: None,
            last_cab_preset,
            last_cab_b_preset,
            last_cab_auto_align,
            link_channel_presets: true,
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

    /// Apply curated, volume-matched 7-string defaults when switching channels
    /// using the single canonical `ObsidianPreset::apply_channel_defaults` definition.
    fn apply_channel_defaults(&mut self, setter: &ParamSetter, ch: ChannelParam) {
        let has_custom_ir = self
            .params
            .custom_ir_path
            .lock()
            .ok()
            .and_then(|p| p.clone())
            .is_some();

        let ch_id = match ch {
            ChannelParam::Acoustic => "acoustic",
            ChannelParam::Clean => "clean",
            ChannelParam::Crunch => "crunch",
            ChannelParam::Rhythm => "rhythm",
            ChannelParam::Lead => "lead",
        };
        let mut preset = ObsidianPreset::from_vst_params(&self.params, "", None);
        let prev_cab = preset.builtin_cab.clone();
        let prev_ir_name = preset.active_ir_name.clone();
        let prev_custom = preset.custom_ir_path.clone();
        preset.apply_channel_defaults(ch_id);
        if has_custom_ir {
            preset.builtin_cab = prev_cab;
            preset.active_ir_name = prev_ir_name;
            preset.custom_ir_path = prev_custom;
        }
        preset.apply_to_vst_params(&self.params, setter);
        if !has_custom_ir {
            let cab_param = preset.cab_preset_param();
            self.last_cab_preset = cab_param;
            self.apply_builtin_cab(cab_param);
        }
    }

    fn channel_accent(&self) -> Color32 {
        match self.params.channel.value() {
            ChannelParam::Acoustic => Color32::from_rgb(218, 178, 108), // Warm Spruce Gold
            ChannelParam::Clean => Color32::from_rgb(78, 205, 196),
            ChannelParam::Crunch => Color32::from_rgb(124, 201, 92),    // Vintage British Emerald
            ChannelParam::Rhythm => Color32::from_rgb(230, 57, 70),
            ChannelParam::Lead => Color32::from_rgb(244, 162, 97),
        }
    }

    fn apply_builtin_cab(&self, preset: CabPresetParam) {
        let sr = self.telemetry.sample_rate.load(Ordering::Relaxed).max(8000.0) as f64;
        let cab: BuiltinCab = preset.into();
        let ir = synthesize_builtin_ir(cab, sr);
        self.ir_bridge
            .send_ir(ir, self.params.cab_auto_align.value());

        if let Ok(mut path) = self.params.custom_ir_path.lock() {
            *path = None;
        }
        if let Ok(mut label) = self.telemetry.active_ir_label.lock() {
            *label = cab.name().to_string();
        }
        if let Ok(mut status) = self.telemetry.ir_status_msg.lock() {
            *status = "Built-in studio cab A active".to_string();
        }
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
    }

    fn browse_and_load_wav_ir(&self) {
        if let Some(path) = rfd::FileDialog::new()
            .set_title("Load Cab A Impulse Response (.wav)")
            .add_filter("WAV Impulse Response", &["wav", "WAV"])
            .pick_file()
        {
            self.load_ir_from_path(path);
        }
    }

    fn browse_and_load_wav_ir_b(&self, setter: &ParamSetter) {
        if let Some(path) = rfd::FileDialog::new()
            .set_title("Load Cab B Impulse Response (.wav)")
            .add_filter("WAV Impulse Response", &["wav", "WAV"])
            .pick_file()
        {
            self.set_param(setter, &self.params.dual_cab_enabled, true);
            self.load_ir_b_from_path(path);
        }
    }

    fn load_ir_from_path(&self, path: PathBuf) {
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
            }
            Err(err) => {
                if let Ok(mut status) = self.telemetry.ir_status_msg.lock() {
                    *status = err;
                }
            }
        }
    }

    fn load_ir_b_from_path(&self, path: PathBuf) {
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
            }
            Err(err) => {
                if let Ok(mut status) = self.telemetry.ir_status_msg.lock() {
                    *status = err;
                }
            }
        }
    }

    fn save_preset_dialog(&self) {
        let ch_name = match self.params.channel.value() {
            ChannelParam::Acoustic => "Acoustic",
            ChannelParam::Clean => "Clean",
            ChannelParam::Crunch => "Crunch",
            ChannelParam::Rhythm => "Rhythm",
            ChannelParam::Lead => "Lead",
        };
        let default_file = format!("Obsidian7_{ch_name}.json");
        if let Some(path) = rfd::FileDialog::new()
            .set_title("Save Obsidian-7 Preset (.json — compatible with Pi 5 Rack PWA)")
            .add_filter("Obsidian-7 Preset JSON", &["json", "JSON"])
            .set_file_name(&default_file)
            .save_file()
        {
            let preset_name = path
                .file_stem()
                .and_then(|s| s.to_str())
                .map(|s| s.to_string());
            let ir_label = self
                .telemetry
                .active_ir_label
                .lock()
                .map(|s| s.clone())
                .unwrap_or_else(|_| BuiltinCab::ObsidianV30.name().to_string());
            let preset = ObsidianPreset::from_vst_params(&self.params, &ir_label, preset_name.clone());
            match preset.to_json_pretty() {
                Ok(json) => match std::fs::write(&path, json) {
                    Ok(()) => {
                        if let Ok(mut status) = self.telemetry.ir_status_msg.lock() {
                            *status = format!(
                                "Saved preset: {}",
                                preset_name.as_deref().unwrap_or("preset")
                            );
                        }
                    }
                    Err(e) => {
                        if let Ok(mut status) = self.telemetry.ir_status_msg.lock() {
                            *status = format!("Preset save failed: {e}");
                        }
                    }
                },
                Err(e) => {
                    if let Ok(mut status) = self.telemetry.ir_status_msg.lock() {
                        *status = e;
                    }
                }
            }
        }
    }

    fn load_preset_dialog(&mut self, setter: &ParamSetter) {
        if let Some(path) = rfd::FileDialog::new()
            .set_title("Load Obsidian-7 Preset (.json from VST or Pi 5 Rack PWA)")
            .add_filter("Obsidian-7 Preset JSON", &["json", "JSON"])
            .pick_file()
        {
            let file_stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("preset")
                .to_string();
            match std::fs::read_to_string(&path) {
                Ok(txt) => match ObsidianPreset::from_json(&txt) {
                    Ok(preset) => {
                        preset.apply_to_vst_params(&self.params, setter);
                        let cab_preset = preset.cab_preset_param();
                        self.last_cab_preset = cab_preset;
                        let cab_b_preset = preset.cab_b_preset_param();
                        self.last_cab_b_preset = cab_b_preset;
                        self.last_cab_auto_align = preset.cab_auto_align;

                        // Restore custom .wav IRs if they exist locally; otherwise load built-in cabs
                        let custom_exists = preset
                            .custom_ir_path
                            .as_ref()
                            .map(|p| PathBuf::from(p).is_file())
                            .unwrap_or(false);
                        if custom_exists {
                            if let Some(ir_p) = preset.custom_ir_path {
                                self.load_ir_from_path(PathBuf::from(ir_p));
                            }
                        } else {
                            self.apply_builtin_cab(cab_preset);
                        }

                        let custom_b_exists = preset
                            .custom_ir_b_path
                            .as_ref()
                            .map(|p| PathBuf::from(p).is_file())
                            .unwrap_or(false);
                        if custom_b_exists {
                            if let Some(ir_p) = preset.custom_ir_b_path {
                                self.load_ir_b_from_path(PathBuf::from(ir_p));
                            }
                        } else {
                            self.apply_builtin_cab_b(cab_b_preset);
                        }

                        if let Ok(mut status) = self.telemetry.ir_status_msg.lock() {
                            let label = preset.name.as_deref().unwrap_or(&file_stem);
                            *status = format!("Loaded preset: {label}");
                        }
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
    }
}

impl NiceEguiApp for ObsidianEguiApp {
    fn build(
        &mut self,
        egui_ctx: egui::Context,
        nice_gui_ctx: GuiContext,
        _frame: &mut Frame,
    ) -> Result<(), nice_plug_egui::baseview::HandlerError> {
        let mut visuals = egui::Visuals::dark();
        visuals.panel_fill = Color32::from_rgb(16, 18, 23);
        visuals.window_fill = Color32::from_rgb(16, 18, 23);
        visuals.override_text_color = Some(Color32::from_rgb(228, 232, 240));
        // Disable egui's default +1px button hover expansion so buttons never jump on hover
        visuals.widgets.noninteractive.expansion = 0.0;
        visuals.widgets.inactive.expansion = 0.0;
        visuals.widgets.hovered.expansion = 0.0;
        visuals.widgets.active.expansion = 0.0;
        visuals.widgets.open.expansion = 0.0;
        visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, Color32::from_rgb(95, 108, 132));
        visuals.widgets.active.bg_stroke = Stroke::new(1.0, Color32::from_rgb(130, 145, 175));
        egui_ctx.set_visuals(visuals);

        self.gui_ctx = Some(nice_gui_ctx);
        Ok(())
    }

    fn editor_closed(&mut self) {
        self.gui_ctx = None;
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut Frame) {
        self.ir_bridge.drain_recycled();

        let Some(gui_ctx) = self.gui_ctx.clone() else {
            return;
        };
        let setter = gui_ctx.param_setter();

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
            self.set_param(&setter, &self.params.channel, ch);
            if self.link_channel_presets {
                self.apply_channel_defaults(&setter, ch);
            }
        }

        // Sync FCB1010 top-row Stompbox CCs (CC 20-26, 28=Harm, 29=Phaser, 30=Trem) into DAW params
        let fx_params: [&BoolParam; 10] = [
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
        ];
        for (i, p) in fx_params.iter().enumerate() {
            let v = self.telemetry.pending_midi_fx[i].swap(-1, Ordering::Relaxed);
            if v == 0 || v == 1 {
                self.set_param(&setter, *p, v == 1);
            }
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
        }

        let bg_rect = ui.max_rect();
        ui.painter().rect_filled(bg_rect, 0.0, Color32::from_rgb(15, 17, 22));
        let top_bar = Rect::from_min_size(bg_rect.min, vec2(bg_rect.width(), 3.0));
        ui.painter().rect_filled(top_bar, 0.0, accent);

        ui.add_space(9.0);

        egui::Frame::NONE
            .inner_margin(egui::Margin::symmetric(16, 4))
            .show(ui, |ui| {
                // === ROW 1: HEADER + CHANNEL FOOTSWITCHES + METERS (848 px inner) ===
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(
                            egui::RichText::new("OBSIDIAN-7")
                                .font(FontId::proportional(23.0))
                                .strong()
                                .color(Color32::from_rgb(240, 244, 250)),
                        );
                        ui.label(
                            egui::RichText::new("7-STRING METAL AMP & RACK")
                                .font(FontId::proportional(9.5))
                                .color(Color32::from_rgb(132, 140, 158)),
                        );
                    });

                    ui.add_space(12.0);

                    let active_ch = self.params.channel.value();
                    for (ch, label, color) in [
                        (
                            ChannelParam::Acoustic,
                            "ACOUST",
                            Color32::from_rgb(218, 178, 108),
                        ),
                        (ChannelParam::Clean, "CLEAN", Color32::from_rgb(78, 205, 196)),
                        (
                            ChannelParam::Crunch,
                            "CRUNCH",
                            Color32::from_rgb(124, 201, 92),
                        ),
                        (ChannelParam::Rhythm, "RHYTHM", Color32::from_rgb(230, 57, 70)),
                        (ChannelParam::Lead, "LEAD", Color32::from_rgb(244, 162, 97)),
                    ] {
                        if channel_switch(ui, label, active_ch == ch, color) {
                            self.set_param(&setter, &self.params.channel, ch);
                            if self.link_channel_presets {
                                self.apply_channel_defaults(&setter, ch);
                            }
                        }
                    }

                    ui.add_space(4.0);
                    if pill_toggle(
                        ui,
                        "AUTO EQ",
                        self.link_channel_presets,
                        Color32::from_rgb(138, 152, 185),
                    ) {
                        self.link_channel_presets = !self.link_channel_presets;
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let os_on = self.params.oversample_4x.value();
                        if pill_toggle(ui, "4x OS", os_on, Color32::from_rgb(120, 175, 255)) {
                            self.set_param(&setter, &self.params.oversample_4x, !os_on);
                        }

                        ui.add_space(10.0);
                        let in_pk = self.telemetry.input_peak.load(Ordering::Relaxed);
                        let in_hold = self.telemetry.input_peak_hold.load(Ordering::Relaxed);
                        let out_pk = self.telemetry.output_peak.load(Ordering::Relaxed);
                        draw_level_meter(ui, "OUT", out_pk, accent);
                        ui.add_space(10.0);
                        if draw_input_cal_meter(ui, in_pk, in_hold) {
                            self.telemetry.input_peak_hold.store(0.0, Ordering::Relaxed);
                        }
                    });
                });

                ui.add_space(8.0);

                // === ROW 2: MAIN AMP FACEPLATE (184 + 8 + 226 + 8 + 422 = 848 px exact) ===
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    // --- PANEL A: INPUT & DI NOISE GATE (184 px) ---
                    section_panel(ui, "INPUT / DI GATE", 184.0, 224.0, accent, |ui| {
                        ui.horizontal(|ui| {
                            draw_knob(ui, &self.params.input_db, &setter, "INPUT", 52.0, accent);
                            ui.add_space(10.0);
                            draw_knob(
                                ui,
                                &self.params.gate_thresh_db,
                                &setter,
                                "GATE",
                                52.0,
                                accent,
                            );
                        });
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            draw_knob(
                                ui,
                                &self.params.gate_release_ms,
                                &setter,
                                "RELEASE",
                                46.0,
                                accent,
                            );
                            ui.add_space(12.0);
                            ui.vertical(|ui| {
                                ui.add_space(10.0);
                                let gate_gain = self.telemetry.gate_gain.load(Ordering::Relaxed);
                                let open = gate_gain > 0.5;
                                let led_col = if open {
                                    Color32::from_rgb(76, 220, 130)
                                } else {
                                    Color32::from_rgb(230, 70, 75)
                                };
                                ui.horizontal(|ui| {
                                    let (r, _) =
                                        ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
                                    ui.painter().circle_filled(r.center(), 4.5, led_col);
                                    ui.label(
                                        egui::RichText::new(if open { "OPEN" } else { "CLAMP" })
                                            .font(FontId::proportional(10.0))
                                            .strong()
                                            .color(led_col),
                                    );
                                });
                                ui.add_space(4.0);
                                let in_hold = self.telemetry.input_peak_hold.load(Ordering::Relaxed);
                                let (cal_db_txt, cal_status, cal_col) = input_cal_status(in_hold);
                                let (badge_rect, badge_resp) =
                                    ui.allocate_exact_size(vec2(82.0, 32.0), Sense::click());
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
                                    pos2(badge_rect.center().x, badge_rect.bottom() - 9.0),
                                    egui::Align2::CENTER_CENTER,
                                    cal_status,
                                    FontId::proportional(8.8),
                                    cal_col,
                                );
                                if badge_resp
                                    .on_hover_text(
                                        "Peak-hold DI level (target: -12 to -6 dBFS on hard palm-mutes).\nClick to reset peak hold.",
                                    )
                                    .clicked()
                                {
                                    self.telemetry.input_peak_hold.store(0.0, Ordering::Relaxed);
                                }
                            });
                        });
                    });

                    // --- PANEL B: PREAMP & SWITCHABLE BOOST (226 px) ---
                    section_panel(ui, "PREAMP / BOOST", 226.0, 224.0, accent, |ui| {
                        ui.horizontal(|ui| {
                            let boost_on = self.params.boost.value();
                            if pill_toggle(
                                ui,
                                "BOOST",
                                boost_on,
                                Color32::from_rgb(80, 225, 120),
                            ) {
                                self.set_param(&setter, &self.params.boost, !boost_on);
                            }
                            ui.add_space(4.0);
                            let bm = self.params.boost_mode.value();
                            for (mode, label) in [
                                (BoostModeParam::Od808, "808"),
                                (BoostModeParam::Grind33, "33"),
                                (BoostModeParam::TcPre, "TC"),
                                (BoostModeParam::RatFuzz, "RAT"),
                            ] {
                                if mini_pill(
                                    ui,
                                    label,
                                    bm == mode,
                                    Color32::from_rgb(110, 225, 150),
                                ) {
                                    self.set_param(&setter, &self.params.boost_mode, mode);
                                }
                            }
                        });

                        ui.add_space(10.0);

                        ui.horizontal(|ui| {
                            ui.add_space(6.0);
                            ui.vertical(|ui| {
                                ui.add_space(14.0);
                                draw_knob(
                                    ui,
                                    &self.params.tight_hz,
                                    &setter,
                                    "TIGHT",
                                    52.0,
                                    accent,
                                );
                            });
                            ui.add_space(20.0);
                            draw_knob(ui, &self.params.gain, &setter, "GAIN", 74.0, accent);
                        });
                    });

                    // --- PANEL C: TONE STACK, POWER AMP & PARALLEL DUAL AMP (422 px) ---
                    section_panel(ui, "TONE STACK / DUAL POWER", 422.0, 224.0, accent, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 16.0;
                            draw_knob(ui, &self.params.bass, &setter, "BASS", 52.0, accent);
                            draw_knob(ui, &self.params.mid, &setter, "MID", 52.0, accent);
                            draw_knob(ui, &self.params.treble, &setter, "TREBLE", 52.0, accent);
                            draw_knob(ui, &self.params.depth, &setter, "DEPTH", 52.0, accent);
                            draw_knob(
                                ui,
                                &self.params.presence,
                                &setter,
                                "PRESENCE",
                                52.0,
                                accent,
                            );
                        });

                        ui.add_space(8.0);

                        // Bottom sub-row: MASTER + Parallel DUAL AMP Blender
                        let dual_col = Color32::from_rgb(245, 158, 86);
                        ui.horizontal(|ui| {
                            ui.add_space(4.0);
                            draw_knob(ui, &self.params.output_db, &setter, "MASTER", 46.0, accent);
                            ui.add_space(16.0);

                            // Subtle framed Dual-Amp module
                            egui::Frame::NONE
                                .fill(Color32::from_rgb(17, 20, 26))
                                .stroke(Stroke::new(1.0, Color32::from_rgb(44, 50, 62)))
                                .corner_radius(CornerRadius::same(5))
                                .inner_margin(egui::Margin::symmetric(10, 6))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.vertical(|ui| {
                                            ui.horizontal(|ui| {
                                                let dual_on = self.params.dual_amp_enabled.value();
                                                if pill_toggle(
                                                    ui,
                                                    if dual_on { "DUAL AMP ON" } else { "DUAL AMP" },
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
                                            ui.add_space(5.0);
                                            ui.horizontal(|ui| {
                                                let dv = self.params.dual_amp_voice.value();
                                                for (v, lbl) in [
                                                    (DualVoiceParam::Grind5150, "5150"),
                                                    (DualVoiceParam::RectoModern, "RECTO"),
                                                    (DualVoiceParam::CleanClarity, "CLEAN"),
                                                    (DualVoiceParam::Valvestate8100, "8100"),
                                                ] {
                                                    if mini_pill(ui, lbl, dv == v, dual_col) {
                                                        self.set_param(
                                                            &setter,
                                                            &self.params.dual_amp_voice,
                                                            v,
                                                        );
                                                    }
                                                }
                                            });
                                        });
                                        ui.add_space(12.0);
                                        draw_knob(
                                            ui,
                                            &self.params.dual_amp_blend,
                                            &setter,
                                            "BLEND",
                                            42.0,
                                            dual_col,
                                        );
                                    });
                                });
                        });
                    });
                });

                ui.add_space(8.0);

                // === ROW 3: LOWER RACK DECK TAB BAR ===
                let fx_any_on = self.params.drop_semitones.value() != 0
                    || self.params.wah_enabled.value()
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
                        "DROP • WAH • FX",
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
                            self.load_preset_dialog(&setter);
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
                                    if ui.selectable_label(false, label).clicked() {
                                        if let Some(preset) = ObsidianPreset::factory_preset(id) {
                                            preset.apply_to_vst_params(&self.params, &setter);
                                            let cab_preset = preset.cab_preset_param();
                                            self.last_cab_preset = cab_preset;
                                            self.apply_builtin_cab(cab_preset);
                                            if let Ok(mut status) =
                                                self.telemetry.ir_status_msg.lock()
                                            {
                                                *status = format!("Factory preset: {label}");
                                            }
                                        }
                                    }
                                }
                            });
                    });
                });

                ui.add_space(6.0);

                // === ROW 4: ACTIVE LOWER RACK DECK (848 x 276 px) ===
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
                    .fill(Color32::from_rgb(13, 16, 23))
                    .stroke(Stroke::new(2.0, status_col))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(egui::Margin::symmetric(22, 16))
                    .show(ui, |ui| {
                        ui.set_min_width(420.0);
                        ui.horizontal(|ui| {
                            ui.label(
                                egui::RichText::new("CHROMATIC TUNER  •  A4 = 440 Hz")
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
                                "Pluck an open string (tracks down to Drop G / A / Low B)".to_string()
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

    /// Tab 1: Mesa Mark V 5-Band Graphic EQ | Cab IR Convolver | Chug & Room Thump
    fn ui_tab_eq_cab(&mut self, ui: &mut Ui, setter: &ParamSetter, accent: Color32) {
        let eq_col = Color32::from_rgb(244, 184, 76);

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            // --- LEFT (368 x 276): MESA MARK V 5-BAND GRAPHIC EQ ---
            section_panel(ui, "MARK V 5-BAND GRAPHIC EQ", 368.0, 276.0, eq_col, |ui| {
                ui.horizontal(|ui| {
                    let geq_on = self.params.mark_eq_enabled.value();
                    if pill_toggle(ui, if geq_on { "EQ ON" } else { "EQ OFF" }, geq_on, eq_col) {
                        self.set_param(setter, &self.params.mark_eq_enabled, !geq_on);
                    }
                    ui.add_space(6.0);
                    if mini_pill(ui, "FLAT", false, eq_col) {
                        self.set_geq_curve(setter, true, [0.0, 0.0, 0.0, 0.0, 0.0]);
                    }
                    if mini_pill(ui, "V-SCOOP", false, eq_col) {
                        self.set_geq_curve(setter, true, ObsidianPreset::mark_eq_preset_gains("v_scoop"));
                    }
                    if mini_pill(ui, "LOOMIS", false, eq_col) {
                        self.set_geq_curve(setter, true, ObsidianPreset::mark_eq_preset_gains("loomis"));
                    }
                    if mini_pill(ui, "LEAD", false, eq_col) {
                        self.set_geq_curve(setter, true, ObsidianPreset::mark_eq_preset_gains("lead"));
                    }
                });

                ui.add_space(10.0);

                // 5 iconic Mesa Mark V vertical faders
                ui.horizontal(|ui| {
                    ui.add_space(8.0);
                    ui.spacing_mut().item_spacing.x = 18.0;
                    draw_geq_fader(ui, &self.params.mark_eq_80, setter, "80 Hz", eq_col);
                    draw_geq_fader(ui, &self.params.mark_eq_240, setter, "240 Hz", eq_col);
                    draw_geq_fader(ui, &self.params.mark_eq_750, setter, "750 Hz", eq_col);
                    draw_geq_fader(ui, &self.params.mark_eq_2200, setter, "2.2 kHz", eq_col);
                    draw_geq_fader(ui, &self.params.mark_eq_6600, setter, "6.6 kHz", eq_col);
                });
            });

            // --- RIGHT STACK (472 px wide = 848 - 368 - 8; 162 + 8 + 106 = 276 px tall) ---
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                // DUAL CABINET IR CONVOLVER (472 x 162)
                section_panel(ui, "CABINET IR CONVOLVER (DUAL BLEND & PAN)", 472.0, 162.0, accent, |ui| {
                    // Row 1: Cab A
                    ui.horizontal(|ui| {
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
                            (CabPresetParam::GlassOpen, "Clean"),
                            (CabPresetParam::GreenbackVintage, "Grnbk"),
                            (CabPresetParam::AcousticDread, "Acoust"),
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
                            if ui
                                .add(
                                    egui::Button::new(
                                        egui::RichText::new("WAV A...")
                                            .font(FontId::proportional(9.5))
                                            .strong(),
                                    )
                                    .fill(Color32::from_rgb(42, 48, 62))
                                    .corner_radius(CornerRadius::same(4)),
                                )
                                .clicked()
                            {
                                self.browse_and_load_wav_ir();
                            }
                        });
                    });

                    ui.add_space(4.0);

                    // Row 2: Cab B
                    let dual_cab_on = self.params.dual_cab_enabled.value();
                    let cab_b_accent = Color32::from_rgb(112, 198, 255);
                    ui.horizontal(|ui| {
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
                            (CabPresetParam::GlassOpen, "Clean"),
                            (CabPresetParam::GreenbackVintage, "Grnbk"),
                            (CabPresetParam::AcousticDread, "Acoust"),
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
                            if ui
                                .add(
                                    egui::Button::new(
                                        egui::RichText::new("WAV B...")
                                            .font(FontId::proportional(9.5))
                                            .strong(),
                                    )
                                    .fill(Color32::from_rgb(42, 48, 62))
                                    .corner_radius(CornerRadius::same(4)),
                                )
                                .clicked()
                            {
                                self.browse_and_load_wav_ir_b(setter);
                            }
                        });
                    });

                    ui.add_space(5.0);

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
                        ui.spacing_mut().slider_width = 92.0;
                        if ui
                            .add_enabled(
                                dual_cab_on,
                                egui::Slider::new(&mut blend, 0.0..=1.0).show_value(false),
                            )
                            .changed()
                        {
                            self.set_param(setter, &self.params.cab_blend, blend);
                        }

                        ui.add_space(6.0);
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
                        if ui
                            .add_enabled(
                                dual_cab_on,
                                egui::Slider::new(&mut spread, 0.0..=1.0).show_value(false),
                            )
                            .changed()
                        {
                            self.set_param(setter, &self.params.cab_spread, spread);
                        }

                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let align_on = self.params.cab_auto_align.value();
                            if mini_pill(
                                ui,
                                "ALIGN",
                                align_on && dual_cab_on,
                                Color32::from_rgb(100, 215, 145),
                            ) {
                                self.set_param(setter, &self.params.cab_auto_align, !align_on);
                                self.last_cab_auto_align = !align_on;
                                self.ir_bridge.realign_b(!align_on);
                            }
                        });
                    });

                    ui.add_space(5.0);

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

                    egui::Frame::NONE
                        .fill(Color32::from_rgb(12, 14, 18))
                        .stroke(Stroke::new(1.0, Color32::from_rgb(42, 47, 58)))
                        .corner_radius(CornerRadius::same(4))
                        .inner_margin(egui::Margin::symmetric(8, 5))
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
                            });
                        });
                });

                // CHUG CONTROL & ROOM THUMP / MIX CUT (472 x 106)
                section_panel(ui, "CHUG CONTROL & LOW-END (170 Hz)", 472.0, 106.0, accent, |ui| {
                    ui.horizontal(|ui| {
                        draw_knob(ui, &self.params.chug_tamer, setter, "TAMER", 48.0, accent);
                        ui.add_space(16.0);
                        ui.vertical(|ui| {
                            ui.add_space(4.0);
                            let gr_db = self.telemetry.chug_gr_db.load(Ordering::Relaxed);
                            ui.label(
                                egui::RichText::new(format!("PALM-MUTE GR: -{gr_db:.1} dB"))
                                    .font(FontId::proportional(10.0))
                                    .strong()
                                    .color(accent),
                            );
                            ui.add_space(4.0);
                            let (rect, _) =
                                ui.allocate_exact_size(vec2(170.0, 9.0), Sense::hover());
                            ui.painter()
                                .rect_filled(rect, 2.0, Color32::from_rgb(12, 14, 18));
                            let frac = (gr_db / 8.5).clamp(0.0, 1.0);
                            if frac > 0.01 {
                                let fill = Rect::from_min_size(
                                    rect.min,
                                    vec2(rect.width() * frac, rect.height()),
                                );
                                ui.painter().rect_filled(fill, 2.0, accent);
                            }
                            ui.add_space(6.0);
                            ui.label(
                                egui::RichText::new("Dynamic Sneap C4 170 Hz clamp")
                                    .font(FontId::proportional(9.5))
                                    .color(Color32::from_rgb(128, 136, 152)),
                            );
                        });
                        ui.add_space(18.0);
                        ui.vertical(|ui| {
                            ui.add_space(6.0);
                            let thump_on = self.params.room_thump.value();
                            if pill_toggle(
                                ui,
                                if thump_on { "ROOM THUMP" } else { "MIX CUT" },
                                thump_on,
                                Color32::from_rgb(245, 145, 72),
                            ) {
                                self.set_param(setter, &self.params.room_thump, !thump_on);
                            }
                            ui.add_space(6.0);
                            ui.label(
                                egui::RichText::new(if thump_on {
                                    "Live 4x12 chest\n48 Hz low-B body"
                                } else {
                                    "Studio mix curve\n78 Hz bass HPF"
                                })
                                .font(FontId::proportional(9.5))
                                .color(Color32::from_rgb(130, 138, 154)),
                            );
                        });
                    });
                });
            });
        });
    }

    /// Tab 2: Pre-Amp Stompboxes (Drop-Tune + Auto-Engage Wah) & Post-Cab Stereo FX Rack
    fn ui_tab_pedals_fx(&mut self, ui: &mut Ui, setter: &ParamSetter, _accent: Color32) {
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 8.0;

            // --- TOP ROW: PRE-AMP STOMPBOXES (360 + 8 + 480 = 848 px exact, 134 px tall) ---
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let drop_col = Color32::from_rgb(225, 108, 255);
                section_panel(ui, "DROP-TUNE PITCH (PRE-AMP)", 360.0, 134.0, drop_col, |ui| {
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.add_space(4.0);
                            let semi = self.params.drop_semitones.value();
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                for (val, lbl) in [(0, "OFF"), (-1, "-1"), (-2, "-2"), (-5, "-5"), (-12, "-12")] {
                                    if mini_pill(ui, lbl, semi == val, drop_col) {
                                        self.set_param(setter, &self.params.drop_semitones, val);
                                    }
                                }
                            });
                            ui.add_space(8.0);
                            ui.label(
                                egui::RichText::new("Zero-latency bypass at OFF\nLower MIX for octave blend")
                                    .font(FontId::proportional(9.5))
                                    .color(Color32::from_rgb(128, 136, 152)),
                            );
                        });
                        ui.add_space(10.0);
                        draw_knob(ui, &self.params.drop_semitones, setter, "SHIFT", 44.0, drop_col);
                        ui.add_space(6.0);
                        draw_knob(ui, &self.params.drop_mix, setter, "MIX", 44.0, drop_col);
                    });
                });

                let wah_col = Color32::from_rgb(255, 198, 72);
                section_panel(ui, "INDUCTOR WAH (PRE-AMP • AUTO-ENGAGE)", 480.0, 134.0, wah_col, |ui| {
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.add_space(4.0);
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
                            ui.add_space(8.0);
                            let active = self.telemetry.wah_active.load(Ordering::Relaxed);
                            ui.horizontal(|ui| {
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
                            ui.label(
                                egui::RichText::new("MIDI CC 4 / CC 11 expression")
                                    .font(FontId::proportional(9.2))
                                    .color(Color32::from_rgb(124, 132, 148)),
                            );
                        });
                        ui.add_space(26.0);
                        draw_knob(ui, &self.params.wah_pos, setter, "PEDAL", 50.0, wah_col);
                        ui.add_space(16.0);
                        draw_knob(ui, &self.params.wah_q, setter, "Q PEAK", 46.0, wah_col);
                    });
                });
            });

            // --- BOTTOM ROW: STEREO POST-FX RACK (118 + 8 + 196 + 8 + 252 + 8 + 258 = 848 px exact) ---
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                // 1. LIVE DOUBLER (118 px)
                let dbl_col = Color32::from_rgb(176, 120, 255);
                let dbl_on = self.params.doubler_enabled.value();
                if fx_panel_with_toggle(ui, "DOUBLER", 118.0, 134.0, dbl_on, dbl_col, |ui| {
                    ui.horizontal(|ui| {
                        ui.add_space(18.0);
                        draw_knob(
                            ui,
                            &self.params.doubler_spread_ms,
                            setter,
                            "SPREAD",
                            44.0,
                            dbl_col,
                        );
                    });
                }) {
                    self.set_param(setter, &self.params.doubler_enabled, !dbl_on);
                }

                // 2. ANALOG BBD CHORUS (196 px)
                let ch_col = Color32::from_rgb(72, 224, 185);
                let ch_on = self.params.chorus_enabled.value();
                if fx_panel_with_toggle(ui, "ANALOG CHORUS", 196.0, 134.0, ch_on, ch_col, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        draw_knob(ui, &self.params.chorus_rate_hz, setter, "RATE", 44.0, ch_col);
                        draw_knob(ui, &self.params.chorus_depth, setter, "DEPTH", 44.0, ch_col);
                        draw_knob(ui, &self.params.chorus_mix, setter, "MIX", 44.0, ch_col);
                    });
                }) {
                    self.set_param(setter, &self.params.chorus_enabled, !ch_on);
                }

                // 3. DUCKING STEREO DELAY w/ TRAILS + DAW BPM SYNC (252 px)
                let dly_col = Color32::from_rgb(86, 196, 232);
                let dly_on = self.params.delay_enabled.value();
                let dly_sync = self.params.delay_sync.value();
                let host_bpm = self.telemetry.host_bpm.load(Ordering::Relaxed);
                let dly_title = if dly_sync == DelaySyncParam::Free {
                    "DELAY (TRAILS)".to_string()
                } else {
                    format!("DELAY • {:.0} BPM", host_bpm)
                };
                if fx_panel_with_toggle(ui, &dly_title, 252.0, 134.0, dly_on, dly_col, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 3.0;
                        for (sync_v, lbl) in [
                            (DelaySyncParam::Free, "FREE"),
                            (DelaySyncParam::Quarter, "1/4"),
                            (DelaySyncParam::DottedEighth, "1/8D"),
                            (DelaySyncParam::Eighth, "1/8"),
                            (DelaySyncParam::QuarterTriplet, "1/4T"),
                        ] {
                            if mini_pill(ui, lbl, dly_sync == sync_v, dly_col) {
                                self.set_param(setter, &self.params.delay_sync, sync_v);
                            }
                        }
                    });
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        draw_knob(ui, &self.params.delay_time_ms, setter, "TIME", 38.0, dly_col);
                        draw_knob(ui, &self.params.delay_feedback, setter, "FDBK", 38.0, dly_col);
                        draw_knob(ui, &self.params.delay_mix, setter, "MIX", 38.0, dly_col);
                        draw_knob(ui, &self.params.delay_duck, setter, "DUCK", 38.0, dly_col);
                    });
                }) {
                    self.set_param(setter, &self.params.delay_enabled, !dly_on);
                }

                // 4. DATTORRO STUDIO + SHIMMER REVERB w/ TRAILS (258 px)
                let rev_col = Color32::from_rgb(138, 168, 255);
                let rev_on = self.params.reverb_enabled.value();
                if fx_panel_with_toggle(ui, "REVERB + SHIMMER", 258.0, 134.0, rev_on, rev_col, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        draw_knob(ui, &self.params.reverb_decay, setter, "DECAY", 44.0, rev_col);
                        draw_knob(ui, &self.params.reverb_tone_hz, setter, "TONE", 44.0, rev_col);
                        draw_knob(ui, &self.params.reverb_shimmer, setter, "SHIM", 44.0, Color32::from_rgb(186, 146, 255));
                        draw_knob(ui, &self.params.reverb_mix, setter, "MIX", 44.0, rev_col);
                    });
                }) {
                    self.set_param(setter, &self.params.reverb_enabled, !rev_on);
                }
            });
        });
    }

    /// Tab 3: Diatonic Harmonizer (472 px) + Right Stack: Analog Phaser (368x134) & Optical/Chop Tremolo (368x134) = 848x276 exact
    fn ui_tab_harm_phaser(&mut self, ui: &mut Ui, setter: &ParamSetter) {
        let harm_col = Color32::from_rgb(245, 118, 178);
        let ph_col = Color32::from_rgb(255, 148, 66);
        let tr_col = Color32::from_rgb(92, 232, 168);

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;

            // --- LEFT (472 x 276): INTELLIGENT DIATONIC HARMONIZER ---
            section_panel(
                ui,
                "DIATONIC HARMONIZER (CLEAN-DI TRACKED • POST-CAB)",
                472.0,
                276.0,
                harm_col,
                |ui| {
                    let h_on = self.params.harm_enabled.value();
                    let det_midi = self.telemetry.harm_detected_midi.load(Ordering::Relaxed);
                    let det_st = self.telemetry.harm_shift_st.load(Ordering::Relaxed);

                    ui.horizontal(|ui| {
                        if pill_toggle(
                            ui,
                            if h_on { "HARMONY ON" } else { "HARMONY OFF" },
                            h_on,
                            harm_col,
                        ) {
                            self.set_param(setter, &self.params.harm_enabled, !h_on);
                        }
                        ui.add_space(8.0);

                        let track_txt = if !h_on {
                            "Bypassed (MIDI CC 28)".to_string()
                        } else if det_midi >= 0 {
                            let root_name = midi_note_name(det_midi);
                            let dst_name = midi_note_name(det_midi + det_st.round() as i32);
                            format!("TRACK: {root_name}  →  {det_st:+.0} st ({dst_name})")
                        } else {
                            "Listening on clean DI...".to_string()
                        };
                        ui.label(
                            egui::RichText::new(track_txt)
                                .font(FontId::proportional(10.0))
                                .strong()
                                .color(if h_on && det_midi >= 0 {
                                    harm_col
                                } else {
                                    Color32::from_rgb(132, 140, 158)
                                }),
                        );
                    });

                    ui.add_space(10.0);

                    // 12-Key selector row
                    ui.label(
                        egui::RichText::new("KEY (TONIC)")
                            .font(FontId::proportional(9.0))
                            .strong()
                            .color(Color32::from_rgb(138, 146, 164)),
                    );
                    ui.add_space(3.0);
                    let cur_key = self.params.harm_key.value();
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 3.0;
                        for (idx, &kname) in KEY_NAMES.iter().enumerate() {
                            if mini_pill(ui, kname, cur_key == idx as i32, harm_col) {
                                self.set_param(setter, &self.params.harm_key, idx as i32);
                            }
                        }
                    });

                    ui.add_space(10.0);

                    // Scale + Interval + Mix row
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.label(
                                egui::RichText::new("SCALE")
                                    .font(FontId::proportional(9.0))
                                    .strong()
                                    .color(Color32::from_rgb(138, 146, 164)),
                            );
                            ui.add_space(3.0);
                            let cur_scale = self.params.harm_scale.value();
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 3.0;
                                for (sc, lbl) in [
                                    (HarmScaleParam::NaturalMinor, "Nat Min"),
                                    (HarmScaleParam::HarmonicMinor, "Harm Min"),
                                    (HarmScaleParam::Phrygian, "Phrygian"),
                                    (HarmScaleParam::PhrygianDom, "Phryg Dom"),
                                    (HarmScaleParam::Dorian, "Dorian"),
                                    (HarmScaleParam::Major, "Major"),
                                ] {
                                    if mini_pill(ui, lbl, cur_scale == sc, harm_col) {
                                        self.set_param(setter, &self.params.harm_scale, sc);
                                    }
                                }
                            });

                            ui.add_space(10.0);

                            ui.label(
                                egui::RichText::new("HARMONY INTERVAL")
                                    .font(FontId::proportional(9.0))
                                    .strong()
                                    .color(Color32::from_rgb(138, 146, 164)),
                            );
                            ui.add_space(3.0);
                            let cur_int = self.params.harm_interval.value();
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 3.0;
                                for (iv, lbl) in [
                                    (HarmIntervalParam::OctDown, "-Oct"),
                                    (HarmIntervalParam::FifthDown, "-5th"),
                                    (HarmIntervalParam::ThirdDown, "-3rd"),
                                    (HarmIntervalParam::ThirdUp, "+3rd"),
                                    (HarmIntervalParam::FifthUp, "+5th"),
                                    (HarmIntervalParam::SixthUp, "+6th"),
                                    (HarmIntervalParam::OctUp, "+Oct"),
                                ] {
                                    if mini_pill(ui, lbl, cur_int == iv, harm_col) {
                                        self.set_param(setter, &self.params.harm_interval, iv);
                                    }
                                }
                            });

                            ui.add_space(10.0);
                            ui.label(
                                egui::RichText::new(
                                    "Tracks clean DI pitch, shifts post-cab tone for zero-mud twin-guitar harmonies.",
                                )
                                .font(FontId::proportional(8.8))
                                .color(Color32::from_rgb(118, 126, 144)),
                            );
                        });

                        ui.add_space(12.0);
                        ui.vertical(|ui| {
                            ui.add_space(12.0);
                            draw_knob(ui, &self.params.harm_mix, setter, "MIX", 54.0, harm_col);
                        });
                    });
                },
            );

            // --- RIGHT STACK (368 px wide; 134 + 8 + 134 = 276 px tall exact) ---
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 8.0;

                // TOP RIGHT: 4-STAGE ANALOG PHASER (368 x 134)
                let ph_on = self.params.phaser_enabled.value();
                if fx_panel_with_toggle(ui, "ANALOG PHASER (CC 29)", 368.0, 134.0, ph_on, ph_col, |ui| {
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 4.0;
                            if mini_pill(ui, "SCRIPT", false, ph_col) {
                                self.set_param(setter, &self.params.phaser_enabled, true);
                                self.set_param(setter, &self.params.phaser_rate_hz, 0.42);
                                self.set_param(setter, &self.params.phaser_depth, 0.65);
                                self.set_param(setter, &self.params.phaser_feedback, 0.35);
                                self.set_param(setter, &self.params.phaser_mix, 0.50);
                            }
                            if mini_pill(ui, "JET", false, ph_col) {
                                self.set_param(setter, &self.params.phaser_enabled, true);
                                self.set_param(setter, &self.params.phaser_rate_hz, 0.28);
                                self.set_param(setter, &self.params.phaser_depth, 0.88);
                                self.set_param(setter, &self.params.phaser_feedback, 0.72);
                                self.set_param(setter, &self.params.phaser_mix, 0.60);
                            }
                            if mini_pill(ui, "CLEAN", false, ph_col) {
                                self.set_param(setter, &self.params.phaser_enabled, true);
                                self.set_param(setter, &self.params.phaser_rate_hz, 0.22);
                                self.set_param(setter, &self.params.phaser_depth, 0.55);
                                self.set_param(setter, &self.params.phaser_feedback, 0.25);
                                self.set_param(setter, &self.params.phaser_mix, 0.40);
                            }
                        });
                        ui.add_space(10.0);
                        ui.spacing_mut().item_spacing.x = 10.0;
                        draw_knob(ui, &self.params.phaser_rate_hz, setter, "RATE", 44.0, ph_col);
                        draw_knob(ui, &self.params.phaser_depth, setter, "DEPTH", 44.0, ph_col);
                        draw_knob(ui, &self.params.phaser_feedback, setter, "RESON", 44.0, ph_col);
                        draw_knob(ui, &self.params.phaser_mix, setter, "MIX", 44.0, ph_col);
                    });
                }) {
                    self.set_param(setter, &self.params.phaser_enabled, !ph_on);
                }

                // BOTTOM RIGHT: OPTICAL & STEREO PAN TREMOLO (368 x 134)
                let tr_on = self.params.trem_enabled.value();
                if fx_panel_with_toggle(ui, "OPTICAL / STEREO TREMOLO (CC 30)", 368.0, 134.0, tr_on, tr_col, |ui| {
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 4.0;
                            if mini_pill(ui, "OPTICAL", false, tr_col) {
                                self.set_param(setter, &self.params.trem_enabled, true);
                                self.set_param(setter, &self.params.trem_rate_hz, 3.8);
                                self.set_param(setter, &self.params.trem_depth, 0.65);
                                self.set_param(setter, &self.params.trem_stereo, 0.0);
                            }
                            if mini_pill(ui, "AUTO-PAN", false, tr_col) {
                                self.set_param(setter, &self.params.trem_enabled, true);
                                self.set_param(setter, &self.params.trem_rate_hz, 2.4);
                                self.set_param(setter, &self.params.trem_depth, 0.82);
                                self.set_param(setter, &self.params.trem_stereo, 1.0);
                            }
                            ui.label(
                                egui::RichText::new("Mono → L/R Pan")
                                    .font(FontId::proportional(8.5))
                                    .color(Color32::from_rgb(122, 130, 148)),
                            );
                        });
                        ui.add_space(16.0);
                        ui.spacing_mut().item_spacing.x = 18.0;
                        draw_knob(ui, &self.params.trem_rate_hz, setter, "RATE", 44.0, tr_col);
                        draw_knob(ui, &self.params.trem_depth, setter, "DEPTH", 44.0, tr_col);
                        draw_knob(ui, &self.params.trem_stereo, setter, "STEREO", 44.0, tr_col);
                    });
                }) {
                    self.set_param(setter, &self.params.trem_enabled, !tr_on);
                }
            });
        });
    }
}

/// Framed gunmetal section panel.
fn section_panel(
    ui: &mut Ui,
    title: &str,
    width: f32,
    height: f32,
    accent: Color32,
    add_contents: impl FnOnce(&mut Ui),
) {
    egui::Frame::NONE
        .fill(Color32::from_rgb(23, 26, 33))
        .stroke(Stroke::new(1.0, Color32::from_rgb(44, 50, 62)))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_min_size(vec2(width - 24.0, height - 20.0));
            ui.set_max_size(vec2(width - 24.0, height - 20.0));
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    let (dot_rect, _) = ui.allocate_exact_size(vec2(5.0, 11.0), Sense::hover());
                    ui.painter().rect_filled(dot_rect, 1.5, accent);
                    ui.label(
                        egui::RichText::new(title)
                            .font(FontId::proportional(10.0))
                            .strong()
                            .color(Color32::from_rgb(172, 180, 198)),
                    );
                });
                ui.add_space(6.0);
                add_contents(ui);
            });
        });
}

/// Compact FX rack module with an illuminated ON/OFF pill right in its header bar.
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
        Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 110)
    } else {
        Color32::from_rgb(44, 50, 62)
    };
    egui::Frame::NONE
        .fill(Color32::from_rgb(23, 26, 33))
        .stroke(Stroke::new(1.0, border_col))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(10, 9))
        .show(ui, |ui| {
            ui.set_min_size(vec2(width - 20.0, height - 18.0));
            ui.set_max_size(vec2(width - 20.0, height - 18.0));
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    let (dot_rect, _) = ui.allocate_exact_size(vec2(5.0, 11.0), Sense::hover());
                    ui.painter().rect_filled(
                        dot_rect,
                        1.5,
                        if active {
                            accent
                        } else {
                            Color32::from_rgb(70, 76, 90)
                        },
                    );
                    ui.label(
                        egui::RichText::new(title)
                            .font(FontId::proportional(9.5))
                            .strong()
                            .color(Color32::from_rgb(172, 180, 198)),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if mini_pill(ui, if active { "ON" } else { "OFF" }, active, accent) {
                            toggled = true;
                        }
                    });
                });
                ui.add_space(10.0);
                add_contents(ui);
            });
        });
    toggled
}

/// Rack tab selector button with live activity LED.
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
        Color32::from_rgb(31, 36, 46)
    } else if response.hovered() {
        Color32::from_rgb(24, 28, 36)
    } else {
        Color32::from_rgb(18, 21, 27)
    };
    let border = if selected {
        Stroke::new(1.3, accent)
    } else {
        Stroke::new(1.0, Color32::from_rgb(44, 50, 62))
    };
    ui.painter()
        .rect(rect, CornerRadius::same(4), bg, border, StrokeKind::Inside);

    if has_active {
        ui.painter()
            .circle_filled(pos2(rect.left() + 12.0, rect.center().y), 3.0, accent);
    }

    ui.painter().text(
        pos2(rect.center().x + 4.0, rect.center().y),
        egui::Align2::CENTER_CENTER,
        label,
        FontId::proportional(10.0),
        if selected {
            Color32::WHITE
        } else {
            Color32::from_rgb(148, 156, 174)
        },
    );
    response.clicked()
}

/// Authentic Mesa Boogie Mark V vertical graphic EQ fader (`-12 dB .. +12 dB`).
fn draw_geq_fader(
    ui: &mut Ui,
    param: &FloatParam,
    setter: &ParamSetter,
    label: &str,
    accent: Color32,
) {
    ui.vertical(|ui| {
        ui.set_width(50.0);
        let track_h = 152.0;
        let track_w = 24.0;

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

            // Recessed fader slot
            let slot = Rect::from_min_max(pos2(cx - 3.0, top), pos2(cx + 3.0, bot));
            painter.rect_filled(slot, 2.0, Color32::from_rgb(10, 12, 16));

            // Center 0 dB tick marks
            painter.line_segment(
                [pos2(cx - 10.0, mid_y), pos2(cx - 4.0, mid_y)],
                Stroke::new(1.0, Color32::from_rgb(78, 86, 102)),
            );
            painter.line_segment(
                [pos2(cx + 4.0, mid_y), pos2(cx + 10.0, mid_y)],
                Stroke::new(1.0, Color32::from_rgb(78, 86, 102)),
            );

            let norm = param.modulated_normalized_value();
            let thumb_y = bot - norm * (bot - top);

            // Glowing fill from 0 dB center to fader position
            let fill_min = thumb_y.min(mid_y);
            let fill_max = thumb_y.max(mid_y);
            if (fill_max - fill_min) > 1.0 {
                let fill = Rect::from_min_max(pos2(cx - 2.5, fill_min), pos2(cx + 2.5, fill_max));
                painter.rect_filled(fill, 1.5, accent);
            }

            // Machined Mesa fader cap
            let cap = Rect::from_center_size(pos2(cx, thumb_y), vec2(20.0, 12.0));
            let cap_col = if response.dragged() || response.hovered() {
                Color32::from_rgb(64, 70, 84)
            } else {
                Color32::from_rgb(44, 49, 60)
            };
            painter.rect(
                cap,
                CornerRadius::same(2),
                cap_col,
                Stroke::new(1.0, Color32::from_rgb(95, 104, 122)),
                StrokeKind::Inside,
            );
            painter.line_segment(
                [pos2(cap.left() + 3.0, thumb_y), pos2(cap.right() - 3.0, thumb_y)],
                Stroke::new(1.8, Color32::from_rgb(245, 248, 255)),
            );

            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(label)
                    .font(FontId::proportional(9.5))
                    .strong()
                    .color(Color32::from_rgb(176, 184, 202)),
            );
            ui.label(
                egui::RichText::new(param.to_string())
                    .font(FontId::proportional(9.0))
                    .color(Color32::from_rgb(122, 130, 146)),
            );
        });
    });
}

/// Glowing channel selector footswitch.
fn channel_switch(ui: &mut Ui, label: &str, active: bool, color: Color32) -> bool {
    let desired = vec2(65.0, 28.0);
    let (rect, response) = ui.allocate_exact_size(desired, Sense::click());
    let bg = if active {
        Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 38)
    } else if response.hovered() {
        Color32::from_rgb(34, 39, 48)
    } else {
        Color32::from_rgb(24, 27, 34)
    };
    let border = if active {
        Stroke::new(1.5, color)
    } else {
        Stroke::new(1.0, Color32::from_rgb(52, 58, 70))
    };

    ui.painter()
        .rect(rect, CornerRadius::same(4), bg, border, StrokeKind::Inside);

    let led_center = pos2(rect.left() + 12.0, rect.center().y);
    ui.painter().circle_filled(
        led_center,
        3.2,
        if active {
            color
        } else {
            Color32::from_rgb(55, 60, 72)
        },
    );

    ui.painter().text(
        pos2(rect.center().x + 6.0, rect.center().y),
        egui::Align2::CENTER_CENTER,
        label,
        FontId::proportional(11.0),
        if active {
            Color32::WHITE
        } else {
            Color32::from_rgb(160, 168, 184)
        },
    );

    response.clicked()
}

/// Compact pill toggle button (custom-painted so hover never shifts or expands layout).
fn pill_toggle(ui: &mut Ui, label: &str, active: bool, color: Color32) -> bool {
    let font = FontId::proportional(10.0);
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
        Color32::from_rgb(44, 50, 64)
    } else {
        Color32::from_rgb(32, 36, 46)
    };
    let border_col = if active {
        color
    } else if hovered {
        Color32::from_rgb(92, 102, 124)
    } else {
        Color32::from_rgb(54, 60, 74)
    };
    let text_col = if active {
        Color32::from_rgb(15, 18, 22)
    } else {
        Color32::from_rgb(185, 192, 208)
    };

    ui.painter().rect(
        rect,
        CornerRadius::same(4),
        bg,
        Stroke::new(1.0, border_col),
        StrokeKind::Inside,
    );
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        label,
        FontId::proportional(10.0),
        text_col,
    );
    response.clicked()
}

/// Ultra-compact mini selector pill (custom-painted with zero hover expansion/jump).
fn mini_pill(ui: &mut Ui, label: &str, active: bool, color: Color32) -> bool {
    let font = FontId::proportional(9.2);
    let galley = ui.painter().layout_no_wrap(label.to_string(), font, Color32::WHITE);
    let desired = vec2((galley.size().x + 10.0).max(26.0), 18.0);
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
        Color32::from_rgb(40, 46, 58)
    } else {
        Color32::from_rgb(28, 32, 41)
    };
    let border_col = if active {
        color
    } else if hovered {
        Color32::from_rgb(88, 98, 120)
    } else {
        Color32::from_rgb(50, 56, 70)
    };
    let text_col = if active {
        Color32::from_rgb(15, 18, 22)
    } else {
        Color32::from_rgb(175, 184, 200)
    };

    ui.painter().rect(
        rect,
        CornerRadius::same(3),
        bg,
        Stroke::new(1.0, border_col),
        StrokeKind::Inside,
    );
    ui.painter().text(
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
            Color32::from_rgb(124, 132, 148),
        );
    }
    let db = 20.0 * hold_linear.max(1e-5).log10();
    let db_str = format!("PK {db:+.1} dB");
    if db >= -1.0 {
        (db_str, "CLIP! -GAIN", Color32::from_rgb(255, 72, 72))
    } else if db > -6.0 {
        (db_str, "HOT  (-TRIM)", Color32::from_rgb(251, 146, 60))
    } else if db >= -12.0 {
        (db_str, "SWEET SPOT", Color32::from_rgb(76, 220, 130))
    } else if db >= -18.0 {
        (db_str, "SOFT (+GAIN)", Color32::from_rgb(251, 191, 36))
    } else {
        (db_str, "LOW  (+GAIN)", Color32::from_rgb(96, 165, 250))
    }
}

/// Calibrated input level meter with highlighted `-12..-6 dBFS` sweet-spot zone & peak-hold tick.
/// Returns `true` if clicked to reset peak-hold.
fn draw_input_cal_meter(ui: &mut Ui, peak_linear: f32, hold_linear: f32) -> bool {
    let db = 20.0 * peak_linear.max(1e-5).log10();
    let hold_db = 20.0 * hold_linear.max(1e-5).log10();
    let norm = ((db + 48.0) / 48.0).clamp(0.0, 1.0);
    let hold_norm = ((hold_db + 48.0) / 48.0).clamp(0.0, 1.0);
    let (_, _, zone_col) = input_cal_status(hold_linear.max(peak_linear));

    let mut reset_clicked = false;
    ui.allocate_ui_with_layout(vec2(78.0, 26.0), Layout::top_down(Align::LEFT), |ui| {
        ui.spacing_mut().item_spacing.y = 3.0;
        let lbl = if hold_linear >= 0.0056 {
            format!("IN {hold_db:.0}dB")
        } else {
            "IN (-12..-6)".to_string()
        };
        ui.label(
            egui::RichText::new(lbl)
                .font(FontId::proportional(9.2))
                .strong()
                .color(if hold_linear >= 0.0056 {
                    zone_col
                } else {
                    Color32::from_rgb(148, 156, 174)
                }),
        );
        let (rect, resp) = ui.allocate_exact_size(vec2(76.0, 8.0), Sense::click());
        if resp
            .on_hover_text("Input DI Meter — green zone is -12 to -6 dBFS. Click to reset peak hold.")
            .clicked()
        {
            reset_clicked = true;
        }
        ui.painter()
            .rect_filled(rect, 2.0, Color32::from_rgb(11, 13, 17));

        // Subtle green target window (-12 dB = 75%, -6 dB = 87.5% on -48..0 scale)
        let z0 = rect.left() + rect.width() * 0.75;
        let z1 = rect.left() + rect.width() * 0.875;
        let zone_rect = Rect::from_min_max(pos2(z0, rect.top()), pos2(z1, rect.bottom()));
        ui.painter().rect_filled(
            zone_rect,
            0.0,
            Color32::from_rgba_unmultiplied(76, 220, 130, 48),
        );

        if norm > 0.01 {
            let fill = Rect::from_min_size(rect.min, vec2(rect.width() * norm, rect.height()));
            ui.painter().rect_filled(fill, 2.0, zone_col);
        }

        // Peak-hold tick needle
        if hold_linear >= 0.0056 {
            let hx = rect.left() + rect.width() * hold_norm;
            ui.painter().line_segment(
                [pos2(hx, rect.top()), pos2(hx, rect.bottom())],
                Stroke::new(1.8, Color32::WHITE),
            );
        }

        // Top/bottom bracket ticks marking -12 dB and -6 dB
        for x in [z0, z1] {
            ui.painter().line_segment(
                [pos2(x, rect.top()), pos2(x, rect.bottom())],
                Stroke::new(1.0, Color32::from_rgba_unmultiplied(120, 240, 165, 130)),
            );
        }
    });
    reset_clicked
}

/// Compact peak level meter bar.
fn draw_level_meter(ui: &mut Ui, label: &str, peak_linear: f32, color: Color32) {
    let db = 20.0 * peak_linear.max(1e-5).log10();
    let norm = ((db + 48.0) / 48.0).clamp(0.0, 1.0);
    let meter_col = if db > -0.5 {
        Color32::from_rgb(255, 70, 70)
    } else {
        color
    };

    ui.allocate_ui_with_layout(vec2(70.0, 26.0), Layout::top_down(Align::LEFT), |ui| {
        ui.spacing_mut().item_spacing.y = 3.0;
        ui.label(
            egui::RichText::new(label)
                .font(FontId::proportional(9.5))
                .strong()
                .color(Color32::from_rgb(148, 156, 174)),
        );
        let (rect, _) = ui.allocate_exact_size(vec2(68.0, 8.0), Sense::hover());
        ui.painter()
            .rect_filled(rect, 2.0, Color32::from_rgb(11, 13, 17));
        if norm > 0.01 {
            let fill = Rect::from_min_size(rect.min, vec2(rect.width() * norm, rect.height()));
            ui.painter().rect_filled(fill, 2.0, meter_col);
        }
    });
}

/// Custom machined rotary amplifier knob bound to a `nice-plug` parameter.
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
        let (rect, response) =
            ui.allocate_exact_size(Vec2::splat(diameter), Sense::click_and_drag());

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
        let radius = diameter * 0.42;
        let norm = param.modulated_normalized_value();

        let start_angle = 1.25 * PI;
        let sweep = -1.5 * PI;
        let current_angle = start_angle + sweep * norm;

        paint_arc(
            painter,
            center,
            radius + 4.0,
            start_angle,
            start_angle + sweep,
            Stroke::new(3.0, Color32::from_rgb(38, 43, 54)),
        );
        if norm > 0.005 {
            paint_arc(
                painter,
                center,
                radius + 4.0,
                start_angle,
                current_angle,
                Stroke::new(3.0, accent),
            );
        }

        let body_col = if response.dragged() || response.hovered() {
            Color32::from_rgb(42, 46, 56)
        } else {
            Color32::from_rgb(32, 36, 44)
        };
        painter.circle_filled(center, radius, body_col);
        painter.circle_stroke(
            center,
            radius,
            Stroke::new(1.2, Color32::from_rgb(66, 73, 88)),
        );

        let dir = vec2(current_angle.cos(), -current_angle.sin());
        let p0 = center + dir * (radius * 0.25);
        let p1 = center + dir * (radius * 0.86);
        painter.line_segment([p0, p1], Stroke::new(2.2, Color32::from_rgb(245, 248, 255)));

        ui.vertical_centered(|ui| {
            ui.label(
                egui::RichText::new(label)
                    .font(FontId::proportional(9.5))
                    .strong()
                    .color(Color32::from_rgb(168, 176, 194)),
            );
            ui.label(
                egui::RichText::new(param.to_string())
                    .font(FontId::proportional(9.0))
                    .color(Color32::from_rgb(122, 130, 146)),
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
