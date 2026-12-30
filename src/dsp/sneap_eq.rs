//! Post-cab dynamic low-mid control (the "Andy Sneap C4" palm-mute tamer)
//! plus switchable **Mix Cut** (studio 78 Hz HPF) vs **Room Thump** (48 Hz
//! extended 7-string low-B chest punch for live playing).
//!
//! Tracks low-mid energy in the 110–250 Hz palm-mute thump region and smoothly
//! ducks a 170 Hz bell filter only when palm mutes boom, leaving open chords
//! and leads full-bodied and warm.

use crate::dsp::flush_denormal_f32;
use crate::dsp::svf::{SvfMode, TptSvf};

#[derive(Debug, Clone)]
pub struct PostCabPolish {
    sample_rate: f32,
    // Detector bandpass centered around 175 Hz (Q=1.0 covers ~110–250 Hz)
    detector_bp: TptSvf,
    // Dynamic bell filter at 170 Hz
    dyn_bell: TptSvf,
    // Studio Mix Cut path: 24 dB/oct 78 Hz HPF + 98 Hz body + gentle 750 Hz FOH vocal pocket
    mix_hp1: TptSvf,
    mix_hp2: TptSvf,
    mix_body: TptSvf,
    mix_mid_carve: TptSvf,
    // Live Room Thump path: 48 Hz sub-guard + 4x12 chest shelf/punch
    room_hp: TptSvf,
    room_shelf: TptSvf,
    room_punch: TptSvf,
    // Post-cab HF polish (15.5 kHz)
    post_lp: TptSvf,
    att_coeff: f32,
    rel_coeff: f32,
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
            mix_body: TptSvf::new(sr as f64, SvfMode::Bell, 98.0, 1.85, 4.6),
            mix_mid_carve: TptSvf::new(sr as f64, SvfMode::Bell, 750.0, 1.0, -1.6),
            room_hp: TptSvf::new(sr as f64, SvfMode::HighPass, 48.0, 0.72, 0.0),
            room_shelf: TptSvf::new(sr as f64, SvfMode::LowShelf, 118.0, 0.75, 4.5),
            room_punch: TptSvf::new(sr as f64, SvfMode::Bell, 90.0, 1.25, 2.2),
            post_lp: TptSvf::new(sr as f64, SvfMode::LowPass, 15500.0, 0.707, 0.0),
            att_coeff: (-1.0 / (0.008 * sr)).exp(),
            rel_coeff: (-1.0 / (0.095 * sr)).exp(),
            env: 0.0,
            gain_reduction_db: 0.0,
            room_mix: 0.0,
            coeff_counter: 0,
        }
    }

    pub fn set_sample_rate(&mut self, sample_rate: f32) {
        let sr = sample_rate.max(8000.0);
        self.sample_rate = sr;
        self.att_coeff = (-1.0 / (0.008 * sr)).exp();
        self.rel_coeff = (-1.0 / (0.095 * sr)).exp();
        self.detector_bp.set_sample_rate(sr as f64);
        self.dyn_bell.set_sample_rate(sr as f64);
        self.mix_hp1.set_sample_rate(sr as f64);
        self.mix_hp2.set_sample_rate(sr as f64);
        self.mix_body.set_sample_rate(sr as f64);
        self.mix_mid_carve.set_sample_rate(sr as f64);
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
        self.mix_body.reset();
        self.mix_mid_carve.reset();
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

        // Keep both parallel voicing branches warm so switching never pops.
        // Apply matching 0.87 headroom trim + tight 98 Hz FOH body + gentle 750 Hz FOH pocket
        // so sub-75 Hz mud is carved steeply while preserving channel unity & acoustic body.
        let mix_sig = self
            .mix_mid_carve
            .process(
                self.mix_body
                    .process(self.mix_hp2.process(self.mix_hp1.process(input))),
            )
            * 0.87;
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

        // Smoothly decay `dyn_bell` to 0 dB before bypassing so automating `tamer_amount` to 0 never clicks.
        if amt <= 0.001 && self.gain_reduction_db.abs() < 0.02 {
            if self.gain_reduction_db != 0.0 {
                self.gain_reduction_db = 0.0;
                self.dyn_bell.set_params(SvfMode::Bell, 170.0, 1.15, 0.0);
            }
            self.env = flush_denormal_f32(self.env * self.rel_coeff);
            return (x, 0.0);
        }

        // Measure 110–250 Hz low-mid energy
        let band = self.detector_bp.process(x).abs();
        if band > self.env {
            self.env = self.att_coeff * self.env + (1.0 - self.att_coeff) * band;
        } else {
            self.env = flush_denormal_f32(self.rel_coeff * self.env + (1.0 - self.rel_coeff) * band);
        }

        let target_gr_db = if amt <= 0.001 {
            0.0
        } else {
            // In Room Thump mode, slightly relax the clamp ceiling so palm mutes move more air
            let max_cut = (8.5 - 2.0 * self.room_mix) * amt;
            let thresh = (0.085 - 0.045 * amt) * (1.0 + 0.15 * self.room_mix);
            if self.env > thresh {
                let over_db = 20.0 * (self.env / thresh.max(1e-5)).log10();
                -(over_db * (0.55 + 0.55 * amt)).min(max_cut)
            } else {
                0.0
            }
        };

        let gr_alpha = if amt <= 0.001 {
            // Smooth ~12 ms release ramp on bypass so dyn_bell never steps audibly
            1.0 / (0.012 * self.sample_rate).max(1.0)
        } else {
            0.04
        };
        self.gain_reduction_db = flush_denormal_f32(
            self.gain_reduction_db + (target_gr_db - self.gain_reduction_db) * gr_alpha,
        );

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

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    #[test]
    fn tamer_bypass_decays_smoothly_without_step_click() {
        let sr = 48_000.0_f32;
        let mut eq = PostCabPolish::new(sr);
        let mut active_gr = 0.0_f32;
        let mut last_y = 0.0_f32;
        for n in 0..4096 {
            let x = 0.45 * (TAU * 170.0 * n as f32 / sr).sin();
            let (y, gr) = eq.process(x, 0.85, true, false);
            active_gr = gr;
            last_y = y;
        }
        assert!(active_gr > 3.0, "expected active GR before bypass, got {active_gr}");

        // Drop tamer_amount to 0.0 instantaneously: output must transition smoothly
        // and GR must decay monotonically toward 0.0 instead of hard-stepping in 1 sample.
        let mut max_step = 0.0_f32;
        let mut gr_after_1 = 0.0_f32;
        let mut gr_settled = 0.0_f32;
        for n in 0..4096 {
            let x = 0.45 * (TAU * 170.0 * (4096 + n) as f32 / sr).sin();
            let (y, gr) = eq.process(x, 0.0, true, false);
            max_step = max_step.max((y - last_y).abs());
            last_y = y;
            if n == 0 {
                gr_after_1 = gr;
            }
            gr_settled = gr;
        }
        assert!(
            gr_after_1 > 2.5,
            "GR must ramp down smoothly instead of snapping to 0 on sample 0 (got {gr_after_1})"
        );
        assert!(
            gr_settled < 1e-4,
            "GR must settle cleanly to 0.0 after bypass (got {gr_settled})"
        );
        assert!(
            max_step < 0.025,
            "bypass transition produced step discontinuity: {max_step}"
        );
    }

    #[test]
    fn mix_cut_matches_midband_headroom_while_cutting_sub_rumble() {
        let sr = 48_000.0_f32;
        let measure_rms = |freq: f32, room_thump: bool| -> f32 {
            let mut eq = PostCabPolish::new(sr);
            let mut sq = 0.0_f64;
            for n in 0..4800 {
                let x = 0.25 * (TAU * freq * n as f32 / sr).sin();
                let (y, _) = eq.process(x, 0.0, true, room_thump);
                if n >= 1600 {
                    sq += (y as f64) * (y as f64);
                }
            }
            (sq / 3200.0).sqrt() as f32
        };

        // Midband (1 kHz) headroom must be level-matched (Mix Cut not hotter than Room Thump)
        let mid_mix = measure_rms(1000.0, false);
        let mid_room = measure_rms(1000.0, true);
        let mid_diff_db = 20.0 * (mid_mix / mid_room.max(1e-9)).log10();
        assert!(
            (-2.0..=0.2).contains(&mid_diff_db),
            "Mix Cut 1 kHz level offset out of bounds: {mid_diff_db:+.2} dB"
        );

        // Sub-rumble (55 Hz) must be cut significantly more in Mix Cut than Room Thump
        let sub_mix = measure_rms(55.0, false);
        let sub_room = measure_rms(55.0, true);
        let sub_delta_db = 20.0 * (sub_room / sub_mix.max(1e-9)).log10();
        assert!(
            sub_delta_db > 8.0,
            "Mix Cut 55 Hz sub cut too weak vs Room Thump: {sub_delta_db:.2} dB"
        );
    }
}
