//! Post-cab dynamic low-mid control (the "Andy Sneap C4" palm-mute tamer)
//! plus switchable **Mix Cut** (studio 78 Hz HPF) vs **Room Thump** (48 Hz
//! extended 7-string low-B chest punch for live playing).
//!
//! Tracks low-mid energy in the 110–250 Hz palm-mute thump region and smoothly
//! ducks a 170 Hz bell filter only when palm mutes boom, leaving open chords
//! and leads full-bodied and warm.

use crate::dsp::svf::{SvfMode, TptSvf};

#[derive(Debug, Clone)]
pub struct PostCabPolish {
    sample_rate: f32,
    // Detector bandpass centered around 175 Hz (Q=1.0 covers ~110–250 Hz)
    detector_bp: TptSvf,
    // Dynamic bell filter at 170 Hz
    dyn_bell: TptSvf,
    // Studio Mix Cut path: 24 dB/oct 78 Hz HPF
    mix_hp1: TptSvf,
    mix_hp2: TptSvf,
    // Live Room Thump path: 48 Hz sub-guard + 4x12 chest shelf/punch
    room_hp: TptSvf,
    room_shelf: TptSvf,
    room_punch: TptSvf,
    // Post-cab HF polish (10.5 kHz)
    post_lp: TptSvf,
    env: f32,
    gain_reduction_db: f32,
    room_mix: f32,
    coeff_counter: u8,
}

impl PostCabPolish {
    pub fn new(sample_rate: f32) -> Self {
        let sr = sample_rate.max(8000.0);
        Self {
            sample_rate: sr,
            detector_bp: TptSvf::new(sr as f64, SvfMode::BandPass, 175.0, 1.0, 0.0),
            dyn_bell: TptSvf::new(sr as f64, SvfMode::Bell, 170.0, 1.15, 0.0),
            mix_hp1: TptSvf::new(sr as f64, SvfMode::HighPass, 78.0, 0.78, 0.0),
            mix_hp2: TptSvf::new(sr as f64, SvfMode::HighPass, 74.0, 0.707, 0.0),
            room_hp: TptSvf::new(sr as f64, SvfMode::HighPass, 48.0, 0.72, 0.0),
            room_shelf: TptSvf::new(sr as f64, SvfMode::LowShelf, 118.0, 0.75, 4.5),
            room_punch: TptSvf::new(sr as f64, SvfMode::Bell, 90.0, 1.25, 2.2),
            post_lp: TptSvf::new(sr as f64, SvfMode::LowPass, 15500.0, 0.707, 0.0),
            env: 0.0,
            gain_reduction_db: 0.0,
            room_mix: 0.0,
            coeff_counter: 0,
        }
    }

    pub fn set_sample_rate(&mut self, sample_rate: f32) {
        let sr = sample_rate.max(8000.0);
        self.sample_rate = sr;
        self.detector_bp.set_sample_rate(sr as f64);
        self.dyn_bell.set_sample_rate(sr as f64);
        self.mix_hp1.set_sample_rate(sr as f64);
        self.mix_hp2.set_sample_rate(sr as f64);
        self.room_hp.set_sample_rate(sr as f64);
        self.room_shelf.set_sample_rate(sr as f64);
        self.room_punch.set_sample_rate(sr as f64);
        self.post_lp.set_sample_rate(sr as f64);
    }

    pub fn reset(&mut self) {
        self.detector_bp.reset();
        self.dyn_bell.reset();
        self.mix_hp1.reset();
        self.mix_hp2.reset();
        self.room_hp.reset();
        self.room_shelf.reset();
        self.room_punch.reset();
        self.post_lp.reset();
        self.env = 0.0;
        self.gain_reduction_db = 0.0;
        self.room_mix = 0.0;
        self.coeff_counter = 0;
    }

    /// Process a single post-cab sample.
    ///
    /// - `tamer_amount`: `0.0..=1.0` controls how aggressively 120–240 Hz palm-mute
    ///   boom is clamped (up to -8.5 dB dynamic cut).
    /// - `apply_cab_filters`: enables post-cabinet low-end voicing and 10.5 kHz LPF polish.
    /// - `room_thump`: `false` = tight studio **Mix Cut** (78 Hz 24 dB/oct HPF);
    ///   `true` = full-bodied live **Room Thump** (48 Hz HPF + 4x12 90–120 Hz chest push).
    #[inline(always)]
    pub fn process(
        &mut self,
        input: f32,
        tamer_amount: f32,
        apply_cab_filters: bool,
        room_thump: bool,
    ) -> (f32, f32) {
        let amt = tamer_amount.clamp(0.0, 1.0);

        // Smooth ~15 ms crossfade between Mix Cut and Room Thump (click-free)
        let target_room = if room_thump { 1.0 } else { 0.0 };
        let ramp = 1.0 / (0.015 * self.sample_rate);
        if self.room_mix < target_room {
            self.room_mix = (self.room_mix + ramp).min(target_room);
        } else if self.room_mix > target_room {
            self.room_mix = (self.room_mix - ramp).max(target_room);
        }

        // Keep both parallel voicing branches warm so switching never pops
        let mix_sig = self.mix_hp2.process(self.mix_hp1.process(input));
        let room_sig = self
            .room_punch
            .process(self.room_shelf.process(self.room_hp.process(input)))
            * 0.88; // Slight headroom trim keeps peaks safe while boosting low-end ratio

        let mut x = if apply_cab_filters {
            let voiced = mix_sig * (1.0 - self.room_mix) + room_sig * self.room_mix;
            self.post_lp.process(voiced)
        } else {
            input
        };

        if amt <= 0.001 {
            self.gain_reduction_db *= 0.99;
            return (x, 0.0);
        }

        // Measure 110–250 Hz low-mid energy
        let band = self.detector_bp.process(x).abs();
        let att = (-1.0 / (0.008 * self.sample_rate)).exp(); // 8 ms attack catches chug bloom
        let rel = (-1.0 / (0.095 * self.sample_rate)).exp(); // 95 ms smooth release
        if band > self.env {
            self.env = att * self.env + (1.0 - att) * band;
        } else {
            self.env = rel * self.env + (1.0 - rel) * band;
        }

        // In Room Thump mode, slightly relax the clamp ceiling so palm mutes move more air
        let max_cut = (8.5 - 2.0 * self.room_mix) * amt;
        let thresh = (0.085 - 0.045 * amt) * (1.0 + 0.15 * self.room_mix);
        let target_gr_db = if self.env > thresh {
            let over_db = 20.0 * (self.env / thresh.max(1e-5)).log10();
            -(over_db * (0.55 + 0.55 * amt)).min(max_cut)
        } else {
            0.0
        };

        self.gain_reduction_db += (target_gr_db - self.gain_reduction_db) * 0.04;

        // Update SVF bell coefficients every 8 samples (plenty fast for 8 ms attack, saves CPU)
        self.coeff_counter = self.coeff_counter.wrapping_add(1);
        if self.coeff_counter & 7 == 0 {
            self.dyn_bell
                .set_params(SvfMode::Bell, 170.0, 1.15, self.gain_reduction_db as f64);
        }

        x = self.dyn_bell.process(x);
        (x, -self.gain_reduction_db)
    }
}
