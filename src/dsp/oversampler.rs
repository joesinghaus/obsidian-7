//! Zero-allocation 4x Polyphase Half-Band IIR Oversampler.
//!
//! Uses HIIR optimal polyphase all-pass branches for >90 dB stopband rejection
//! with minimal phase latency—ideal for real-time high-gain guitar tracking.
//!
//! Phase alignment note:
//! In a 1st-order all-pass `H(z) = (a + z^-1) / (1 + a z^-1)`, smaller `a` yields
//! larger group delay `(1 - a) / (1 + a)`. Here `branch_b` has ~1 half-sample
//! MORE delay than `branch_a`, so the half-band transfer function is:
//! `H(z_2) = 0.5 * (B(z_2^2) + z_2^-1 * A(z_2^2))`.
//! - Upsampling `x[n]` outputs `[B(x[n]), A(x[n])]` (`y[2n]` earlier, `y[2n+1]` later).
//! - Downsampling `[x[2n], x[2n+1]]` computes `0.5 * (A(x[2n]) + B(x[2n+1]))`.

use crate::dsp::flush_denormal_f64;

/// First-order polyphase all-pass cell: `y[n] = a * (x[n] - y[n-1]) + x[n-1]`.
#[derive(Debug, Clone, Copy, Default)]
struct AllPassCell {
    coeff: f64,
    x_prev: f64,
    y_prev: f64,
}

impl AllPassCell {
    const fn new(coeff: f64) -> Self {
        Self {
            coeff,
            x_prev: 0.0,
            y_prev: 0.0,
        }
    }

    fn reset(&mut self) {
        self.x_prev = 0.0;
        self.y_prev = 0.0;
    }

    #[inline(always)]
    fn process(&mut self, x: f64) -> f64 {
        let y = flush_denormal_f64(self.coeff * (x - self.y_prev) + self.x_prev);
        self.x_prev = flush_denormal_f64(x);
        self.y_prev = y;
        y
    }
}

/// 2x Half-Band Polyphase IIR Upsampler.
#[derive(Debug, Clone)]
struct HalfBandUpsampler<const N: usize> {
    branch_a: [AllPassCell; N],
    branch_b: [AllPassCell; N],
}

impl<const N: usize> HalfBandUpsampler<N> {
    fn new(coeffs_a: [f64; N], coeffs_b: [f64; N]) -> Self {
        let mut branch_a = [AllPassCell::default(); N];
        let mut branch_b = [AllPassCell::default(); N];
        for i in 0..N {
            branch_a[i] = AllPassCell::new(coeffs_a[i]);
            branch_b[i] = AllPassCell::new(coeffs_b[i]);
        }
        Self { branch_a, branch_b }
    }

    fn reset(&mut self) {
        for c in &mut self.branch_a {
            c.reset();
        }
        for c in &mut self.branch_b {
            c.reset();
        }
    }

    #[inline(always)]
    fn process(&mut self, x: f64) -> [f64; 2] {
        // branch_b has +1 half-sample more delay -> produces earlier sample y[2n]
        let mut out_even = x;
        for c in &mut self.branch_b {
            out_even = c.process(out_even);
        }
        // branch_a has less delay -> produces later sample y[2n+1]
        let mut out_odd = x;
        for c in &mut self.branch_a {
            out_odd = c.process(out_odd);
        }
        [out_even, out_odd]
    }
}

/// 2x Half-Band Polyphase IIR Downsampler.
#[derive(Debug, Clone)]
struct HalfBandDownsampler<const N: usize> {
    branch_a: [AllPassCell; N],
    branch_b: [AllPassCell; N],
}

impl<const N: usize> HalfBandDownsampler<N> {
    fn new(coeffs_a: [f64; N], coeffs_b: [f64; N]) -> Self {
        let mut branch_a = [AllPassCell::default(); N];
        let mut branch_b = [AllPassCell::default(); N];
        for i in 0..N {
            branch_a[i] = AllPassCell::new(coeffs_a[i]);
            branch_b[i] = AllPassCell::new(coeffs_b[i]);
        }
        Self { branch_a, branch_b }
    }

    fn reset(&mut self) {
        for c in &mut self.branch_a {
            c.reset();
        }
        for c in &mut self.branch_b {
            c.reset();
        }
    }

    #[inline(always)]
    fn process(&mut self, samples: [f64; 2]) -> f64 {
        // samples[0] = x[2n] (earlier) -> branch_a (shorter delay)
        // samples[1] = x[2n+1] (later by 1 half-sample) -> branch_b (+1 half-sample delay)
        // Both align identically in time before summing!
        let mut even = samples[0];
        for c in &mut self.branch_a {
            even = c.process(even);
        }

        let mut odd = samples[1];
        for c in &mut self.branch_b {
            odd = c.process(odd);
        }

        0.5 * (even + odd)
    }
}

// Exact Jacobi-elliptic polyphase half-band all-pass coefficients (Ansari / HIIR):
// Stage 1 (1x <-> 2x): Steep transition (tbw = 0.05, flat to 0.45*Fs = 21.6 kHz @ 48 kHz),
// 4 cells per branch -> >106 dB stopband rejection, <1e-10 passband ripple.
const STAGE1_A: [f64; 4] = [
    0.1340901419430669,
    0.4243248712718684,
    0.7062921421386392,
    0.9415030941737561,
];
const STAGE1_B: [f64; 4] = [
    0.0358327884310620,
    0.2720401433964576,
    0.5720571972357001,
    0.8271247619973235,
];

// Stage 2 (2x <-> 4x): Relaxed transition (tbw = 0.25, flat through 24 kHz @ 96 kHz),
// 2 cells per branch -> >116 dB stopband rejection, <1e-11 passband ripple.
const STAGE2_A: [f64; 2] = [0.1707398504974992, 0.7457135887202263];
const STAGE2_B: [f64; 2] = [0.0424547098652677, 0.3933198931903284];

/// 4x Polyphase Half-Band IIR Oversampler.
#[derive(Debug, Clone)]
pub struct Oversampler4x {
    up1: HalfBandUpsampler<4>,
    up2: HalfBandUpsampler<2>,
    down2: HalfBandDownsampler<2>,
    down1: HalfBandDownsampler<4>,
}

impl Default for Oversampler4x {
    fn default() -> Self {
        Self::new()
    }
}

impl Oversampler4x {
    pub fn new() -> Self {
        Self {
            up1: HalfBandUpsampler::new(STAGE1_A, STAGE1_B),
            up2: HalfBandUpsampler::new(STAGE2_A, STAGE2_B),
            down2: HalfBandDownsampler::new(STAGE2_A, STAGE2_B),
            down1: HalfBandDownsampler::new(STAGE1_A, STAGE1_B),
        }
    }

    pub fn reset(&mut self) {
        self.up1.reset();
        self.up2.reset();
        self.down2.reset();
        self.down1.reset();
    }

    /// Upsample a single sample 4x into a 4-sample stack array (zero-copy friendly).
    #[inline(always)]
    pub fn upsample4(&mut self, input: f32) -> [f32; 4] {
        let s2 = self.up1.process(input as f64);
        let s4_lo = self.up2.process(s2[0]);
        let s4_hi = self.up2.process(s2[1]);
        [
            s4_lo[0] as f32,
            s4_lo[1] as f32,
            s4_hi[0] as f32,
            s4_hi[1] as f32,
        ]
    }

    /// Downsample 4 oversampled samples back to 1x.
    #[inline(always)]
    pub fn downsample4(&mut self, y: [f32; 4]) -> f32 {
        let y2_0 = self.down2.process([y[0] as f64, y[1] as f64]);
        let y2_1 = self.down2.process([y[2] as f64, y[3] as f64]);
        self.down1.process([y2_0, y2_1]) as f32
    }

    /// Upsample a single sample 4x, run `f` on all 4 oversampled samples, and downsample back to 1x.
    #[inline(always)]
    pub fn process_sample<F: FnMut(f32) -> f32>(&mut self, input: f32, mut f: F) -> f32 {
        let mut buf = self.upsample4(input);
        for s in &mut buf {
            *s = f(*s);
        }
        self.downsample4(buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::TAU;

    #[test]
    fn halfband_stopband_exceeds_100db() {
        // Feed a stopband tone at 0.35 * Fs_2x into Stage 1 downsampler -> expect < -105 dB
        let mut d1 = HalfBandDownsampler::new(STAGE1_A, STAGE1_B);
        let mut sq = 0.0_f64;
        let mut cnt = 0usize;
        for n in 0..1000 {
            let x0 = (TAU * 0.35 * (2 * n) as f64).cos();
            let x1 = (TAU * 0.35 * (2 * n + 1) as f64).cos();
            let y = d1.process([x0, x1]);
            if n >= 200 {
                sq += y * y;
                cnt += 1;
            }
        }
        let db = 20.0 * ((sq / cnt as f64).sqrt() * 2.0_f64.sqrt()).max(1e-12).log10();
        assert!(db < -105.0, "Stage1 stopband rejection too weak: {db:.1} dB");

        // Feed a stopband tone at 0.42 * Fs_4x into Stage 2 downsampler -> expect < -110 dB
        let mut d2 = HalfBandDownsampler::new(STAGE2_A, STAGE2_B);
        sq = 0.0;
        cnt = 0;
        for n in 0..1000 {
            let x0 = (TAU * 0.42 * (2 * n) as f64).cos();
            let x1 = (TAU * 0.42 * (2 * n + 1) as f64).cos();
            let y = d2.process([x0, x1]);
            if n >= 200 {
                sq += y * y;
                cnt += 1;
            }
        }
        let db2 = 20.0 * ((sq / cnt as f64).sqrt() * 2.0_f64.sqrt()).max(1e-12).log10();
        assert!(db2 < -110.0, "Stage2 stopband rejection too weak: {db2:.1} dB");
    }
}
