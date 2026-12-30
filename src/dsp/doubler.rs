//! Studio Live Stereo Doubler for single-guitar tracking & jamming.
//!
//! Creates a wide, natural double-tracked L/R wall from a single mono guitar
//! without harsh static Haas comb-filtering:
//! - Fractional delay line on the right side (6–28 ms spread)
//! - Organic slow human timing/micro-pitch drift on both sides (incommensurate LFOs)
//! - Subtle complementary mic-angle tonal tilt (L vs R)
//! - Dual all-pass phase decorrelation on R to improve mono compatibility

use crate::dsp::flush_denormal_f32;
use crate::dsp::svf::{SvfMode, TptSvf};
use std::f32::consts::TAU;

/// Simple 1st-order all-pass filter for mono-friendly phase decorrelation.
#[derive(Debug, Clone, Default)]
struct FirstOrderAllPass {
    a: f32,
    x1: f32,
    y1: f32,
}

impl FirstOrderAllPass {
    fn new(sample_rate: f32, freq_hz: f32) -> Self {
        let mut s = Self::default();
        s.set_freq(sample_rate, freq_hz);
        s
    }

    fn set_freq(&mut self, sample_rate: f32, freq_hz: f32) {
        let tan_w = (std::f32::consts::PI * freq_hz.clamp(50.0, sample_rate * 0.4) / sample_rate).tan();
        self.a = (tan_w - 1.0) / (tan_w + 1.0);
    }

    fn reset(&mut self) {
        self.x1 = 0.0;
        self.y1 = 0.0;
    }

    #[inline(always)]
    fn process(&mut self, x: f32) -> f32 {
        let y = flush_denormal_f32(self.a * x + self.x1 - self.a * self.y1);
        self.x1 = flush_denormal_f32(x);
        self.y1 = y;
        y
    }
}

#[derive(Debug, Clone)]
pub struct StereoDoubler {
    sample_rate: f32,
    buf_l: Vec<f32>,
    buf_r: Vec<f32>,
    write_pos: usize,
    phase_l: f32,
    phase_r: f32,
    // Complementary subtle tonal tilt (emulates slightly different mic angle on L vs R)
    tilt_l: TptSvf,
    tilt_r: TptSvf,
    // Phase decorrelators on R channel
    ap1: FirstOrderAllPass,
    ap2: FirstOrderAllPass,
    // Click-free engagement crossfade
    mix: f32,
    buffers_cleared: bool,
}

impl StereoDoubler {
    pub fn new(sample_rate: f32) -> Self {
        let sr = sample_rate.max(8000.0);
        let max_delay_samples = ((0.060 * sr) as usize).max(512).next_power_of_two();
        Self {
            sample_rate: sr,
            buf_l: vec![0.0; max_delay_samples],
            buf_r: vec![0.0; max_delay_samples],
            write_pos: 0,
            phase_l: 0.0,
            phase_r: 1.7,
            tilt_l: TptSvf::new(sr as f64, SvfMode::Bell, 1750.0, 0.9, 1.3),
            tilt_r: TptSvf::new(sr as f64, SvfMode::Bell, 1750.0, 0.9, -1.3),
            ap1: FirstOrderAllPass::new(sr, 420.0),
            ap2: FirstOrderAllPass::new(sr, 1850.0),
            mix: 0.0,
            buffers_cleared: true,
        }
    }

    pub fn set_sample_rate(&mut self, sample_rate: f32) {
        let sr = sample_rate.max(8000.0);
        self.sample_rate = sr;
        let max_delay_samples = ((0.060 * sr) as usize).max(512).next_power_of_two();
        self.buf_l.resize(max_delay_samples, 0.0);
        self.buf_r.resize(max_delay_samples, 0.0);
        self.buf_l.fill(0.0);
        self.buf_r.fill(0.0);
        self.write_pos = 0;
        self.tilt_l.set_sample_rate(sr as f64);
        self.tilt_r.set_sample_rate(sr as f64);
        self.ap1.set_freq(sr, 420.0);
        self.ap2.set_freq(sr, 1850.0);
        self.buffers_cleared = true;
    }

    pub fn reset(&mut self) {
        self.buf_l.fill(0.0);
        self.buf_r.fill(0.0);
        self.write_pos = 0;
        self.tilt_l.reset();
        self.tilt_r.reset();
        self.ap1.reset();
        self.ap2.reset();
        self.mix = 0.0;
        self.buffers_cleared = true;
    }

    #[inline(always)]
    fn read_linear(buf: &[f32], write_pos: usize, delay_samples: f32) -> f32 {
        let mask = buf.len() - 1;
        let max_d = (buf.len() - 2) as f32;
        let d = delay_samples.clamp(0.0, max_d);
        let d_int = d as usize;
        let frac = d - d_int as f32;
        let idx0 = write_pos.wrapping_sub(d_int) & mask;
        let idx1 = write_pos.wrapping_sub(d_int + 1) & mask;
        buf[idx0] + (buf[idx1] - buf[idx0]) * frac
    }

    /// Process a stereo sample pair `(left, right)`.
    ///
    /// - When `enabled == false`, smoothly ramps to bit-transparent pass-through.
    /// - When `enabled == true`, synthesizes a wide, organic L/R double-tracked stereo image.
    /// - `spread_ms`: Right-side timing offset in milliseconds (`6.0..=28.0 ms`).
    #[inline(always)]
    pub fn process(&mut self, left: f32, right: f32, enabled: bool, spread_ms: f32) -> (f32, f32) {
        let target = if enabled { 1.0 } else { 0.0 };
        let ramp = 1.0 / (0.015 * self.sample_rate).max(1.0);
        if (target - self.mix).abs() <= ramp {
            self.mix = target;
        } else if target > self.mix {
            self.mix += ramp;
        } else {
            self.mix -= ramp;
        }

        // True zero-cost bypass when fully off (clear stale delay ring once on idle entry)
        if self.mix <= 1e-5 {
            if !self.buffers_cleared {
                self.buf_l.fill(0.0);
                self.buf_r.fill(0.0);
                self.write_pos = 0;
                self.tilt_l.reset();
                self.tilt_r.reset();
                self.ap1.reset();
                self.ap2.reset();
                self.mix = 0.0;
                self.buffers_cleared = true;
            }
            return (left, right);
        }
        self.buffers_cleared = false;

        // Advance incommensurate slow LFOs for human pick-timing & micro-pitch drift
        self.phase_l = (self.phase_l + TAU * 0.37 / self.sample_rate) % TAU;
        self.phase_r = (self.phase_r + TAU * 0.53 / self.sample_rate) % TAU;

        // Preserve stereo L/R input (so panned Dual-Cab keeps Cab A on Left and runs Cab B
        // through the humanized Right delay/drift path — identical to mono when left == right!)
        let src_l = self.tilt_l.process(left);
        let src_r = self.ap2.process(self.ap1.process(self.tilt_r.process(right)));

        let mask = self.buf_l.len() - 1;
        self.buf_l[self.write_pos] = src_l;
        self.buf_r[self.write_pos] = src_r;

        // L channel stays tight near 0..1.4 ms (keeps live playing feel immediate!)
        let delay_l_ms = 0.7 + 0.55 * self.phase_l.sin();
        // R channel sits at `spread_ms` +/- 0.9 ms organic wander
        let delay_r_ms = (spread_ms.clamp(4.0, 35.0) + 0.85 * self.phase_r.sin()).max(2.0);

        let wet_l = Self::read_linear(&self.buf_l, self.write_pos, delay_l_ms * 0.001 * self.sample_rate);
        let wet_r = Self::read_linear(&self.buf_r, self.write_pos, delay_r_ms * 0.001 * self.sample_rate);

        self.write_pos = (self.write_pos + 1) & mask;

        let out_l = left * (1.0 - self.mix) + wet_l * self.mix;
        let out_r = right * (1.0 - self.mix) + wet_r * self.mix;
        (out_l, out_r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doubler_clears_stale_buffer_on_idle_bypass() {
        let sr = 48_000.0_f32;
        let mut d = StereoDoubler::new(sr);
        for n in 0..4096 {
            let x = 0.5 * (TAU * 330.0 * n as f32 / sr).sin();
            d.process(x, x, true, 20.0);
        }
        // Bypass until fully settled (> 15 ms)
        for _ in 0..2048 {
            d.process(0.0, 0.0, false, 20.0);
        }
        // Re-enable in silence -> zero stale audio may leak
        let mut leak = 0.0_f32;
        for _ in 0..2048 {
            let (yl, yr) = d.process(0.0, 0.0, true, 20.0);
            leak = leak.max(yl.abs().max(yr.abs()));
        }
        assert!(leak < 1e-6, "stale audio leaked on doubler re-enable: {leak}");
    }
}
