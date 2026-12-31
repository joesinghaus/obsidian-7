//! Unified Post-Cab Stereo FX Rack shared identically by the DAW plugin (VST3/CLAP)
//! and both FOH (Outs 1–2) and IEM (Outs 3–4) buses of `obsidian-rack`.
//!
//! Signal chain:
//! `Diatonic Harmonizer -> 4-Stage Analog Phaser -> Optical / Stereo Pan Tremolo ->`
//! `Live Stereo Doubler -> Analog BBD Chorus -> Ducking Tape Delay (Trails) ->`
//! `Dattorro Studio + Shimmer Reverb (Trails)`

use crate::dsp::chorus::{ChorusMode, StereoChorus};
use crate::dsp::delay::DuckingStereoDelay;
use crate::dsp::doubler::StereoDoubler;
use crate::dsp::harmonizer::{DiatonicHarmonizer, HarmInterval, HarmScale};
use crate::dsp::phaser::StereoPhaser;
use crate::dsp::reverb::{ReverbMode, StudioReverb};
use crate::dsp::tremolo::{StereoTremolo, TremMode};

#[derive(Debug, Clone, Copy)]
pub struct StereoFxParams {
    pub harm_enabled: bool,
    pub harm_key: i32,
    pub harm_scale: HarmScale,
    pub harm_interval: HarmInterval,
    pub harm_mix: f32,
    pub harm_spread: f32,

    pub phaser_enabled: bool,
    pub phaser_rate_hz: f32,
    pub phaser_depth: f32,
    pub phaser_feedback: f32,
    pub phaser_mix: f32,

    pub trem_enabled: bool,
    pub trem_mode: TremMode,
    pub trem_rate_hz: f32,
    pub trem_depth: f32,
    pub trem_stereo: f32,

    pub doubler_enabled: bool,
    pub doubler_spread_ms: f32,

    pub chorus_enabled: bool,
    pub chorus_mode: ChorusMode,
    pub chorus_rate_hz: f32,
    pub chorus_depth: f32,
    pub chorus_mix: f32,

    pub delay_enabled: bool,
    pub delay_time_ms: f32,
    pub delay_feedback: f32,
    pub delay_mix: f32,
    pub delay_duck: f32,

    pub reverb_enabled: bool,
    pub reverb_mode: ReverbMode,
    pub reverb_decay: f32,
    pub reverb_tone_hz: f32,
    pub reverb_mix: f32,
    pub reverb_shimmer: f32,
}

#[derive(Debug, Clone, Copy)]
pub struct StereoFxOutput {
    pub left: f32,
    pub right: f32,
    pub delay_duck_db: f32,
    pub harm_detected_midi: i32,
    pub harm_shift_st: f32,
}

#[derive(Debug, Clone)]
pub struct StereoFxChain {
    harmonizer: DiatonicHarmonizer,
    phaser: StereoPhaser,
    tremolo: StereoTremolo,
    doubler: StereoDoubler,
    chorus: StereoChorus,
    delay: DuckingStereoDelay,
    reverb: StudioReverb,
}

impl StereoFxChain {
    pub fn new(sample_rate: f32) -> Self {
        Self {
            harmonizer: DiatonicHarmonizer::new(sample_rate),
            phaser: StereoPhaser::new(sample_rate),
            tremolo: StereoTremolo::new(sample_rate),
            doubler: StereoDoubler::new(sample_rate),
            chorus: StereoChorus::new(sample_rate),
            delay: DuckingStereoDelay::new(sample_rate),
            reverb: StudioReverb::new(sample_rate),
        }
    }

    pub fn set_sample_rate(&mut self, sample_rate: f32) {
        self.harmonizer.set_sample_rate(sample_rate);
        self.phaser.set_sample_rate(sample_rate);
        self.tremolo.set_sample_rate(sample_rate);
        self.doubler.set_sample_rate(sample_rate);
        self.chorus.set_sample_rate(sample_rate);
        self.delay.set_sample_rate(sample_rate);
        self.reverb.set_sample_rate(sample_rate);
    }

    pub fn reset(&mut self) {
        self.harmonizer.reset();
        self.phaser.reset();
        self.tremolo.reset();
        self.doubler.reset();
        self.chorus.reset();
        self.delay.reset();
        self.reverb.reset();
    }

    /// Feed clean gated DI signal pre-amp for low-latency Harmonizer pitch tracking.
    #[inline(always)]
    pub fn analyze_di(&mut self, clean_di: f32) {
        self.harmonizer.analyze_di(clean_di);
    }

    #[inline(always)]
    pub fn process(&mut self, in_l: f32, in_r: f32, p: &StereoFxParams) -> StereoFxOutput {
        let ((hl, hr), harm_detected_midi, harm_shift_st) = self.harmonizer.process(
            in_l,
            in_r,
            p.harm_enabled,
            p.harm_key,
            p.harm_scale,
            p.harm_interval,
            p.harm_mix,
            p.harm_spread,
        );
        let (pl, pr) = self.phaser.process(
            hl,
            hr,
            p.phaser_enabled,
            p.phaser_rate_hz,
            p.phaser_depth,
            p.phaser_feedback,
            p.phaser_mix,
        );
        let (trl, trr) = self.tremolo.process(
            pl,
            pr,
            p.trem_enabled,
            p.trem_mode,
            p.trem_rate_hz,
            p.trem_depth,
            p.trem_stereo,
        );
        let (dl, dr) = self
            .doubler
            .process(trl, trr, p.doubler_enabled, p.doubler_spread_ms);
        let (cl, cr) = self.chorus.process_with_mode(
            dl,
            dr,
            p.chorus_enabled,
            p.chorus_mode,
            p.chorus_rate_hz,
            p.chorus_depth,
            p.chorus_mix,
        );
        let ((tl, tr), delay_duck_db) = self.delay.process(
            cl,
            cr,
            p.delay_enabled,
            p.delay_time_ms,
            p.delay_feedback,
            p.delay_mix,
            p.delay_duck,
        );
        let (left, right) = self.reverb.process_with_mode(
            tl,
            tr,
            p.reverb_enabled,
            p.reverb_mode,
            p.reverb_decay,
            p.reverb_tone_hz,
            p.reverb_mix,
            p.reverb_shimmer,
        );
        StereoFxOutput {
            left,
            right,
            delay_duck_db,
            harm_detected_midi,
            harm_shift_st,
        }
    }
}
