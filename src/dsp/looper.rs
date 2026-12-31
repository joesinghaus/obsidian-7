//! Zero-Allocation Post-FX Stereo Wet Looper (60s stereo + 1-layer Undo/Redo).
//!
//! Designed for live stage use inside `obsidian-rack`:
//! - Sits **post-FX** (after Harmonizer/Phaser/Tremolo/Doubler/Chorus/Delay/Reverb)
//!   and **pre-limiter / pre-click**, so loops replay their original recorded wet tone
//!   even after switching amp channels or toggling pedals, and the IEM metronome click
//!   is never captured into the loop.
//! - **60 seconds stereo** (`f32`) with **O(1)-per-sample 1-layer Undo/Redo** using a
//!   generation-tagged dual-layer buffer (`base` + `layer` + `gen`), avoiding multi-MB
//!   `memcpy` spikes on the real-time audio thread.
//! - **1-switch Ditto-style workflow** (`RecPlay`):
//!   `Empty -> Recording -> Playing <-> Overdubbing` and `Stopped -> Playing`, plus
//!   **double-tap within 350 ms → Stop** with bit-exact rollback of the brief accidental
//!   overdub slice so double-tapping never pollutes your loop or destroys prior Undo state.
//! - **Click-free 6 ms raised-cosine crossfades** on loop-boundary wrap-around (using live
//!   tail overlap for zero volume dip), Play/Stop/Clear, Overdub punch-in/out, and Undo/Redo.

use crate::dsp::flush_denormal_f32;
use std::f32::consts::PI;

/// Maximum stereo loop duration in seconds (60s @ 48 kHz ≈ 49 MB total with Undo layer).
pub const MAX_LOOP_SECS: f32 = 60.0;
/// Raised-cosine crossfade duration for loop splice, Play/Stop/Clear, Overdub punch, and Undo.
const XFADE_SECS: f32 = 0.006;
/// Double-tap window for 1-switch Ditto-style `RecPlay` → `Stop`.
const DOUBLE_TAP_SECS: f32 = 0.350;
/// Minimum valid loop length so accidental tiny taps on Empty do not lock a short buzz.
const MIN_LOOP_SECS: f32 = 0.150;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum LooperState {
    Empty = 0,
    Recording = 1,
    Playing = 2,
    Overdubbing = 3,
    Stopped = 4,
}

impl LooperState {
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Empty => "empty",
            Self::Recording => "recording",
            Self::Playing => "playing",
            Self::Overdubbing => "overdubbing",
            Self::Stopped => "stopped",
        }
    }

    #[inline]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Recording,
            2 => Self::Playing,
            3 => Self::Overdubbing,
            4 => Self::Stopped,
            _ => Self::Empty,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum LooperCommand {
    /// 1-switch Ditto-style trigger (Rec / Play / Overdub; double-tap while Playing → Stop).
    RecPlay = 1,
    /// Dedicated Stop (never clears if already stopped).
    Stop = 2,
    /// 2-button MIDI pedal helper: Stop if active, Clear if already stopped.
    StopOrClear = 3,
    /// Immediately clear loop back to Empty (click-free fade-out).
    Clear = 4,
    /// Toggle Undo / Redo on the latest overdub layer.
    UndoRedo = 5,
}

impl LooperCommand {
    #[inline]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::RecPlay),
            2 => Some(Self::Stop),
            3 => Some(Self::StopOrClear),
            4 => Some(Self::Clear),
            5 => Some(Self::UndoRedo),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct LooperStatus {
    pub state: LooperState,
    pub pos_secs: f32,
    pub len_secs: f32,
    pub can_undo: bool,
    pub undone: bool,
    pub overdubs: u32,
}

#[derive(Debug, Clone, Copy, Default)]
struct RollbackFrame {
    idx: usize,
    base_l: f32,
    base_r: f32,
    layer_l: f32,
    layer_r: f32,
    layer_gen: u8,
}

/// Gentle ±6 dB headroom safety clamp when baking stacked overdub layers into `base`.
#[inline(always)]
fn bake_headroom(x: f32) -> f32 {
    if x.abs() <= 1.6 {
        x
    } else {
        let excess = x.abs() - 1.6;
        x.signum() * (1.6 + excess / (1.0 + excess * 0.8))
    }
}

#[inline(always)]
fn db_to_gain(db: f32) -> f32 {
    10.0_f32.powf(db * 0.05)
}

#[derive(Debug, Clone)]
pub struct StereoLooper {
    sr: f32,
    max_frames: usize,
    xfade_frames: usize,
    min_loop_frames: usize,
    double_tap_frames: usize,

    // Pre-allocated stereo loop storage (interleaved L, R) + per-frame overdub generation tag.
    base: Vec<f32>,
    layer: Vec<f32>,
    layer_gen: Vec<u8>,

    // Compact rollback buffer (~400 KB) for bit-exact Ditto double-tap Stop cancellation.
    rollback: Vec<RollbackFrame>,
    rollback_len: usize,
    rollback_armed: bool,
    rollback_prev_gen: u8,
    rollback_prev_can_undo: bool,
    rollback_prev_undone: bool,
    rollback_prev_overdubs: u32,

    state: LooperState,
    loop_len: usize,
    pos: usize,
    cur_gen: u8,
    discarded_gen: Option<u8>,
    can_undo: bool,
    undone: bool,
    overdubs: u32,

    samples_since_rec_play: usize,
    splice_pos: usize,
    splice_len: usize,
    ov_tail_rem: usize,
    ov_tail_len: usize,

    out_env: f32,
    ov_env: f32,
    undo_env: f32,
    level_smooth: f32,
    level_alpha: f32,
    env_step: f32,

    stopping_fade: bool,
    clear_hold_l: f32,
    clear_hold_r: f32,
    clear_fade_rem: usize,
    last_out_l: f32,
    last_out_r: f32,
}

impl StereoLooper {
    /// Allocate a full 60-second stereo looper with 1-layer Undo/Redo at `sample_rate`.
    pub fn new(sample_rate: f32) -> Self {
        Self::with_max_secs(sample_rate, MAX_LOOP_SECS)
    }

    /// Allocate a stereo looper with custom `max_secs` capacity (useful for fast unit tests).
    pub fn with_max_secs(sample_rate: f32, max_secs: f32) -> Self {
        let sr = sample_rate.max(8000.0);
        let max_frames = ((sr * max_secs.max(0.5)).round() as usize).max(4096);
        let xfade_frames = ((sr * XFADE_SECS).round() as usize).max(16);
        let min_loop_frames = ((sr * MIN_LOOP_SECS).round() as usize)
            .max(xfade_frames * 4)
            .min(max_frames / 2);
        let double_tap_frames = ((sr * DOUBLE_TAP_SECS).round() as usize).max(64);
        let rollback_cap = double_tap_frames + 128;

        Self {
            sr,
            max_frames,
            xfade_frames,
            min_loop_frames,
            double_tap_frames,
            base: vec![0.0_f32; max_frames * 2],
            layer: vec![0.0_f32; max_frames * 2],
            layer_gen: vec![0_u8; max_frames],
            rollback: vec![RollbackFrame::default(); rollback_cap],
            rollback_len: 0,
            rollback_armed: false,
            rollback_prev_gen: 0,
            rollback_prev_can_undo: false,
            rollback_prev_undone: false,
            rollback_prev_overdubs: 0,
            state: LooperState::Empty,
            loop_len: 0,
            pos: 0,
            cur_gen: 0,
            discarded_gen: None,
            can_undo: false,
            undone: false,
            overdubs: 0,
            samples_since_rec_play: double_tap_frames + 1,
            splice_pos: 0,
            splice_len: 0,
            ov_tail_rem: 0,
            ov_tail_len: 0,
            out_env: 0.0,
            ov_env: 0.0,
            undo_env: 1.0,
            level_smooth: 1.0,
            level_alpha: 1.0 - (-1.0 / (0.010 * sr)).exp(),
            env_step: 1.0 / xfade_frames as f32,
            stopping_fade: false,
            clear_hold_l: 0.0,
            clear_hold_r: 0.0,
            clear_fade_rem: 0,
            last_out_l: 0.0,
            last_out_r: 0.0,
        }
    }

    /// Current read-only status snapshot for telemetry/UI.
    #[inline]
    pub fn status(&self) -> LooperStatus {
        let len_frames = if self.state == LooperState::Recording {
            self.pos
        } else {
            self.loop_len
        };
        LooperStatus {
            state: self.state,
            pos_secs: self.pos as f32 / self.sr,
            len_secs: len_frames as f32 / self.sr,
            can_undo: self.can_undo,
            undone: self.undone,
            overdubs: self.overdubs,
        }
    }

    /// Apply a lock-free command from MIDI foot controller or PWA WebSocket.
    pub fn handle_command(&mut self, cmd: LooperCommand) {
        match cmd {
            LooperCommand::RecPlay => self.cmd_rec_play(),
            LooperCommand::Stop => self.cmd_stop(),
            LooperCommand::StopOrClear => self.cmd_stop_or_clear(),
            LooperCommand::Clear => self.cmd_clear(),
            LooperCommand::UndoRedo => self.cmd_undo_redo(),
        }
    }

    fn flush_discarded_gen(&mut self) {
        if let Some(dg) = self.discarded_gen.take() {
            for g in &mut self.layer_gen[..self.loop_len] {
                if *g == dg {
                    *g = 0;
                }
            }
        }
    }

    fn bake_all_layers(&mut self) {
        let dg = self.discarded_gen.take();
        for i in 0..self.loop_len {
            let g = self.layer_gen[i];
            if g != 0 && Some(g) != dg {
                let i2 = i * 2;
                self.base[i2] = bake_headroom(self.base[i2] + self.layer[i2]);
                self.base[i2 + 1] = bake_headroom(self.base[i2 + 1] + self.layer[i2 + 1]);
            }
            self.layer_gen[i] = 0;
        }
    }

    fn finish_recording_to_playing(&mut self) {
        self.loop_len = self.pos;
        self.pos = 0;
        self.state = LooperState::Playing;
        self.splice_pos = 0;
        self.splice_len = self.xfade_frames.min(self.loop_len / 4);
        self.out_env = 0.0;
        self.stopping_fade = false;
        self.samples_since_rec_play = self.double_tap_frames + 1;
    }

    fn cmd_rec_play(&mut self) {
        match self.state {
            LooperState::Empty => {
                self.state = LooperState::Recording;
                self.pos = 0;
                self.loop_len = 0;
                self.cur_gen = 0;
                self.discarded_gen = None;
                self.can_undo = false;
                self.undone = false;
                self.overdubs = 0;
                self.out_env = 0.0;
                self.ov_env = 0.0;
                self.undo_env = 1.0;
                self.splice_pos = 0;
                self.splice_len = 0;
                self.ov_tail_rem = 0;
                self.stopping_fade = false;
                self.rollback_armed = false;
                self.rollback_len = 0;
                self.samples_since_rec_play = 0;
            }
            LooperState::Recording => {
                if self.pos < self.min_loop_frames {
                    // Too short — cancel cleanly back to Empty
                    self.state = LooperState::Empty;
                    self.pos = 0;
                    self.loop_len = 0;
                    self.samples_since_rec_play = self.double_tap_frames + 1;
                } else {
                    self.finish_recording_to_playing();
                }
            }
            LooperState::Playing => {
                if self.loop_len == 0 {
                    self.state = LooperState::Empty;
                    return;
                }
                // Arm bit-exact rollback for the first 350 ms so a Ditto-style double-tap
                // immediately stops playback without leaving a 200 ms overdub artifact.
                self.rollback_len = 0;
                self.rollback_prev_gen = self.cur_gen;
                self.rollback_prev_can_undo = self.can_undo;
                self.rollback_prev_undone = self.undone;
                self.rollback_prev_overdubs = self.overdubs;
                self.rollback_armed = true;

                // If previous layer was undone, mark it discarded lazily (only purged after
                // double-tap window passes so double-tap Stop still preserves Redo state!).
                if self.undone && self.cur_gen != 0 {
                    self.discarded_gen = Some(self.cur_gen);
                }

                if self.cur_gen >= 250 {
                    self.bake_all_layers();
                    self.cur_gen = 1;
                } else {
                    self.cur_gen += 1;
                }

                self.state = LooperState::Overdubbing;
                self.undone = false;
                self.undo_env = 1.0;
                self.can_undo = true;
                self.overdubs = self.overdubs.saturating_add(1);
                self.ov_env = 0.0;
                self.ov_tail_rem = 0;
                self.stopping_fade = false;
                self.samples_since_rec_play = 0;
            }
            LooperState::Overdubbing => {
                if self.rollback_armed && self.samples_since_rec_play <= self.double_tap_frames {
                    // Ditto-style 1-switch DOUBLE-TAP → rollback accidental slice & STOP!
                    for k in (0..self.rollback_len).rev() {
                        let f = self.rollback[k];
                        let i2 = f.idx * 2;
                        self.base[i2] = f.base_l;
                        self.base[i2 + 1] = f.base_r;
                        self.layer[i2] = f.layer_l;
                        self.layer[i2 + 1] = f.layer_r;
                        self.layer_gen[f.idx] = f.layer_gen;
                    }
                    self.cur_gen = self.rollback_prev_gen;
                    self.can_undo = self.rollback_prev_can_undo;
                    self.undone = self.rollback_prev_undone;
                    self.undo_env = if self.undone { 0.0 } else { 1.0 };
                    self.overdubs = self.rollback_prev_overdubs;
                    self.discarded_gen = None;
                    self.rollback_armed = false;
                    self.rollback_len = 0;
                    self.ov_env = 0.0;
                    self.ov_tail_rem = 0;
                    self.state = LooperState::Stopped;
                    self.stopping_fade = self.out_env > 1e-4;
                    if !self.stopping_fade {
                        self.pos = 0;
                    }
                    self.samples_since_rec_play = self.double_tap_frames + 1;
                } else {
                    // Single tap while Overdubbing → punch out smoothly to Playing
                    self.flush_discarded_gen();
                    self.rollback_armed = false;
                    self.rollback_len = 0;
                    self.state = LooperState::Playing;
                    let tail = self.xfade_frames.min(self.loop_len / 4).max(1);
                    self.ov_tail_rem = tail;
                    self.ov_tail_len = tail;
                    self.samples_since_rec_play = 0;
                }
            }
            LooperState::Stopped => {
                if self.loop_len > 0 {
                    self.pos = 0;
                    self.out_env = 0.0;
                    self.stopping_fade = false;
                    self.state = LooperState::Playing;
                    self.samples_since_rec_play = self.double_tap_frames + 1;
                } else {
                    self.state = LooperState::Empty;
                }
            }
        }
    }

    fn cmd_stop(&mut self) {
        match self.state {
            LooperState::Empty | LooperState::Stopped => {}
            LooperState::Recording => {
                if self.pos < self.min_loop_frames {
                    self.state = LooperState::Empty;
                    self.pos = 0;
                    self.loop_len = 0;
                } else {
                    self.loop_len = self.pos;
                    // Apply short fade-out on the end of the recorded loop so later play starts cleanly
                    let xf = self.xfade_frames.min(self.loop_len / 4);
                    for k in 0..xf {
                        let w = 0.5 * (1.0 + (PI * (k + 1) as f32 / (xf + 1) as f32).cos());
                        let i2 = (self.loop_len - xf + k) * 2;
                        self.base[i2] *= w;
                        self.base[i2 + 1] *= w;
                    }
                    self.pos = 0;
                    self.out_env = 0.0;
                    self.stopping_fade = false;
                    self.state = LooperState::Stopped;
                }
            }
            LooperState::Playing | LooperState::Overdubbing => {
                self.flush_discarded_gen();
                self.rollback_armed = false;
                self.rollback_len = 0;
                self.ov_env = 0.0;
                self.ov_tail_rem = 0;
                self.state = LooperState::Stopped;
                self.stopping_fade = self.out_env > 1e-4;
                if !self.stopping_fade {
                    self.pos = 0;
                }
            }
        }
    }

    fn cmd_stop_or_clear(&mut self) {
        if self.state == LooperState::Stopped {
            self.cmd_clear();
        } else {
            self.cmd_stop();
        }
    }

    fn cmd_clear(&mut self) {
        if self.out_env > 1e-4 && (self.last_out_l.abs() > 1e-5 || self.last_out_r.abs() > 1e-5) {
            self.clear_hold_l = self.last_out_l;
            self.clear_hold_r = self.last_out_r;
            self.clear_fade_rem = self.xfade_frames;
        }
        self.state = LooperState::Empty;
        self.loop_len = 0;
        self.pos = 0;
        self.cur_gen = 0;
        self.discarded_gen = None;
        self.can_undo = false;
        self.undone = false;
        self.overdubs = 0;
        self.rollback_armed = false;
        self.rollback_len = 0;
        self.splice_pos = 0;
        self.splice_len = 0;
        self.ov_tail_rem = 0;
        self.out_env = 0.0;
        self.ov_env = 0.0;
        self.undo_env = 1.0;
        self.stopping_fade = false;
        self.last_out_l = 0.0;
        self.last_out_r = 0.0;
    }

    fn cmd_undo_redo(&mut self) {
        if !self.can_undo || self.loop_len == 0 {
            return;
        }
        if self.state == LooperState::Overdubbing {
            // Punch out & undo the layer currently being overdubbed
            self.flush_discarded_gen();
            self.rollback_armed = false;
            self.rollback_len = 0;
            self.ov_env = 0.0;
            self.ov_tail_rem = 0;
            self.state = LooperState::Playing;
            self.undone = true;
        } else {
            self.undone = !self.undone;
        }
    }

    #[inline(always)]
    fn read_frame(&self, idx: usize) -> (f32, f32) {
        let i2 = idx * 2;
        let mut l = self.base[i2];
        let mut r = self.base[i2 + 1];
        let g = self.layer_gen[idx];
        if g != 0 && Some(g) != self.discarded_gen {
            if g == self.cur_gen {
                l += self.layer[i2] * self.undo_env;
                r += self.layer[i2 + 1] * self.undo_env;
            } else {
                l += self.layer[i2];
                r += self.layer[i2 + 1];
            }
        }
        (l, r)
    }

    #[inline(always)]
    fn write_overdub_sample(&mut self, idx: usize, in_l: f32, in_r: f32, weight: f32) {
        let i2 = idx * 2;
        if self.rollback_armed && self.rollback_len < self.rollback.len() {
            self.rollback[self.rollback_len] = RollbackFrame {
                idx,
                base_l: self.base[i2],
                base_r: self.base[i2 + 1],
                layer_l: self.layer[i2],
                layer_r: self.layer[i2 + 1],
                layer_gen: self.layer_gen[idx],
            };
            self.rollback_len += 1;
        }
        let g = self.layer_gen[idx];
        let wl = in_l * weight;
        let wr = in_r * weight;
        if g == self.cur_gen {
            self.layer[i2] = flush_denormal_f32(self.layer[i2] + wl);
            self.layer[i2 + 1] = flush_denormal_f32(self.layer[i2 + 1] + wr);
        } else {
            if g != 0 && Some(g) != self.discarded_gen {
                self.base[i2] = bake_headroom(self.base[i2] + self.layer[i2]);
                self.base[i2 + 1] = bake_headroom(self.base[i2 + 1] + self.layer[i2 + 1]);
            }
            self.layer[i2] = flush_denormal_f32(wl);
            self.layer[i2 + 1] = flush_denormal_f32(wr);
            self.layer_gen[idx] = self.cur_gen;
        }
    }

    /// Process one stereo post-FX sample `(in_l, in_r)` and return the stereo **loop playback**
    /// sample `(loop_l, loop_r)` to sum with the live signal.
    #[inline(always)]
    pub fn process_sample(&mut self, in_l: f32, in_r: f32, level_db: f32) -> (f32, f32) {
        // Advance double-tap timer (capped just past window)
        if self.samples_since_rec_play <= self.double_tap_frames {
            self.samples_since_rec_play += 1;
            if self.rollback_armed && self.samples_since_rec_play > self.double_tap_frames {
                // Double-tap window expired: confirm overdub and free rollback buffer
                self.flush_discarded_gen();
                self.rollback_armed = false;
                self.rollback_len = 0;
            }
        }

        // Smooth loop playback level trim (-24..+6 dB)
        let tgt_lvl = db_to_gain(level_db.clamp(-24.0, 6.0));
        self.level_smooth = flush_denormal_f32(
            self.level_smooth + (tgt_lvl - self.level_smooth) * self.level_alpha,
        );

        // Smooth Undo/Redo envelope (6 ms)
        let tgt_undo = if self.undone { 0.0 } else { 1.0 };
        if self.undo_env < tgt_undo {
            self.undo_env = (self.undo_env + self.env_step).min(1.0);
        } else if self.undo_env > tgt_undo {
            self.undo_env = (self.undo_env - self.env_step).max(0.0);
        }

        // Click-free Clear fade-out tail if Clear was pressed while playing
        if self.clear_fade_rem > 0 {
            let frac = self.clear_fade_rem as f32 / self.xfade_frames as f32;
            let w = 0.5 * (1.0 - (PI * frac).cos());
            self.clear_fade_rem -= 1;
            return (self.clear_hold_l * w, self.clear_hold_r * w);
        }

        match self.state {
            LooperState::Empty => (0.0, 0.0),
            LooperState::Recording => {
                let i2 = self.pos * 2;
                self.base[i2] = in_l;
                self.base[i2 + 1] = in_r;
                self.layer_gen[self.pos] = 0;
                self.pos += 1;
                if self.pos >= self.max_frames {
                    // Hit 60s ceiling — automatically close loop and start seamless playback
                    self.finish_recording_to_playing();
                }
                (0.0, 0.0)
            }
            LooperState::Playing => {
                if self.loop_len == 0 {
                    self.state = LooperState::Empty;
                    return (0.0, 0.0);
                }
                let idx = self.pos;

                // Seamless 6 ms loop-boundary wrap crossfade on first pass after Recording
                if self.splice_pos < self.splice_len {
                    let t = (self.splice_pos + 1) as f32 / (self.splice_len + 1) as f32;
                    let w = 0.5 * (1.0 - (PI * t).cos()); // 0 -> 1
                    let i2 = idx * 2;
                    self.base[i2] = self.base[i2] * w + in_l * (1.0 - w);
                    self.base[i2 + 1] = self.base[i2 + 1] * w + in_r * (1.0 - w);
                    self.splice_pos += 1;
                }

                // Read playback BEFORE writing any punch-out tail so live audio doesn't double
                let (pl, pr) = self.read_frame(idx);

                // Smooth 6 ms overdub punch-out fade into `layer`
                if self.ov_tail_rem > 0 {
                    let t = self.ov_tail_rem as f32 / self.ov_tail_len.max(1) as f32;
                    let w = 0.5 * (1.0 - (PI * t).cos()) * self.ov_env;
                    self.write_overdub_sample(idx, in_l, in_r, w);
                    self.ov_tail_rem -= 1;
                    if self.ov_tail_rem == 0 {
                        self.ov_env = 0.0;
                    }
                }

                self.out_env = (self.out_env + self.env_step).min(1.0);
                self.pos += 1;
                if self.pos >= self.loop_len {
                    self.pos = 0;
                }

                let g = self.out_env * self.level_smooth;
                let ol = pl * g;
                let or_ = pr * g;
                self.last_out_l = ol;
                self.last_out_r = or_;
                (ol, or_)
            }
            LooperState::Overdubbing => {
                if self.loop_len == 0 {
                    self.state = LooperState::Empty;
                    return (0.0, 0.0);
                }
                let idx = self.pos;
                // Read existing loop BEFORE summing new live sample
                let (pl, pr) = self.read_frame(idx);

                self.ov_env = (self.ov_env + self.env_step).min(1.0);
                let w = 0.5 * (1.0 - (PI * self.ov_env).cos());
                self.write_overdub_sample(idx, in_l, in_r, w);

                self.out_env = (self.out_env + self.env_step).min(1.0);
                self.pos += 1;
                if self.pos >= self.loop_len {
                    self.pos = 0;
                }

                let g = self.out_env * self.level_smooth;
                let ol = pl * g;
                let or_ = pr * g;
                self.last_out_l = ol;
                self.last_out_r = or_;
                (ol, or_)
            }
            LooperState::Stopped => {
                if self.stopping_fade && self.loop_len > 0 && self.out_env > 1e-4 {
                    let (pl, pr) = self.read_frame(self.pos);
                    self.out_env = (self.out_env - self.env_step).max(0.0);
                    self.pos += 1;
                    if self.pos >= self.loop_len {
                        self.pos = 0;
                    }
                    let g = self.out_env * self.level_smooth;
                    let ol = pl * g;
                    let or_ = pr * g;
                    self.last_out_l = ol;
                    self.last_out_r = or_;
                    if self.out_env <= 1e-4 {
                        self.out_env = 0.0;
                        self.stopping_fade = false;
                        self.pos = 0;
                        self.last_out_l = 0.0;
                        self.last_out_r = 0.0;
                    }
                    (ol, or_)
                } else {
                    self.stopping_fade = false;
                    self.out_env = 0.0;
                    self.last_out_l = 0.0;
                    self.last_out_r = 0.0;
                    (0.0, 0.0)
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    #[test]
    fn record_play_overdub_undo_redo_lifecycle_preserves_stereo_wet_signal() {
        let sr = 48_000.0_f32;
        let mut lp = StereoLooper::with_max_secs(sr, 4.0);
        assert_eq!(lp.status().state, LooperState::Empty);

        // Start recording a 0.50 s stereo chord (L = 220 Hz, R = 330 Hz)
        lp.handle_command(LooperCommand::RecPlay);
        assert_eq!(lp.status().state, LooperState::Recording);
        let loop_n = (0.50 * sr) as usize;
        for n in 0..loop_n {
            let l = 0.4 * (TAU * 220.0 * n as f32 / sr).sin();
            let r = 0.35 * (TAU * 330.0 * n as f32 / sr).sin();
            let (ol, or_) = lp.process_sample(l, r, 0.0);
            assert_eq!((ol, or_), (0.0, 0.0));
        }

        // Tap RecPlay to lock loop and play
        lp.handle_command(LooperCommand::RecPlay);
        let st = lp.status();
        assert_eq!(st.state, LooperState::Playing);
        assert!((st.len_secs - 0.50).abs() < 1e-3);

        // Advance one full revolution feeding silence on live input; verify stereo playback matches
        let mut rms_l = 0.0_f64;
        let mut rms_r = 0.0_f64;
        let mut stereo_diff = 0.0_f64;
        for n in 0..loop_n {
            let (ol, or_) = lp.process_sample(0.0, 0.0, 0.0);
            if n >= 1000 && n < loop_n - 1000 {
                rms_l += (ol as f64) * (ol as f64);
                rms_r += (or_ as f64) * (or_ as f64);
                stereo_diff += ((ol - or_) as f64).abs();
            }
        }
        let count = (loop_n - 2000) as f64;
        assert!((rms_l / count).sqrt() > 0.25, "Left channel playback missing");
        assert!((rms_r / count).sqrt() > 0.20, "Right channel playback missing");
        assert!(stereo_diff / count > 0.15, "Stereo image collapsed to mono");

        // Overdub a bright 880 Hz lead note over the full loop
        lp.handle_command(LooperCommand::RecPlay);
        assert_eq!(lp.status().state, LooperState::Overdubbing);
        for n in 0..loop_n {
            let ov = 0.35 * (TAU * 880.0 * n as f32 / sr).sin();
            let _ = lp.process_sample(ov, ov, 0.0);
        }
        lp.handle_command(LooperCommand::RecPlay);
        assert_eq!(lp.status().state, LooperState::Playing);
        assert!(lp.status().can_undo);
        assert!(!lp.status().undone);
        assert_eq!(lp.status().overdubs, 1);

        // Measure playback RMS with overdub active
        let mut with_ov = 0.0_f64;
        for n in 0..loop_n {
            let (ol, _) = lp.process_sample(0.0, 0.0, 0.0);
            if n >= 1000 && n < loop_n - 1000 {
                with_ov += (ol as f64) * (ol as f64);
            }
        }

        // Undo overdub -> RMS drops cleanly back to base level
        lp.handle_command(LooperCommand::UndoRedo);
        assert!(lp.status().undone);
        let mut after_undo = 0.0_f64;
        for n in 0..loop_n {
            let (ol, _) = lp.process_sample(0.0, 0.0, 0.0);
            if n >= 1000 && n < loop_n - 1000 {
                after_undo += (ol as f64) * (ol as f64);
            }
        }
        assert!(
            with_ov > after_undo * 1.35,
            "Overdub energy should be clearly audible before Undo: with={with_ov} undo={after_undo}"
        );
        assert!(
            ((after_undo / rms_l) - 1.0).abs() < 0.05,
            "Undo should restore exact base loop energy: base={rms_l} undo={after_undo}"
        );

        // Redo -> restores overdub energy
        lp.handle_command(LooperCommand::UndoRedo);
        assert!(!lp.status().undone);
        let mut after_redo = 0.0_f64;
        for n in 0..loop_n {
            let (ol, _) = lp.process_sample(0.0, 0.0, 0.0);
            if n >= 1000 && n < loop_n - 1000 {
                after_redo += (ol as f64) * (ol as f64);
            }
        }
        assert!(
            ((after_redo / with_ov) - 1.0).abs() < 0.05,
            "Redo should restore exact overdubbed loop energy: with={with_ov} redo={after_redo}"
        );
    }

    #[test]
    fn ditto_double_tap_stops_and_rolls_back_accidental_overdub_slice() {
        let sr = 48_000.0_f32;
        let mut lp = StereoLooper::with_max_secs(sr, 2.0);
        let loop_n = (0.40 * sr) as usize;

        // Record a clean 0.40s base loop of constant +0.25
        lp.handle_command(LooperCommand::RecPlay);
        for _ in 0..loop_n {
            let _ = lp.process_sample(0.25, 0.25, 0.0);
        }
        lp.handle_command(LooperCommand::RecPlay);
        // Settle past splice & initial fade
        for _ in 0..loop_n {
            let _ = lp.process_sample(0.25, 0.25, 0.0);
        }

        // Double-tap RecPlay 120 ms apart while loud garbage (+0.9) enters live input
        lp.handle_command(LooperCommand::RecPlay);
        assert_eq!(lp.status().state, LooperState::Overdubbing);
        for _ in 0..((0.12 * sr) as usize) {
            let _ = lp.process_sample(0.90, 0.90, 0.0);
        }
        lp.handle_command(LooperCommand::RecPlay);
        assert_eq!(lp.status().state, LooperState::Stopped);
        assert_eq!(lp.status().overdubs, 0);
        assert!(!lp.status().can_undo);

        // Drain 6 ms stop fade
        for _ in 0..600 {
            let _ = lp.process_sample(0.0, 0.0, 0.0);
        }
        assert_eq!(lp.process_sample(0.0, 0.0, 0.0), (0.0, 0.0));

        // Resume Playing and verify NONE of the +0.90 garbage polluted the loop!
        lp.handle_command(LooperCommand::RecPlay);
        assert_eq!(lp.status().state, LooperState::Playing);
        let mut max_err = 0.0_f32;
        for n in 0..loop_n {
            let (ol, _) = lp.process_sample(0.0, 0.0, 0.0);
            if n >= 600 {
                max_err = max_err.max((ol - 0.25).abs());
            }
        }
        assert!(
            max_err < 1e-3,
            "Double-tap Stop should roll back accidental overdub slice cleanly, max_err={max_err}"
        );
    }

    #[test]
    fn boundary_wrap_crossfade_prevents_clicks_and_stop_clear_works() {
        let sr = 48_000.0_f32;
        let mut lp = StereoLooper::with_max_secs(sr, 2.0);
        // Non-integer number of cycles of 237 Hz so raw splice would jump massively
        let loop_n = (0.31 * sr) as usize;
        lp.handle_command(LooperCommand::RecPlay);
        for n in 0..loop_n {
            let x = 0.5 * (TAU * 237.0 * n as f32 / sr).sin();
            let _ = lp.process_sample(x, x, 0.0);
        }
        lp.handle_command(LooperCommand::RecPlay);
        // Continue live signal across the 6 ms splice overlap window, then run 2 loops
        let mut prev = 0.0_f32;
        let mut max_wrap_jump = 0.0_f32;
        for n in 0..(loop_n * 2) {
            let live = if n < 1000 {
                0.5 * (TAU * 237.0 * (loop_n + n) as f32 / sr).sin()
            } else {
                0.0
            };
            let (ol, _) = lp.process_sample(live, live, 0.0);
            if n > loop_n - 50 && n < loop_n + 50 {
                max_wrap_jump = max_wrap_jump.max((ol - prev).abs());
            }
            prev = ol;
        }
        // Single-sample step of a 0.5-amp 237 Hz sine at 48 kHz is ~0.0155; splice stays smooth (< 0.04)
        assert!(
            max_wrap_jump < 0.04,
            "Loop boundary wrap had discontinuity click: max_wrap_jump={max_wrap_jump}"
        );

        // StopOrClear: first press stops, second press clears to Empty
        lp.handle_command(LooperCommand::StopOrClear);
        assert_eq!(lp.status().state, LooperState::Stopped);
        lp.handle_command(LooperCommand::StopOrClear);
        assert_eq!(lp.status().state, LooperState::Empty);
        assert_eq!(lp.status().len_secs, 0.0);
    }

    #[test]
    fn recording_auto_closes_cleanly_at_max_capacity() {
        let sr = 48_000.0_f32;
        let mut lp = StereoLooper::with_max_secs(sr, 0.6);
        let cap = lp.max_frames;
        lp.handle_command(LooperCommand::RecPlay);
        for _ in 0..cap {
            let _ = lp.process_sample(0.2, -0.2, 0.0);
        }
        assert_eq!(lp.status().state, LooperState::Playing);
        assert_eq!(lp.loop_len, cap);
    }
}
