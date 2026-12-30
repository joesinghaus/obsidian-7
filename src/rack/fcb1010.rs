//! Stock-firmware **Behringer FCB1010** 2,352-byte SysEx (`.syx`) generator, parser,
//! Obsidian-7 pedalboard layout builder, and direct `midir` hardware MIDI OUT flasher.
//!
//! Format verified against Behringer FCB1010 stock v2.4/v2.5 firmware:
//! - Total length: **2,352 bytes**
//! - Header (`0..7`): `[0xF0, 0x00, 0x20, 0x32, 0x01, 0x0C, 0x0F]`
//! - 100 presets (10 banks × 10 pedals) × 16 raw bytes = 1,600 raw bytes, packed into
//!   8-byte MIDI-safe blocks (7 data bytes `[0..=127]` + 1 MSB flag byte carrying bits `0..=6`).
//! - Bit 7 enable polarity: `0` = enabled, `1` = disabled for `PC1..5`, `CNT1`, `CNT2`,
//!   `EXP A`, `EXP B`, `NOTE`; `1` = enabled for `Switch 1` & `Switch 2` relays.
//! - Global MIDI channel table at bytes `2311..=2321` (skipping MSB byte `2318`) and
//!   mirrored at `2331..=2341` (skipping MSB byte `2334`), global flags at `2329/2330/2334`,
//!   expression calibration at `2343..=2346`, and EOX `0xF7` at byte `2351`.

use crate::midi_map::{MidiCcAction, MidiMap};
use serde::{Deserialize, Serialize};

pub const FCB1010_SYSEX_LEN: usize = 2352;
pub const FCB1010_NUM_PRESETS: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FcbLayout {
    /// Bank 00: Bottom 1-4 = Scenes 1-4, Pedal 5 = Tap Tempo, Top 6-10 = Prev/Next Song, Boost, Delay, Tuner.
    /// Bank 01: Bottom 1-4 = Scenes 5-8, Pedal 5 = Tap Tempo, Top 6-10 = Mark EQ, Comp, Harmonizer, Reverb, Phaser.
    StageAllInOne,
    /// Bank 00: Pedals 1-10 = Scenes 1-10 (PC 0-9) directly.
    /// Bank 01: Prev/Next Song, Tap Tempo, Tuner, Boost, Mark EQ, Comp, Harmonizer, Delay, Reverb.
    TenScenes,
    /// Bank 00: Bottom 1-5 = All 5 Channels (Acoustic, Clean, Crunch, Rhythm, Lead),
    /// Top 6-10 = Boost, Mark EQ, Delay, Reverb, Tuner (ideal for Preset Mode / jamming).
    ChannelsAndStomps,
}

impl FcbLayout {
    pub fn from_str_id(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "ten_scenes" | "10_scenes" | "scenes" => Self::TenScenes,
            "channels_and_stomps" | "channels" | "jam" => Self::ChannelsAndStomps,
            _ => Self::StageAllInOne,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::StageAllInOne => "stage_all_in_one",
            Self::TenScenes => "ten_scenes",
            Self::ChannelsAndStomps => "channels_and_stomps",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::StageAllInOne => "Stage All-in-One",
            Self::TenScenes => "10 Scenes (Bank 00)",
            Self::ChannelsAndStomps => "5 Channels + Stomps",
        }
    }

    pub fn filename(self) -> &'static str {
        match self {
            Self::StageAllInOne => "obsidian7_fcb1010_stage.syx",
            Self::TenScenes => "obsidian7_fcb1010_10scenes.syx",
            Self::ChannelsAndStomps => "obsidian7_fcb1010_channels.syx",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fcb1010Preset {
    pub pc1_enabled: bool,
    pub pc1_program: u8,
    pub pc2_enabled: bool,
    pub pc2_program: u8,
    pub pc3_enabled: bool,
    pub pc3_program: u8,
    pub pc4_enabled: bool,
    pub pc4_program: u8,
    pub pc5_enabled: bool,
    pub pc5_program: u8,
    pub cc1_enabled: bool,
    pub cc1_controller: u8,
    pub cc1_value: u8,
    pub cc2_enabled: bool,
    pub cc2_controller: u8,
    pub cc2_value: u8,
    pub switch1_enabled: bool,
    pub switch2_enabled: bool,
    pub exp_a_enabled: bool,
    pub exp_a_controller: u8,
    pub exp_a_min: u8,
    pub exp_a_max: u8,
    pub exp_b_enabled: bool,
    pub exp_b_controller: u8,
    pub exp_b_min: u8,
    pub exp_b_max: u8,
    pub note_enabled: bool,
    pub note_value: u8,
}

impl Default for Fcb1010Preset {
    fn default() -> Self {
        Self {
            pc1_enabled: false,
            pc1_program: 0,
            pc2_enabled: false,
            pc2_program: 0,
            pc3_enabled: false,
            pc3_program: 0,
            pc4_enabled: false,
            pc4_program: 0,
            pc5_enabled: false,
            pc5_program: 0,
            cc1_enabled: false,
            cc1_controller: 0,
            cc1_value: 0,
            cc2_enabled: false,
            cc2_controller: 0,
            cc2_value: 0,
            switch1_enabled: false,
            switch2_enabled: false,
            exp_a_enabled: true,
            exp_a_controller: 4,
            exp_a_min: 0,
            exp_a_max: 127,
            exp_b_enabled: true,
            exp_b_controller: 7,
            exp_b_min: 0,
            exp_b_max: 127,
            note_enabled: false,
            note_value: 60,
        }
    }
}

impl Fcb1010Preset {
    pub fn with_expr(exp_a_cc: u8, exp_b_cc: u8) -> Self {
        Self {
            exp_a_enabled: true,
            exp_a_controller: exp_a_cc & 0x7F,
            exp_a_min: 0,
            exp_a_max: 127,
            exp_b_enabled: true,
            exp_b_controller: exp_b_cc & 0x7F,
            exp_b_min: 0,
            exp_b_max: 127,
            ..Self::default()
        }
    }

    pub fn set_pc1(&mut self, program: u8) {
        self.pc1_enabled = true;
        self.pc1_program = program & 0x7F;
    }

    /// Stock FCB1010 stompbox toggle: sets CNT1=127 and CNT2=0 on the same CC so alternating
    /// presses flip the effect ON and OFF cleanly.
    pub fn set_cc_toggle(&mut self, cc: u8) {
        let cc7 = cc & 0x7F;
        self.cc1_enabled = true;
        self.cc1_controller = cc7;
        self.cc1_value = 127;
        self.cc2_enabled = true;
        self.cc2_controller = cc7;
        self.cc2_value = 0;
    }

    /// Momentary/trigger CC (e.g. Tap Tempo, Prev Song, Next Song): sends `127` on every press.
    pub fn set_cc_trigger(&mut self, cc: u8) {
        self.cc1_enabled = true;
        self.cc1_controller = cc & 0x7F;
        self.cc1_value = 127;
        self.cc2_enabled = false;
        self.cc2_controller = 0;
        self.cc2_value = 0;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fcb1010Config {
    pub presets: Vec<Fcb1010Preset>,
    /// 0-based MIDI channels (`0..=15` -> MIDI Ch `1..=16`) for each global function slot.
    pub pc1_midi_channel: u8,
    pub pc2_midi_channel: u8,
    pub pc3_midi_channel: u8,
    pub pc4_midi_channel: u8,
    pub pc5_midi_channel: u8,
    pub cc1_midi_channel: u8,
    pub cc2_midi_channel: u8,
    pub exp_a_midi_channel: u8,
    pub exp_b_midi_channel: u8,
    pub note_midi_channel: u8,
    pub direct_select: bool,
    pub running_status: bool,
    pub merge: bool,
    pub switch1_invert: bool,
    pub switch2_invert: bool,
    pub exp_a_cal_min: u8,
    pub exp_a_cal_max: u8,
    pub exp_b_cal_min: u8,
    pub exp_b_cal_max: u8,
}

impl Fcb1010Config {
    pub fn new(midi_channel_0_based: u8, exp_a_cc: u8, exp_b_cc: u8) -> Self {
        let ch = midi_channel_0_based & 0x0F;
        Self {
            presets: (0..FCB1010_NUM_PRESETS)
                .map(|_| Fcb1010Preset::with_expr(exp_a_cc, exp_b_cc))
                .collect(),
            pc1_midi_channel: ch,
            pc2_midi_channel: ch,
            pc3_midi_channel: ch,
            pc4_midi_channel: ch,
            pc5_midi_channel: ch,
            cc1_midi_channel: ch,
            cc2_midi_channel: ch,
            exp_a_midi_channel: ch,
            exp_b_midi_channel: ch,
            note_midi_channel: ch,
            direct_select: false,
            running_status: true,
            merge: true,
            switch1_invert: false,
            switch2_invert: false,
            exp_a_cal_min: 0,
            exp_a_cal_max: 127,
            exp_b_cal_min: 0,
            exp_b_cal_max: 127,
        }
    }

    /// Encode this 100-preset configuration into an exact 2,352-byte stock FCB1010 SysEx dump.
    pub fn encode_sysex(&self) -> [u8; FCB1010_SYSEX_LEN] {
        let mut data = [0u8; FCB1010_SYSEX_LEN];
        data[0] = 0xF0;
        data[1] = 0x00;
        data[2] = 0x20;
        data[3] = 0x32;
        data[4] = 0x01;
        data[5] = 0x0C;
        data[6] = 0x0F;

        // 1. Pack all 100 × 16 MSB enable/relay flags into the 8th byte of each 8-byte packet
        //    starting at offset 14 (bit 0..6 of each MSB byte).
        let mut flag_off = 14usize;
        let mut bit = 0u8;
        let mut push_flag = |data: &mut [u8; FCB1010_SYSEX_LEN], val: bool| {
            if val {
                data[flag_off] |= 1u8 << bit;
            }
            bit += 1;
            if bit > 6 {
                bit = 0;
                flag_off += 8;
            }
        };

        for idx in 0..FCB1010_NUM_PRESETS {
            let p = self.presets.get(idx).cloned().unwrap_or_default();
            push_flag(&mut data, !p.pc1_enabled);
            push_flag(&mut data, !p.pc2_enabled);
            push_flag(&mut data, !p.pc3_enabled);
            push_flag(&mut data, !p.pc4_enabled);
            push_flag(&mut data, !p.pc5_enabled);
            push_flag(&mut data, !p.cc1_enabled);
            push_flag(&mut data, p.switch1_enabled);
            push_flag(&mut data, !p.cc2_enabled);
            push_flag(&mut data, p.switch2_enabled);
            push_flag(&mut data, !p.exp_a_enabled);
            push_flag(&mut data, false);
            push_flag(&mut data, false);
            push_flag(&mut data, !p.exp_b_enabled);
            push_flag(&mut data, false);
            push_flag(&mut data, false);
            push_flag(&mut data, !p.note_enabled);
        }

        // 2. Pack all 100 × 16 7-bit parameter bytes starting at offset 7, skipping every MSB byte.
        let mut val_off = 7usize;
        let mut push_val = |data: &mut [u8; FCB1010_SYSEX_LEN], v: u8| {
            data[val_off] = v & 0x7F;
            val_off += 1;
            if (val_off - 6).is_multiple_of(8) {
                val_off += 1;
            }
        };

        for idx in 0..FCB1010_NUM_PRESETS {
            let p = self.presets.get(idx).cloned().unwrap_or_default();
            push_val(&mut data, p.pc1_program);
            push_val(&mut data, p.pc2_program);
            push_val(&mut data, p.pc3_program);
            push_val(&mut data, p.pc4_program);
            push_val(&mut data, p.pc5_program);
            push_val(&mut data, p.cc1_controller);
            push_val(&mut data, p.cc1_value);
            push_val(&mut data, p.cc2_controller);
            push_val(&mut data, p.cc2_value);
            push_val(&mut data, p.exp_a_controller);
            push_val(&mut data, p.exp_a_min);
            push_val(&mut data, p.exp_a_max);
            push_val(&mut data, p.exp_b_controller);
            push_val(&mut data, p.exp_b_min);
            push_val(&mut data, p.exp_b_max);
            push_val(&mut data, p.note_value);
        }

        // 3. Global MIDI channels (primary + mirrored block) & global flags
        data[2311] = self.pc1_midi_channel & 0x0F;
        data[2312] = self.pc2_midi_channel & 0x0F;
        data[2313] = self.pc3_midi_channel & 0x0F;
        data[2314] = self.pc4_midi_channel & 0x0F;
        data[2315] = self.pc5_midi_channel & 0x0F;
        data[2316] = self.cc1_midi_channel & 0x0F;
        data[2317] = self.cc2_midi_channel & 0x0F;
        data[2319] = self.exp_a_midi_channel & 0x0F;
        data[2320] = self.exp_b_midi_channel & 0x0F;
        data[2321] = self.note_midi_channel & 0x0F;

        data[2331] = self.pc1_midi_channel & 0x0F;
        data[2332] = self.pc2_midi_channel & 0x0F;
        data[2333] = self.pc3_midi_channel & 0x0F;
        data[2335] = self.pc4_midi_channel & 0x0F;
        data[2336] = self.pc5_midi_channel & 0x0F;
        data[2337] = self.cc1_midi_channel & 0x0F;
        data[2338] = self.cc2_midi_channel & 0x0F;
        data[2339] = self.exp_a_midi_channel & 0x0F;
        data[2340] = self.exp_b_midi_channel & 0x0F;
        data[2341] = self.note_midi_channel & 0x0F;

        data[2329] = if self.switch2_invert { 64 } else { 0 };
        let mut gflags = 0u8;
        if self.direct_select {
            gflags |= 2;
        }
        if self.running_status {
            gflags |= 4;
        }
        if self.merge {
            gflags |= 16;
        }
        data[2330] = gflags;
        data[2334] = 3 | if self.switch1_invert { 4 } else { 0 };

        data[2343] = self.exp_a_cal_min & 0x7F;
        data[2344] = self.exp_a_cal_max & 0x7F;
        data[2345] = self.exp_b_cal_min & 0x7F;
        data[2346] = self.exp_b_cal_max & 0x7F;

        data[FCB1010_SYSEX_LEN - 1] = 0xF7;
        data
    }

    /// Parse a 2,352-byte stock FCB1010 SysEx dump back into `Fcb1010Config`.
    pub fn decode_sysex(data: &[u8]) -> Result<Self, String> {
        if data.len() != FCB1010_SYSEX_LEN {
            return Err(format!(
                "Expected {} SysEx bytes, got {}",
                FCB1010_SYSEX_LEN,
                data.len()
            ));
        }
        if data[0] != 0xF0
            || data[1] != 0x00
            || data[2] != 0x20
            || data[3] != 0x32
            || data[5] != 0x0C
            || data[6] != 0x0F
            || data[FCB1010_SYSEX_LEN - 1] != 0xF7
        {
            return Err("Not a valid Behringer FCB1010 SysEx memory dump".to_string());
        }

        let mut presets = vec![Fcb1010Preset::default(); FCB1010_NUM_PRESETS];
        let mut flag_off = 14usize;
        let mut bit = 0u8;
        let mut pop_flag = |invert: bool| -> bool {
            let raw = (data[flag_off] & (1u8 << bit)) != 0;
            bit += 1;
            if bit > 6 {
                bit = 0;
                flag_off += 8;
            }
            if invert { !raw } else { raw }
        };

        for p in &mut presets {
            p.pc1_enabled = pop_flag(true);
            p.pc2_enabled = pop_flag(true);
            p.pc3_enabled = pop_flag(true);
            p.pc4_enabled = pop_flag(true);
            p.pc5_enabled = pop_flag(true);
            p.cc1_enabled = pop_flag(true);
            p.switch1_enabled = pop_flag(false);
            p.cc2_enabled = pop_flag(true);
            p.switch2_enabled = pop_flag(false);
            p.exp_a_enabled = pop_flag(true);
            let _ = pop_flag(false);
            let _ = pop_flag(false);
            p.exp_b_enabled = pop_flag(true);
            let _ = pop_flag(false);
            let _ = pop_flag(false);
            p.note_enabled = pop_flag(true);
        }

        let mut val_off = 7usize;
        let mut pop_val = || -> u8 {
            let v = data[val_off];
            val_off += 1;
            if (val_off - 6).is_multiple_of(8) {
                val_off += 1;
            }
            v
        };

        for p in &mut presets {
            p.pc1_program = pop_val();
            p.pc2_program = pop_val();
            p.pc3_program = pop_val();
            p.pc4_program = pop_val();
            p.pc5_program = pop_val();
            p.cc1_controller = pop_val();
            p.cc1_value = pop_val();
            p.cc2_controller = pop_val();
            p.cc2_value = pop_val();
            p.exp_a_controller = pop_val();
            p.exp_a_min = pop_val();
            p.exp_a_max = pop_val();
            p.exp_b_controller = pop_val();
            p.exp_b_min = pop_val();
            p.exp_b_max = pop_val();
            p.note_value = pop_val();
        }

        Ok(Self {
            presets,
            pc1_midi_channel: data[2311],
            pc2_midi_channel: data[2312],
            pc3_midi_channel: data[2313],
            pc4_midi_channel: data[2314],
            pc5_midi_channel: data[2315],
            cc1_midi_channel: data[2316],
            cc2_midi_channel: data[2317],
            exp_a_midi_channel: data[2319],
            exp_b_midi_channel: data[2320],
            note_midi_channel: data[2321],
            direct_select: (data[2330] & 2) != 0,
            running_status: (data[2330] & 4) != 0,
            merge: (data[2330] & 16) != 0,
            switch1_invert: (data[2334] & 4) != 0,
            switch2_invert: (data[2329] & 64) != 0,
            exp_a_cal_min: data[2343],
            exp_a_cal_max: data[2344],
            exp_b_cal_min: data[2345],
            exp_b_cal_max: data[2346],
        })
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct FcbPedalSummary {
    pub bank: u8,
    pub pedal: u8,
    pub label: String,
    pub midi: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct FcbLayoutPreview {
    pub id: String,
    pub label: String,
    pub filename: String,
    pub midi_channel: u8,
    pub exp_a: String,
    pub exp_b: String,
    pub bank0: Vec<FcbPedalSummary>,
    pub bank1: Vec<FcbPedalSummary>,
}

fn find_cc(map: &MidiMap, action: MidiCcAction, fallback: u8, used: &mut [bool; 128]) -> u8 {
    if let Some(cc) = map
        .cc
        .iter()
        .find_map(|(&cc, &act)| (act == action).then_some(cc))
    {
        if (cc as usize) < used.len() {
            used[cc as usize] = true;
        }
        return cc;
    }
    let fb = fallback & 0x7F;
    if !used[fb as usize] {
        used[fb as usize] = true;
        return fb;
    }
    // Fallback CC is already assigned to another action — pick the first unused CC (1..=119)
    if let Some(free_cc) = (1..=119u8).find(|&cc| !used[cc as usize]) {
        used[free_cc as usize] = true;
        return free_cc;
    }
    fb
}

fn find_pc(map: &MidiMap, channel_name: &str, fallback: u8) -> u8 {
    map.program_channels
        .iter()
        .find_map(|(&pc, name)| name.eq_ignore_ascii_case(channel_name).then_some(pc))
        .unwrap_or(fallback)
}

/// Build an FCB1010 configuration + human-readable Bank 00 / Bank 01 preview from the active `MidiMap`.
pub fn build_obsidian_layout(map: &MidiMap, layout: FcbLayout) -> (Fcb1010Config, FcbLayoutPreview) {
    let midi_ch_1based = map.midi_channel.unwrap_or(1).clamp(1, 16);
    let ch0 = midi_ch_1based - 1;

    let mut used_ccs = [false; 128];
    for &cc in map.cc.keys() {
        if (cc as usize) < used_ccs.len() {
            used_ccs[cc as usize] = true;
        }
    }

    let cc_wah = find_cc(map, MidiCcAction::Wah, 4, &mut used_ccs);
    let cc_swell = find_cc(map, MidiCcAction::VolumeSwell, 7, &mut used_ccs);
    let cc_boost = find_cc(map, MidiCcAction::Boost, 20, &mut used_ccs);
    let cc_mark_eq = find_cc(map, MidiCcAction::MarkEq, 21, &mut used_ccs);
    let cc_delay = find_cc(map, MidiCcAction::Delay, 24, &mut used_ccs);
    let cc_reverb = find_cc(map, MidiCcAction::Reverb, 25, &mut used_ccs);
    let cc_harm = find_cc(map, MidiCcAction::Harmonizer, 28, &mut used_ccs);
    let cc_phaser = find_cc(map, MidiCcAction::Phaser, 29, &mut used_ccs);
    let cc_comp = find_cc(map, MidiCcAction::Compressor, 33, &mut used_ccs);
    let cc_prev_song = find_cc(map, MidiCcAction::PrevSong, 31, &mut used_ccs);
    let cc_next_song = find_cc(map, MidiCcAction::NextSong, 32, &mut used_ccs);
    let cc_tap = find_cc(map, MidiCcAction::TapTempo, 64, &mut used_ccs);
    let cc_tuner = find_cc(map, MidiCcAction::Tuner, 65, &mut used_ccs);

    let mut cfg = Fcb1010Config::new(ch0, cc_wah, cc_swell);
    let mut bank0 = Vec::with_capacity(10);
    let mut bank1 = Vec::with_capacity(10);

    let set_pc = |cfg: &mut Fcb1010Config, bank: u8, pedal: u8, pc: u8, label: &str| {
        let idx = (bank as usize) * 10 + (pedal as usize - 1);
        cfg.presets[idx].set_pc1(pc);
        FcbPedalSummary {
            bank,
            pedal,
            label: label.to_string(),
            midi: format!("PC {pc}"),
        }
    };
    let set_trig = |cfg: &mut Fcb1010Config, bank: u8, pedal: u8, cc: u8, label: &str| {
        let idx = (bank as usize) * 10 + (pedal as usize - 1);
        cfg.presets[idx].set_cc_trigger(cc);
        FcbPedalSummary {
            bank,
            pedal,
            label: label.to_string(),
            midi: format!("CC {cc} (127)"),
        }
    };
    let set_tog = |cfg: &mut Fcb1010Config, bank: u8, pedal: u8, cc: u8, label: &str| {
        let idx = (bank as usize) * 10 + (pedal as usize - 1);
        cfg.presets[idx].set_cc_toggle(cc);
        FcbPedalSummary {
            bank,
            pedal,
            label: label.to_string(),
            midi: format!("CC {cc} (127/0)"),
        }
    };

    match layout {
        FcbLayout::StageAllInOne => {
            // Bank 00: Scenes 1-4 + Tap Tempo | Prev Song, Next Song, Boost, Delay, Tuner
            bank0.push(set_pc(&mut cfg, 0, 1, 0, "Scene 1"));
            bank0.push(set_pc(&mut cfg, 0, 2, 1, "Scene 2"));
            bank0.push(set_pc(&mut cfg, 0, 3, 2, "Scene 3"));
            bank0.push(set_pc(&mut cfg, 0, 4, 3, "Scene 4"));
            bank0.push(set_trig(&mut cfg, 0, 5, cc_tap, "Tap Tempo"));
            bank0.push(set_trig(&mut cfg, 0, 6, cc_prev_song, "Prev Song"));
            bank0.push(set_trig(&mut cfg, 0, 7, cc_next_song, "Next Song"));
            bank0.push(set_tog(&mut cfg, 0, 8, cc_boost, "Boost"));
            bank0.push(set_tog(&mut cfg, 0, 9, cc_delay, "Delay"));
            bank0.push(set_tog(&mut cfg, 0, 10, cc_tuner, "Stage Tuner"));

            // Bank 01: Scenes 5-8 + Tap Tempo | Mark EQ, Comp, Harmonizer, Reverb, Phaser
            bank1.push(set_pc(&mut cfg, 1, 1, 4, "Scene 5"));
            bank1.push(set_pc(&mut cfg, 1, 2, 5, "Scene 6"));
            bank1.push(set_pc(&mut cfg, 1, 3, 6, "Scene 7"));
            bank1.push(set_pc(&mut cfg, 1, 4, 7, "Scene 8"));
            bank1.push(set_trig(&mut cfg, 1, 5, cc_tap, "Tap Tempo"));
            bank1.push(set_tog(&mut cfg, 1, 6, cc_mark_eq, "Mark V EQ"));
            bank1.push(set_tog(&mut cfg, 1, 7, cc_comp, "Compressor"));
            bank1.push(set_tog(&mut cfg, 1, 8, cc_harm, "Harmonizer"));
            bank1.push(set_tog(&mut cfg, 1, 9, cc_reverb, "Reverb"));
            bank1.push(set_tog(&mut cfg, 1, 10, cc_phaser, "Phaser"));

            // Banks 02-09: Direct Scenes 1-10 (PC 0-9) for big songs
            for bank in 2..10u8 {
                for pedal in 1..=10u8 {
                    let _ = set_pc(&mut cfg, bank, pedal, pedal - 1, "Scene");
                }
            }
        }
        FcbLayout::TenScenes => {
            // Bank 00: Full 10 scenes directly under your feet (PC 0-9)
            for pedal in 1..=10u8 {
                bank0.push(set_pc(
                    &mut cfg,
                    0,
                    pedal,
                    pedal - 1,
                    &format!("Scene {pedal}"),
                ));
            }
            // Bank 01: Song navigation + core stomps
            bank1.push(set_trig(&mut cfg, 1, 1, cc_prev_song, "Prev Song"));
            bank1.push(set_trig(&mut cfg, 1, 2, cc_next_song, "Next Song"));
            bank1.push(set_trig(&mut cfg, 1, 3, cc_tap, "Tap Tempo"));
            bank1.push(set_tog(&mut cfg, 1, 4, cc_tuner, "Stage Tuner"));
            bank1.push(set_tog(&mut cfg, 1, 5, cc_boost, "Boost"));
            bank1.push(set_tog(&mut cfg, 1, 6, cc_mark_eq, "Mark V EQ"));
            bank1.push(set_tog(&mut cfg, 1, 7, cc_comp, "Compressor"));
            bank1.push(set_tog(&mut cfg, 1, 8, cc_harm, "Harmonizer"));
            bank1.push(set_tog(&mut cfg, 1, 9, cc_delay, "Delay"));
            bank1.push(set_tog(&mut cfg, 1, 10, cc_reverb, "Reverb"));

            for bank in 2..10u8 {
                for pedal in 1..=10u8 {
                    let _ = set_pc(&mut cfg, bank, pedal, pedal - 1, "Scene");
                }
            }
        }
        FcbLayout::ChannelsAndStomps => {
            // Bank 00: All 5 amp channels (bottom row) + 5 core stomps (top row)
            let pc_ac = find_pc(map, "acoustic", 0);
            let pc_cl = find_pc(map, "clean", 1);
            let pc_cr = find_pc(map, "crunch", 2);
            let pc_rh = find_pc(map, "rhythm", 3);
            let pc_ld = find_pc(map, "lead", 4);
            bank0.push(set_pc(&mut cfg, 0, 1, pc_ac, "Acoustic"));
            bank0.push(set_pc(&mut cfg, 0, 2, pc_cl, "Clean"));
            bank0.push(set_pc(&mut cfg, 0, 3, pc_cr, "Crunch"));
            bank0.push(set_pc(&mut cfg, 0, 4, pc_rh, "Rhythm"));
            bank0.push(set_pc(&mut cfg, 0, 5, pc_ld, "Lead"));
            bank0.push(set_tog(&mut cfg, 0, 6, cc_boost, "Boost"));
            bank0.push(set_tog(&mut cfg, 0, 7, cc_comp, "Compressor"));
            bank0.push(set_tog(&mut cfg, 0, 8, cc_delay, "Delay"));
            bank0.push(set_tog(&mut cfg, 0, 9, cc_reverb, "Reverb"));
            bank0.push(set_tog(&mut cfg, 0, 10, cc_tuner, "Stage Tuner"));

            // Bank 01: Extra FX + Tap Tempo + Song Nav
            bank1.push(set_trig(&mut cfg, 1, 1, cc_prev_song, "Prev Song"));
            bank1.push(set_trig(&mut cfg, 1, 2, cc_next_song, "Next Song"));
            bank1.push(set_trig(&mut cfg, 1, 3, cc_tap, "Tap Tempo"));
            bank1.push(set_tog(&mut cfg, 1, 4, cc_mark_eq, "Mark V EQ"));
            bank1.push(set_tog(&mut cfg, 1, 5, cc_harm, "Harmonizer"));
            bank1.push(set_tog(&mut cfg, 1, 6, cc_phaser, "Phaser"));
            bank1.push(set_tog(
                &mut cfg,
                1,
                7,
                find_cc(map, MidiCcAction::Tremolo, 30, &mut used_ccs),
                "Tremolo",
            ));
            bank1.push(set_tog(
                &mut cfg,
                1,
                8,
                find_cc(map, MidiCcAction::Chorus, 23, &mut used_ccs),
                "Chorus",
            ));
            bank1.push(set_tog(
                &mut cfg,
                1,
                9,
                find_cc(map, MidiCcAction::Doubler, 22, &mut used_ccs),
                "Doubler",
            ));
            bank1.push(set_tog(
                &mut cfg,
                1,
                10,
                find_cc(map, MidiCcAction::RoomThump, 26, &mut used_ccs),
                "Room Thump",
            ));

            for bank in 2..10u8 {
                for pedal in 1..=10u8 {
                    let _ = set_pc(&mut cfg, bank, pedal, pedal - 1, "Scene");
                }
            }
        }
    }

    let preview = FcbLayoutPreview {
        id: layout.id().to_string(),
        label: layout.label().to_string(),
        filename: layout.filename().to_string(),
        midi_channel: midi_ch_1based,
        exp_a: format!("CC {cc_wah} (Auto-Wah, 0-127)"),
        exp_b: format!("CC {cc_swell} (Vol Swell, 0-127)"),
        bank0,
        bank1,
    };
    (cfg, preview)
}

/// Enumerate available hardware/virtual MIDI output ports via `midir`.
pub fn list_midi_output_ports() -> Vec<String> {
    let Ok(out) = midir::MidiOutput::new("obsidian7-fcb-list") else {
        return Vec::new();
    };
    out.ports()
        .iter()
        .filter_map(|p| out.port_name(p).ok())
        .collect()
}

/// Transmit a 2,352-byte FCB1010 SysEx dump directly over a connected hardware MIDI OUT port.
pub fn send_sysex_to_midi_port(port_name: Option<&str>, sysex: &[u8]) -> Result<String, String> {
    if sysex.len() != FCB1010_SYSEX_LEN || sysex[0] != 0xF0 || sysex[sysex.len() - 1] != 0xF7 {
        return Err("Invalid FCB1010 SysEx payload".to_string());
    }
    let out = midir::MidiOutput::new("obsidian7-fcb-flash")
        .map_err(|e| format!("Failed initializing MIDI output: {e}"))?;
    let ports = out.ports();
    if ports.is_empty() {
        return Err(
            "No MIDI output ports found — connect your interface (e.g. Scarlett 4i4 / MOTU M4) first."
                .to_string(),
        );
    }

    let chosen = if let Some(target) = port_name.filter(|s| !s.trim().is_empty()) {
        let needle = target.to_ascii_lowercase();
        ports
            .iter()
            .find(|p| {
                out.port_name(p)
                    .map(|n| n == target || n.to_ascii_lowercase().contains(&needle))
                    .unwrap_or(false)
            })
            .ok_or_else(|| format!("MIDI output port '{target}' not found"))?
    } else {
        // Prefer real hardware MIDI interface over virtual IAC/Midi Through ports
        ports
            .iter()
            .find(|p| {
                out.port_name(p)
                    .map(|n| {
                        let l = n.to_ascii_lowercase();
                        !l.contains("through") && !l.contains("iac")
                    })
                    .unwrap_or(false)
            })
            .unwrap_or(&ports[0])
    };

    let resolved_name = out
        .port_name(chosen)
        .unwrap_or_else(|_| "MIDI OUT".to_string());
    let mut conn = out
        .connect(chosen, "obsidian7-sysex-tx")
        .map_err(|e| format!("Failed opening MIDI output '{resolved_name}': {e}"))?;
    conn.send(sysex)
        .map_err(|e| format!("Failed sending 2,352-byte SysEx to '{resolved_name}': {e}"))?;
    // Allow OS/USB-MIDI driver buffer to finish clocking out 2,352 bytes (~750 ms @ 31.25 kbaud DIN MIDI!)
    std::thread::sleep(std::time::Duration::from_millis(900));
    drop(conn);
    Ok(resolved_name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fcb1010_sysex_roundtrip_is_bit_exact_and_strictly_7bit_midi_safe() {
        let map = MidiMap::default();
        for layout in [
            FcbLayout::StageAllInOne,
            FcbLayout::TenScenes,
            FcbLayout::ChannelsAndStomps,
        ] {
            let (cfg, preview) = build_obsidian_layout(&map, layout);
            let syx = cfg.encode_sysex();

            assert_eq!(syx.len(), FCB1010_SYSEX_LEN);
            assert_eq!(syx[0], 0xF0);
            assert_eq!(&syx[1..7], &[0x00, 0x20, 0x32, 0x01, 0x0C, 0x0F]);
            assert_eq!(syx[FCB1010_SYSEX_LEN - 1], 0xF7);
            // Every interior payload byte must be strictly 7-bit (MSB == 0)
            for (i, &b) in syx[1..FCB1010_SYSEX_LEN - 1].iter().enumerate() {
                assert!(
                    b <= 0x7F,
                    "Byte {} exceeded 7-bit MIDI range: 0x{:02X} ({:?})",
                    i + 1,
                    b,
                    layout
                );
            }

            let decoded = Fcb1010Config::decode_sysex(&syx).expect("decode generated sysex");
            assert_eq!(decoded.presets.len(), FCB1010_NUM_PRESETS);
            assert_eq!(decoded, cfg, "Roundtrip mismatch for layout {:?}", layout);
            assert_eq!(preview.bank0.len(), 10);
            assert_eq!(preview.bank1.len(), 10);
        }
    }

    #[test]
    fn stage_layout_respects_custom_midi_map_ccs_and_channel() {
        let mut map = MidiMap {
            midi_channel: Some(3),
            ..Default::default()
        };
        map.cc.clear();
        map.cc.insert(11, MidiCcAction::Wah);
        map.cc.insert(7, MidiCcAction::VolumeSwell);
        map.cc.insert(50, MidiCcAction::Boost);
        map.cc.insert(55, MidiCcAction::Tuner);
        map.cc.insert(60, MidiCcAction::TapTempo);

        let (cfg, preview) = build_obsidian_layout(&map, FcbLayout::StageAllInOne);
        assert_eq!(cfg.pc1_midi_channel, 2); // 0-based Ch 3
        assert_eq!(cfg.cc1_midi_channel, 2);
        assert_eq!(preview.midi_channel, 3);
        // Pedal 5 = Tap Tempo (CC 60 trigger), Pedal 8 = Boost (CC 50 toggle), Pedal 10 = Tuner (CC 55 toggle)
        assert!(cfg.presets[4].cc1_enabled && !cfg.presets[4].cc2_enabled);
        assert_eq!(cfg.presets[4].cc1_controller, 60);
        assert_eq!(cfg.presets[7].cc1_controller, 50);
        assert_eq!(cfg.presets[7].cc2_controller, 50);
        assert_eq!(cfg.presets[7].cc1_value, 127);
        assert_eq!(cfg.presets[7].cc2_value, 0);
        assert_eq!(cfg.presets[9].cc1_controller, 55);
        assert_eq!(cfg.presets[0].exp_a_controller, 11);
        assert_eq!(cfg.presets[0].exp_b_controller, 7);
    }

    #[test]
    fn default_layout_compressor_cc33_matches_default_map_and_fallback_avoids_collisions() {
        let def = MidiMap::default();
        assert_eq!(def.cc.get(&33), Some(&MidiCcAction::Compressor));
        let (cfg_def, _) = build_obsidian_layout(&def, FcbLayout::StageAllInOne);
        // Bank 01 Pedal 7 (index 16) = Compressor -> CC 33
        assert_eq!(cfg_def.presets[16].cc1_controller, 33);

        // If Compressor is unmapped and CC 33 is bound to ClickToggle, Compressor must NOT reuse CC 33!
        let mut custom = MidiMap::default();
        custom.cc.insert(33, MidiCcAction::ClickToggle);
        let (cfg_custom, _) = build_obsidian_layout(&custom, FcbLayout::StageAllInOne);
        let comp_cc = cfg_custom.presets[16].cc1_controller;
        assert_ne!(comp_cc, 33, "fallback CC must not collide with mapped ClickToggle");
        assert!(
            !custom.cc.contains_key(&comp_cc),
            "fallback CC {comp_cc} should not collide with any existing mapped CC"
        );
    }
}
