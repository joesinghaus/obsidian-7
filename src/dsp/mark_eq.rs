//! Authentic Mesa Boogie Mark IIC+ / Mark V 5-Band Graphic EQ.
//!
//! Classic inductor-voiced frequencies:
//! - **80 Hz**  (`±12 dB`) — Massive closed-back sub-chest thump
//! - **240 Hz** (`±12 dB`) — Low-mid punch / warmth (pull down to de-mud 7-strings)
//! - **750 Hz** (`±12 dB`) — The legendary Mesa V-scoop / vocal-mid slider
//! - **2200 Hz** (`±12 dB`) — Aggressive upper-mid chainsaw bite & pick attack
//! - **6600 Hz** (`±12 dB`) — Glassy top-end air & presence
//!
//! Uses proportional-Q ZDF bell filters (narrower/more focused as you push toward
//! ±12 dB, just like real LC inductor circuits), dirty-checked coefficient updates,
//! and click-free 15 ms bypass crossfade.

use crate::dsp::svf::{SvfMode, TptSvf};

pub const MARK_EQ_FREQS: [f64; 5] = [80.0, 240.0, 750.0, 2200.0, 6600.0];
const BASE_QS: [f64; 5] = [1.05, 1.25, 1.35, 1.25, 1.05];

#[derive(Debug, Clone)]
pub struct MarkGraphicEq {
    sr: f64,
    bands: [TptSvf; 5],
    cached_db: [f32; 5],
    cache_valid: bool,
    bypass_mix: f32,
    tick: u8,
}

impl MarkGraphicEq {
    pub fn new(sample_rate: f64) -> Self {
        let sr = sample_rate.max(8000.0);
        Self {
            sr,
            bands: [
                TptSvf::new(sr, SvfMode::Bell, MARK_EQ_FREQS[0], BASE_QS[0], 0.0),
                TptSvf::new(sr, SvfMode::Bell, MARK_EQ_FREQS[1], BASE_QS[1], 0.0),
                TptSvf::new(sr, SvfMode::Bell, MARK_EQ_FREQS[2], BASE_QS[2], 0.0),
                TptSvf::new(sr, SvfMode::Bell, MARK_EQ_FREQS[3], BASE_QS[3], 0.0),
                TptSvf::new(sr, SvfMode::Bell, MARK_EQ_FREQS[4], BASE_QS[4], 0.0),
            ],
            cached_db: [0.0; 5],
            cache_valid: false,
            bypass_mix: 0.0,
            tick: 0,
        }
    }

    pub fn set_sample_rate(&mut self, sample_rate: f64) {
        self.sr = sample_rate.max(8000.0);
        for b in &mut self.bands {
            b.set_sample_rate(self.sr);
        }
        self.cache_valid = false;
    }

    pub fn reset(&mut self) {
        for b in &mut self.bands {
            b.reset();
        }
        self.bypass_mix = 0.0;
        self.cache_valid = false;
        self.tick = 0;
    }

    fn update_bands(&mut self, gains_db: [f32; 5]) {
        for i in 0..5 {
            let g = gains_db[i].clamp(-12.0, 12.0);
            if !self.cache_valid || (g - self.cached_db[i]).abs() > 0.02 {
                // Proportional-Q inductor feel: subtly tightens Q on deeper cuts/boosts
                let prop_q = BASE_QS[i] * (1.0 + 0.025 * (g.abs() as f64));
                self.bands[i].set_params(SvfMode::Bell, MARK_EQ_FREQS[i], prop_q, g as f64);
                self.cached_db[i] = g;
            }
        }
        self.cache_valid = true;
    }

    #[inline(always)]
    pub fn process(&mut self, input: f32, enabled: bool, gains_db: [f32; 5]) -> f32 {
        let target = if enabled { 1.0 } else { 0.0 };
        let ramp = 1.0 / (0.015 * self.sr as f32);
        if self.bypass_mix < target {
            self.bypass_mix = (self.bypass_mix + ramp).min(target);
        } else if self.bypass_mix > target {
            self.bypass_mix = (self.bypass_mix - ramp).max(target);
        }

        if self.bypass_mix <= 1e-5 {
            return input;
        }

        self.tick = self.tick.wrapping_add(1);
        if (self.tick & 7 == 0) || !self.cache_valid {
            self.update_bands(gains_db);
        }

        let mut y = input;
        for b in &mut self.bands {
            y = b.process(y);
        }

        input * (1.0 - self.bypass_mix) + y * self.bypass_mix
    }
}
