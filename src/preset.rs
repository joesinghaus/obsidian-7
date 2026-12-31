//! Shared portable `.json` preset format for **Obsidian-7** (VST3, CLAP, and `obsidian-rack` PWA).
//!
//! Uses identical field names and parameter scales as `RackParams` with `#[serde(default)]`,
//! so a `.json` saved from Ableton Live (VST3/CLAP) imports directly into the Raspberry Pi 5
//! rack PWA—and a `.json` exported from the live rack loads bit-for-bit back into Ableton!

use crate::dsp::amp::{AmpChannel, BoostMode, DualAmpVoice};
use crate::dsp::cab::BuiltinCab;
use crate::dsp::chorus::ChorusMode;
use crate::dsp::delay::DelaySubdivision;
use crate::dsp::harmonizer::{HarmInterval, HarmScale};
use crate::dsp::reverb::ReverbMode;
use crate::dsp::tremolo::TremMode;
#[cfg(feature = "plugin")]
use crate::params::{
    BoostModeParam, CabPresetParam, ChannelParam, ChorusModeParam, DelaySyncParam, DualVoiceParam,
    HarmIntervalParam, HarmScaleParam, ObsidianParams, ReverbModeParam, TremModeParam,
};
#[cfg(feature = "plugin")]
use nice_plug::prelude::*;
use serde::{Deserialize, Serialize};

/// Canonical per-channel settings remembered independently for each of the 5 amp channels
/// (`acoustic`, `clean`, `crunch`, `rhythm`, `lead`): everything on the **AMP** and
/// **EQ & CAB** tabs except rig-level hardware switches (`input_db`, `output_db`,
/// `oversample_4x`, `cab_enabled`, `room_thump`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChannelStrip {
    // Gate (AMP tab)
    pub gate_thresh_db: f32,
    pub gate_release_ms: f32,

    // Pre-Amp Parallel Compressor (AMP tab)
    pub comp_enabled: bool,
    pub comp_amount: f32,
    pub comp_mix: f32,

    // Preamp & Switchable Boost (AMP tab)
    pub boost: bool,
    pub boost_mode: String,
    pub tight_hz: f32,
    pub gain: f32,

    // Parallel Dual Amp (AMP tab)
    pub dual_amp_enabled: bool,
    pub dual_amp_voice: String,
    pub dual_amp_blend: f32,

    // Tone Stack & Power Amp (AMP tab)
    pub bass: f32,
    pub mid: f32,
    pub treble: f32,
    pub depth: f32,
    pub presence: f32,

    // Mesa Mark V 5-Band Graphic EQ (EQ & CAB tab)
    pub mark_eq_enabled: bool,
    pub mark_eq_80: f32,
    pub mark_eq_240: f32,
    pub mark_eq_750: f32,
    pub mark_eq_2200: f32,
    pub mark_eq_6600: f32,

    // Cabinet A + B / Dual-Cab (EQ & CAB tab)
    pub builtin_cab: String,
    pub active_ir_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_ir_path: Option<String>,
    pub dual_cab_enabled: bool,
    pub builtin_cab_b: String,
    pub active_ir_b_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_ir_b_path: Option<String>,
    pub cab_blend: f32,
    pub cab_spread: f32,
    pub cab_auto_align: bool,

    // Chug Control (EQ & CAB tab)
    pub chug_tamer: f32,
}

impl Default for ChannelStrip {
    fn default() -> Self {
        Self {
            gate_thresh_db: -62.0,
            gate_release_ms: 65.0,
            comp_enabled: false,
            comp_amount: 0.45,
            comp_mix: 0.70,
            boost: true,
            boost_mode: "od808".to_string(),
            tight_hz: 155.0,
            gain: 0.62,
            dual_amp_enabled: false,
            dual_amp_voice: "grind_5150".to_string(),
            dual_amp_blend: 0.35,
            bass: 0.50,
            mid: 0.50,
            treble: 0.50,
            depth: 0.50,
            presence: 0.50,
            mark_eq_enabled: false,
            mark_eq_80: 0.0,
            mark_eq_240: 0.0,
            mark_eq_750: 0.0,
            mark_eq_2200: 0.0,
            mark_eq_6600: 0.0,
            builtin_cab: "obsidian_v30".to_string(),
            active_ir_name: BuiltinCab::ObsidianV30.name().to_string(),
            custom_ir_path: None,
            dual_cab_enabled: false,
            builtin_cab_b: "greenback_4x12".to_string(),
            active_ir_b_name: BuiltinCab::GreenbackVintage.name().to_string(),
            custom_ir_b_path: None,
            cab_blend: 0.50,
            cab_spread: 0.0,
            cab_auto_align: true,
            chug_tamer: 0.28,
        }
    }
}

impl ChannelStrip {
    /// Curated, volume-matched 7-string starting point for one of the 5 channels.
    pub fn default_for(channel: &str) -> Self {
        let mut s = Self::default();
        match channel {
            "acoustic" => {
                s.boost = false;
                s.tight_hz = 80.0;
                s.gain = 0.50;
                s.gate_thresh_db = -68.0;
                s.chug_tamer = 0.12;
                s.builtin_cab = "acoustic_dread".to_string();
                s.active_ir_name = BuiltinCab::AcousticDread.name().to_string();
            }
            "clean" => {
                s.boost = false;
                s.tight_hz = 95.0;
                s.gain = 0.38;
                s.gate_thresh_db = -66.0;
                s.chug_tamer = 0.15;
                s.builtin_cab = "glass_open".to_string();
                s.active_ir_name = BuiltinCab::GlassOpen.name().to_string();
            }
            "crunch" => {
                s.boost = false;
                s.tight_hz = 135.0;
                s.gain = 0.56;
                s.gate_thresh_db = -62.0;
                s.chug_tamer = 0.18;
                s.builtin_cab = "greenback_4x12".to_string();
                s.active_ir_name = BuiltinCab::GreenbackVintage.name().to_string();
            }
            "lead" => {
                s.boost = true;
                s.tight_hz = 115.0;
                s.gain = 0.74;
                s.gate_thresh_db = -64.0;
                s.gate_release_ms = 115.0;
                s.chug_tamer = 0.12;
                s.builtin_cab = "shadow_dark".to_string();
                s.active_ir_name = BuiltinCab::ShadowDark.name().to_string();
            }
            _ => {}
        }
        s
    }

    pub fn clamp_all(&mut self) {
        let def = Self::default();
        self.gate_thresh_db = clamp_finite(self.gate_thresh_db, -80.0, -20.0, def.gate_thresh_db);
        self.gate_release_ms = clamp_finite(self.gate_release_ms, 15.0, 250.0, def.gate_release_ms);
        self.comp_amount = clamp_finite(self.comp_amount, 0.0, 1.0, def.comp_amount);
        self.comp_mix = clamp_finite(self.comp_mix, 0.0, 1.0, def.comp_mix);
        self.boost_mode = canonical_boost_mode(&self.boost_mode).to_string();
        self.tight_hz = clamp_finite(self.tight_hz, 60.0, 350.0, def.tight_hz);
        self.gain = clamp_finite(self.gain, 0.0, 1.0, def.gain);
        self.dual_amp_voice = canonical_dual_voice(&self.dual_amp_voice).to_string();
        self.dual_amp_blend = clamp_finite(self.dual_amp_blend, 0.0, 1.0, def.dual_amp_blend);
        self.bass = clamp_finite(self.bass, 0.0, 1.0, def.bass);
        self.mid = clamp_finite(self.mid, 0.0, 1.0, def.mid);
        self.treble = clamp_finite(self.treble, 0.0, 1.0, def.treble);
        self.depth = clamp_finite(self.depth, 0.0, 1.0, def.depth);
        self.presence = clamp_finite(self.presence, 0.0, 1.0, def.presence);
        self.mark_eq_80 = clamp_finite(self.mark_eq_80, -12.0, 12.0, def.mark_eq_80);
        self.mark_eq_240 = clamp_finite(self.mark_eq_240, -12.0, 12.0, def.mark_eq_240);
        self.mark_eq_750 = clamp_finite(self.mark_eq_750, -12.0, 12.0, def.mark_eq_750);
        self.mark_eq_2200 = clamp_finite(self.mark_eq_2200, -12.0, 12.0, def.mark_eq_2200);
        self.mark_eq_6600 = clamp_finite(self.mark_eq_6600, -12.0, 12.0, def.mark_eq_6600);
        self.builtin_cab = canonical_builtin_cab(&self.builtin_cab).to_string();
        if self.active_ir_name.trim().is_empty() {
            self.active_ir_name = self.builtin_cab_enum().name().to_string();
        }
        self.builtin_cab_b = canonical_builtin_cab(&self.builtin_cab_b).to_string();
        if self.active_ir_b_name.trim().is_empty() {
            self.active_ir_b_name = self.builtin_cab_b_enum().name().to_string();
        }
        self.cab_blend = clamp_finite(self.cab_blend, 0.0, 1.0, def.cab_blend);
        self.cab_spread = clamp_finite(self.cab_spread, 0.0, 1.0, def.cab_spread);
        self.chug_tamer = clamp_finite(self.chug_tamer, 0.0, 1.0, def.chug_tamer);
    }

    pub fn builtin_cab_enum(&self) -> BuiltinCab {
        match self.builtin_cab.as_str() {
            "shadow_dark" => BuiltinCab::ShadowDark,
            "glass_open" => BuiltinCab::GlassOpen,
            "alnico_blue" => BuiltinCab::AlnicoBlue,
            "greenback_4x12" => BuiltinCab::GreenbackVintage,
            "acoustic_dread" => BuiltinCab::AcousticDread,
            "acoustic_concert" => BuiltinCab::AcousticConcert,
            _ => BuiltinCab::ObsidianV30,
        }
    }

    pub fn builtin_cab_b_enum(&self) -> BuiltinCab {
        match self.builtin_cab_b.as_str() {
            "shadow_dark" => BuiltinCab::ShadowDark,
            "glass_open" => BuiltinCab::GlassOpen,
            "alnico_blue" => BuiltinCab::AlnicoBlue,
            "greenback_4x12" => BuiltinCab::GreenbackVintage,
            "acoustic_dread" => BuiltinCab::AcousticDread,
            "acoustic_concert" => BuiltinCab::AcousticConcert,
            _ => BuiltinCab::ObsidianV30,
        }
    }

    #[cfg(feature = "plugin")]
    pub fn boost_mode_param(&self) -> BoostModeParam {
        match self.boost_mode.as_str() {
            "grind33" => BoostModeParam::Grind33,
            "tc_pre" => BoostModeParam::TcPre,
            "rat_fuzz" => BoostModeParam::RatFuzz,
            _ => BoostModeParam::Od808,
        }
    }

    #[cfg(feature = "plugin")]
    pub fn dual_voice_param(&self) -> DualVoiceParam {
        match self.dual_amp_voice.as_str() {
            "recto_modern" => DualVoiceParam::RectoModern,
            "clean_clarity" => DualVoiceParam::CleanClarity,
            "valvestate_8100" => DualVoiceParam::Valvestate8100,
            _ => DualVoiceParam::Grind5150,
        }
    }

    #[cfg(feature = "plugin")]
    pub fn cab_preset_param(&self) -> CabPresetParam {
        match self.builtin_cab.as_str() {
            "shadow_dark" => CabPresetParam::ShadowDark,
            "glass_open" => CabPresetParam::GlassOpen,
            "alnico_blue" => CabPresetParam::AlnicoBlue,
            "greenback_4x12" => CabPresetParam::GreenbackVintage,
            "acoustic_dread" => CabPresetParam::AcousticDread,
            "acoustic_concert" => CabPresetParam::AcousticConcert,
            _ => CabPresetParam::ObsidianV30,
        }
    }

    #[cfg(feature = "plugin")]
    pub fn cab_b_preset_param(&self) -> CabPresetParam {
        match self.builtin_cab_b.as_str() {
            "shadow_dark" => CabPresetParam::ShadowDark,
            "glass_open" => CabPresetParam::GlassOpen,
            "alnico_blue" => CabPresetParam::AlnicoBlue,
            "greenback_4x12" => CabPresetParam::GreenbackVintage,
            "acoustic_dread" => CabPresetParam::AcousticDread,
            "acoustic_concert" => CabPresetParam::AcousticConcert,
            _ => CabPresetParam::ObsidianV30,
        }
    }

    /// Apply only this channel's Amp + EQ & Cab strip to VST parameters,
    /// leaving shared rig switches (`input_db`, `output_db`, `oversample_4x`,
    /// `cab_enabled`, `room_thump`) and all FX pedals untouched.
    #[cfg(feature = "plugin")]
    pub fn apply_to_vst_params(&self, params: &ObsidianParams, setter: &ParamSetter) {
        let mut s = self.clone();
        s.clamp_all();

        fn set_p<P: Param>(setter: &ParamSetter, param: &P, val: P::Plain) {
            setter.begin_set_parameter(param);
            setter.set_parameter(param, val);
            setter.end_set_parameter(param);
        }

        set_p(setter, &params.gate_thresh_db, s.gate_thresh_db);
        set_p(setter, &params.gate_release_ms, s.gate_release_ms);
        set_p(setter, &params.comp_enabled, s.comp_enabled);
        set_p(setter, &params.comp_amount, s.comp_amount);
        set_p(setter, &params.comp_mix, s.comp_mix);
        set_p(setter, &params.boost, s.boost);
        set_p(setter, &params.boost_mode, s.boost_mode_param());
        set_p(setter, &params.tight_hz, s.tight_hz);
        set_p(setter, &params.gain, s.gain);
        set_p(setter, &params.dual_amp_enabled, s.dual_amp_enabled);
        set_p(setter, &params.dual_amp_voice, s.dual_voice_param());
        set_p(setter, &params.dual_amp_blend, s.dual_amp_blend);
        set_p(setter, &params.bass, s.bass);
        set_p(setter, &params.mid, s.mid);
        set_p(setter, &params.treble, s.treble);
        set_p(setter, &params.depth, s.depth);
        set_p(setter, &params.presence, s.presence);
        set_p(setter, &params.mark_eq_enabled, s.mark_eq_enabled);
        set_p(setter, &params.mark_eq_80, s.mark_eq_80);
        set_p(setter, &params.mark_eq_240, s.mark_eq_240);
        set_p(setter, &params.mark_eq_750, s.mark_eq_750);
        set_p(setter, &params.mark_eq_2200, s.mark_eq_2200);
        set_p(setter, &params.mark_eq_6600, s.mark_eq_6600);
        set_p(setter, &params.builtin_cab, s.cab_preset_param());
        set_p(setter, &params.dual_cab_enabled, s.dual_cab_enabled);
        set_p(setter, &params.builtin_cab_b, s.cab_b_preset_param());
        set_p(setter, &params.cab_blend, s.cab_blend);
        set_p(setter, &params.cab_spread, s.cab_spread);
        set_p(setter, &params.cab_auto_align, s.cab_auto_align);
        set_p(setter, &params.chug_tamer, s.chug_tamer);
    }
}

/// 5-channel Amp + EQ & Cab memory bank persisted alongside live state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChannelBank {
    pub acoustic: ChannelStrip,
    pub clean: ChannelStrip,
    pub crunch: ChannelStrip,
    pub rhythm: ChannelStrip,
    pub lead: ChannelStrip,
}

impl Default for ChannelBank {
    fn default() -> Self {
        Self {
            acoustic: ChannelStrip::default_for("acoustic"),
            clean: ChannelStrip::default_for("clean"),
            crunch: ChannelStrip::default_for("crunch"),
            rhythm: ChannelStrip::default_for("rhythm"),
            lead: ChannelStrip::default_for("lead"),
        }
    }
}

impl ChannelBank {
    pub fn canonical_channel(channel: &str) -> &'static str {
        match channel {
            "acoustic" => "acoustic",
            "clean" => "clean",
            "crunch" => "crunch",
            "lead" => "lead",
            _ => "rhythm",
        }
    }

    pub fn get(&self, channel: &str) -> &ChannelStrip {
        match Self::canonical_channel(channel) {
            "acoustic" => &self.acoustic,
            "clean" => &self.clean,
            "crunch" => &self.crunch,
            "lead" => &self.lead,
            _ => &self.rhythm,
        }
    }

    pub fn get_mut(&mut self, channel: &str) -> &mut ChannelStrip {
        match Self::canonical_channel(channel) {
            "acoustic" => &mut self.acoustic,
            "clean" => &mut self.clean,
            "crunch" => &mut self.crunch,
            "lead" => &mut self.lead,
            _ => &mut self.rhythm,
        }
    }

    pub fn clamp_all(&mut self) {
        self.acoustic.clamp_all();
        self.clean.clamp_all();
        self.crunch.clamp_all();
        self.rhythm.clamp_all();
        self.lead.clamp_all();
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ObsidianPreset {
    pub format: String,
    pub version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,

    // Channel: "acoustic" | "clean" | "rhythm" | "lead"
    pub channel: String,

    // Input & Gate
    pub input_db: f32,
    pub gate_thresh_db: f32,
    pub gate_release_ms: f32,

    // Pre-Amp Pedals
    pub wah_enabled: bool,
    pub wah_auto_engage: bool,
    pub wah_pos: f32,
    pub wah_q: f32,

    // Pre-Amp Parallel Compressor
    pub comp_enabled: bool,
    pub comp_amount: f32,
    pub comp_mix: f32,

    // Preamp & Switchable Boost ("od808" | "grind33" | "tc_pre")
    pub boost: bool,
    pub boost_mode: String,
    pub tight_hz: f32,
    pub gain: f32,

    // Parallel Dual Amp ("grind_5150" | "recto_modern" | "clean_clarity")
    pub dual_amp_enabled: bool,
    pub dual_amp_voice: String,
    pub dual_amp_blend: f32,

    // Tone Stack & Power Amp
    pub bass: f32,
    pub mid: f32,
    pub treble: f32,
    pub depth: f32,
    pub presence: f32,
    pub oversample_4x: bool,

    // Mesa Mark V 5-Band Graphic EQ (-12..+12 dB)
    pub mark_eq_enabled: bool,
    pub mark_eq_80: f32,
    pub mark_eq_240: f32,
    pub mark_eq_750: f32,
    pub mark_eq_2200: f32,
    pub mark_eq_6600: f32,

    // Cabinet IR ("obsidian_v30" | "shadow_dark" | "glass_open" | "alnico_blue" | "greenback_4x12" | "acoustic_dread" | "acoustic_concert")
    pub cab_enabled: bool,
    pub builtin_cab: String,
    pub active_ir_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_ir_path: Option<String>,

    // Optional Dual-Cab Blending & Stereo Pan Spread (Cab B = 0% extra CPU when disabled)
    pub dual_cab_enabled: bool,
    pub builtin_cab_b: String,
    pub active_ir_b_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_ir_b_path: Option<String>,
    pub cab_blend: f32,
    pub cab_spread: f32,
    pub cab_auto_align: bool,

    // Chug Control, Low-End Mode & Stereo FX
    pub chug_tamer: f32,
    pub room_thump: bool,
    pub doubler_enabled: bool,
    pub doubler_spread_ms: f32,
    pub chorus_enabled: bool,
    pub chorus_mode: String,
    pub chorus_rate_hz: f32,
    pub chorus_depth: f32,
    pub chorus_mix: f32,
    pub delay_enabled: bool,
    pub delay_sync: String,
    pub delay_time_ms: f32,
    pub delay_feedback: f32,
    pub delay_mix: f32,
    pub delay_duck: f32,
    pub reverb_enabled: bool,
    pub reverb_mode: String,
    pub reverb_decay: f32,
    pub reverb_tone_hz: f32,
    pub reverb_mix: f32,
    pub reverb_shimmer: f32,

    // Intelligent Diatonic Harmonizer, 4-Stage Analog Phaser & Optical/Chop Tremolo
    pub harm_enabled: bool,
    pub harm_key: i32,
    pub harm_scale: String,
    pub harm_interval: String,
    pub harm_mix: f32,
    pub harm_spread: f32,
    pub harm_twin_rig: bool,
    pub phaser_enabled: bool,
    pub phaser_rate_hz: f32,
    pub phaser_depth: f32,
    pub phaser_feedback: f32,
    pub phaser_mix: f32,
    pub trem_enabled: bool,
    pub trem_mode: String,
    pub trem_rate_hz: f32,
    pub trem_depth: f32,
    pub trem_stereo: f32,

    // Master Output
    pub output_db: f32,
}

impl Default for ObsidianPreset {
    fn default() -> Self {
        Self {
            format: "obsidian-7-preset".to_string(),
            version: 1,
            name: None,
            channel: "rhythm".to_string(),
            input_db: 0.0,
            gate_thresh_db: -62.0,
            gate_release_ms: 65.0,
            wah_enabled: false,
            wah_auto_engage: true,
            wah_pos: 0.0,
            wah_q: 0.50,
            comp_enabled: false,
            comp_amount: 0.45,
            comp_mix: 0.70,
            boost: true,
            boost_mode: "od808".to_string(),
            tight_hz: 155.0,
            gain: 0.62,
            dual_amp_enabled: false,
            dual_amp_voice: "grind_5150".to_string(),
            dual_amp_blend: 0.35,
            bass: 0.50,
            mid: 0.50,
            treble: 0.50,
            depth: 0.50,
            presence: 0.50,
            oversample_4x: true,
            mark_eq_enabled: false,
            mark_eq_80: 0.0,
            mark_eq_240: 0.0,
            mark_eq_750: 0.0,
            mark_eq_2200: 0.0,
            mark_eq_6600: 0.0,
            cab_enabled: true,
            builtin_cab: "obsidian_v30".to_string(),
            active_ir_name: BuiltinCab::ObsidianV30.name().to_string(),
            custom_ir_path: None,
            dual_cab_enabled: false,
            builtin_cab_b: "greenback_4x12".to_string(),
            active_ir_b_name: BuiltinCab::GreenbackVintage.name().to_string(),
            custom_ir_b_path: None,
            cab_blend: 0.50,
            cab_spread: 0.0,
            cab_auto_align: true,
            chug_tamer: 0.28,
            room_thump: false,
            doubler_enabled: false,
            doubler_spread_ms: 15.0,
            chorus_enabled: false,
            chorus_mode: "stereo".to_string(),
            chorus_rate_hz: 0.65,
            chorus_depth: 0.55,
            chorus_mix: 0.42,
            delay_enabled: false,
            delay_sync: "free".to_string(),
            delay_time_ms: 380.0,
            delay_feedback: 0.38,
            delay_mix: 0.30,
            delay_duck: 0.65,
            reverb_enabled: false,
            reverb_mode: "hall".to_string(),
            reverb_decay: 0.62,
            reverb_tone_hz: 4200.0,
            reverb_mix: 0.24,
            reverb_shimmer: 0.0,
            harm_enabled: false,
            harm_key: 4,
            harm_scale: "nat_min".to_string(),
            harm_interval: "third_up".to_string(),
            harm_mix: 0.45,
            harm_spread: 0.50,
            harm_twin_rig: false,
            phaser_enabled: false,
            phaser_rate_hz: 0.45,
            phaser_depth: 0.65,
            phaser_feedback: 0.45,
            phaser_mix: 0.50,
            trem_enabled: false,
            trem_mode: "optical".to_string(),
            trem_rate_hz: 3.8,
            trem_depth: 0.68,
            trem_stereo: 0.50,
            output_db: 0.0,
        }
    }
}

impl ObsidianPreset {
    pub fn clamp_all(&mut self) {
        let def = Self::default();
        self.channel = ChannelBank::canonical_channel(&self.channel.trim().to_ascii_lowercase())
            .to_string();
        self.input_db = clamp_finite(self.input_db, -18.0, 18.0, def.input_db);
        self.gate_thresh_db = clamp_finite(self.gate_thresh_db, -80.0, -20.0, def.gate_thresh_db);
        self.gate_release_ms = clamp_finite(self.gate_release_ms, 15.0, 250.0, def.gate_release_ms);
        self.wah_pos = clamp_finite(self.wah_pos, 0.0, 1.0, def.wah_pos);
        self.wah_q = clamp_finite(self.wah_q, 0.0, 1.0, def.wah_q);
        self.comp_amount = clamp_finite(self.comp_amount, 0.0, 1.0, def.comp_amount);
        self.comp_mix = clamp_finite(self.comp_mix, 0.0, 1.0, def.comp_mix);
        self.boost_mode = canonical_boost_mode(&self.boost_mode).to_string();
        self.tight_hz = clamp_finite(self.tight_hz, 60.0, 350.0, def.tight_hz);
        self.gain = clamp_finite(self.gain, 0.0, 1.0, def.gain);
        self.dual_amp_voice = canonical_dual_voice(&self.dual_amp_voice).to_string();
        self.dual_amp_blend = clamp_finite(self.dual_amp_blend, 0.0, 1.0, def.dual_amp_blend);
        self.bass = clamp_finite(self.bass, 0.0, 1.0, def.bass);
        self.mid = clamp_finite(self.mid, 0.0, 1.0, def.mid);
        self.treble = clamp_finite(self.treble, 0.0, 1.0, def.treble);
        self.depth = clamp_finite(self.depth, 0.0, 1.0, def.depth);
        self.presence = clamp_finite(self.presence, 0.0, 1.0, def.presence);
        self.mark_eq_80 = clamp_finite(self.mark_eq_80, -12.0, 12.0, def.mark_eq_80);
        self.mark_eq_240 = clamp_finite(self.mark_eq_240, -12.0, 12.0, def.mark_eq_240);
        self.mark_eq_750 = clamp_finite(self.mark_eq_750, -12.0, 12.0, def.mark_eq_750);
        self.mark_eq_2200 = clamp_finite(self.mark_eq_2200, -12.0, 12.0, def.mark_eq_2200);
        self.mark_eq_6600 = clamp_finite(self.mark_eq_6600, -12.0, 12.0, def.mark_eq_6600);
        self.builtin_cab = canonical_builtin_cab(&self.builtin_cab).to_string();
        if self.active_ir_name.trim().is_empty() {
            self.active_ir_name = self.builtin_cab_enum().name().to_string();
        }
        self.builtin_cab_b = canonical_builtin_cab(&self.builtin_cab_b).to_string();
        if self.active_ir_b_name.trim().is_empty() {
            self.active_ir_b_name = self.builtin_cab_b_enum().name().to_string();
        }
        self.cab_blend = clamp_finite(self.cab_blend, 0.0, 1.0, def.cab_blend);
        self.cab_spread = clamp_finite(self.cab_spread, 0.0, 1.0, def.cab_spread);
        self.chug_tamer = clamp_finite(self.chug_tamer, 0.0, 1.0, def.chug_tamer);
        self.doubler_spread_ms =
            clamp_finite(self.doubler_spread_ms, 6.0, 28.0, def.doubler_spread_ms);
        self.chorus_mode = canonical_chorus_mode(&self.chorus_mode).to_string();
        self.chorus_rate_hz = clamp_finite(self.chorus_rate_hz, 0.15, 4.0, def.chorus_rate_hz);
        self.chorus_depth = clamp_finite(self.chorus_depth, 0.0, 1.0, def.chorus_depth);
        self.chorus_mix = clamp_finite(self.chorus_mix, 0.0, 1.0, def.chorus_mix);
        self.delay_sync = DelaySubdivision::from_str_id(&self.delay_sync.trim().to_ascii_lowercase())
            .as_str_id()
            .to_string();
        self.delay_time_ms = clamp_finite(self.delay_time_ms, 80.0, 900.0, def.delay_time_ms);
        self.delay_feedback = clamp_finite(self.delay_feedback, 0.0, 0.75, def.delay_feedback);
        self.delay_mix = clamp_finite(self.delay_mix, 0.0, 0.65, def.delay_mix);
        self.delay_duck = clamp_finite(self.delay_duck, 0.0, 1.0, def.delay_duck);
        self.reverb_mode = canonical_reverb_mode(&self.reverb_mode).to_string();
        self.reverb_decay = clamp_finite(self.reverb_decay, 0.20, 0.90, def.reverb_decay);
        self.reverb_tone_hz = clamp_finite(self.reverb_tone_hz, 1500.0, 8000.0, def.reverb_tone_hz);
        self.reverb_mix = clamp_finite(self.reverb_mix, 0.0, 0.60, def.reverb_mix);
        self.reverb_shimmer = clamp_finite(self.reverb_shimmer, 0.0, 1.0, def.reverb_shimmer);
        self.harm_key = self.harm_key.clamp(0, 11);
        self.harm_scale = canonical_harm_scale(&self.harm_scale).to_string();
        self.harm_interval = canonical_harm_interval(&self.harm_interval).to_string();
        self.harm_mix = clamp_finite(self.harm_mix, 0.0, 1.0, def.harm_mix);
        self.harm_spread = clamp_finite(self.harm_spread, 0.0, 1.0, def.harm_spread);
        self.phaser_rate_hz = clamp_finite(self.phaser_rate_hz, 0.10, 5.0, def.phaser_rate_hz);
        self.phaser_depth = clamp_finite(self.phaser_depth, 0.0, 1.0, def.phaser_depth);
        self.phaser_feedback = clamp_finite(self.phaser_feedback, 0.0, 0.85, def.phaser_feedback);
        self.phaser_mix = clamp_finite(self.phaser_mix, 0.0, 1.0, def.phaser_mix);
        self.trem_mode = canonical_trem_mode(&self.trem_mode).to_string();
        self.trem_rate_hz = clamp_finite(self.trem_rate_hz, 0.4, 12.0, def.trem_rate_hz);
        self.trem_depth = clamp_finite(self.trem_depth, 0.0, 1.0, def.trem_depth);
        self.trem_stereo = clamp_finite(self.trem_stereo, 0.0, 1.0, def.trem_stereo);
        self.output_db = clamp_finite(self.output_db, -24.0, 12.0, def.output_db);
    }

    #[cfg(feature = "plugin")]
    pub fn from_vst_params(
        params: &ObsidianParams,
        active_ir_label: &str,
        active_ir_b_label: &str,
        name: Option<String>,
    ) -> Self {
        let channel = match params.channel.value() {
            ChannelParam::Acoustic => "acoustic",
            ChannelParam::Clean => "clean",
            ChannelParam::Crunch => "crunch",
            ChannelParam::Rhythm => "rhythm",
            ChannelParam::Lead => "lead",
        }
        .to_string();

        let boost_mode = match params.boost_mode.value() {
            BoostModeParam::Od808 => "od808",
            BoostModeParam::Grind33 => "grind33",
            BoostModeParam::TcPre => "tc_pre",
            BoostModeParam::RatFuzz => "rat_fuzz",
        }
        .to_string();

        let dual_amp_voice = match params.dual_amp_voice.value() {
            DualVoiceParam::Grind5150 => "grind_5150",
            DualVoiceParam::RectoModern => "recto_modern",
            DualVoiceParam::CleanClarity => "clean_clarity",
            DualVoiceParam::Valvestate8100 => "valvestate_8100",
        }
        .to_string();

        let builtin_cab = match params.builtin_cab.value() {
            CabPresetParam::ObsidianV30 => "obsidian_v30",
            CabPresetParam::ShadowDark => "shadow_dark",
            CabPresetParam::GlassOpen => "glass_open",
            CabPresetParam::AlnicoBlue => "alnico_blue",
            CabPresetParam::GreenbackVintage => "greenback_4x12",
            CabPresetParam::AcousticDread => "acoustic_dread",
            CabPresetParam::AcousticConcert => "acoustic_concert",
        }
        .to_string();

        let builtin_cab_b = match params.builtin_cab_b.value() {
            CabPresetParam::ObsidianV30 => "obsidian_v30",
            CabPresetParam::ShadowDark => "shadow_dark",
            CabPresetParam::GlassOpen => "glass_open",
            CabPresetParam::AlnicoBlue => "alnico_blue",
            CabPresetParam::GreenbackVintage => "greenback_4x12",
            CabPresetParam::AcousticDread => "acoustic_dread",
            CabPresetParam::AcousticConcert => "acoustic_concert",
        }
        .to_string();

        let chorus_mode = match params.chorus_mode.value() {
            ChorusModeParam::Stereo => "stereo",
            ChorusModeParam::Jc120 => "jc120",
        }
        .to_string();

        let reverb_mode = match params.reverb_mode.value() {
            ReverbModeParam::Hall => "hall",
            ReverbModeParam::Spring => "spring",
        }
        .to_string();

        let harm_scale = match params.harm_scale.value() {
            HarmScaleParam::NaturalMinor => "nat_min",
            HarmScaleParam::HarmonicMinor => "harm_min",
            HarmScaleParam::Phrygian => "phrygian",
            HarmScaleParam::PhrygianDom => "phryg_dom",
            HarmScaleParam::Dorian => "dorian",
            HarmScaleParam::Major => "major",
        }
        .to_string();

        let harm_interval = match params.harm_interval.value() {
            HarmIntervalParam::OctDown => "oct_down",
            HarmIntervalParam::FifthDown => "fifth_down",
            HarmIntervalParam::ThirdDown => "third_down",
            HarmIntervalParam::ThirdUp => "third_up",
            HarmIntervalParam::FifthUp => "fifth_up",
            HarmIntervalParam::SixthUp => "sixth_up",
            HarmIntervalParam::OctUp => "oct_up",
        }
        .to_string();

        let delay_sync = match params.delay_sync.value() {
            DelaySyncParam::Quarter => "1/4",
            DelaySyncParam::DottedEighth => "1/8d",
            DelaySyncParam::Eighth => "1/8",
            DelaySyncParam::QuarterTriplet => "1/4t",
            DelaySyncParam::Free => "free",
        }
        .to_string();

        let trem_mode = match params.trem_mode.value() {
            TremModeParam::Optical => "optical",
            TremModeParam::Harmonic => "harmonic",
            TremModeParam::Chop => "chop",
        }
        .to_string();

        let custom_ir_path = params
            .custom_ir_path
            .lock()
            .ok()
            .and_then(|p| p.clone());

        Self {
            format: "obsidian-7-preset".to_string(),
            version: 1,
            name,
            channel,
            input_db: params.input_db.value(),
            gate_thresh_db: params.gate_thresh_db.value(),
            gate_release_ms: params.gate_release_ms.value(),
            wah_enabled: params.wah_enabled.value(),
            wah_auto_engage: params.wah_auto_engage.value(),
            wah_pos: params.wah_pos.value(),
            wah_q: params.wah_q.value(),
            comp_enabled: params.comp_enabled.value(),
            comp_amount: params.comp_amount.value(),
            comp_mix: params.comp_mix.value(),
            boost: params.boost.value(),
            boost_mode,
            tight_hz: params.tight_hz.value(),
            gain: params.gain.value(),
            dual_amp_enabled: params.dual_amp_enabled.value(),
            dual_amp_voice,
            dual_amp_blend: params.dual_amp_blend.value(),
            bass: params.bass.value(),
            mid: params.mid.value(),
            treble: params.treble.value(),
            depth: params.depth.value(),
            presence: params.presence.value(),
            oversample_4x: params.oversample_4x.value(),
            mark_eq_enabled: params.mark_eq_enabled.value(),
            mark_eq_80: params.mark_eq_80.value(),
            mark_eq_240: params.mark_eq_240.value(),
            mark_eq_750: params.mark_eq_750.value(),
            mark_eq_2200: params.mark_eq_2200.value(),
            mark_eq_6600: params.mark_eq_6600.value(),
            cab_enabled: params.cab_enabled.value(),
            builtin_cab,
            active_ir_name: if active_ir_label.trim().is_empty() {
                BuiltinCab::from(params.builtin_cab.value()).name().to_string()
            } else {
                active_ir_label.to_string()
            },
            custom_ir_path,
            dual_cab_enabled: params.dual_cab_enabled.value(),
            builtin_cab_b,
            active_ir_b_name: if active_ir_b_label.trim().is_empty() {
                BuiltinCab::from(params.builtin_cab_b.value()).name().to_string()
            } else {
                active_ir_b_label.to_string()
            },
            custom_ir_b_path: params
                .custom_ir_b_path
                .lock()
                .ok()
                .and_then(|p| p.clone()),
            cab_blend: params.cab_blend.value(),
            cab_spread: params.cab_spread.value(),
            cab_auto_align: params.cab_auto_align.value(),
            chug_tamer: params.chug_tamer.value(),
            room_thump: params.room_thump.value(),
            doubler_enabled: params.doubler_enabled.value(),
            doubler_spread_ms: params.doubler_spread_ms.value(),
            chorus_enabled: params.chorus_enabled.value(),
            chorus_mode,
            chorus_rate_hz: params.chorus_rate_hz.value(),
            chorus_depth: params.chorus_depth.value(),
            chorus_mix: params.chorus_mix.value(),
            delay_enabled: params.delay_enabled.value(),
            delay_sync,
            delay_time_ms: params.delay_time_ms.value(),
            delay_feedback: params.delay_feedback.value(),
            delay_mix: params.delay_mix.value(),
            delay_duck: params.delay_duck.value(),
            reverb_enabled: params.reverb_enabled.value(),
            reverb_mode,
            reverb_decay: params.reverb_decay.value(),
            reverb_tone_hz: params.reverb_tone_hz.value(),
            reverb_mix: params.reverb_mix.value(),
            reverb_shimmer: params.reverb_shimmer.value(),
            harm_enabled: params.harm_enabled.value(),
            harm_key: params.harm_key.value(),
            harm_scale,
            harm_interval,
            harm_mix: params.harm_mix.value(),
            harm_spread: params.harm_spread.value(),
            harm_twin_rig: params.harm_twin_rig.value(),
            phaser_enabled: params.phaser_enabled.value(),
            phaser_rate_hz: params.phaser_rate_hz.value(),
            phaser_depth: params.phaser_depth.value(),
            phaser_feedback: params.phaser_feedback.value(),
            phaser_mix: params.phaser_mix.value(),
            trem_enabled: params.trem_enabled.value(),
            trem_mode,
            trem_rate_hz: params.trem_rate_hz.value(),
            trem_depth: params.trem_depth.value(),
            trem_stereo: params.trem_stereo.value(),
            output_db: params.output_db.value(),
        }
    }

    pub fn amp_channel(&self) -> AmpChannel {
        match self.channel.as_str() {
            "acoustic" => AmpChannel::Acoustic,
            "clean" => AmpChannel::Clean,
            "crunch" => AmpChannel::Crunch,
            "lead" => AmpChannel::Lead,
            _ => AmpChannel::Rhythm,
        }
    }

    pub fn boost_mode_enum(&self) -> BoostMode {
        match self.boost_mode.as_str() {
            "grind33" => BoostMode::Grind33,
            "tc_pre" => BoostMode::TcPre,
            "rat_fuzz" => BoostMode::RatFuzz,
            _ => BoostMode::Od808,
        }
    }

    pub fn dual_voice_enum(&self) -> DualAmpVoice {
        match self.dual_amp_voice.as_str() {
            "recto_modern" => DualAmpVoice::RectoModern,
            "clean_clarity" => DualAmpVoice::CleanClarity,
            "valvestate_8100" => DualAmpVoice::Valvestate8100,
            _ => DualAmpVoice::Grind5150,
        }
    }

    pub fn builtin_cab_enum(&self) -> BuiltinCab {
        match self.builtin_cab.as_str() {
            "shadow_dark" => BuiltinCab::ShadowDark,
            "glass_open" => BuiltinCab::GlassOpen,
            "alnico_blue" => BuiltinCab::AlnicoBlue,
            "greenback_4x12" => BuiltinCab::GreenbackVintage,
            "acoustic_dread" => BuiltinCab::AcousticDread,
            "acoustic_concert" => BuiltinCab::AcousticConcert,
            _ => BuiltinCab::ObsidianV30,
        }
    }

    pub fn builtin_cab_b_enum(&self) -> BuiltinCab {
        match self.builtin_cab_b.as_str() {
            "shadow_dark" => BuiltinCab::ShadowDark,
            "glass_open" => BuiltinCab::GlassOpen,
            "alnico_blue" => BuiltinCab::AlnicoBlue,
            "greenback_4x12" => BuiltinCab::GreenbackVintage,
            "acoustic_dread" => BuiltinCab::AcousticDread,
            "acoustic_concert" => BuiltinCab::AcousticConcert,
            _ => BuiltinCab::ObsidianV30,
        }
    }

    pub fn chorus_mode_enum(&self) -> ChorusMode {
        match self.chorus_mode.as_str() {
            "jc120" => ChorusMode::Jc120,
            _ => ChorusMode::Stereo,
        }
    }

    pub fn reverb_mode_enum(&self) -> ReverbMode {
        match self.reverb_mode.as_str() {
            "spring" => ReverbMode::Spring,
            _ => ReverbMode::Hall,
        }
    }

    pub fn harm_scale_enum(&self) -> HarmScale {
        match self.harm_scale.as_str() {
            "harm_min" => HarmScale::HarmonicMinor,
            "phrygian" => HarmScale::Phrygian,
            "phryg_dom" => HarmScale::PhrygianDom,
            "dorian" => HarmScale::Dorian,
            "major" => HarmScale::Major,
            _ => HarmScale::NaturalMinor,
        }
    }

    pub fn harm_interval_enum(&self) -> HarmInterval {
        match self.harm_interval.as_str() {
            "oct_down" => HarmInterval::OctDown,
            "fifth_down" => HarmInterval::FifthDown,
            "third_down" => HarmInterval::ThirdDown,
            "fifth_up" => HarmInterval::FifthUp,
            "sixth_up" => HarmInterval::SixthUp,
            "oct_up" => HarmInterval::OctUp,
            _ => HarmInterval::ThirdUp,
        }
    }

    pub fn delay_subdiv_enum(&self) -> DelaySubdivision {
        DelaySubdivision::from_str_id(&self.delay_sync)
    }

    pub fn trem_mode_enum(&self) -> TremMode {
        match self.trem_mode.as_str() {
            "harmonic" => TremMode::Harmonic,
            "chop" => TremMode::Chop,
            _ => TremMode::Optical,
        }
    }

    pub fn mark_eq_preset_gains(name: &str) -> [f32; 5] {
        match name {
            "v_scoop" => [3.5, 1.0, -5.5, 3.0, 2.0],
            "loomis" => [2.0, -1.5, 1.0, 3.5, 1.0],
            "lead" => [1.5, 1.0, 1.0, 3.0, 1.5],
            _ => [0.0, 0.0, 0.0, 0.0, 0.0],
        }
    }

    pub fn apply_mark_eq_preset(&mut self, name: &str) {
        self.mark_eq_enabled = true;
        let g = Self::mark_eq_preset_gains(name);
        self.mark_eq_80 = g[0];
        self.mark_eq_240 = g[1];
        self.mark_eq_750 = g[2];
        self.mark_eq_2200 = g[3];
        self.mark_eq_6600 = g[4];
    }

    /// Snapshot all per-channel Amp + EQ & Cab parameters from this preset.
    pub fn capture_channel_strip(&self) -> ChannelStrip {
        ChannelStrip {
            gate_thresh_db: self.gate_thresh_db,
            gate_release_ms: self.gate_release_ms,
            comp_enabled: self.comp_enabled,
            comp_amount: self.comp_amount,
            comp_mix: self.comp_mix,
            boost: self.boost,
            boost_mode: self.boost_mode.clone(),
            tight_hz: self.tight_hz,
            gain: self.gain,
            dual_amp_enabled: self.dual_amp_enabled,
            dual_amp_voice: self.dual_amp_voice.clone(),
            dual_amp_blend: self.dual_amp_blend,
            bass: self.bass,
            mid: self.mid,
            treble: self.treble,
            depth: self.depth,
            presence: self.presence,
            mark_eq_enabled: self.mark_eq_enabled,
            mark_eq_80: self.mark_eq_80,
            mark_eq_240: self.mark_eq_240,
            mark_eq_750: self.mark_eq_750,
            mark_eq_2200: self.mark_eq_2200,
            mark_eq_6600: self.mark_eq_6600,
            builtin_cab: self.builtin_cab.clone(),
            active_ir_name: self.active_ir_name.clone(),
            custom_ir_path: self.custom_ir_path.clone(),
            dual_cab_enabled: self.dual_cab_enabled,
            builtin_cab_b: self.builtin_cab_b.clone(),
            active_ir_b_name: self.active_ir_b_name.clone(),
            custom_ir_b_path: self.custom_ir_b_path.clone(),
            cab_blend: self.cab_blend,
            cab_spread: self.cab_spread,
            cab_auto_align: self.cab_auto_align,
            chug_tamer: self.chug_tamer,
        }
    }

    /// Apply a saved per-channel Amp + EQ & Cab strip onto this preset,
    /// leaving shared rig switches and all FX pedals untouched.
    pub fn apply_channel_strip(&mut self, s: &ChannelStrip) {
        self.gate_thresh_db = s.gate_thresh_db;
        self.gate_release_ms = s.gate_release_ms;
        self.comp_enabled = s.comp_enabled;
        self.comp_amount = s.comp_amount;
        self.comp_mix = s.comp_mix;
        self.boost = s.boost;
        self.boost_mode = s.boost_mode.clone();
        self.tight_hz = s.tight_hz;
        self.gain = s.gain;
        self.dual_amp_enabled = s.dual_amp_enabled;
        self.dual_amp_voice = s.dual_amp_voice.clone();
        self.dual_amp_blend = s.dual_amp_blend;
        self.bass = s.bass;
        self.mid = s.mid;
        self.treble = s.treble;
        self.depth = s.depth;
        self.presence = s.presence;
        self.mark_eq_enabled = s.mark_eq_enabled;
        self.mark_eq_80 = s.mark_eq_80;
        self.mark_eq_240 = s.mark_eq_240;
        self.mark_eq_750 = s.mark_eq_750;
        self.mark_eq_2200 = s.mark_eq_2200;
        self.mark_eq_6600 = s.mark_eq_6600;
        self.builtin_cab = s.builtin_cab.clone();
        self.active_ir_name = s.active_ir_name.clone();
        self.custom_ir_path = s.custom_ir_path.clone();
        self.dual_cab_enabled = s.dual_cab_enabled;
        self.builtin_cab_b = s.builtin_cab_b.clone();
        self.active_ir_b_name = s.active_ir_b_name.clone();
        self.custom_ir_b_path = s.custom_ir_b_path.clone();
        self.cab_blend = s.cab_blend;
        self.cab_spread = s.cab_spread;
        self.cab_auto_align = s.cab_auto_align;
        self.chug_tamer = s.chug_tamer;
    }

    /// Apply curated, volume-matched 7-string starter defaults (Amp/Cab + starter FX)
    /// for building factory presets, starter setlist scenes, and offline benchmarks.
    /// Returns the matching built-in cabinet preset.
    pub fn apply_channel_defaults(&mut self, channel: &str) -> BuiltinCab {
        let ch = ChannelBank::canonical_channel(channel);
        self.channel = ch.to_string();
        let strip = ChannelStrip::default_for(ch);
        let cab = strip.builtin_cab_enum();
        self.apply_channel_strip(&strip);
        match ch {
            "acoustic" => {
                self.chorus_enabled = false;
                self.chorus_rate_hz = 0.50;
                self.chorus_depth = 0.35;
                self.chorus_mix = 0.24;
                self.delay_enabled = false;
                self.reverb_enabled = true;
                self.reverb_decay = 0.58;
                self.reverb_tone_hz = 6200.0;
                self.reverb_mix = 0.22;
            }
            "clean" => {
                self.chorus_enabled = true;
                self.chorus_rate_hz = 0.65;
                self.chorus_depth = 0.55;
                self.chorus_mix = 0.42;
                self.delay_enabled = true;
                self.delay_time_ms = 420.0;
                self.delay_feedback = 0.42;
                self.delay_mix = 0.28;
                self.delay_duck = 0.45;
                self.reverb_enabled = true;
                self.reverb_decay = 0.68;
                self.reverb_tone_hz = 4800.0;
                self.reverb_mix = 0.24;
            }
            "crunch" => {
                self.chorus_enabled = false;
                self.delay_enabled = false;
                self.reverb_enabled = true;
                self.reverb_decay = 0.56;
                self.reverb_tone_hz = 4600.0;
                self.reverb_mix = 0.18;
            }
            "lead" => {
                self.chorus_enabled = false;
                self.delay_enabled = true;
                self.delay_time_ms = 390.0;
                self.delay_feedback = 0.42;
                self.delay_mix = 0.30;
                self.delay_duck = 0.62;
                self.reverb_enabled = true;
                self.reverb_decay = 0.66;
                self.reverb_tone_hz = 3600.0;
                self.reverb_mix = 0.22;
            }
            _ => {
                self.chorus_enabled = false;
                self.delay_enabled = false;
                self.reverb_enabled = false;
            }
        }
        cab
    }

    #[cfg(feature = "plugin")]
    pub fn channel_param(&self) -> ChannelParam {
        match self.channel.as_str() {
            "acoustic" => ChannelParam::Acoustic,
            "clean" => ChannelParam::Clean,
            "crunch" => ChannelParam::Crunch,
            "lead" => ChannelParam::Lead,
            _ => ChannelParam::Rhythm,
        }
    }

    #[cfg(feature = "plugin")]
    pub fn boost_mode_param(&self) -> BoostModeParam {
        match self.boost_mode.as_str() {
            "grind33" => BoostModeParam::Grind33,
            "tc_pre" => BoostModeParam::TcPre,
            "rat_fuzz" => BoostModeParam::RatFuzz,
            _ => BoostModeParam::Od808,
        }
    }

    #[cfg(feature = "plugin")]
    pub fn dual_voice_param(&self) -> DualVoiceParam {
        match self.dual_amp_voice.as_str() {
            "recto_modern" => DualVoiceParam::RectoModern,
            "clean_clarity" => DualVoiceParam::CleanClarity,
            "valvestate_8100" => DualVoiceParam::Valvestate8100,
            _ => DualVoiceParam::Grind5150,
        }
    }

    #[cfg(feature = "plugin")]
    pub fn cab_preset_param(&self) -> CabPresetParam {
        match self.builtin_cab.as_str() {
            "shadow_dark" => CabPresetParam::ShadowDark,
            "glass_open" => CabPresetParam::GlassOpen,
            "alnico_blue" => CabPresetParam::AlnicoBlue,
            "greenback_4x12" => CabPresetParam::GreenbackVintage,
            "acoustic_dread" => CabPresetParam::AcousticDread,
            "acoustic_concert" => CabPresetParam::AcousticConcert,
            _ => CabPresetParam::ObsidianV30,
        }
    }

    #[cfg(feature = "plugin")]
    pub fn cab_b_preset_param(&self) -> CabPresetParam {
        match self.builtin_cab_b.as_str() {
            "shadow_dark" => CabPresetParam::ShadowDark,
            "glass_open" => CabPresetParam::GlassOpen,
            "alnico_blue" => CabPresetParam::AlnicoBlue,
            "greenback_4x12" => CabPresetParam::GreenbackVintage,
            "acoustic_dread" => CabPresetParam::AcousticDread,
            "acoustic_concert" => CabPresetParam::AcousticConcert,
            _ => CabPresetParam::ObsidianV30,
        }
    }

    #[cfg(feature = "plugin")]
    pub fn chorus_mode_param(&self) -> ChorusModeParam {
        match self.chorus_mode.as_str() {
            "jc120" => ChorusModeParam::Jc120,
            _ => ChorusModeParam::Stereo,
        }
    }

    #[cfg(feature = "plugin")]
    pub fn reverb_mode_param(&self) -> ReverbModeParam {
        match self.reverb_mode.as_str() {
            "spring" => ReverbModeParam::Spring,
            _ => ReverbModeParam::Hall,
        }
    }

    #[cfg(feature = "plugin")]
    pub fn harm_scale_param(&self) -> HarmScaleParam {
        match self.harm_scale.as_str() {
            "harm_min" => HarmScaleParam::HarmonicMinor,
            "phrygian" => HarmScaleParam::Phrygian,
            "phryg_dom" => HarmScaleParam::PhrygianDom,
            "dorian" => HarmScaleParam::Dorian,
            "major" => HarmScaleParam::Major,
            _ => HarmScaleParam::NaturalMinor,
        }
    }

    #[cfg(feature = "plugin")]
    pub fn harm_interval_param(&self) -> HarmIntervalParam {
        match self.harm_interval.as_str() {
            "oct_down" => HarmIntervalParam::OctDown,
            "fifth_down" => HarmIntervalParam::FifthDown,
            "third_down" => HarmIntervalParam::ThirdDown,
            "fifth_up" => HarmIntervalParam::FifthUp,
            "sixth_up" => HarmIntervalParam::SixthUp,
            "oct_up" => HarmIntervalParam::OctUp,
            _ => HarmIntervalParam::ThirdUp,
        }
    }

    #[cfg(feature = "plugin")]
    pub fn delay_sync_param(&self) -> DelaySyncParam {
        match self.delay_sync.as_str() {
            "1/4" => DelaySyncParam::Quarter,
            "1/8d" => DelaySyncParam::DottedEighth,
            "1/8" => DelaySyncParam::Eighth,
            "1/4t" => DelaySyncParam::QuarterTriplet,
            _ => DelaySyncParam::Free,
        }
    }

    #[cfg(feature = "plugin")]
    pub fn trem_mode_param(&self) -> TremModeParam {
        match self.trem_mode.as_str() {
            "harmonic" => TremModeParam::Harmonic,
            "chop" => TremModeParam::Chop,
            _ => TremModeParam::Optical,
        }
    }

    #[cfg(feature = "plugin")]
    pub fn apply_to_vst_params(&self, params: &ObsidianParams, setter: &ParamSetter) {
        let mut p = self.clone();
        p.clamp_all();

        fn set_p<P: Param>(setter: &ParamSetter, param: &P, val: P::Plain) {
            setter.begin_set_parameter(param);
            setter.set_parameter(param, val);
            setter.end_set_parameter(param);
        }

        set_p(setter, &params.channel, p.channel_param());
        set_p(setter, &params.input_db, p.input_db);
        set_p(setter, &params.gate_thresh_db, p.gate_thresh_db);
        set_p(setter, &params.gate_release_ms, p.gate_release_ms);
        set_p(setter, &params.wah_enabled, p.wah_enabled);
        set_p(setter, &params.wah_auto_engage, p.wah_auto_engage);
        set_p(setter, &params.wah_pos, p.wah_pos);
        set_p(setter, &params.wah_q, p.wah_q);
        set_p(setter, &params.comp_enabled, p.comp_enabled);
        set_p(setter, &params.comp_amount, p.comp_amount);
        set_p(setter, &params.comp_mix, p.comp_mix);
        set_p(setter, &params.boost, p.boost);
        set_p(setter, &params.boost_mode, p.boost_mode_param());
        set_p(setter, &params.tight_hz, p.tight_hz);
        set_p(setter, &params.gain, p.gain);
        set_p(setter, &params.dual_amp_enabled, p.dual_amp_enabled);
        set_p(setter, &params.dual_amp_voice, p.dual_voice_param());
        set_p(setter, &params.dual_amp_blend, p.dual_amp_blend);
        set_p(setter, &params.bass, p.bass);
        set_p(setter, &params.mid, p.mid);
        set_p(setter, &params.treble, p.treble);
        set_p(setter, &params.depth, p.depth);
        set_p(setter, &params.presence, p.presence);
        set_p(setter, &params.oversample_4x, p.oversample_4x);
        set_p(setter, &params.mark_eq_enabled, p.mark_eq_enabled);
        set_p(setter, &params.mark_eq_80, p.mark_eq_80);
        set_p(setter, &params.mark_eq_240, p.mark_eq_240);
        set_p(setter, &params.mark_eq_750, p.mark_eq_750);
        set_p(setter, &params.mark_eq_2200, p.mark_eq_2200);
        set_p(setter, &params.mark_eq_6600, p.mark_eq_6600);
        set_p(setter, &params.cab_enabled, p.cab_enabled);
        set_p(setter, &params.builtin_cab, p.cab_preset_param());
        set_p(setter, &params.dual_cab_enabled, p.dual_cab_enabled);
        set_p(setter, &params.builtin_cab_b, p.cab_b_preset_param());
        set_p(setter, &params.cab_blend, p.cab_blend);
        set_p(setter, &params.cab_spread, p.cab_spread);
        set_p(setter, &params.cab_auto_align, p.cab_auto_align);
        set_p(setter, &params.chug_tamer, p.chug_tamer);
        set_p(setter, &params.room_thump, p.room_thump);
        set_p(setter, &params.doubler_enabled, p.doubler_enabled);
        set_p(setter, &params.doubler_spread_ms, p.doubler_spread_ms);
        set_p(setter, &params.chorus_enabled, p.chorus_enabled);
        set_p(setter, &params.chorus_mode, p.chorus_mode_param());
        set_p(setter, &params.chorus_rate_hz, p.chorus_rate_hz);
        set_p(setter, &params.chorus_depth, p.chorus_depth);
        set_p(setter, &params.chorus_mix, p.chorus_mix);
        set_p(setter, &params.delay_enabled, p.delay_enabled);
        set_p(setter, &params.delay_sync, p.delay_sync_param());
        set_p(setter, &params.delay_time_ms, p.delay_time_ms);
        set_p(setter, &params.delay_feedback, p.delay_feedback);
        set_p(setter, &params.delay_mix, p.delay_mix);
        set_p(setter, &params.delay_duck, p.delay_duck);
        set_p(setter, &params.reverb_enabled, p.reverb_enabled);
        set_p(setter, &params.reverb_mode, p.reverb_mode_param());
        set_p(setter, &params.reverb_decay, p.reverb_decay);
        set_p(setter, &params.reverb_tone_hz, p.reverb_tone_hz);
        set_p(setter, &params.reverb_mix, p.reverb_mix);
        set_p(setter, &params.reverb_shimmer, p.reverb_shimmer);
        set_p(setter, &params.harm_enabled, p.harm_enabled);
        set_p(setter, &params.harm_key, p.harm_key);
        set_p(setter, &params.harm_scale, p.harm_scale_param());
        set_p(setter, &params.harm_interval, p.harm_interval_param());
        set_p(setter, &params.harm_mix, p.harm_mix);
        set_p(setter, &params.harm_spread, p.harm_spread);
        set_p(setter, &params.harm_twin_rig, p.harm_twin_rig);
        set_p(setter, &params.phaser_enabled, p.phaser_enabled);
        set_p(setter, &params.phaser_rate_hz, p.phaser_rate_hz);
        set_p(setter, &params.phaser_depth, p.phaser_depth);
        set_p(setter, &params.phaser_feedback, p.phaser_feedback);
        set_p(setter, &params.phaser_mix, p.phaser_mix);
        set_p(setter, &params.trem_enabled, p.trem_enabled);
        set_p(setter, &params.trem_mode, p.trem_mode_param());
        set_p(setter, &params.trem_rate_hz, p.trem_rate_hz);
        set_p(setter, &params.trem_depth, p.trem_depth);
        set_p(setter, &params.trem_stereo, p.trem_stereo);
        set_p(setter, &params.output_db, p.output_db);
    }

    /// Curated starter factory presets shared identically by VST3/CLAP and `obsidian-rack` PWA.
    pub fn factory_preset_catalog() -> &'static [(&'static str, &'static str)] {
        &[
            ("modern_rhythm", "Modern 7-String Rhythm"),
            ("low_tuning_wall", "Low-Tuning Dual Wall"),
            ("tech_grind", "Old-School Tech Grind"),
            ("atmospheric_black", "Atmospheric Black"),
            ("liquid_lead", "Singing Liquid Lead"),
            ("shimmer_clean", "Ambient Shimmer Clean"),
            ("acoustic_hall", "Acoustic Hall"),
        ]
    }

    /// Build one of the built-in curated factory presets by stable ID.
    pub fn factory_preset(id: &str) -> Option<Self> {
        let mut p = Self::default();
        match id {
            "modern_rhythm" => {
                p.apply_channel_defaults("rhythm");
                p.name = Some("Modern 7-String Rhythm".to_string());
                p.apply_mark_eq_preset("loomis");
                p.doubler_enabled = true;
                p.doubler_spread_ms = 14.0;
                Some(p)
            }
            "low_tuning_wall" => {
                p.apply_channel_defaults("rhythm");
                p.name = Some("Low-Tuning Dual Wall".to_string());
                p.boost = true;
                p.boost_mode = "grind33".to_string();
                p.tight_hz = 255.0;
                p.gain = 0.64;
                p.dual_amp_enabled = true;
                p.dual_amp_voice = "valvestate_8100".to_string();
                p.dual_amp_blend = 0.45;
                p.bass = 0.44;
                p.mid = 0.50;
                p.treble = 0.52;
                p.depth = 0.40;
                p.presence = 0.52;
                p.mark_eq_enabled = true;
                p.mark_eq_80 = 2.0;
                p.mark_eq_240 = -2.5;
                p.mark_eq_750 = -1.5;
                p.mark_eq_2200 = 3.0;
                p.mark_eq_6600 = 1.0;
                p.chug_tamer = 0.70;
                p.doubler_enabled = true;
                p.doubler_spread_ms = 16.0;
                p.reverb_enabled = false;
                p.output_db = -1.0;
                Some(p)
            }
            "tech_grind" => {
                p.apply_channel_defaults("rhythm");
                p.name = Some("Old-School Tech Grind".to_string());
                p.boost = true;
                p.boost_mode = "od808".to_string();
                p.tight_hz = 215.0;
                p.gain = 0.62;
                p.dual_amp_enabled = true;
                p.dual_amp_voice = "valvestate_8100".to_string();
                p.dual_amp_blend = 0.68;
                p.bass = 0.42;
                p.mid = 0.56;
                p.treble = 0.54;
                p.depth = 0.34;
                p.presence = 0.54;
                p.mark_eq_enabled = true;
                p.mark_eq_80 = 1.5;
                p.mark_eq_240 = -2.0;
                p.mark_eq_750 = 1.5;
                p.mark_eq_2200 = 3.5;
                p.mark_eq_6600 = 1.0;
                p.chug_tamer = 0.60;
                p.doubler_enabled = true;
                p.doubler_spread_ms = 13.0;
                p.reverb_enabled = false;
                p.output_db = -2.0;
                Some(p)
            }
            "atmospheric_black" => {
                p.apply_channel_defaults("crunch");
                p.name = Some("Atmospheric Black".to_string());
                p.boost = true;
                p.boost_mode = "rat_fuzz".to_string();
                p.tight_hz = 105.0;
                p.gain = 0.66;
                p.bass = 0.54;
                p.mid = 0.46;
                p.treble = 0.44;
                p.depth = 0.56;
                p.presence = 0.44;
                p.mark_eq_enabled = true;
                p.mark_eq_80 = 1.0;
                p.mark_eq_240 = 2.0;
                p.mark_eq_750 = 0.5;
                p.mark_eq_2200 = -1.5;
                p.mark_eq_6600 = -1.0;
                p.chug_tamer = 0.15;
                p.doubler_enabled = true;
                p.doubler_spread_ms = 14.0;
                p.reverb_enabled = true;
                p.reverb_decay = 0.82;
                p.reverb_tone_hz = 3200.0;
                p.reverb_mix = 0.36;
                Some(p)
            }
            "liquid_lead" => {
                p.apply_channel_defaults("lead");
                p.name = Some("Singing Liquid Lead".to_string());
                p.boost = true;
                p.boost_mode = "od808".to_string();
                p.gain = 0.66;
                p.mid = 0.56;
                p.presence = 0.52;
                p.mark_eq_enabled = true;
                p.mark_eq_80 = 0.5;
                p.mark_eq_240 = -1.5;
                p.mark_eq_750 = 2.0;
                p.mark_eq_2200 = 2.0;
                p.mark_eq_6600 = -0.5;
                p.doubler_enabled = true;
                p.doubler_spread_ms = 11.0;
                p.delay_enabled = true;
                p.delay_time_ms = 390.0;
                p.delay_feedback = 0.34;
                p.delay_mix = 0.28;
                p.delay_duck = 0.70;
                p.reverb_enabled = true;
                p.reverb_decay = 0.65;
                p.reverb_mix = 0.24;
                Some(p)
            }
            "shimmer_clean" => {
                p.apply_channel_defaults("clean");
                p.name = Some("Ambient Shimmer Clean".to_string());
                p.comp_enabled = true;
                p.comp_amount = 0.45;
                p.comp_mix = 0.65;
                p.doubler_enabled = true;
                p.doubler_spread_ms = 12.0;
                p.chorus_enabled = true;
                p.chorus_rate_hz = 0.55;
                p.chorus_depth = 0.52;
                p.chorus_mix = 0.36;
                p.delay_enabled = true;
                p.delay_time_ms = 375.0;
                p.delay_feedback = 0.40;
                p.delay_mix = 0.28;
                p.delay_duck = 0.45;
                p.reverb_enabled = true;
                p.reverb_decay = 0.78;
                p.reverb_mix = 0.34;
                p.reverb_shimmer = 0.28;
                Some(p)
            }
            "acoustic_hall" => {
                p.apply_channel_defaults("acoustic");
                p.name = Some("Acoustic Hall".to_string());
                p.comp_enabled = true;
                p.comp_amount = 0.35;
                p.comp_mix = 0.60;
                p.doubler_enabled = true;
                p.doubler_spread_ms = 12.0;
                p.reverb_enabled = true;
                p.reverb_decay = 0.72;
                p.reverb_tone_hz = 4800.0;
                p.reverb_mix = 0.30;
                Some(p)
            }
            _ => None,
        }
    }

    pub fn to_json_pretty(&self) -> Result<String, String> {
        serde_json::to_string_pretty(self).map_err(|e| format!("JSON serialize error: {e}"))
    }

    pub fn from_json(txt: &str) -> Result<Self, String> {
        let mut p: Self =
            serde_json::from_str(txt).map_err(|e| format!("Invalid Obsidian-7 preset JSON: {e}"))?;
        p.clamp_all();
        Ok(p)
    }
}

#[inline]
fn clamp_finite(v: f32, min: f32, max: f32, default: f32) -> f32 {
    if v.is_finite() {
        v.clamp(min, max)
    } else {
        default
    }
}

fn canonical_boost_mode(s: &str) -> &'static str {
    match s.trim().to_ascii_lowercase().as_str() {
        "grind33" => "grind33",
        "tc_pre" => "tc_pre",
        "rat_fuzz" => "rat_fuzz",
        _ => "od808",
    }
}

fn canonical_dual_voice(s: &str) -> &'static str {
    match s.trim().to_ascii_lowercase().as_str() {
        "recto_modern" => "recto_modern",
        "clean_clarity" => "clean_clarity",
        "valvestate_8100" => "valvestate_8100",
        _ => "grind_5150",
    }
}

fn canonical_builtin_cab(s: &str) -> &'static str {
    match s.trim().to_ascii_lowercase().as_str() {
        "shadow_dark" => "shadow_dark",
        "glass_open" => "glass_open",
        "alnico_blue" => "alnico_blue",
        "greenback_4x12" => "greenback_4x12",
        "acoustic_dread" => "acoustic_dread",
        "acoustic_concert" => "acoustic_concert",
        _ => "obsidian_v30",
    }
}

fn canonical_chorus_mode(s: &str) -> &'static str {
    match s.trim().to_ascii_lowercase().as_str() {
        "jc120" => "jc120",
        _ => "stereo",
    }
}

fn canonical_reverb_mode(s: &str) -> &'static str {
    match s.trim().to_ascii_lowercase().as_str() {
        "spring" => "spring",
        _ => "hall",
    }
}

fn canonical_harm_scale(s: &str) -> &'static str {
    match s.trim().to_ascii_lowercase().as_str() {
        "harm_min" => "harm_min",
        "phrygian" => "phrygian",
        "phryg_dom" => "phryg_dom",
        "dorian" => "dorian",
        "major" => "major",
        _ => "nat_min",
    }
}

fn canonical_harm_interval(s: &str) -> &'static str {
    match s.trim().to_ascii_lowercase().as_str() {
        "oct_down" => "oct_down",
        "fifth_down" => "fifth_down",
        "third_down" => "third_down",
        "fifth_up" => "fifth_up",
        "sixth_up" => "sixth_up",
        "oct_up" => "oct_up",
        _ => "third_up",
    }
}

fn canonical_trem_mode(s: &str) -> &'static str {
    match s.trim().to_ascii_lowercase().as_str() {
        "harmonic" => "harmonic",
        "chop" => "chop",
        _ => "optical",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vst_preset_json_roundtrip_and_clamping() {
        let preset = ObsidianPreset {
            name: Some("Nevermore Lead".to_string()),
            channel: "lead".to_string(),
            gain: 0.74,
            mark_eq_enabled: true,
            mark_eq_750: -4.5,
            delay_enabled: true,
            delay_time_ms: 410.0,
            trem_enabled: true,
            trem_mode: "harmonic".to_string(),
            ..Default::default()
        };

        let json = preset.to_json_pretty().expect("serialize preset");
        let parsed = ObsidianPreset::from_json(&json).expect("deserialize preset");
        assert_eq!(parsed.channel, "lead");
        assert!((parsed.gain - 0.74).abs() < 1e-6);
        assert!((parsed.mark_eq_750 + 4.5).abs() < 1e-6);
        assert!(parsed.delay_enabled);
        assert!((parsed.delay_time_ms - 410.0).abs() < 1e-6);
        assert_eq!(parsed.trem_mode, "harmonic");
        assert_eq!(parsed.trem_mode_enum(), TremMode::Harmonic);
    }

    #[cfg(feature = "rack")]
    #[test]
    fn vst_preset_and_rack_params_are_bidirectionally_compatible() {
        use crate::rack::state::RackParams;

        // 1. VST Preset -> RackParams (preserves rack FOH/IEM routing defaults!)
        let vst = ObsidianPreset {
            channel: "lead".to_string(),
            gain: 0.76,
            mark_eq_enabled: true,
            mark_eq_2200: 3.5,
            builtin_cab: "shadow_dark".to_string(),
            ..Default::default()
        };
        let vst_json = vst.to_json_pretty().unwrap();

        let rack: RackParams = serde_json::from_str(&vst_json).unwrap();
        assert_eq!(rack.channel, "lead");
        assert!((rack.gain - 0.76).abs() < 1e-6);
        assert!(rack.mark_eq_enabled);
        assert!((rack.mark_eq_2200 - 3.5).abs() < 1e-6);
        assert_eq!(rack.builtin_cab, "shadow_dark");
        assert!(!rack.foh_room_thump);
        assert!(rack.iem_room_thump);

        // 2. RackParams -> VST Preset
        let rack_json = serde_json::to_string_pretty(&rack).unwrap();
        let back = ObsidianPreset::from_json(&rack_json).unwrap();
        assert_eq!(back.channel, "lead");
        assert!((back.gain - 0.76).abs() < 1e-6);
        assert_eq!(back.builtin_cab, "shadow_dark");
    }

    #[test]
    fn factory_presets_all_build_and_roundtrip() {
        let catalog = ObsidianPreset::factory_preset_catalog();
        assert_eq!(catalog.len(), 7);
        for &(id, label) in catalog {
            let p = ObsidianPreset::factory_preset(id).expect("factory preset exists");
            assert_eq!(p.name.as_deref(), Some(label));
            assert!(
                p.doubler_enabled,
                "factory preset '{id}' should have stereo doubler enabled by default"
            );
            let json = p.to_json_pretty().expect("serialize");
            let parsed = ObsidianPreset::from_json(&json).expect("deserialize");
            assert_eq!(parsed.channel, p.channel);
            assert_eq!(parsed.boost_mode, p.boost_mode);
            assert_eq!(parsed.dual_amp_voice, p.dual_amp_voice);
            assert_eq!(parsed.builtin_cab, p.builtin_cab);
        }
    }

    #[test]
    fn channel_strip_roundtrips_amp_eq_cab_and_leaves_fx_and_rig_shared() {
        let mut p = ObsidianPreset {
            // Shared rig & FX controls
            input_db: 4.5,
            output_db: -3.0,
            oversample_4x: false,
            cab_enabled: false,
            room_thump: true,
            delay_enabled: true,
            delay_time_ms: 415.0,
            reverb_enabled: true,
            // Per-channel Rhythm Amp + EQ & Cab settings
            gain: 0.88,
            comp_enabled: true,
            comp_amount: 0.72,
            dual_amp_enabled: true,
            dual_amp_voice: "valvestate_8100".to_string(),
            mark_eq_enabled: true,
            mark_eq_750: -6.0,
            dual_cab_enabled: true,
            builtin_cab_b: "shadow_dark".to_string(),
            chug_tamer: 0.77,
            gate_thresh_db: -50.0,
            ..Default::default()
        };

        let mut bank = ChannelBank::default();
        *bank.get_mut("rhythm") = p.capture_channel_strip();

        // Switch to Clean
        p.channel = "clean".to_string();
        p.apply_channel_strip(bank.get("clean"));
        assert!((p.gain - 0.38).abs() < 1e-5);
        assert!(!p.comp_enabled);
        assert!(!p.dual_amp_enabled);
        assert!(!p.mark_eq_enabled);
        assert!(!p.dual_cab_enabled);
        assert_eq!(p.builtin_cab, "glass_open");
        // Shared controls must be completely untouched
        assert!((p.input_db - 4.5).abs() < 1e-5);
        assert!((p.output_db + 3.0).abs() < 1e-5);
        assert!(!p.oversample_4x);
        assert!(!p.cab_enabled);
        assert!(p.room_thump);
        assert!(p.delay_enabled);
        assert!((p.delay_time_ms - 415.0).abs() < 1e-5);
        assert!(p.reverb_enabled);

        // Switch back to Rhythm -> every per-channel tweak returns verbatim
        p.channel = "rhythm".to_string();
        p.apply_channel_strip(bank.get("rhythm"));
        assert!((p.gain - 0.88).abs() < 1e-5);
        assert!(p.comp_enabled);
        assert!((p.comp_amount - 0.72).abs() < 1e-5);
        assert!(p.dual_amp_enabled);
        assert_eq!(p.dual_amp_voice, "valvestate_8100");
        assert!(p.mark_eq_enabled);
        assert!((p.mark_eq_750 + 6.0).abs() < 1e-5);
        assert!(p.dual_cab_enabled);
        assert_eq!(p.builtin_cab_b, "shadow_dark");
        assert!((p.chug_tamer - 0.77).abs() < 1e-5);
        assert!((p.gate_thresh_db + 50.0).abs() < 1e-5);
    }

    #[test]
    fn all_channel_defaults_center_tone_and_power_knobs_at_noon() {
        for ch in ["acoustic", "clean", "crunch", "rhythm", "lead"] {
            let s = ChannelStrip::default_for(ch);
            assert!((s.bass - 0.50).abs() < 1e-6, "{ch} bass != 0.50");
            assert!((s.mid - 0.50).abs() < 1e-6, "{ch} mid != 0.50");
            assert!((s.treble - 0.50).abs() < 1e-6, "{ch} treble != 0.50");
            assert!((s.depth - 0.50).abs() < 1e-6, "{ch} depth != 0.50");
            assert!((s.presence - 0.50).abs() < 1e-6, "{ch} presence != 0.50");
        }
    }

    #[test]
    fn clamp_all_canonicalizes_enum_strings_and_sanitizes_non_finite_floats() {
        let mut p = ObsidianPreset {
            channel: "  LEAD ".to_string(),
            boost_mode: "invalid_boost".to_string(),
            dual_amp_voice: "  RECTO_MODERN ".to_string(),
            builtin_cab: "bogus_cab".to_string(),
            builtin_cab_b: "SHADOW_DARK".to_string(),
            delay_sync: " 1/8D ".to_string(),
            harm_scale: "unknown_scale".to_string(),
            harm_interval: "OCT_UP".to_string(),
            harm_key: 99,
            gain: f32::NAN,
            input_db: f32::INFINITY,
            ..Default::default()
        };
        p.clamp_all();
        assert_eq!(p.channel, "lead");
        assert_eq!(p.boost_mode, "od808");
        assert_eq!(p.dual_amp_voice, "recto_modern");
        assert_eq!(p.builtin_cab, "obsidian_v30");
        assert_eq!(p.builtin_cab_b, "shadow_dark");
        assert_eq!(p.delay_sync, "1/8d");
        assert_eq!(p.harm_scale, "nat_min");
        assert_eq!(p.harm_interval, "oct_up");
        assert_eq!(p.harm_key, 11);
        assert!(p.gain.is_finite());
        assert!(p.input_db.is_finite());

        let mut p_bad_ch = ObsidianPreset {
            channel: "djent_9000".to_string(),
            delay_sync: "1/32".to_string(),
            harm_interval: "ninth".to_string(),
            ..Default::default()
        };
        p_bad_ch.clamp_all();
        assert_eq!(p_bad_ch.channel, "rhythm");
        assert_eq!(p_bad_ch.delay_sync, "free");
        assert_eq!(p_bad_ch.harm_interval, "third_up");

        let mut strip = ChannelStrip {
            boost_mode: "RAT_FUZZ".to_string(),
            dual_amp_voice: "bogus".to_string(),
            builtin_cab: "GLASS_OPEN".to_string(),
            builtin_cab_b: "bogus_b".to_string(),
            gain: f32::NAN,
            ..Default::default()
        };
        strip.clamp_all();
        assert_eq!(strip.boost_mode, "rat_fuzz");
        assert_eq!(strip.dual_amp_voice, "grind_5150");
        assert_eq!(strip.builtin_cab, "glass_open");
        assert_eq!(strip.builtin_cab_b, "obsidian_v30");
        assert!(strip.gain.is_finite());
    }

    #[cfg(feature = "plugin")]
    #[test]
    fn from_vst_params_preserves_custom_cab_b_label() {
        let params = ObsidianParams::default();
        let preset = ObsidianPreset::from_vst_params(
            &params,
            "MyCustomCabA",
            "MyCustomCabB",
            Some("Test".to_string()),
        );
        assert_eq!(preset.active_ir_name, "MyCustomCabA");
        assert_eq!(preset.active_ir_b_name, "MyCustomCabB");
    }
}
