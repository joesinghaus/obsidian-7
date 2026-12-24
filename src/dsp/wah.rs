//! Pre-amp CryBaby / Morley Bad Horsie Inductor Wah with Auto-Engage.
//!
//! Runs directly before the OD boost and preamp so its resonant bandpass peak
//! drives the tube saturation into vocal, screaming lead sweeps.
//!
//! - Exponential sweep from `340 Hz` (heel) to `2,250 Hz` (toe)
//! - Subtle inductor harmonic warmth + parallel dry body so 7-string lows stay thick
//! - **Auto-Engage** (Morley Bad Horsie style): rocking `pedal_pos` above `4%`
//!   engages cleanly over 15 ms; resting at heel-down (`< 3%`) for 220 ms
//!   auto-bypasses with zero clicks (no toe switch needed!)

use crate::dsp::svf::{SvfMode, TptSvf};

#[derive(Debug, Clone)]
pub struct InductorWah {
    sr: f32,
    bp: TptSvf,
    smooth_pos: f32,
    bypass_mix: f32,
    auto_active: bool,
    heel_timer_samples: u32,
    last_freq: f32,
    last_q: f32,
    tick: u8,
}

impl InductorWah {
    pub fn new(sample_rate: f32) -> Self {
        let sr = sample_rate.max(8000.0);
        Self {
            sr,
            bp: TptSvf::new(sr as f64, SvfMode::BandPass, 800.0, 3.8, 0.0),
            smooth_pos: 0.0,
            bypass_mix: 0.0,
            auto_active: false,
            heel_timer_samples: 0,
            last_freq: -1.0,
            last_q: -1.0,
            tick: 0,
        }
    }

    pub fn set_sample_rate(&mut self, sample_rate: f32) {
        self.sr = sample_rate.max(8000.0);
        self.bp.set_sample_rate(self.sr as f64);
        self.last_freq = -1.0;
    }

    pub fn reset(&mut self) {
        self.bp.reset();
        self.smooth_pos = 0.0;
        self.bypass_mix = 0.0;
        self.auto_active = false;
        self.heel_timer_samples = 0;
        self.last_freq = -1.0;
        self.tick = 0;
    }

    /// Process one pre-amp sample.
    ///
    /// - `enabled`: manual engage switch (great for cocked-wah rhythm/lead tones)
    /// - `auto_engage`: when true, rocking `pedal_pos > 0.04` automatically engages wah
    ///   and returning `< 0.03` for 220 ms auto-bypasses it
    /// - `pedal_pos`: `0.0` (heel) .. `1.0` (toe)
    /// - `resonance`: `0.0..=1.0` (maps to musical inductor Q `2.4..6.2`)
    #[inline(always)]
    pub fn process(
        &mut self,
        input: f32,
        enabled: bool,
        auto_engage: bool,
        pedal_pos: f32,
        resonance: f32,
    ) -> (f32, bool) {
        let pos = pedal_pos.clamp(0.0, 1.0);

        // Auto-engage state machine (Morley Bad Horsie feel)
        if auto_engage {
            let release_samples = (0.220 * self.sr) as u32;
            if pos > 0.04 {
                self.auto_active = true;
                self.heel_timer_samples = 0;
            } else if pos < 0.03 && self.auto_active {
                self.heel_timer_samples = self.heel_timer_samples.saturating_add(1);
                if self.heel_timer_samples >= release_samples {
                    self.auto_active = false;
                }
            }
        } else {
            self.auto_active = false;
            self.heel_timer_samples = 0;
        }

        let active = enabled || self.auto_active;
        let target = if active { 1.0 } else { 0.0 };
        let ramp = 1.0 / (0.015 * self.sr);
        if self.bypass_mix < target {
            self.bypass_mix = (self.bypass_mix + ramp).min(target);
        } else if self.bypass_mix > target {
            self.bypass_mix = (self.bypass_mix - ramp).max(target);
        }

        // Smooth pedal motion (~8 ms) prevents zipper noise on 7-bit MIDI CC steps!
        let pos_alpha = 1.0 / (0.008 * self.sr).max(1.0);
        self.smooth_pos += (pos - self.smooth_pos) * pos_alpha;

        if self.bypass_mix <= 1e-5 {
            return (input, false);
        }

        // Exponential sweep: 340 Hz (heel) -> 2250 Hz (toe), authentic CryBaby pot taper
        let freq = 340.0 * (2250.0_f32 / 340.0).powf(self.smooth_pos);
        // Slightly widen Q at extreme heel/toe so it never sounds thin or piercing
        let q_base = 2.4 + resonance.clamp(0.0, 1.0) * 3.8;
        let q = q_base * (1.0 - 0.18 * self.smooth_pos);

        self.tick = self.tick.wrapping_add(1);
        if (self.tick & 3 == 0)
            && ((freq - self.last_freq).abs() > 0.5 || (q - self.last_q).abs() > 0.02)
        {
            self.bp.set_params(SvfMode::BandPass, freq as f64, q as f64, 0.0);
            self.last_freq = freq;
            self.last_q = q;
        }

        // Authentic CryBaby inductor topology: resonant bandpass + subtle warm dry body
        let bp_out = self.bp.process(input);
        // Mild Fasel-inductor core warmth
        let ind = (bp_out * 1.45) / (1.0 + 0.12 * bp_out * bp_out).sqrt();
        // Gain-compensated resonant peak + 22% dry blend keeps chords meaty
        let wet = input * 0.22 + ind * 1.55;

        let out = input * (1.0 - self.bypass_mix) + wet * self.bypass_mix;
        (out, active)
    }
}
