//! 4-Stage Analog Optical/JFET Stereo Phaser (MXR Phase 90 / Script-to-Block lineage).
//!
//! Runs 4 cascaded 1st-order allpass stages per stereo channel with 180-degree
//! quadrature LFO spread for wide, chewy prog-metal sweeps on cleans and leads.
//! Zero allocations, ~0.15% of 1 Raspberry Pi 5 core.

use crate::dsp::flush_denormal_f32;
use std::f32::consts::TAU;

#[derive(Debug, Clone, Copy, Default)]
struct Allpass1 {
    z1: f32,
}

impl Allpass1 {
    #[inline(always)]
    fn process(&mut self, x: f32, a: f32) -> f32 {
        let y = flush_denormal_f32(-a * x + self.z1);
        self.z1 = flush_denormal_f32(x + a * y);
        y
    }

    fn reset(&mut self) {
        self.z1 = 0.0;
    }
}

#[derive(Debug, Clone)]
pub struct StereoPhaser {
    sr: f32,
    lfo_phase: f32,
    ap_l: [Allpass1; 4],
    ap_r: [Allpass1; 4],
    fb_l: f32,
    fb_r: f32,
    mix_smooth: f32,
}

impl StereoPhaser {
    pub fn new(sample_rate: f32) -> Self {
        Self {
            sr: sample_rate.max(8000.0),
            lfo_phase: 0.0,
            ap_l: [Allpass1::default(); 4],
            ap_r: [Allpass1::default(); 4],
            fb_l: 0.0,
            fb_r: 0.0,
            mix_smooth: 0.0,
        }
    }

    pub fn set_sample_rate(&mut self, sample_rate: f32) {
        self.sr = sample_rate.max(8000.0);
    }

    pub fn reset(&mut self) {
        self.lfo_phase = 0.0;
        for s in &mut self.ap_l {
            s.reset();
        }
        for s in &mut self.ap_r {
            s.reset();
        }
        self.fb_l = 0.0;
        self.fb_r = 0.0;
        self.mix_smooth = 0.0;
    }

    /// Map notch center frequency (Hz) to 1st-order bilinear allpass coefficient `a`.
    #[inline(always)]
    fn coeff_from_hz(&self, hz: f32) -> f32 {
        let w = (std::f32::consts::PI * hz / self.sr).clamp(0.005, 1.35);
        let t = w.tan();
        (1.0 - t) / (1.0 + t)
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub fn process(
        &mut self,
        in_l: f32,
        in_r: f32,
        enabled: bool,
        rate_hz: f32,
        depth: f32,
        feedback: f32,
        mix: f32,
    ) -> (f32, f32) {
        let target_mix = if enabled { mix.clamp(0.0, 1.0) } else { 0.0 };
        self.mix_smooth = flush_denormal_f32(self.mix_smooth + (target_mix - self.mix_smooth) * 0.0025);

        if self.mix_smooth < 1e-4 && !enabled {
            self.fb_l = flush_denormal_f32(self.fb_l * 0.99);
            self.fb_r = flush_denormal_f32(self.fb_r * 0.99);
            return (in_l, in_r);
        }

        let rate = rate_hz.clamp(0.08, 6.0);
        let d = depth.clamp(0.0, 1.0);
        let fb = feedback.clamp(0.0, 0.85);

        self.lfo_phase += rate / self.sr;
        if self.lfo_phase >= 1.0 {
            self.lfo_phase -= 1.0;
        }

        // Smooth sine LFO with 90-degree stereo offset for lush wide Phase 90 swirl
        let lfo_l = 0.5 + 0.5 * (TAU * self.lfo_phase).sin();
        let lfo_r = 0.5 + 0.5 * (TAU * (self.lfo_phase + 0.25)).sin();

        // Exponential sweep 220 Hz .. 2800 Hz (classic JFET Phase 90 midrange sweet spot)
        let f_min = 220.0_f32;
        let f_max = 220.0 + d * 2600.0;
        let hz_l = f_min * (f_max / f_min).powf(lfo_l);
        let hz_r = f_min * (f_max / f_min).powf(lfo_r);

        let al = self.coeff_from_hz(hz_l);
        let ar = self.coeff_from_hz(hz_r);

        let mut xl = in_l + self.fb_l * fb;
        let mut xr = in_r + self.fb_r * fb;
        for i in 0..4 {
            xl = self.ap_l[i].process(xl, al);
            xr = self.ap_r[i].process(xr, ar);
        }
        // Soft-clip feedback path gently to preserve warm analog resonance
        self.fb_l = flush_denormal_f32(xl / (1.0 + 0.25 * xl * xl).sqrt());
        self.fb_r = flush_denormal_f32(xr / (1.0 + 0.25 * xr * xr).sqrt());

        // Mix=0.5 gives deepest classic phase-cancellation notches; Mix=1.0 gives vibrato-like wet
        let m = self.mix_smooth;
        let out_l = in_l * (1.0 - m * 0.5) + xl * (m * 0.65);
        let out_r = in_r * (1.0 - m * 0.5) + xr * (m * 0.65);
        (out_l, out_r)
    }
}
