//! Core 5-channel 7-string metal guitar amplifier DSP engine.
//!
//! Voiced for crushing, tight, musical 7-string tones (Nevermore / Andy Sneap style):
//! - **Clean**: Dark, glassy, piano-like cleans with subtle optical leveling
//! - **Rhythm**: Tight pre-shaped 4-stage cascaded tube preamp with dynamic bias
//!   compression (percussive pick snap), real inter-stage coupling, and zero fuzz
//! - **Lead**: Thick, singing vocal mids with fluid sustain and smooth top end
//! - **Switchable Pre-Boost**: OD808 (classic TS/Maxon) | Grind 33 (Fortin 33 clank) | TC Pre
//! - **Parallel Dual-Amp Blend**: Blend a complementary Amp B (`5150 Grind`, `Recto Modern`,
//!   or `Clean Clarity`) right alongside the main amp for massive studio layering
//! - **Optimized Real-Time Path**: All `exp()` envelope coefficients are precomputed on
//!   sample-rate changes and SVF `tan()` coefficients only update when controls actually move.

use crate::dsp::flush_denormal_f32;
use crate::dsp::oversampler::Oversampler4x;
use crate::dsp::svf::{OnePoleHp, OnePoleLp, SvfMode, TptSvf};

/// 1st-order Antiderivative Antialiasing (ADAA1) state in `f64` precision.
/// Uses exact closed-form `sqrt`-based antiderivatives (zero `log`/`cosh`, negligible CPU)
/// to suppress high-order fold-back harmonics across cascaded high-gain tube stages.
#[derive(Debug, Clone, Copy, Default)]
struct Adaa1 {
    x_prev: f64,
    f_prev: f64,
    init: bool,
}

impl Adaa1 {
    #[inline(always)]
    fn reset(&mut self) {
        self.x_prev = 0.0;
        self.f_prev = 0.0;
        self.init = false;
    }

    #[inline(always)]
    fn process<F, G>(&mut self, x: f32, f: F, antideriv: G) -> f32
    where
        F: FnOnce(f64) -> f64,
        G: FnOnce(f64) -> f64,
    {
        let xd = x as f64;
        let fx = antideriv(xd);
        if !self.init {
            self.x_prev = xd;
            self.f_prev = fx;
            self.init = true;
            return f(xd) as f32;
        }
        let dx = xd - self.x_prev;
        let y = if dx.abs() > 1e-5 {
            (fx - self.f_prev) / dx
        } else {
            f(0.5 * (xd + self.x_prev))
        };
        self.x_prev = xd;
        self.f_prev = fx;
        y as f32
    }

    /// ADAA1 for symmetric algebraic soft-clipper `s / sqrt(1 + k * s^2)`.
    #[inline(always)]
    fn alg_clip(&mut self, s: f32, k: f64) -> f32 {
        self.process(
            s,
            |v| v / (1.0 + k * v * v).sqrt(),
            |v| (1.0 + k * v * v).sqrt() / k,
        )
    }

    /// ADAA1 for pure bounded Child-Langmuir even-order harmonic bloom `m*v^2 / (1 + m*v^2)`.
    /// Generates velvety, phase-coherent 2nd & 4th octave singing overtones from a smooth,
    /// un-squared fundamental tap — zero odd harshness, exact 0.0 in silence, alias-free!
    #[inline(always)]
    fn even_bloom(&mut self, x: f32, drive: f32, m: f64) -> f32 {
        let sm = m.sqrt();
        let shape = |v: f64| -> f64 {
            let v2 = v * v;
            (m * v2) / (1.0 + m * v2)
        };
        let antideriv = |v: f64| -> f64 { v - (sm * v).atan() / sm };
        self.process(x * drive, shape, antideriv)
    }

    /// ADAA1 for asymmetric tube-triode waveshaper `triode_shape(x * drive + bias) - triode_shape(bias)`.
    #[inline(always)]
    fn triode(&mut self, x: f32, drive: f32, bias: f32) -> f32 {
        const KP: f64 = 1.15 * 1.15;
        const KN: f64 = 0.78 * 0.78;
        let shape = |v: f64| -> f64 {
            let k = if v >= 0.0 { KP } else { KN };
            v / (1.0 + k * v * v).sqrt()
        };
        let antideriv = |v: f64| -> f64 {
            let k = if v >= 0.0 { KP } else { KN };
            ((1.0 + k * v * v).sqrt() - 1.0) / k
        };
        let s = x * drive + bias;
        self.process(s, shape, antideriv) - shape(bias as f64) as f32
    }

    /// ADAA1 for asymmetric JFET / solid-state waveshaper (stiff Valvestate 8100 / VH-140C knee).
    #[inline(always)]
    fn jfet(&mut self, x: f32, drive: f32, bias: f32) -> f32 {
        const KP: f64 = 1.65 * 1.65;
        const KN: f64 = 1.32 * 1.32;
        let shape = |v: f64| -> f64 {
            let k = if v >= 0.0 { KP } else { KN };
            v / (1.0 + k * v * v).sqrt()
        };
        let antideriv = |v: f64| -> f64 {
            let k = if v >= 0.0 { KP } else { KN };
            ((1.0 + k * v * v).sqrt() - 1.0) / k
        };
        let s = x * drive + bias;
        (self.process(s, shape, antideriv) - shape(bias as f64) as f32) * 1.32
    }

    /// ADAA1 for C2-continuous 39k cold-clipper stage (SLO-100 / 5150).
    #[inline(always)]
    fn cold_clipper(&mut self, x: f32, drive: f32, dyn_bias: f32) -> f32 {
        const HI: f64 = 0.22;
        const LO: f64 = -0.75;
        const HEAD: f64 = 0.58;
        const FLOOR: f64 = 0.48;
        let shape = |s: f64| -> f64 {
            if s > HI {
                let d = (s - HI) / HEAD;
                HI + HEAD * (d / (1.0 + d * d).sqrt())
            } else if s < LO {
                let d = (s - LO) / FLOOR;
                LO + FLOOR * (d / (1.0 + d * d).sqrt())
            } else {
                s
            }
        };
        let antideriv = |s: f64| -> f64 {
            if s > HI {
                let d = (s - HI) / HEAD;
                0.5 * HI * HI + HI * (s - HI) + HEAD * HEAD * ((1.0 + d * d).sqrt() - 1.0)
            } else if s < LO {
                let d = (s - LO) / FLOOR;
                0.5 * LO * LO + LO * (s - LO) + FLOOR * FLOOR * ((1.0 + d * d).sqrt() - 1.0)
            } else {
                0.5 * s * s
            }
        };
        let s = x * drive - dyn_bias;
        self.process(s, shape, antideriv) + dyn_bias * 0.5
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AmpChannel {
    Acoustic = 0,
    Clean = 1,
    Rhythm = 2,
    Lead = 3,
    Crunch = 4,
}

impl AmpChannel {
    /// Parallel Preamp Blend voices (5150, Recto, Clean Attack, 8100) are voiced for
    /// the driven channels (`Crunch`, `Rhythm`, `Lead`) and bypassed on `Acoustic` and `Clean`.
    #[inline(always)]
    pub const fn supports_preamp_blend(self) -> bool {
        matches!(self, Self::Crunch | Self::Rhythm | Self::Lead)
    }

    /// Per-channel tone-stack / power-stage center offsets `(bass, mid, treble, depth, presence)`
    /// in normalized knob units (`0.0..=1.0`) so that `0.50` (`5.0` noon) produces each channel's
    /// exact calibrated voicing.
    #[inline(always)]
    pub const fn tone_center_offsets(self) -> (f32, f32, f32, f32, f32) {
        match self {
            Self::Acoustic => (0.02, -0.02, 0.02, 0.00, 0.02),
            Self::Clean => (0.04, -0.04, 0.12, 0.02, 0.08),
            Self::Crunch => (0.02, 0.12, 0.08, 0.02, 0.06),
            Self::Rhythm => (0.08, 0.06, 0.06, 0.14, 0.06),
            Self::Lead => (0.02, 0.04, 0.04, 0.02, 0.02),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoostMode {
    /// Classic Maxon OD808 / TS9: tight low-cut + 1.15 kHz mid push + smooth diode clip
    Od808 = 0,
    /// Fortin 33 / Grind style: aggressive 260 Hz low cut + razor 1.8 kHz pick clank
    Grind33 = 1,
    /// TC Electronic Integrated Preamp: high-headroom clean boost + sculpted low/high contour
    TcPre = 2,
    /// ProCo RAT / LM308 warm fuzz-distortion: slew-limited op-amp + hard diode clip + 3.1 kHz filter
    /// (massive glowing wall-of-chords atmospheric black metal / WITTR / doom / sludge)
    RatFuzz = 3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DualAmpVoice {
    /// Tight, biting 5150-style upper-mid chainsaw layer
    Grind5150 = 0,
    /// Scooped, massive Modern Rectifier wall layer
    RectoModern = 1,
    /// Ultra-clean dynamic DI articulation layer (secret studio chord-definition trick)
    CleanClarity = 2,
    /// Marshall Valvestate 8100 / Ampeg VH-140C dry zero-sag solid-state death-metal layer
    /// (Death / Atheist / Nile razor-tight midrange articulation)
    Valvestate8100 = 3,
}

#[derive(Debug, Clone, Copy)]
pub struct AmpControl {
    pub channel: AmpChannel,
    pub gain: f32,          // 0.0..=1.0
    pub tight_hz: f32,      // 60.0..=350.0 Hz pre-distortion high-pass
    pub boost: bool,        // Enable pre-amp boost pedal
    pub boost_mode: BoostMode,
    pub bass: f32,          // 0.0..=1.0 (0.5 = neutral)
    pub mid: f32,           // 0.0..=1.0 (0.5 = neutral)
    pub treble: f32,        // 0.0..=1.0 (0.5 = neutral)
    pub depth: f32,         // 0.0..=1.0 (0.5 = neutral) power-amp low resonance
    pub presence: f32,      // 0.0..=1.0 (0.5 = neutral) power-amp high shelf
    pub oversample: bool,
    pub dual_amp: bool,     // Parallel Amp B blending
    pub dual_voice: DualAmpVoice,
    pub dual_blend: f32,    // 0.0..=1.0 wet ratio of Amp B
}

impl Default for AmpControl {
    fn default() -> Self {
        Self {
            channel: AmpChannel::Rhythm,
            gain: 0.58,
            tight_hz: 195.0,
            boost: true,
            boost_mode: BoostMode::Od808,
            bass: 0.50,
            mid: 0.50,
            treble: 0.50,
            depth: 0.50,
            presence: 0.50,
            oversample: true,
            dual_amp: false,
            dual_voice: DualAmpVoice::Grind5150,
            dual_blend: 0.35,
        }
    }
}

#[derive(Debug, Clone)]
pub struct MetalAmp {
    base_sr: f64,
    os_sr: f64,
    oversampler: Oversampler4x,

    // Pre-computed envelope coefficients (ZERO exp() inside the sample loop!)
    clean_att: f32,
    clean_rel: f32,
    lead_att: f32,
    lead_rel: f32,
    grid_att: f32,
    grid_rel_rhythm: f32,
    grid_rel_lead: f32,
    sag_att: f32,
    sag_rel: f32,

    // Pre-distortion input shaping (runs at oversampled rate)
    tight_hpf: OnePoleHp,
    boost_low_shelf: TptSvf,
    boost_mid: TptSvf,
    boost_lp: OnePoleLp,
    boost_slew: f32,

    // Clean & Acoustic channel optical leveling, bright cap, spruce top-plate dynamics,
    // bronze-string air, decay HF damping & transient snap
    clean_env: f32,
    clean_bright_hp: OnePoleHp,
    clean_scoop: TptSvf,
    clean_air: TptSvf,
    ac_dehumbuck: TptSvf,
    ac_brilliance: TptSvf,
    ac_sparkle: TptSvf,
    ac_spruce_low_bp: TptSvf,
    ac_spruce_bark_bp: TptSvf,
    ac_decay_lp: OnePoleLp,
    ac_snap_hp: OnePoleHp,
    ac_snap_lp: OnePoleLp,
    ac_exc_bp: TptSvf,
    ac_exc_hp: OnePoleHp,
    ac_comp_att: f32,
    ac_comp_rel: f32,
    ac_fast_env: f32,
    ac_slow_env: f32,
    ac_fast_att: f32,
    ac_slow_att: f32,
    ac_env_rel: f32,
    ac_rms_s1: f32,
    ac_rms_env: f32,
    ac_decay_ref: f32,
    ac_rms_alpha: f32,
    ac_decay_att: f32,
    ac_decay_rel: f32,

    // Crunch bright cap & analytical iron output-transformer flux state (runs at os_sr)
    cr_bright_hp: OnePoleHp,
    cr_flux_lp: OnePoleLp,
    cr_flux_alpha: f32,
    cr_flux_state: f32,

    // Main cascaded preamp inter-stage filters & ADAA1 clipper states
    adaa_boost: Adaa1,
    adaa_s1: Adaa1,
    adaa_s2: Adaa1,
    adaa_s3: Adaa1,
    adaa_s4: Adaa1,
    adaa_lead_bloom: Adaa1,
    adaa_power: Adaa1,
    stage1_bright: TptSvf,
    inter1_hp: OnePoleHp,
    inter1_lp: OnePoleLp,
    lead_bloom_dc: OnePoleHp,
    lead_bloom_lp: OnePoleLp,
    inter2_mid_focus: TptSvf,
    inter2_hp: OnePoleHp,
    inter2_lp: OnePoleLp,
    cold_dc: OnePoleHp,
    inter3_lp: OnePoleLp,
    stage4_dc: OnePoleHp,
    grid_env: f32,

    // Parallel Amp B (phase-aligned 4-stage ADAA1 preamp inside the same oversampled pass)
    b_adaa_s1: Adaa1,
    b_adaa_s2: Adaa1,
    b_adaa_s3: Adaa1,
    b_adaa_s4: Adaa1,
    b_hp: OnePoleHp,
    b_bright: TptSvf,
    b_inter1_hp: OnePoleHp,
    b_inter1_lp: OnePoleLp,
    b_mid: TptSvf,
    b_inter2_hp: OnePoleHp,
    b_inter2_lp: OnePoleLp,
    b_cold_dc: OnePoleHp,
    b_inter3_lp: OnePoleLp,
    b_post_eq: TptSvf,
    b_dc: OnePoleHp,
    b_env: f32,
    b_grid_env: f32,
    b_clean_delay: [f32; 96],
    b_clean_wr: usize,
    dual_split_a: OnePoleLp,
    dual_split_b: OnePoleLp,
    dual_mix: f32,

    // Tone stack & Power amp (runs at base sample rate)
    power_low_body: TptSvf,
    power_dc: OnePoleHp,
    tone_bass: TptSvf,
    tone_mid: TptSvf,
    tone_treble: TptSvf,
    power_depth: TptSvf,
    power_presence: TptSvf,
    // Reactive 4x12 V30 Speaker Impedance Curve (98 Hz resonance, 285 Hz trough, 3.2 kHz coil rise)
    sic_res_bp: TptSvf,
    sic_trough: TptSvf,
    sic_induct: TptSvf,
    // Open-Back 2x12 Clean Speaker Impedance Curve (76 Hz bloom, 240 Hz trough, 3.4 kHz shimmer)
    // + fast-attack / 55 ms release dynamic paper-cone transient cushion (runs at base_sr on Clean only)
    clean_sic_res: TptSvf,
    clean_sic_trough: TptSvf,
    clean_sic_chime: TptSvf,
    clean_cone_env: f32,
    clean_cone_att: f32,
    clean_cone_rel: f32,
    sag_low_lp: OnePoleLp,
    power_lp: OnePoleLp,
    sag_env: f32,

    boost_mix: f32,
    last_oversample: bool,
    coeff_tick: u8,

    // Cached control snapshot so SVF tan() coefficients only recompute when knobs move
    cache_valid: bool,
    c_channel: AmpChannel,
    c_boost_mode: BoostMode,
    c_dual_voice: DualAmpVoice,
    c_tight_hz: f32,
    c_bass: f32,
    c_mid: f32,
    c_treble: f32,
    c_depth: f32,
    c_presence: f32,
}

impl MetalAmp {
    pub fn new(sample_rate: f64) -> Self {
        let base_sr = sample_rate.max(8000.0);
        let os_sr = base_sr * 4.0;

        let mut amp = Self {
            base_sr,
            os_sr,
            oversampler: Oversampler4x::new(),

            clean_att: 0.99,
            clean_rel: 0.999,
            lead_att: 0.99,
            lead_rel: 0.999,
            grid_att: 0.99,
            grid_rel_rhythm: 0.999,
            grid_rel_lead: 0.999,
            sag_att: 0.99,
            sag_rel: 0.999,

            tight_hpf: OnePoleHp::new(os_sr, 180.0),
            boost_low_shelf: TptSvf::new(os_sr, SvfMode::LowShelf, 220.0, 0.707, -4.5),
            boost_mid: TptSvf::new(os_sr, SvfMode::Bell, 1150.0, 1.1, 4.5),
            boost_lp: OnePoleLp::new(os_sr, 4600.0),
            boost_slew: 0.0,

            clean_env: 0.0,
            clean_bright_hp: OnePoleHp::new(os_sr, 3000.0),
            clean_scoop: TptSvf::new(os_sr, SvfMode::Bell, 420.0, 0.90, -1.2),
            clean_air: TptSvf::new(os_sr, SvfMode::HighShelf, 4800.0, 0.707, 1.2),
            ac_dehumbuck: TptSvf::new(os_sr, SvfMode::Bell, 720.0, 0.68, -8.8),
            ac_brilliance: TptSvf::new(os_sr, SvfMode::HighShelf, 2800.0, 0.707, 3.6),
            ac_sparkle: TptSvf::new(os_sr, SvfMode::HighShelf, 7000.0, 0.707, 3.0),
            ac_spruce_low_bp: TptSvf::new(os_sr, SvfMode::BandPass, 155.0, 1.35, 0.0),
            ac_spruce_bark_bp: TptSvf::new(os_sr, SvfMode::BandPass, 3700.0, 1.05, 0.0),
            ac_decay_lp: OnePoleLp::new(os_sr, 4000.0),
            ac_snap_hp: OnePoleHp::new(os_sr, 2600.0),
            ac_snap_lp: OnePoleLp::new(os_sr, 11500.0),
            ac_exc_bp: TptSvf::new(os_sr, SvfMode::BandPass, 1850.0, 0.58, 0.0),
            ac_exc_hp: OnePoleHp::new(os_sr, 3600.0),
            ac_comp_att: 0.99,
            ac_comp_rel: 0.999,
            ac_fast_env: 0.0,
            ac_slow_env: 0.0,
            ac_fast_att: 0.99,
            ac_slow_att: 0.999,
            ac_env_rel: 0.999,
            ac_rms_s1: 0.0,
            ac_rms_env: 0.0,
            ac_decay_ref: 0.0,
            ac_rms_alpha: 0.999,
            ac_decay_att: 0.99,
            ac_decay_rel: 0.999,

            cr_bright_hp: OnePoleHp::new(os_sr, 2800.0),
            cr_flux_lp: OnePoleLp::new(os_sr, 320.0),
            cr_flux_alpha: 0.92,
            cr_flux_state: 0.0,

            adaa_boost: Adaa1::default(),
            adaa_s1: Adaa1::default(),
            adaa_s2: Adaa1::default(),
            adaa_s3: Adaa1::default(),
            adaa_s4: Adaa1::default(),
            adaa_lead_bloom: Adaa1::default(),
            adaa_power: Adaa1::default(),
            stage1_bright: TptSvf::new(os_sr, SvfMode::HighShelf, 1800.0, 0.707, 2.5),
            inter1_hp: OnePoleHp::new(os_sr, 65.0),
            inter1_lp: OnePoleLp::new(os_sr, 5200.0),
            lead_bloom_dc: OnePoleHp::new(os_sr, 240.0),
            lead_bloom_lp: OnePoleLp::new(os_sr, 920.0),
            inter2_mid_focus: TptSvf::new(os_sr, SvfMode::Bell, 1850.0, 1.2, 2.8),
            inter2_hp: OnePoleHp::new(os_sr, 95.0),
            inter2_lp: OnePoleLp::new(os_sr, 4500.0),
            cold_dc: OnePoleHp::new(os_sr, 35.0),
            inter3_lp: OnePoleLp::new(os_sr, 4200.0),
            stage4_dc: OnePoleHp::new(os_sr, 25.0),
            grid_env: 0.0,

            b_adaa_s1: Adaa1::default(),
            b_adaa_s2: Adaa1::default(),
            b_adaa_s3: Adaa1::default(),
            b_adaa_s4: Adaa1::default(),
            b_hp: OnePoleHp::new(os_sr, 220.0),
            b_bright: TptSvf::new(os_sr, SvfMode::HighShelf, 1900.0, 0.707, 4.0),
            b_inter1_hp: OnePoleHp::new(os_sr, 85.0),
            b_inter1_lp: OnePoleLp::new(os_sr, 5300.0),
            b_mid: TptSvf::new(os_sr, SvfMode::Bell, 2200.0, 1.15, 4.8),
            b_inter2_hp: OnePoleHp::new(os_sr, 120.0),
            b_inter2_lp: OnePoleLp::new(os_sr, 4600.0),
            b_cold_dc: OnePoleHp::new(os_sr, 35.0),
            b_inter3_lp: OnePoleLp::new(os_sr, 4350.0),
            b_post_eq: TptSvf::new(os_sr, SvfMode::Bell, 2600.0, 0.85, 2.6),
            b_dc: OnePoleHp::new(os_sr, 25.0),
            b_env: 0.0,
            b_grid_env: 0.0,
            b_clean_delay: [0.0; 96],
            b_clean_wr: 0,
            dual_split_a: OnePoleLp::new(os_sr, 1400.0),
            dual_split_b: OnePoleLp::new(os_sr, 1400.0),
            dual_mix: 0.0,

            power_low_body: TptSvf::new(base_sr, SvfMode::Bell, 420.0, 0.85, -3.5),
            power_dc: OnePoleHp::new(base_sr, 18.0),
            tone_bass: TptSvf::new(base_sr, SvfMode::LowShelf, 115.0, 0.72, 0.0),
            tone_mid: TptSvf::new(base_sr, SvfMode::Bell, 720.0, 0.80, 0.0),
            tone_treble: TptSvf::new(base_sr, SvfMode::HighShelf, 2400.0, 0.72, 0.0),
            power_depth: TptSvf::new(base_sr, SvfMode::LowShelf, 100.0, 0.85, 0.0),
            power_presence: TptSvf::new(base_sr, SvfMode::HighShelf, 3500.0, 0.75, 0.0),
            sic_res_bp: TptSvf::new(base_sr, SvfMode::BandPass, 98.0, 2.3, 0.0),
            sic_trough: TptSvf::new(base_sr, SvfMode::Bell, 285.0, 0.95, -1.6),
            sic_induct: TptSvf::new(base_sr, SvfMode::Bell, 3100.0, 1.05, 1.2),
            clean_sic_res: TptSvf::new(base_sr, SvfMode::Bell, 76.0, 1.60, 1.5),
            clean_sic_trough: TptSvf::new(base_sr, SvfMode::Bell, 240.0, 0.95, -1.0),
            clean_sic_chime: TptSvf::new(base_sr, SvfMode::Bell, 3400.0, 0.95, 1.4),
            clean_cone_env: 0.0,
            clean_cone_att: 0.99,
            clean_cone_rel: 0.999,
            sag_low_lp: OnePoleLp::new(os_sr, 220.0),
            power_lp: OnePoleLp::new(base_sr, 8500.0),
            sag_env: 0.0,

            boost_mix: 0.0,
            last_oversample: true,
            coeff_tick: 0,

            cache_valid: false,
            c_channel: AmpChannel::Rhythm,
            c_boost_mode: BoostMode::Od808,
            c_dual_voice: DualAmpVoice::Grind5150,
            c_tight_hz: -1.0,
            c_bass: -1.0,
            c_mid: -1.0,
            c_treble: -1.0,
            c_depth: -1.0,
            c_presence: -1.0,
        };
        amp.recompute_env_coeffs();
        amp
    }

    fn recompute_env_coeffs(&mut self) {
        let os = self.os_sr as f32;
        let base = self.base_sr as f32;
        self.clean_att = (-1.0 / (0.012 * os)).exp();
        self.clean_rel = (-1.0 / (0.180 * os)).exp();
        self.lead_att = (-1.0 / (0.0045 * os)).exp();
        self.lead_rel = (-1.0 / (0.230 * os)).exp();
        self.ac_comp_att = (-1.0 / (0.0012 * os)).exp();
        self.ac_comp_rel = (-1.0 / (0.145 * os)).exp();
        self.ac_fast_att = (-1.0 / (0.0018 * os)).exp();
        self.ac_slow_att = (-1.0 / (0.028 * os)).exp();
        self.ac_env_rel = (-1.0 / (0.075 * os)).exp();
        // Smooth 2-pole spruce-top RMS tracker (22 ms per pole) & 380 ms decay tail reference
        self.ac_rms_alpha = (-1.0 / (0.022 * os)).exp();
        self.ac_decay_att = (-1.0 / (0.006 * os)).exp();
        self.ac_decay_rel = (-1.0 / (0.380 * os)).exp();
        // Clean open-back 2x12 paper-cone transient cushion (2 ms attack / 55 ms release @ base_sr)
        self.clean_cone_att = (-1.0 / (0.002 * base)).exp();
        self.clean_cone_rel = (-1.0 / (0.055 * base)).exp();
        self.grid_att = (-1.0 / (0.002 * os)).exp();
        self.grid_rel_rhythm = (-1.0 / (0.045 * os)).exp();
        self.grid_rel_lead = (-1.0 / (0.055 * os)).exp();
        self.sag_att = (-1.0 / (0.014 * os)).exp();
        self.sag_rel = (-1.0 / (0.105 * os)).exp();
        // ~63.4 us magnetic flux hysteresis smoothing (matches 0.72 @ 48 kHz invariant of OS rate)
        self.cr_flux_alpha = (-1.0 / (0.000_063_4 * os)).exp();
    }

    pub fn set_sample_rate(&mut self, sample_rate: f64) {
        self.base_sr = sample_rate.max(8000.0);
        self.update_internal_rates(self.last_oversample);

        self.power_low_body.set_sample_rate(self.base_sr);
        self.power_dc.set_cutoff(self.base_sr, 18.0);
        self.tone_bass.set_sample_rate(self.base_sr);
        self.tone_mid.set_sample_rate(self.base_sr);
        self.tone_treble.set_sample_rate(self.base_sr);
        self.power_depth.set_sample_rate(self.base_sr);
        self.power_presence.set_sample_rate(self.base_sr);
        self.sic_res_bp.set_sample_rate(self.base_sr);
        self.sic_trough.set_sample_rate(self.base_sr);
        self.sic_induct.set_sample_rate(self.base_sr);
        self.clean_sic_res.set_sample_rate(self.base_sr);
        self.clean_sic_trough.set_sample_rate(self.base_sr);
        self.clean_sic_chime.set_sample_rate(self.base_sr);
        self.power_lp.set_cutoff(self.base_sr, 8500.0);
        self.cache_valid = false;
    }

    fn update_internal_rates(&mut self, oversample: bool) {
        self.last_oversample = oversample;
        self.os_sr = if oversample {
            self.base_sr * 4.0
        } else {
            self.base_sr
        };
        self.recompute_env_coeffs();

        self.tight_hpf.set_cutoff(self.os_sr, 180.0);
        self.boost_low_shelf.set_sample_rate(self.os_sr);
        self.boost_mid.set_sample_rate(self.os_sr);
        self.boost_lp.set_cutoff(self.os_sr, 4600.0);

        self.clean_bright_hp.set_cutoff(self.os_sr, 3000.0);
        self.clean_scoop.set_sample_rate(self.os_sr);
        self.clean_air.set_sample_rate(self.os_sr);
        self.ac_dehumbuck.set_sample_rate(self.os_sr);
        self.ac_brilliance.set_sample_rate(self.os_sr);
        self.ac_sparkle.set_sample_rate(self.os_sr);
        self.ac_spruce_low_bp.set_sample_rate(self.os_sr);
        self.ac_spruce_bark_bp.set_sample_rate(self.os_sr);
        self.ac_decay_lp.set_cutoff(self.os_sr, 4000.0);
        self.ac_snap_hp.set_cutoff(self.os_sr, 2600.0);
        self.ac_snap_lp.set_cutoff(self.os_sr, 11500.0);
        self.ac_exc_bp.set_sample_rate(self.os_sr);
        self.ac_exc_hp.set_cutoff(self.os_sr, 3600.0);
        self.cr_bright_hp.set_cutoff(self.os_sr, 2800.0);
        self.cr_flux_lp.set_cutoff(self.os_sr, 320.0);

        self.stage1_bright.set_sample_rate(self.os_sr);
        self.inter1_hp.set_cutoff(self.os_sr, 65.0);
        self.inter1_lp.set_cutoff(self.os_sr, 5200.0);
        self.lead_bloom_dc.set_cutoff(self.os_sr, 240.0);
        self.lead_bloom_lp.set_cutoff(self.os_sr, 920.0);
        self.inter2_mid_focus.set_sample_rate(self.os_sr);
        self.inter2_hp.set_cutoff(self.os_sr, 95.0);
        self.inter2_lp.set_cutoff(self.os_sr, 4500.0);
        self.cold_dc.set_cutoff(self.os_sr, 35.0);
        self.inter3_lp.set_cutoff(self.os_sr, 4200.0);
        self.stage4_dc.set_cutoff(self.os_sr, 25.0);

        self.b_hp.set_cutoff(self.os_sr, 220.0);
        self.b_bright.set_sample_rate(self.os_sr);
        self.b_inter1_hp.set_cutoff(self.os_sr, 85.0);
        self.b_inter1_lp.set_cutoff(self.os_sr, 5300.0);
        self.b_mid.set_sample_rate(self.os_sr);
        self.b_inter2_hp.set_cutoff(self.os_sr, 120.0);
        self.b_inter2_lp.set_cutoff(self.os_sr, 4600.0);
        self.b_cold_dc.set_cutoff(self.os_sr, 35.0);
        self.b_inter3_lp.set_cutoff(self.os_sr, 4350.0);
        self.b_post_eq.set_sample_rate(self.os_sr);
        self.b_dc.set_cutoff(self.os_sr, 25.0);
        self.dual_split_a.set_cutoff(self.os_sr, 1400.0);
        self.dual_split_b.set_cutoff(self.os_sr, 1400.0);
        self.sag_low_lp.set_cutoff(self.os_sr, 220.0);
        self.cache_valid = false;
    }

    pub fn reset(&mut self) {
        self.oversampler.reset();
        self.tight_hpf.reset();
        self.boost_low_shelf.reset();
        self.boost_mid.reset();
        self.boost_lp.reset();
        self.boost_slew = 0.0;
        self.clean_env = 0.0;
        self.clean_bright_hp.reset();
        self.clean_scoop.reset();
        self.clean_air.reset();
        self.ac_dehumbuck.reset();
        self.ac_brilliance.reset();
        self.ac_sparkle.reset();
        self.ac_spruce_low_bp.reset();
        self.ac_spruce_bark_bp.reset();
        self.ac_decay_lp.reset();
        self.ac_snap_hp.reset();
        self.ac_snap_lp.reset();
        self.ac_exc_bp.reset();
        self.ac_exc_hp.reset();
        self.ac_fast_env = 0.0;
        self.ac_slow_env = 0.0;
        self.ac_rms_s1 = 0.0;
        self.ac_rms_env = 0.0;
        self.ac_decay_ref = 0.0;
        self.cr_bright_hp.reset();
        self.cr_flux_lp.reset();
        self.cr_flux_state = 0.0;
        self.adaa_boost.reset();
        self.adaa_s1.reset();
        self.adaa_s2.reset();
        self.adaa_s3.reset();
        self.adaa_s4.reset();
        self.adaa_lead_bloom.reset();
        self.adaa_power.reset();
        self.stage1_bright.reset();
        self.inter1_hp.reset();
        self.inter1_lp.reset();
        self.lead_bloom_dc.reset();
        self.lead_bloom_lp.reset();
        self.inter2_mid_focus.reset();
        self.inter2_hp.reset();
        self.inter2_lp.reset();
        self.cold_dc.reset();
        self.inter3_lp.reset();
        self.stage4_dc.reset();
        self.grid_env = 0.0;
        self.b_adaa_s1.reset();
        self.b_adaa_s2.reset();
        self.b_adaa_s3.reset();
        self.b_adaa_s4.reset();
        self.b_hp.reset();
        self.b_bright.reset();
        self.b_inter1_hp.reset();
        self.b_inter1_lp.reset();
        self.b_mid.reset();
        self.b_inter2_hp.reset();
        self.b_inter2_lp.reset();
        self.b_cold_dc.reset();
        self.b_inter3_lp.reset();
        self.b_post_eq.reset();
        self.b_dc.reset();
        self.b_env = 0.0;
        self.b_grid_env = 0.0;
        self.b_clean_delay = [0.0; 96];
        self.b_clean_wr = 0;
        self.dual_split_a.reset();
        self.dual_split_b.reset();
        self.dual_mix = 0.0;
        self.power_low_body.reset();
        self.power_dc.reset();
        self.tone_bass.reset();
        self.tone_mid.reset();
        self.tone_treble.reset();
        self.power_depth.reset();
        self.power_presence.reset();
        self.sic_res_bp.reset();
        self.sic_trough.reset();
        self.sic_induct.reset();
        self.clean_sic_res.reset();
        self.clean_sic_trough.reset();
        self.clean_sic_chime.reset();
        self.clean_cone_env = 0.0;
        self.sag_low_lp.reset();
        self.power_lp.reset();
        self.sag_env = 0.0;
        self.coeff_tick = 0;
        self.cache_valid = false;
    }

    #[inline(always)]
    fn process_preamp_sample(&mut self, input: f32, ctrl: &AmpControl) -> f32 {
        let raw = input * 0.78;
        let mut x = self.tight_hpf.process(raw);

        // Switchable Pre-Amp Boost Pedal (OD808 | Grind 33 | TC Pre)
        let target_boost = if ctrl.boost { 1.0 } else { 0.0 };
        self.boost_mix = flush_denormal_f32(self.boost_mix + (target_boost - self.boost_mix) * 0.004);
        if self.boost_mix > 0.0005 {
            let b = self.boost_low_shelf.process(x);
            let b = self.boost_mid.process(b);
            let b = match ctrl.boost_mode {
                BoostMode::Od808 => {
                    // Warm asymmetric TS/OD808 diode compression (ADAA1 antialiased)
                    let s = b * 1.85;
                    self.boost_lp.process(self.adaa_boost.alg_clip(s, 1.0)) * 1.55
                }
                BoostMode::Grind33 => {
                    // Fortin 33: high-headroom razor clank boost (minimal clipping)
                    let s = b * 1.15;
                    self.boost_lp.process(self.adaa_boost.alg_clip(s, 0.18)) * 1.95
                }
                BoostMode::TcPre => {
                    // TC Integrated Preamp: transparent high-voltage clean kick
                    let s = b * 1.05;
                    self.boost_lp.process(self.adaa_boost.alg_clip(s, 0.10)) * 1.75
                }
                BoostMode::RatFuzz => {
                    // ProCo RAT / LM308 warm wall-of-chords fuzz-distortion:
                    // Gentle op-amp slew-rate limiting softens ice-pick spikes before
                    // hard-knee symmetrical silicon diode clipping + warm 3.15 kHz Filter rolloff.
                    let target = b * 3.8;
                    let max_step = (2600.0 / self.os_sr as f32).clamp(0.002, 0.25);
                    let delta = (target - self.boost_slew).clamp(-max_step, max_step);
                    self.boost_slew = flush_denormal_f32(self.boost_slew + delta);
                    let a = self.boost_slew.abs();
                    let clipped = self.boost_slew / (1.0 + 0.28 * a + 0.95 * a * a).sqrt();
                    self.boost_lp.process(clipped) * 1.38
                }
            };
            x = x * (1.0 - self.boost_mix) + b * self.boost_mix;
        }

        let main_out = match ctrl.channel {
            AmpChannel::Acoustic => self.process_acoustic_preamp(x, ctrl.gain),
            AmpChannel::Clean => self.process_clean_preamp(x, ctrl.gain),
            AmpChannel::Crunch => self.process_crunch_preamp(x, ctrl.gain),
            AmpChannel::Rhythm => self.process_rhythm_preamp(x, ctrl.gain),
            AmpChannel::Lead => self.process_lead_preamp(x, ctrl.gain),
        };

        // Optional Parallel Preamp Blend (runs phase-aligned in the same OS pass on Crunch/Rhythm/Lead)
        let target_dual = if ctrl.dual_amp && ctrl.channel.supports_preamp_blend() {
            ctrl.dual_blend.clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.dual_mix = flush_denormal_f32(self.dual_mix + (target_dual - self.dual_mix) * 0.003);
        if self.dual_mix > 0.0005 {
            let b_out = self.process_amp_b(raw, x, ctrl.gain, ctrl.dual_voice);
            // Frequency-aware complementary blend (zero-phase exact reconstruction `lo + hi == x`):
            // - Below 1.4 kHz (coherent fundamentals, γ² ≈ 0.95+): linear crossfade `(1-m, m)`
            //   keeps low-mids & power-amp headroom dead-flat with zero mud surge.
            // - Above 1.4 kHz (high coherence ~0.7–0.85 for 4-stage voices, lower for CleanClarity):
            //   45% equal-power blend between linear and cos/sin prevents both mid-sweep presence
            //   dips AND mid-sweep brightness humps so 0% -> 100% sweeps smoothly and monotonically!
            let m = self.dual_mix;
            let a_lo = self.dual_split_a.process(main_out);
            let a_hi = main_out - a_lo;
            let b_lo = self.dual_split_b.process(b_out);
            let b_hi = b_out - b_lo;
            let lo = a_lo * (1.0 - m) + b_lo * m;
            let angle = m * std::f32::consts::FRAC_PI_2;
            let eq_w = if ctrl.dual_voice == DualAmpVoice::CleanClarity {
                0.85
            } else {
                0.42
            };
            let hi_a_g = (1.0 - m) + eq_w * (angle.cos() - (1.0 - m));
            let hi_b_g = m + eq_w * (angle.sin() - m);
            let hi = a_hi * hi_a_g + b_hi * hi_b_g;
            lo + hi
        } else {
            main_out
        }
    }

    #[inline(always)]
    fn process_amp_b(&mut self, raw: f32, shaped: f32, gain: f32, voice: DualAmpVoice) -> f32 {
        let g = gain.clamp(0.0, 1.0);
        match voice {
            DualAmpVoice::Grind5150 => {
                // Tight, snarling 5150 Block-Letter / EVH Red 4-stage ADAA1 preamp:
                // Exact 4-stage + 3-inter-stage-LPF topology matched to Rhythm A so 120 Hz–6 kHz
                // stays phase-locked (no extra pre-S1 HPF skew), voicing tighter inter-stage
                // lows and a fiercer 2.2 kHz chainsaw upper-mid snarl.
                let abs_in = shaped.abs();
                if abs_in > self.b_env {
                    self.b_env = self.clean_att * self.b_env + (1.0 - self.clean_att) * abs_in;
                } else {
                    self.b_env = flush_denormal_f32(
                        self.clean_rel * self.b_env + (1.0 - self.clean_rel) * abs_in,
                    );
                }
                let sustain_lift = 1.50 / (1.0 + self.b_env * 1.25);
                let pot = 0.65 + g * 1.62 + g * g * 0.85;

                let pos = shaped.max(0.0);
                if pos > self.b_grid_env {
                    self.b_grid_env =
                        self.grid_att * self.b_grid_env + (1.0 - self.grid_att) * pos;
                } else {
                    self.b_grid_env = flush_denormal_f32(
                        self.grid_rel_rhythm * self.b_grid_env + (1.0 - self.grid_rel_rhythm) * pos,
                    );
                }
                let dyn_bias = (self.b_grid_env * 0.36).min(0.22);

                let mut b = self.b_bright.process(shaped * sustain_lift * 2.65);
                b = self.b_adaa_s1.triode(b, 2.35 + g * 3.25, 0.09);
                b = self.b_inter1_lp.process(self.b_inter1_hp.process(b));

                b *= pot;
                b = self.b_mid.process(b);
                b = self.b_adaa_s2.triode(b, 2.70 + g * 4.45, -0.11 - dyn_bias * 0.40);
                b = self.b_inter2_lp.process(self.b_inter2_hp.process(b));

                b *= 1.38 + g * 0.92;
                b = self.b_adaa_s3.cold_clipper(b, 2.60 + g * 3.70, dyn_bias);
                b = self.b_inter3_lp.process(self.b_cold_dc.process(b));

                // Stage 4 runs AFTER b_inter3_lp (matching Rhythm A) so crisp upper-mid bite survives!
                b = self.b_adaa_s4.triode(b, 2.00 + g * 1.45, 0.07);
                self.b_dc.process(self.b_post_eq.process(b)) * 0.54
            }
            DualAmpVoice::RectoModern => {
                // Huge Mesa Dual Rectifier Red Modern 4-stage ADAA1 wall:
                // Big tight 120-250 Hz punch, deep 500 Hz scoop (clears mud/boxiness), glassy
                // 2.8 kHz pre-clip presence sizzle, and asymmetric 4-stage cathode-biased grit.
                let abs_in = shaped.abs();
                if abs_in > self.b_env {
                    self.b_env = self.clean_att * self.b_env + (1.0 - self.clean_att) * abs_in;
                } else {
                    self.b_env = flush_denormal_f32(
                        self.clean_rel * self.b_env + (1.0 - self.clean_rel) * abs_in,
                    );
                }
                let sustain_lift = 1.50 / (1.0 + self.b_env * 1.25);
                let pot = 0.68 + g * 1.62 + g * g * 0.85;

                let mut b = self.b_bright.process(shaped * sustain_lift * 2.55);
                b = self.b_adaa_s1.triode(b, 2.35 + g * 3.20, -0.12);
                b = self.b_inter1_lp.process(self.b_inter1_hp.process(b));

                b *= pot;
                b = self.b_mid.process(b);
                b = self.b_adaa_s2.triode(b, 2.80 + g * 4.55, 0.14);
                b = self.b_inter2_lp.process(self.b_inter2_hp.process(b));

                b *= 1.40 + g * 0.92;
                b = self.b_adaa_s3.triode(b, 2.55 + g * 3.55, -0.12);
                b = self.b_inter3_lp.process(self.b_cold_dc.process(b));

                b = self.b_adaa_s4.triode(b, 2.10 + g * 1.50, 0.09);
                self.b_dc.process(self.b_post_eq.process(b)) * 0.59
            }
            DualAmpVoice::CleanClarity => {
                // Studio clean-DI articulation & pick-snap layer:
                // Fast optical leveling + makeup lifts real -20..-32 dBFS DIs into Rhythm's
                // preamp bus range (~-7 dBFS) so blending never drops output volume; 145 Hz HPF
                // + 380 Hz de-humbuck scoop prevents mud, +11 dB @ 1.9 kHz shelf + amplitude-linear
                // pick-attack sheen cuts crisply through a 4x12 V30 cab, and a fixed delay locks
                // its phase onto Rhythm A's 4-stage group delay!
                let abs_in = raw.abs();
                if abs_in > self.b_env {
                    self.b_env = self.ac_fast_att * self.b_env + (1.0 - self.ac_fast_att) * abs_in;
                } else {
                    self.b_env = flush_denormal_f32(
                        self.ac_comp_rel * self.b_env + (1.0 - self.ac_comp_rel) * abs_in,
                    );
                }
                let comp_gain = 1.0 / (1.0 + self.b_env * 24.0);
                let leveled = raw * comp_gain * 24.0;
                let mut b = self.b_hp.process(leveled);
                b = self.b_bright.process(b);
                b = self.b_mid.process(b);

                // Amplitude-linear even-harmonic pick-attack shimmer (decays to 0 in silence)
                let eps = 0.012_f32;
                let rect = (b * b + eps * eps).sqrt() - eps;
                let sheen = self.b_inter2_hp.process(rect) * 0.72;

                let out = self
                    .b_dc
                    .process(self.b_post_eq.process(self.b_adaa_s1.alg_clip((b + sheen) * 2.15, 0.55)))
                    * 0.86;

                // Time-align clean path to Amp A's ~16-sample (@ 192 kHz OS) / 4-sample (@ 48 kHz 1x) group delay
                let len = self.b_clean_delay.len();
                self.b_clean_delay[self.b_clean_wr] = out;
                let delay = ((16.0 * (self.os_sr / 192_000.0)).round() as usize).clamp(1, len - 1);
                let rd = (self.b_clean_wr + len - delay) % len;
                self.b_clean_wr = (self.b_clean_wr + 1) % len;
                self.b_clean_delay[rd]
            }
            DualAmpVoice::Valvestate8100 => {
                // Marshall Valvestate 8100 / Ampeg VH-140C dry solid-state tech-death 4-stage ADAA1:
                // Zero tube sag, stiff asymmetric JFET/transistor clipping, razor-tight low end,
                // iconic 1.85 kHz Contour mid-bite, and phase-locked 4-stage LPF cutoffs!
                let abs_in = shaped.abs();
                if abs_in > self.b_env {
                    self.b_env = self.clean_att * self.b_env + (1.0 - self.clean_att) * abs_in;
                } else {
                    self.b_env = flush_denormal_f32(
                        self.clean_rel * self.b_env + (1.0 - self.clean_rel) * abs_in,
                    );
                }
                let sustain_lift = 1.45 / (1.0 + self.b_env * 1.25);
                let pot = 0.66 + g * 1.58 + g * g * 0.80;

                let mut b = self.b_bright.process(shaped * sustain_lift * 2.55);
                b = self.b_adaa_s1.jfet(b, 2.35 + g * 3.15, 0.08);
                b = self.b_inter1_lp.process(self.b_inter1_hp.process(b));

                b *= pot;
                b = self.b_mid.process(b);
                b = self.b_adaa_s2.jfet(b, 2.50 + g * 3.85, -0.07);
                b = self.b_inter2_lp.process(self.b_inter2_hp.process(b));

                b *= 1.38 + g * 0.88;
                b = self.b_adaa_s3.alg_clip(b * (2.25 + g * 2.95), 1.40);
                b = self.b_inter3_lp.process(self.b_cold_dc.process(b));

                b = self.b_adaa_s4.jfet(b, 2.00 + g * 1.45, 0.05);
                self.b_dc.process(self.b_post_eq.process(b)) * 0.58
            }
        }
    }

    #[inline(always)]
    fn process_acoustic_preamp(&mut self, input: f32, gain: f32) -> f32 {
        // 1. Studio LA-2A-style soft-knee optical leveling: smooth peak catch (1.2 ms) +
        //    musical optical release (145 ms) with progressive knee lifts quiet arpeggios
        //    to live unity (~-18 dBFS) while smoothly taming hot strums with zero clipping.
        let abs_x = input.abs();
        if abs_x > self.clean_env {
            self.clean_env = self.ac_comp_att * self.clean_env + (1.0 - self.ac_comp_att) * abs_x;
        } else {
            self.clean_env = flush_denormal_f32(
                self.ac_comp_rel * self.clean_env + (1.0 - self.ac_comp_rel) * abs_x,
            );
        }
        let comp = 1.0 / (1.0 + self.clean_env * 16.0 + self.clean_env * self.clean_env * 28.0);

        // 2. Natural bronze-string pick transient shaper (2.6-11.5 kHz plectrum-on-string snap)
        if abs_x > self.ac_fast_env {
            self.ac_fast_env =
                self.ac_fast_att * self.ac_fast_env + (1.0 - self.ac_fast_att) * abs_x;
        } else {
            self.ac_fast_env = flush_denormal_f32(
                self.ac_env_rel * self.ac_fast_env + (1.0 - self.ac_env_rel) * abs_x,
            );
        }
        if abs_x > self.ac_slow_env {
            self.ac_slow_env =
                self.ac_slow_att * self.ac_slow_env + (1.0 - self.ac_slow_att) * abs_x;
        } else {
            self.ac_slow_env = flush_denormal_f32(
                self.ac_env_rel * self.ac_slow_env + (1.0 - self.ac_env_rel) * abs_x,
            );
        }
        let raw_trans = (self.ac_fast_env - self.ac_slow_env).max(0.0) * 3.4;
        let transient = raw_trans / (1.0 + raw_trans); // Smooth ceiling (< 1.0)

        // 2b. Smooth 2-pole envelope tracker (22 ms + 22 ms -> ~-60 dB audio-rate ripple,
        //     keeping steady-state tones 100% IMD3-free!) driving spruce top-plate dynamics
        //     and natural bronze-string decay HF damping.
        self.ac_rms_s1 = flush_denormal_f32(
            self.ac_rms_alpha * self.ac_rms_s1 + (1.0 - self.ac_rms_alpha) * abs_x,
        );
        self.ac_rms_env = flush_denormal_f32(
            self.ac_rms_alpha * self.ac_rms_env + (1.0 - self.ac_rms_alpha) * self.ac_rms_s1,
        );
        if self.ac_rms_env > self.ac_decay_ref {
            self.ac_decay_ref = flush_denormal_f32(
                self.ac_decay_att * self.ac_decay_ref
                    + (1.0 - self.ac_decay_att) * self.ac_rms_env,
            );
        } else {
            self.ac_decay_ref = flush_denormal_f32(
                self.ac_decay_rel * self.ac_decay_ref
                    + (1.0 - self.ac_decay_rel) * self.ac_rms_env,
            );
        }
        // Soft picking / arpeggios stay below threshold (vel ~ 0 -> full warm Helmholtz A0);
        // hard chord strums smoothly stiffen the spruce top plate (vel -> 1).
        let vel_raw = (self.ac_rms_env - 0.075).max(0.0) * 14.0;
        let vel = vel_raw / (1.0 + vel_raw);
        // Envelope decay ratio: 0.0 on pick attacks & steady-state tones, smoothly ramping
        // toward 1.0 during note decay so sustained bronze tails mellow above ~4 kHz.
        let decay_amt = if self.ac_decay_ref > 1e-4 {
            let ratio = (self.ac_rms_env / self.ac_decay_ref).clamp(0.0, 1.0);
            ((1.0 - ratio) * 1.9).clamp(0.0, 1.0)
        } else {
            0.0
        };

        // `gain` knob smoothly sweeps acoustic string air & bronze shimmer (0..10),
        // staying 100% clean and distortion-free at every setting.
        let g = gain.clamp(0.0, 1.0);
        let leveled = input * comp * 7.90;

        // 3. Amplitude-linear phosphor-bronze overtone exciter (runs at 4x oversampling -> zero alias):
        //    Magnetic pickups roll off sharply above 2.5 kHz. Smooth full-wave even-harmonic
        //    rectification (`sqrt(u^2 + eps^2) - eps`) on 1.0-3.5 kHz clean string partials
        //    synthesizes genuine dynamic 2nd/4th bronze harmonics (3.6-14 kHz) proportional
        //    to note loudness, decaying cleanly to zero in silence (zero noise-floor lift!).
        let mid_hi = self.ac_exc_bp.process(leveled);
        let eps = 0.010_f32;
        let rect = (mid_hi * mid_hi + eps * eps).sqrt() - eps;
        let even_harm = self.ac_exc_hp.process(rect) * (0.44 + g * 0.52);

        let snap_band = self.ac_snap_lp.process(self.ac_snap_hp.process(leveled));
        let snap = snap_band * transient * (0.34 + g * 0.44);

        // 4. Musical de-humbuck contour (clears the 500-1100 Hz magnetic pickup hump while
        //    preserving Dreadnought spruce body and opening condenser-mic bronze shimmer)
        let mut x = self.ac_dehumbuck.process(leveled);
        let bright = self.ac_brilliance.process(x);
        // Crossfade brilliance smoothly with `gain` so low gain = warm mahogany, high gain = bright spruce
        x = x * (0.50 - g * 0.35) + bright * (0.50 + g * 0.35);
        x = self.ac_sparkle.process(x);

        // 5. Velocity-dependent spruce top-plate dynamics (zero per-sample tan/exp):
        //    Unity-normalized BandPass taps provide phase-coherent dynamic EQ:
        //    - Soft picking: full open 98-195 Hz Helmholtz A0 warmth
        //    - Hard strums: tighten 115-210 Hz excess mud (up to -2.5 dB) while opening
        //      2.4-5.8 kHz woody top-plate bark and string tension (up to +2.3 dB)
        let mud_bp = self.ac_spruce_low_bp.process(x) * (1.0 / 1.35);
        let bark_bp = self.ac_spruce_bark_bp.process(x) * (1.0 / 1.05);
        x = x - mud_bp * (vel * 0.25) + bark_bp * (vel * 0.30);

        x += snap + even_harm;

        // 6. Natural decay-dependent HF string damping: real steel/bronze strings lose upper
        //    harmonic brilliance faster during decay (~1.5-2.5 dB above 4 kHz on sustained tails)
        //    while initial pick attacks pass 100% undarkened.
        let hf_damped = self.ac_decay_lp.process(x);
        let damp_mix = decay_amt * 0.25;
        x = x * (1.0 - damp_mix) + hf_damped * damp_mix;

        x = self.stage4_dc.process(x);
        x * 2.90
    }

    #[inline(always)]
    fn process_clean_preamp(&mut self, input: f32, gain: f32) -> f32 {
        // Studio LA-2A-style optical leveling + Fender Blackface / 6L6 preamp:
        // Fast peak tracking (1.8 ms) + musical optical release (145 ms) keeps delicate
        // arpeggios lush and volume-matched to Rhythm/Crunch live (~-17 dBFS) while
        // sharp pluck transients stay crystal-clear at low-to-mid gain and push smoothly
        // into touch-sensitive asymmetric tube warmth when cranked above 0.55.
        let abs_x = input.abs();
        if abs_x > self.clean_env {
            self.clean_env = self.ac_fast_att * self.clean_env + (1.0 - self.ac_fast_att) * abs_x;
        } else {
            self.clean_env = flush_denormal_f32(
                self.ac_comp_rel * self.clean_env + (1.0 - self.ac_comp_rel) * abs_x,
            );
        }
        let g = gain.clamp(0.0, 1.0);
        let push = ((g - 0.52) / 0.48).clamp(0.0, 1.0);
        let comp_depth = 10.5 * (1.0 - push * 0.12);
        let comp_gain = 1.0 / (1.0 + self.clean_env * comp_depth);
        let leveled = input * comp_gain * 3.35;

        // Volume-dependent Fender Blackface bright cap (3.0 kHz HP bypass):
        // injects glassy chime at low-to-mid gain ((1 - g)^2 * 0.32), tapering smoothly
        // to zero above 0.65 so cranked clean gets warm & fat instead of ice-picky.
        let hi_taper = 1.0 - ((g - 0.65).max(0.0) / 0.35).min(1.0);
        let bright_amt = (1.0 - g) * (1.0 - g) * 0.32 * hi_taper;
        let bright = self.clean_bright_hp.process(leveled) * bright_amt;

        // Crystal-clear high headroom for g <= 0.52; touch-sensitive asymmetric triode push
        // for g in 0.55..1.0 so light touch stays glassy and hard chords bloom with even warmth.
        let touch = (self.clean_env * 5.0).min(1.0);
        let drive = 0.46 + g * 0.92 + push * push * (1.65 + touch * 0.75);
        let bias = 0.020 + push * (0.08 + touch * 0.14);
        let mut x = self.adaa_s1.triode(leveled + bright, drive, bias);
        x = self.clean_scoop.process(x);
        x = self.clean_air.process(x);
        x = self.stage4_dc.process(x);
        let trim = 1.53 / (1.0 + push * 1.95);
        x * trim
    }

    #[inline(always)]
    fn process_crunch_preamp(&mut self, input: f32, gain: f32) -> f32 {
        // Opeth / Laney GH100L / Marshall JMP British progressive crunch:
        // Cranked 2-stage ECC83 preamp + phase-inverter/EL34 saturation so light picking
        // stays present, bell-like, and glassy, while digging in compresses naturally into
        // thick, woody midrange crunch instead of jumping wildly in volume.
        let g = gain.clamp(0.0, 1.0);
        let pot = 0.72 + g * 1.45 + g * g * 0.70;

        let pos = input.max(0.0);
        if pos > self.grid_env {
            self.grid_env = self.grid_att * self.grid_env + (1.0 - self.grid_att) * pos;
        } else {
            self.grid_env = flush_denormal_f32(
                self.grid_rel_lead * self.grid_env + (1.0 - self.grid_rel_lead) * pos,
            );
        }
        let dyn_bias = (self.grid_env * 0.34).min(0.22);

        // Classic Marshall bright cap: keeps sparkle & chime alive at low-to-mid gain,
        // naturally tapers off as gain climbs so cranked crunch stays thick and never piercing.
        let bright = self.cr_bright_hp.process(input) * ((1.0 - g) * 0.42);

        // Stage 1: warm asymmetric British input triode — stays crystal-clean on soft arpeggios,
        // starts soaking up hard-strum transients cleanly into even-order harmonic warmth.
        let mut x = self
            .adaa_s1
            .triode(input * 2.15 + bright, 1.65 + g * 2.10, 0.06);
        x = self.inter1_lp.process(self.inter1_hp.process(x));

        // Stage 2: woody 980 Hz British mid-bark + dynamic cathode-follower compression
        x *= pot;
        x = self.inter2_mid_focus.process(x);
        x = self
            .adaa_s2
            .triode(x, 1.85 + g * 2.85, -0.07 - dyn_bias * 0.40);
        x = self.inter3_lp.process(self.stage4_dc.process(x));
        x * 0.74
    }

    #[inline(always)]
    fn process_rhythm_preamp(&mut self, input: f32, gain: f32) -> f32 {
        let g = gain.clamp(0.0, 1.0);

        // Subtle sustain-keeping input leveler: preserves explosive palm-mute pick snap
        // while keeping decaying sustained notes & harmonics saturated like a real 5150/Recto.
        let abs_in = input.abs();
        if abs_in > self.clean_env {
            self.clean_env = self.clean_att * self.clean_env + (1.0 - self.clean_att) * abs_in;
        } else {
            self.clean_env = flush_denormal_f32(
                self.clean_rel * self.clean_env + (1.0 - self.clean_rel) * abs_in,
            );
        }
        let sustain_lift = 1.50 / (1.0 + self.clean_env * 1.25);

        let pot = 0.62 + g * 1.55 + g * g * 0.85;

        let pos = input.max(0.0);
        if pos > self.grid_env {
            self.grid_env = self.grid_att * self.grid_env + (1.0 - self.grid_att) * pos;
        } else {
            self.grid_env = flush_denormal_f32(
                self.grid_rel_rhythm * self.grid_env + (1.0 - self.grid_rel_rhythm) * pos,
            );
        }
        let dyn_bias = (self.grid_env * 0.42).min(0.26);

        // Stage 1: hot 5150/SLO input triode (real high-gain voltage gain even at -9 dBFS DI)
        let mut x = self.stage1_bright.process(input * sustain_lift * 2.55);
        x = self.adaa_s1.triode(x, 2.25 + g * 3.10, 0.08);
        x = self.inter1_lp.process(self.inter1_hp.process(x));

        // Stage 2: aggressive upper-mid pick bite into thick cascaded saturation
        x *= pot;
        x = self.inter2_mid_focus.process(x);
        x = self.adaa_s2.triode(x, 2.55 + g * 4.35, -0.10 - dyn_bias * 0.45);
        x = self.inter2_lp.process(self.inter2_hp.process(x));

        // Stage 3: 39k cold-clipper stage (percussive, explosive palm-mute "chug" bounce)
        x *= 1.32 + g * 0.90;
        x = self.adaa_s3.cold_clipper(x, 2.45 + g * 3.55, dyn_bias);
        x = self.inter3_lp.process(self.cold_dc.process(x));

        // Stage 4: dense cathode-follower saturation for thick harmonic sustain, zero fizz
        x = self.adaa_s4.triode(x, 1.90 + g * 1.40, 0.06);
        x = self.stage4_dc.process(x);
        x * 0.56
    }

    #[inline(always)]
    fn process_lead_preamp(&mut self, input: f32, gain: f32) -> f32 {
        let g = gain.clamp(0.0, 1.0);
        // Creamy, singing liquid-lead preamp (Mesa Mark IIC+/V & SLO-100 / Dumble lineage):
        // 1. Fast-attack, slow-release optical sustain bloomer lifts quiet upper-fret legato &
        //    held bends (~10 dB quieter than low-B chugs) into effortless violin-like sustain
        //    while gently rounding sharp pick transients so attack stays velvety, never clinical.
        let abs_in = input.abs();
        if abs_in > self.clean_env {
            self.clean_env = self.lead_att * self.clean_env + (1.0 - self.lead_att) * abs_in;
        } else {
            self.clean_env = flush_denormal_f32(
                self.lead_rel * self.clean_env + (1.0 - self.lead_rel) * abs_in,
            );
        }
        let sustain_lift = 2.65 / (1.0 + self.clean_env * 3.40);

        // Dynamic grid-conduction bias follower: swells even-order (2nd/4th octave) singing
        // overtones naturally on sustained bends and vibrato without sputtery cold-clip choke.
        let pos = input.max(0.0);
        if pos > self.grid_env {
            self.grid_env = self.grid_att * self.grid_env + (1.0 - self.grid_att) * pos;
        } else {
            self.grid_env = flush_denormal_f32(
                self.grid_rel_lead * self.grid_env + (1.0 - self.grid_rel_lead) * pos,
            );
        }
        let dyn_bias = (self.grid_env * 0.45).min(0.24);

        let pot = 0.62 + g * 1.18 + g * g * 0.72;

        // Stage 1: vocal-emphasized warm Class-A input triode (creamy 820 Hz pre-emphasis,
        // zero harsh pick-scratch shelf -> velvety fundamental saturation + rich 2nd harmonic)
        let mut x = self.stage1_bright.process(input * sustain_lift * 2.25);
        x = self.adaa_s1.triode(x, 2.15 + g * 2.45, 0.14);
        x = self.inter1_lp.process(self.inter1_hp.process(x));

        // Stage 2: broad singing vocal throat focus (1.22 kHz) into smooth asymmetric triode
        // (soft enough to keep harmonic roundness instead of flat-topped square-wave H5 buzz)
        x *= pot;
        x = self.inter2_mid_focus.process(x);
        x = self
            .adaa_s2
            .triode(x, 2.35 + g * 3.55, 0.20 + dyn_bias * 0.45);
        x = self.inter2_lp.process(self.inter2_hp.process(x));

        // Stage 3: velvety liquid lead triode (fluid sustain without harsh odd-harmonic edge)
        x *= 1.18 + g * 0.68;
        x = self
            .adaa_s3
            .triode(x, 2.15 + g * 2.85, 0.24 + dyn_bias * 0.50);
        x = self.inter3_lp.process(self.cold_dc.process(x));

        // Stage 4: smooth Class-A cathode-follower polish
        x = self.adaa_s4.triode(x, 1.80 + g * 1.25, 0.16);
        x = self.stage4_dc.process(x);
        x * 0.64
    }

    fn update_controls(&mut self, ctrl: &AmpControl) {
        if ctrl.oversample != self.last_oversample {
            self.update_internal_rates(ctrl.oversample);
        }

        let eps = 1e-4_f32;
        let ch_changed = !self.cache_valid || ctrl.channel != self.c_channel;
        let boost_changed = !self.cache_valid || ctrl.boost_mode != self.c_boost_mode;
        let dual_changed = !self.cache_valid || ctrl.dual_voice != self.c_dual_voice;

        if ch_changed || (ctrl.tight_hz - self.c_tight_hz).abs() > 0.1 {
            let effective_tight = match ctrl.channel {
                AmpChannel::Acoustic => (ctrl.tight_hz * 0.45).clamp(55.0, 140.0) as f64,
                AmpChannel::Clean => (ctrl.tight_hz * 0.40).clamp(40.0, 120.0) as f64,
                AmpChannel::Crunch => (ctrl.tight_hz * 0.68).clamp(65.0, 190.0) as f64,
                AmpChannel::Rhythm => ctrl.tight_hz.clamp(60.0, 350.0) as f64,
                AmpChannel::Lead => (ctrl.tight_hz * 0.65).clamp(50.0, 210.0) as f64,
            };
            self.tight_hpf.set_cutoff(self.os_sr, effective_tight);
            self.c_tight_hz = ctrl.tight_hz;
        }

        if boost_changed {
            match ctrl.boost_mode {
                BoostMode::Od808 => {
                    self.boost_low_shelf
                        .set_params(SvfMode::LowShelf, 220.0, 0.707, -4.5);
                    self.boost_mid.set_params(SvfMode::Bell, 1150.0, 1.1, 4.5);
                    self.boost_lp.set_cutoff(self.os_sr, 4600.0);
                }
                BoostMode::Grind33 => {
                    self.boost_low_shelf
                        .set_params(SvfMode::LowShelf, 280.0, 0.75, -8.0);
                    self.boost_mid.set_params(SvfMode::Bell, 1850.0, 1.25, 7.5);
                    self.boost_lp.set_cutoff(self.os_sr, 6200.0);
                }
                BoostMode::TcPre => {
                    self.boost_low_shelf
                        .set_params(SvfMode::LowShelf, 190.0, 0.72, -6.0);
                    self.boost_mid
                        .set_params(SvfMode::HighShelf, 2100.0, 0.75, 5.5);
                    self.boost_lp.set_cutoff(self.os_sr, 7200.0);
                }
                BoostMode::RatFuzz => {
                    // Preserves massive 140-350 Hz chord warmth + vocal 820 Hz mid presence,
                    // rolling off harsh wasp-fizz above 3.15 kHz like the classic RAT Filter knob.
                    self.boost_low_shelf
                        .set_params(SvfMode::LowShelf, 160.0, 0.72, -1.5);
                    self.boost_mid.set_params(SvfMode::Bell, 820.0, 0.85, 3.6);
                    self.boost_lp.set_cutoff(self.os_sr, 3150.0);
                }
            }
            self.c_boost_mode = ctrl.boost_mode;
        }

        if dual_changed {
            self.b_adaa_s1.reset();
            self.b_adaa_s2.reset();
            self.b_adaa_s3.reset();
            self.b_adaa_s4.reset();
            self.b_clean_delay = [0.0; 96];
            self.b_clean_wr = 0;
            match ctrl.dual_voice {
                DualAmpVoice::Grind5150 => {
                    // Tight 5150 chainsaw: aggressive 1.85 kHz bright + snarling 2.25 kHz upper-mid
                    // bite + post-stage-4 2.6 kHz presence grind; LPFs matched close to Rhythm A!
                    self.b_bright
                        .set_params(SvfMode::HighShelf, 1850.0, 0.707, 4.8);
                    self.b_inter1_hp.set_cutoff(self.os_sr, 90.0);
                    self.b_inter1_lp.set_cutoff(self.os_sr, 5400.0);
                    self.b_mid.set_params(SvfMode::Bell, 2250.0, 1.15, 5.4);
                    self.b_inter2_hp.set_cutoff(self.os_sr, 125.0);
                    self.b_inter2_lp.set_cutoff(self.os_sr, 4700.0);
                    self.b_cold_dc.set_cutoff(self.os_sr, 35.0);
                    self.b_inter3_lp.set_cutoff(self.os_sr, 4650.0);
                    self.b_post_eq
                        .set_params(SvfMode::Bell, 2600.0, 0.85, 2.6);
                    self.b_dc.set_cutoff(self.os_sr, 25.0);
                }
                DualAmpVoice::RectoModern => {
                    // Dual Rectifier Modern wall: tight big low-end + post-stage 500 Hz scoop + glassy 2.7 kHz sizzle
                    self.b_bright
                        .set_params(SvfMode::HighShelf, 2700.0, 0.707, 5.2);
                    self.b_inter1_hp.set_cutoff(self.os_sr, 76.0);
                    self.b_inter1_lp.set_cutoff(self.os_sr, 5450.0);
                    self.b_mid.set_params(SvfMode::Bell, 480.0, 0.88, -5.6);
                    self.b_inter2_hp.set_cutoff(self.os_sr, 102.0);
                    self.b_inter2_lp.set_cutoff(self.os_sr, 4750.0);
                    self.b_cold_dc.set_cutoff(self.os_sr, 35.0);
                    self.b_inter3_lp.set_cutoff(self.os_sr, 4550.0);
                    self.b_post_eq
                        .set_params(SvfMode::Bell, 480.0, 0.85, -3.2);
                    self.b_dc.set_cutoff(self.os_sr, 25.0);
                }
                DualAmpVoice::CleanClarity => {
                    // Tight clean-DI pick articulation: 145 Hz HPF + 380 Hz de-mud + 1.9 kHz snap + post chime
                    self.b_hp.set_cutoff(self.os_sr, 145.0);
                    self.b_bright
                        .set_params(SvfMode::Bell, 380.0, 0.78, -6.5);
                    self.b_mid
                        .set_params(SvfMode::HighShelf, 1900.0, 0.707, 11.0);
                    self.b_inter2_hp.set_cutoff(self.os_sr, 2400.0);
                    self.b_post_eq
                        .set_params(SvfMode::HighShelf, 2800.0, 0.707, 3.5);
                    self.b_dc.set_cutoff(self.os_sr, 25.0);
                }
                DualAmpVoice::Valvestate8100 => {
                    // Marshall 8100 / Ampeg VH-140C razor-tight solid-state death-metal chainsaw
                    // with signature post-clip 1.75 kHz Contour mid-razor!
                    self.b_bright
                        .set_params(SvfMode::HighShelf, 2000.0, 0.707, 5.0);
                    self.b_inter1_hp.set_cutoff(self.os_sr, 110.0);
                    self.b_inter1_lp.set_cutoff(self.os_sr, 5500.0);
                    self.b_mid.set_params(SvfMode::Bell, 1850.0, 1.35, 6.0);
                    self.b_inter2_hp.set_cutoff(self.os_sr, 145.0);
                    self.b_inter2_lp.set_cutoff(self.os_sr, 4800.0);
                    self.b_cold_dc.set_cutoff(self.os_sr, 40.0);
                    self.b_inter3_lp.set_cutoff(self.os_sr, 4750.0);
                    self.b_post_eq
                        .set_params(SvfMode::Bell, 1750.0, 1.05, 3.2);
                    self.b_dc.set_cutoff(self.os_sr, 28.0);
                }
            }
            self.c_dual_voice = ctrl.dual_voice;
        }

        if ch_changed {
            self.adaa_s1.reset();
            self.adaa_s2.reset();
            self.adaa_s3.reset();
            self.adaa_s4.reset();
            self.adaa_lead_bloom.reset();
            self.adaa_power.reset();
            if self.cache_valid && ctrl.channel != self.c_channel {
                // Reset shared envelopes, flux, and boost/dual crossfade states so switching
                // between channels with incompatible internal scales (e.g. boosted Rhythm ->
                // Acoustic or Acoustic -> Crunch) never pumps compressors or causes -11..-33 dB dips.
                self.clean_env = 0.0;
                self.clean_cone_env = 0.0;
                self.sag_env = 0.0;
                self.grid_env = 0.0;
                self.ac_fast_env = 0.0;
                self.ac_slow_env = 0.0;
                self.ac_rms_s1 = 0.0;
                self.ac_rms_env = 0.0;
                self.ac_decay_ref = 0.0;
                self.cr_flux_state = 0.0;
                self.boost_slew = 0.0;
                self.oversampler.reset();
                self.tight_hpf.reset();
                self.clean_bright_hp.reset();
                self.ac_spruce_low_bp.reset();
                self.ac_spruce_bark_bp.reset();
                self.ac_decay_lp.reset();
                self.clean_sic_res.reset();
                self.clean_sic_trough.reset();
                self.clean_sic_chime.reset();
                self.stage4_dc.reset();
                self.boost_mix = if ctrl.boost { 1.0 } else { 0.0 };
                self.dual_mix = if ctrl.dual_amp && ctrl.channel.supports_preamp_blend() {
                    ctrl.dual_blend.clamp(0.0, 1.0)
                } else {
                    0.0
                };
            }
            match ctrl.channel {
                AmpChannel::Rhythm => {
                    self.stage1_bright
                        .set_params(SvfMode::HighShelf, 1800.0, 0.707, 2.5);
                    self.inter1_hp.set_cutoff(self.os_sr, 65.0);
                    self.inter1_lp.set_cutoff(self.os_sr, 5200.0);
                    self.inter2_mid_focus
                        .set_params(SvfMode::Bell, 1780.0, 1.15, 3.2);
                    self.inter2_hp.set_cutoff(self.os_sr, 95.0);
                    self.inter2_lp.set_cutoff(self.os_sr, 4500.0);
                    self.inter3_lp.set_cutoff(self.os_sr, 4250.0);
                    self.power_low_body
                        .set_params(SvfMode::Bell, 400.0, 0.85, -1.6);
                    self.power_lp.set_cutoff(self.base_sr, 5200.0);
                }
                AmpChannel::Lead => {
                    // Creamy Mesa Mark IIC+ / SLO-100 singing liquid lead:
                    // - Warm 820 Hz vocal pre-emphasis + smoother inter-stage LPs (3.5 / 3.4 kHz)
                    //   kill clinical pick-scratch intermod BEFORE heavy tube saturation
                    // - Open post-Stage-3/power LPs (4.85 / 5.7 kHz) let pure, tube-generated
                    //   2nd/3rd/4th/5th singing overtones bloom cleanly into ShadowDark's ribbon
                    // - Warm +0.8 dB @ 420 Hz chest resonance fattens upper-fret bends
                    self.stage1_bright
                        .set_params(SvfMode::Bell, 820.0, 0.72, 2.6);
                    self.inter1_hp.set_cutoff(self.os_sr, 55.0);
                    self.inter1_lp.set_cutoff(self.os_sr, 3500.0);
                    self.inter2_mid_focus
                        .set_params(SvfMode::Bell, 1220.0, 0.72, 3.2);
                    self.inter2_hp.set_cutoff(self.os_sr, 78.0);
                    self.inter2_lp.set_cutoff(self.os_sr, 3400.0);
                    self.inter3_lp.set_cutoff(self.os_sr, 4850.0);
                    self.power_low_body
                        .set_params(SvfMode::Bell, 380.0, 0.78, 1.4);
                    self.power_lp.set_cutoff(self.base_sr, 5600.0);
                }
                AmpChannel::Crunch => {
                    // Woody British Laney/Marshall midrange growl (980 Hz), open chime without
                    // 6-10 kHz power-tube fizz (4.55 kHz / 5.45 kHz), and warm vintage low-mid body.
                    self.inter1_hp.set_cutoff(self.os_sr, 65.0);
                    self.inter1_lp.set_cutoff(self.os_sr, 5200.0);
                    self.inter2_mid_focus
                        .set_params(SvfMode::Bell, 980.0, 0.78, 2.8);
                    self.inter2_hp.set_cutoff(self.os_sr, 95.0);
                    self.inter2_lp.set_cutoff(self.os_sr, 4500.0);
                    self.inter3_lp.set_cutoff(self.os_sr, 4550.0);
                    self.power_low_body
                        .set_params(SvfMode::Bell, 340.0, 0.80, -0.6);
                    self.power_lp.set_cutoff(self.base_sr, 5450.0);
                }
                AmpChannel::Clean => {
                    // `power_low_body` is bypassed for Clean in `process()`
                    self.power_lp.set_cutoff(self.base_sr, 12000.0);
                }
                AmpChannel::Acoustic => {
                    // Both `power_low_body` and `power_lp` are bypassed for linear studio Acoustic headroom
                }
            }
            self.c_channel = ctrl.channel;
        }

        let (b0, m0, t0, d0, p0) = ctrl.channel.tone_center_offsets();

        if !self.cache_valid || ch_changed || (ctrl.bass - self.c_bass).abs() > eps {
            let bass_db = (((ctrl.bass - 0.5) + b0) * 24.0) as f64;
            self.tone_bass
                .set_params(SvfMode::LowShelf, 115.0, 0.72, bass_db);
            self.c_bass = ctrl.bass;
        }
        if !self.cache_valid || ch_changed || (ctrl.mid - self.c_mid).abs() > eps {
            let mid_db = (((ctrl.mid - 0.5) + m0) * 26.0) as f64;
            self.tone_mid
                .set_params(SvfMode::Bell, 720.0, 0.80, mid_db);
            self.c_mid = ctrl.mid;
        }
        if !self.cache_valid || ch_changed || (ctrl.treble - self.c_treble).abs() > eps {
            let treble_db = (((ctrl.treble - 0.5) + t0) * 24.0) as f64;
            self.tone_treble
                .set_params(SvfMode::HighShelf, 2400.0, 0.72, treble_db);
            self.c_treble = ctrl.treble;
        }
        if !self.cache_valid || ch_changed || (ctrl.depth - self.c_depth).abs() > eps {
            let depth_db = (((ctrl.depth - 0.5) + d0) * 20.0) as f64;
            self.power_depth
                .set_params(SvfMode::LowShelf, 100.0, 0.85, depth_db);
            self.c_depth = ctrl.depth;
        }
        if !self.cache_valid || ch_changed || (ctrl.presence - self.c_presence).abs() > eps {
            let presence_db = (((ctrl.presence - 0.5) + p0) * 20.0) as f64;
            self.power_presence
                .set_params(SvfMode::HighShelf, 3500.0, 0.75, presence_db);
            self.c_presence = ctrl.presence;
        }

        self.cache_valid = true;
    }

    /// Nonlinear Class-AB push-pull power stage + dynamic rail sag (runs inside the
    /// 4x oversampled loop alongside the preamp so power-tube harmonics never fold back
    /// into the audible speaker passband!).
    #[inline(always)]
    fn process_power_nonlinear_sample(&mut self, pre_out: f32, ctrl: &AmpControl) -> f32 {
        if ctrl.channel == AmpChannel::Acoustic {
            // True linear high-headroom studio acoustic stage: zero waveshaper clipping!
            // Uses `sag_env` as a transparent gain-envelope peak guard (instant peak catch,
            // smooth 105 ms release) ONLY above `CEIL`, so normal chords & hot strums pass
            // 100% distortion-free while sharp 1 ms pluck spikes stay below the bus limiter.
            let c = pre_out * 7.0;
            let abs_c = c.abs();
            if abs_c > self.sag_env {
                self.sag_env = abs_c;
            } else {
                self.sag_env = flush_denormal_f32(self.sag_env * self.sag_rel);
            }
            const CEIL: f32 = 4.90;
            if self.sag_env > CEIL {
                c * (CEIL / self.sag_env)
            } else {
                c
            }
        } else if ctrl.channel == AmpChannel::Clean {
            // High-headroom 6L6 / Twin clean power stage:
            // - At gain <= 0.52 (default 0.38..0.42): pure linear headroom below ceiling (zero THD/IMD3)
            // - Above 0.55 (0.65..1.0): subtle 6L6 rail sag + smooth ADAA1 asymmetric Class-A/6L6
            //   even-order tube warmth & bluesy edge-of-breakup when pushed hard!
            let g = ctrl.gain.clamp(0.0, 1.0);
            let push = ((g - 0.52) / 0.48).clamp(0.0, 1.0);
            if push > 0.0 {
                let curr_draw = pre_out.abs();
                if curr_draw > self.sag_env {
                    self.sag_env =
                        self.sag_att * self.sag_env + (1.0 - self.sag_att) * curr_draw;
                } else {
                    self.sag_env = flush_denormal_f32(
                        self.sag_rel * self.sag_env + (1.0 - self.sag_rel) * curr_draw,
                    );
                }
            } else {
                self.sag_env = flush_denormal_f32(self.sag_rel * self.sag_env);
            }
            let rail = 1.0 / (1.0 + self.sag_env * (0.18 * push));
            let c = pre_out * 6.2 * rail;
            let thresh = 3.8;
            let clean_c = if c.abs() > thresh {
                let sgn = c.signum();
                let over = c.abs() - thresh;
                sgn * (thresh + over / (1.0 + over * over).sqrt())
            } else {
                c
            };
            if push > 0.001 {
                let p_drive = 0.55 + push * 0.65;
                let tube =
                    self.adaa_power
                        .triode(c * 0.36, p_drive, 0.06 * push)
                        * (2.78 / p_drive);
                let blend = push * push;
                clean_c * (1.0 - blend) + tube * blend
            } else {
                clean_c
            }
        } else {
            let sag_depth = match ctrl.channel {
                AmpChannel::Crunch => 0.48,
                AmpChannel::Rhythm => 0.22,
                AmpChannel::Lead => 0.38,
                AmpChannel::Clean | AmpChannel::Acoustic => 0.0,
            };
            // Low-frequency current-weighted power-supply sag: heavy low-B palm-mutes pull
            // more transformer/rectifier current than upper-string notes, creating dynamic
            // sag compression and a physical rebound bloom as filter caps recharge.
            let low_curr = self.sag_low_lp.process(pre_out).abs();
            let curr_draw = pre_out.abs() * 0.48 + low_curr * 1.10;
            if curr_draw > self.sag_env {
                self.sag_env = self.sag_att * self.sag_env + (1.0 - self.sag_att) * curr_draw;
            } else {
                self.sag_env = flush_denormal_f32(
                    self.sag_rel * self.sag_env + (1.0 - self.sag_rel) * curr_draw,
                );
            }
            let rail = 1.0 / (1.0 + self.sag_env * sag_depth);

            let power_drive = match ctrl.channel {
                AmpChannel::Crunch => 2.35 + ctrl.gain.clamp(0.0, 1.0) * 1.35,
                AmpChannel::Rhythm => 1.26,
                AmpChannel::Lead => 1.52,
                AmpChannel::Clean | AmpChannel::Acoustic => 1.0,
            };
            let s = pre_out * power_drive * rail;
            if ctrl.channel == AmpChannel::Crunch {
                // Push-pull EL34 soft power-tube overdrive + analytical output-transformer
                // iron-core flux saturation: naturally compresses hard strums into rich,
                // woody crunch while keeping quiet arpeggios open, chimey, and audible!
                let pt = self.adaa_power.alg_clip(s, 1.35);
                let low = self.cr_flux_lp.process(pt);
                let high = pt - low;
                let flux_in = low * 1.30 + self.cr_flux_state * 0.14;
                let flux_sat = flux_in / (1.0 + 0.72 * flux_in * flux_in).sqrt();
                self.cr_flux_state = flush_denormal_f32(
                    self.cr_flux_state * self.cr_flux_alpha + flux_sat * (1.0 - self.cr_flux_alpha),
                );
                // Calibrated to match Rhythm/Lead headroom with zero bus clipping even when boosted
                ((flux_sat * 0.80 + self.cr_flux_state * 0.12) + high) * 0.72
            } else if ctrl.channel == AmpChannel::Lead {
                // Spongy, singing EL34/6L6 lead power stage + Class-A Child-Langmuir even-order
                // harmonic bloom: low-passing the power-tube output at 920 Hz recovers a smooth,
                // un-squared fundamental whose ADAA1 quadratic bloom injects lush, phase-locked
                // 2nd & 4th octave singing overtones right at the output (never erased by clipping!).
                let pt = self.adaa_power.alg_clip(s, 0.62);
                let fund = self.lead_bloom_lp.process(pt);
                let bloom_raw = self.adaa_lead_bloom.even_bloom(
                    fund,
                    1.68 + ctrl.gain.clamp(0.0, 1.0) * 0.55,
                    0.98,
                );
                let bloom = self.lead_bloom_dc.process(bloom_raw);
                (pt + bloom * 1.14) * 0.89
            } else {
                self.adaa_power.alg_clip(s, 0.55)
            }
        }
    }

    #[inline(always)]
    pub fn process(&mut self, input: f32, ctrl: &AmpControl) -> f32 {
        self.coeff_tick = self.coeff_tick.wrapping_add(1);
        if (self.coeff_tick & 7 == 0)
            || !self.cache_valid
            || ctrl.oversample != self.last_oversample
            || ctrl.channel != self.c_channel
            || ctrl.boost_mode != self.c_boost_mode
            || ctrl.dual_voice != self.c_dual_voice
        {
            self.update_controls(ctrl);
        }

        // 1. Oversampled nonlinear preamp (+ optional parallel Amp B) + power-tube stage!
        let nl_out = if ctrl.oversample {
            let mut os_buf = self.oversampler.upsample4(input);
            for s in &mut os_buf {
                let pre = self.process_preamp_sample(*s, ctrl);
                *s = self.process_power_nonlinear_sample(pre, ctrl);
            }
            self.oversampler.downsample4(os_buf)
        } else {
            let pre = self.process_preamp_sample(input, ctrl);
            self.process_power_nonlinear_sample(pre, ctrl)
        };

        // 2. Linear power-stage DC guard & low-mid body voicing (runs at base sample rate)
        let mut x = if matches!(ctrl.channel, AmpChannel::Clean | AmpChannel::Acoustic) {
            self.power_dc.process(nl_out)
        } else {
            self.power_low_body.process(self.power_dc.process(nl_out))
        };

        // 3. Authoritative 3-band Tone Stack (Bass / Mid / Treble)
        x = self.tone_bass.process(x);
        x = self.tone_mid.process(x);
        x = self.tone_treble.process(x);

        // 4. Negative-Feedback Depth & Presence + Reactive 4x12 Speaker Impedance Curve + HF Polish
        x = self.power_depth.process(x);
        x = self.power_presence.process(x);
        if matches!(
            ctrl.channel,
            AmpChannel::Rhythm | AmpChannel::Lead | AmpChannel::Crunch
        ) {
            // Reactive 4x12 V30 load interaction inside the NFB loop:
            // - Dynamic 98 Hz cabinet resonance bloom (loosens subtly under heavy low-end sag)
            // - 285 Hz nominal-impedance trough (de-boxes lower mids for tighter chug punch)
            // - 3.2 kHz voice-coil inductive rise (organic air/bite kept below power_lp)
            let res_bloom = self.sic_res_bp.process(x);
            let res_amt = 0.17 + (self.sag_env * 0.15).min(0.11);
            x = self.sic_induct.process(self.sic_trough.process(x + res_bloom * res_amt)) * 0.96;
        } else if ctrl.channel == AmpChannel::Clean {
            // Open-Back 2x12 Speaker Impedance Curve (base_sr, zero overhead on other channels):
            // - 76 Hz wide open-baffle low resonance (+1.5 dB piano-string bloom)
            // - 240 Hz subtle boxiness clear (-1.0 dB)
            // - 3.4 kHz voice-coil inductive air/shimmer (+1.4 dB)
            x = self
                .clean_sic_chime
                .process(self.clean_sic_trough.process(self.clean_sic_res.process(x)));
            // Dynamic Paper-Cone Cushion (2 ms attack / 55 ms release soft-knee transient cushion):
            // tames sterile magnetic DI pluck spikes above threshold with zero steady-state THD.
            let abs_c = x.abs();
            if abs_c > self.clean_cone_env {
                self.clean_cone_env =
                    self.clean_cone_att * self.clean_cone_env + (1.0 - self.clean_cone_att) * abs_c;
            } else {
                self.clean_cone_env = flush_denormal_f32(
                    self.clean_cone_rel * self.clean_cone_env + (1.0 - self.clean_cone_rel) * abs_c,
                );
            }
            const CONE_THRESH: f32 = 1.80;
            if self.clean_cone_env > CONE_THRESH {
                let over = self.clean_cone_env - CONE_THRESH;
                let knee = over * over / (over + 0.65);
                x /= 1.0 + knee * 0.42;
            }
        }
        if ctrl.channel != AmpChannel::Acoustic {
            x = self.power_lp.process(x);
        }

        // Per-channel calibrated output trim:
        // - Rhythm (0.36): keeps heavy low-B Room Thump chugs out of the safety limiter (0 dB GR, full transient punch)
        // - Lead (0.41): natural ~+1.5 to +1.9 dB solo boost over Rhythm when stepping on Lead live
        // - Clean / Acoustic / Crunch (0.44): balanced unity headroom
        let out_trim = match ctrl.channel {
            AmpChannel::Rhythm => 0.36,
            AmpChannel::Lead => 0.40,
            _ => 0.44,
        };
        x * out_trim
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    #[test]
    fn channel_switch_resets_envelopes_without_volume_collapse() {
        let sr = 48_000.0;
        let mut amp = MetalAmp::new(sr);
        let mut amp_fresh = MetalAmp::new(sr);

        let rhythm = AmpControl {
            channel: AmpChannel::Rhythm,
            gain: 0.70,
            boost: true,
            ..AmpControl::default()
        };
        let acoustic = AmpControl {
            channel: AmpChannel::Acoustic,
            gain: 0.50,
            boost: false,
            ..AmpControl::default()
        };

        // Hammer Rhythm with hot boosted DI so clean_env saturates high
        for n in 0..4096 {
            let x = 0.50 * (TAU * 110.0 * n as f32 / sr as f32).sin();
            let _ = amp.process(x, &rhythm);
        }

        // Switch immediately (non-multiple-of-8 tick too!) to Acoustic and compare
        // first 512 samples RMS against a fresh Acoustic instance.
        let mut sq_switched = 0.0_f64;
        let mut sq_fresh = 0.0_f64;
        for n in 0..512 {
            let x = 0.15 * (TAU * 330.0 * n as f32 / sr as f32).sin();
            let ys = amp.process(x, &acoustic);
            let yf = amp_fresh.process(x, &acoustic);
            assert!(ys.is_finite());
            sq_switched += (ys as f64) * (ys as f64);
            sq_fresh += (yf as f64) * (yf as f64);
        }
        let delta_db = 10.0 * (sq_switched / sq_fresh.max(1e-12)).log10();
        assert!(
            delta_db > -3.0,
            "Rhythm -> Acoustic switch caused envelope-collapse dip: {delta_db:.2} dB"
        );

        // Also test Acoustic (high sag_env) -> Crunch switch
        let crunch = AmpControl {
            channel: AmpChannel::Crunch,
            gain: 0.56,
            boost: false,
            ..AmpControl::default()
        };
        for n in 0..2048 {
            let x = 0.60 * (TAU * 220.0 * n as f32 / sr as f32).sin();
            let _ = amp.process(x, &acoustic);
        }
        let mut amp_crunch_fresh = MetalAmp::new(sr);
        let mut sq_c_sw = 0.0_f64;
        let mut sq_c_fr = 0.0_f64;
        for n in 0..512 {
            let x = 0.15 * (TAU * 220.0 * n as f32 / sr as f32).sin();
            let ys = amp.process(x, &crunch);
            let yf = amp_crunch_fresh.process(x, &crunch);
            assert!(ys.is_finite());
            sq_c_sw += (ys as f64) * (ys as f64);
            sq_c_fr += (yf as f64) * (yf as f64);
        }
        let c_delta_db = 10.0 * (sq_c_sw / sq_c_fr.max(1e-12)).log10();
        assert!(
            c_delta_db > -3.0,
            "Acoustic -> Crunch switch caused sag_env collapse dip: {c_delta_db:.2} dB"
        );

        // Also verify Rhythm -> Clean switch resets envelopes cleanly without volume collapse
        let clean = AmpControl {
            channel: AmpChannel::Clean,
            gain: 0.42,
            boost: false,
            ..AmpControl::default()
        };
        for n in 0..2048 {
            let x = 0.50 * (TAU * 110.0 * n as f32 / sr as f32).sin();
            let _ = amp.process(x, &rhythm);
        }
        let mut amp_clean_fresh = MetalAmp::new(sr);
        let mut sq_cl_sw = 0.0_f64;
        let mut sq_cl_fr = 0.0_f64;
        for n in 0..512 {
            let x = 0.15 * (TAU * 330.0 * n as f32 / sr as f32).sin();
            let ys = amp.process(x, &clean);
            let yf = amp_clean_fresh.process(x, &clean);
            assert!(ys.is_finite());
            sq_cl_sw += (ys as f64) * (ys as f64);
            sq_cl_fr += (yf as f64) * (yf as f64);
        }
        let cl_delta_db = 10.0 * (sq_cl_sw / sq_cl_fr.max(1e-12)).log10();
        assert!(
            cl_delta_db > -3.0,
            "Rhythm -> Clean switch caused envelope collapse dip: {cl_delta_db:.2} dB"
        );
    }

    fn dft_mag(slice: &[f32], freq: f64, sr: f64) -> f64 {
        let (mut re, mut im) = (0.0_f64, 0.0_f64);
        let n = slice.len().max(1) as f64;
        for (i, &s) in slice.iter().enumerate() {
            // Hann window for clean spectral estimation at arbitrary frequencies
            let w = 0.5 * (1.0 - (std::f64::consts::TAU * i as f64 / n).cos());
            let ph = std::f64::consts::TAU * freq * i as f64 / sr;
            let sw = s as f64 * w;
            re += sw * ph.cos();
            im -= sw * ph.sin();
        }
        (re * re + im * im).sqrt() / n
    }

    #[test]
    fn clean_bright_cap_linearity_and_pushed_warmth() {
        let sr = 48_000.0_f64;
        let n_total = 16_384usize;
        let skip = 8_192usize;

        // 1. Volume-dependent Fender bright cap: low gain (0.20) sparkles measurably more than high gain (0.85)
        let measure_sparkle = |gain: f32| -> f64 {
            let mut amp = MetalAmp::new(sr);
            let ctrl = AmpControl {
                channel: AmpChannel::Clean,
                gain,
                tight_hz: 95.0,
                boost: false,
                oversample: true,
                ..AmpControl::default()
            };
            let mut out = Vec::with_capacity(n_total);
            for n in 0..n_total {
                let t = std::f64::consts::TAU * n as f64 / sr;
                // Small-signal dual tone (400 Hz body + 4500 Hz chime)
                let x = (0.015 * (400.0 * t).sin() + 0.015 * (4500.0 * t).sin()) as f32;
                out.push(amp.process(x, &ctrl));
            }
            let tail = &out[skip..];
            let lo = dft_mag(tail, 400.0, sr).max(1e-12);
            let hi = dft_mag(tail, 4500.0, sr).max(1e-12);
            20.0 * (hi / lo).log10()
        };
        let sparkle_low = measure_sparkle(0.20);
        let sparkle_high = measure_sparkle(0.85);
        let sparkle_delta_db = sparkle_low - sparkle_high;
        assert!(
            sparkle_delta_db > 0.8,
            "Clean bright cap should sparkle more at gain=0.20 ({sparkle_low:+.2} dB) than gain=0.85 ({sparkle_high:+.2} dB), delta={sparkle_delta_db:+.2} dB"
        );

        // 2. Linearity at default gain=0.42 (-6 dBFS single-tone odd THD < -38 dB & two-tone IMD3 < -34 dB)
        let measure_harmonics = |gain: f32, amp_in: f64| -> (f64, f64, f64, f32) {
            let mut amp = MetalAmp::new(sr);
            let ctrl = AmpControl {
                channel: AmpChannel::Clean,
                gain,
                tight_hz: 95.0,
                boost: false,
                oversample: true,
                ..AmpControl::default()
            };
            let f0 = 300.0_f64;
            let mut out = Vec::with_capacity(n_total);
            for n in 0..n_total {
                let x = (amp_in * (std::f64::consts::TAU * f0 * n as f64 / sr).sin()) as f32;
                out.push(amp.process(x, &ctrl));
            }
            let s = &out[skip..];
            let h1 = dft_mag(s, f0, sr).max(1e-12);
            let h2 = dft_mag(s, 2.0 * f0, sr);
            let h3 = dft_mag(s, 3.0 * f0, sr);
            let h4 = dft_mag(s, 4.0 * f0, sr);
            let h5 = dft_mag(s, 5.0 * f0, sr);
            let odd_thd_db = 20.0 * ((h3 * h3 + h5 * h5).sqrt() / h1).max(1e-12).log10();
            let total_thd_db =
                20.0 * ((h2 * h2 + h3 * h3 + h4 * h4 + h5 * h5).sqrt() / h1).max(1e-12).log10();
            let h2_db = 20.0 * (h2 / h1).max(1e-12).log10();
            (odd_thd_db, total_thd_db, h2_db, amp.clean_cone_env)
        };

        let (odd_clean, total_clean, h2_clean, steady_1t_cone_env) = measure_harmonics(0.42, 0.50);
        assert!(
            odd_clean < -38.0,
            "Clean odd THD at gain=0.42 (-6 dBFS) too high: {odd_clean:.2} dB (limit -38 dB)"
        );
        assert!(
            steady_1t_cone_env <= 1.80,
            "Paper-cone cushion tripped on steady-state -6 dBFS single tone: env={steady_1t_cone_env:.3}"
        );

        // Two-tone IMD3 check at gain=0.42
        let mut amp_imd = MetalAmp::new(sr);
        let ctrl_clean = AmpControl {
            channel: AmpChannel::Clean,
            gain: 0.42,
            tight_hz: 95.0,
            boost: false,
            oversample: true,
            ..AmpControl::default()
        };
        let (f1, f2) = (330.0_f64, 554.37_f64);
        let mut out_imd = Vec::with_capacity(n_total);
        for n in 0..n_total {
            let t = std::f64::consts::TAU * n as f64 / sr;
            let x = (0.25 * ((f1 * t).sin() + (f2 * t).sin())) as f32;
            out_imd.push(amp_imd.process(x, &ctrl_clean));
        }
        let s2 = &out_imd[skip..];
        let fund = (dft_mag(s2, f1, sr).powi(2) + dft_mag(s2, f2, sr).powi(2)).sqrt();
        let imd_lo = dft_mag(s2, 2.0 * f1 - f2, sr);
        let imd_hi = dft_mag(s2, 2.0 * f2 - f1, sr);
        let imd3_db =
            20.0 * ((imd_lo.powi(2) + imd_hi.powi(2)).sqrt() / fund.max(1e-12)).max(1e-12).log10();
        assert!(
            imd3_db < -34.0,
            "Clean IMD3 at gain=0.42 (-6 dBFS) too high: {imd3_db:.2} dB (limit -34 dB)"
        );
        // Steady-state -6 dBFS tone must NOT trip the paper-cone spike cushion
        assert!(
            amp_imd.clean_cone_env <= 1.80,
            "Paper-cone cushion tripped on steady-state -6 dBFS signal: env={:.3}",
            amp_imd.clean_cone_env
        );

        // Sharp magnetic DI pluck spike (silence -> sudden 0.45 pluck burst) SHOULD engage
        // the 2 ms / 55 ms paper-cone cushion smoothly without clipping or non-finite output.
        let mut amp_spike = MetalAmp::new(sr);
        let mut peak_cone_env = 0.0_f32;
        for n in 0..1024 {
            let x = if (128..384).contains(&n) {
                0.45 * (TAU * 1200.0 * n as f32 / sr as f32).sin()
            } else {
                0.0
            };
            let y = amp_spike.process(x, &ctrl_clean);
            assert!(y.is_finite());
            peak_cone_env = peak_cone_env.max(amp_spike.clean_cone_env);
        }
        assert!(
            peak_cone_env > 1.80,
            "Paper-cone cushion should engage on sharp pluck spikes: peak_env={peak_cone_env:.3}"
        );

        // 3. Pushed warmth at gain=0.90: measurably richer even & overall harmonics + touch sensitivity
        let (_odd_push, total_push, h2_push, _) = measure_harmonics(0.90, 0.50);
        let (_odd_soft_push, total_soft_push, _h2_soft, _) = measure_harmonics(0.90, 0.04);
        assert!(
            total_push > total_clean + 10.0 && h2_push > h2_clean + 6.0,
            "Pushed Clean (gain=0.90) should add rich tube warmth vs gain=0.42: total {total_push:.1} vs {total_clean:.1} dB, H2 {h2_push:.1} vs {h2_clean:.1} dB"
        );
        assert!(
            total_push > total_soft_push + 6.0,
            "Pushed Clean (gain=0.90) should clean up on light picking: loud {total_push:.1} vs soft {total_soft_push:.1} dB"
        );
    }

    #[test]
    fn clean_open_back_2x12_sic_boosts_76hz_and_3400hz_over_240hz() {
        for &sr in &[44_100.0_f64, 48_000.0, 96_000.0, 192_000.0] {
            let n_total = ((sr * 0.25) as usize).max(8_192);
            let skip = n_total / 2;

            // Measure isolated Open-Back 2x12 SIC transfer gain at 76 Hz, 240 Hz, and 3400 Hz
            let measure_sic = |freq: f64| -> f64 {
                let mut amp = MetalAmp::new(sr);
                let mut out = Vec::with_capacity(n_total);
                for n in 0..n_total {
                    let x = (std::f64::consts::TAU * freq * n as f64 / sr).sin() as f32;
                    let y = amp.clean_sic_chime.process(
                        amp.clean_sic_trough
                            .process(amp.clean_sic_res.process(x)),
                    );
                    out.push(y);
                }
                20.0 * (dft_mag(&out[skip..], freq, sr) * 4.0).max(1e-12).log10()
            };

            let g76 = measure_sic(76.0);
            let g240 = measure_sic(240.0);
            let g3400 = measure_sic(3400.0);
            let low_boost = g76 - g240;
            let chime_boost = g3400 - g240;
            assert!(
                low_boost > 2.0 && low_boost < 3.0,
                "Open-back 2x12 SIC 76 Hz vs 240 Hz delta out of range at {sr} Hz: {low_boost:+.2} dB (76={g76:+.2}, 240={g240:+.2})"
            );
            assert!(
                chime_boost > 1.9 && chime_boost < 2.9,
                "Open-back 2x12 SIC 3.4 kHz vs 240 Hz delta out of range at {sr} Hz: {chime_boost:+.2} dB (3400={g3400:+.2}, 240={g240:+.2})"
            );
        }
    }

    #[test]
    fn acoustic_spruce_velocity_decay_damping_and_multirate_linearity() {
        for &sr in &[44_100.0_f64, 48_000.0, 96_000.0, 192_000.0] {
            let ctrl = AmpControl {
                channel: AmpChannel::Acoustic,
                gain: 0.50,
                tight_hz: 80.0,
                boost: false,
                oversample: true,
                ..AmpControl::default()
            };

            // 1. Velocity-dependent spruce top-plate dynamics: hard strum tightens 155 Hz
            //    and opens 3.7 kHz woody bark relative to soft picking.
            let measure_tilt = |amp_in: f64| -> f64 {
                let mut amp = MetalAmp::new(sr);
                let n_total = (sr * 0.45) as usize;
                let skip = (sr * 0.25) as usize;
                let mut out = Vec::with_capacity(n_total);
                for n in 0..n_total {
                    let t = std::f64::consts::TAU * n as f64 / sr;
                    let x = (amp_in * ((155.0 * t).sin() + (3700.0 * t).sin())) as f32;
                    let y = amp.process(x, &ctrl);
                    assert!(y.is_finite(), "Non-finite Acoustic output at {sr} Hz");
                    out.push(y);
                }
                let s = &out[skip..];
                let lo = dft_mag(s, 155.0, sr).max(1e-12);
                let hi = dft_mag(s, 3700.0, sr).max(1e-12);
                20.0 * (hi / lo).log10()
            };
            let tilt_soft = measure_tilt(0.012);
            let tilt_hard = measure_tilt(0.22);
            let vel_shift_db = tilt_hard - tilt_soft;
            assert!(
                vel_shift_db > 1.8,
                "Acoustic spruce velocity shift (3.7k/155Hz hard vs soft) too small at {sr} Hz: {vel_shift_db:+.2} dB (soft={tilt_soft:+.2}, hard={tilt_hard:+.2})"
            );

            // 2. Natural decay-dependent HF string damping: sustained tail (>4 kHz) mellows
            //    smoothly relative to initial attack without darkening the attack.
            let mut amp_dec = MetalAmp::new(sr);
            let n_dec = (sr * 0.90) as usize;
            let mut out_dec = Vec::with_capacity(n_dec);
            for n in 0..n_dec {
                let t_s = n as f64 / sr;
                // Smooth 10 ms ramp into an exponentially decaying note (tau = 0.28 s)
                let env = (t_s / 0.010).min(1.0) * (-t_s / 0.28).exp();
                let x = (0.14
                    * env
                    * ((std::f64::consts::TAU * 260.0 * t_s).sin()
                        + (std::f64::consts::TAU * 6200.0 * t_s).sin()))
                    as f32;
                let y = amp_dec.process(x, &ctrl);
                assert!(y.is_finite());
                out_dec.push(y);
            }
            let a0 = (sr * 0.025) as usize;
            let a1 = (sr * 0.105) as usize;
            let d0 = (sr * 0.420) as usize;
            let d1 = (sr * 0.650) as usize;
            let atk_ratio_db = 20.0
                * (dft_mag(&out_dec[a0..a1], 6200.0, sr)
                    / dft_mag(&out_dec[a0..a1], 260.0, sr).max(1e-12))
                .max(1e-12)
                .log10();
            let tail_ratio_db = 20.0
                * (dft_mag(&out_dec[d0..d1], 6200.0, sr)
                    / dft_mag(&out_dec[d0..d1], 260.0, sr).max(1e-12))
                .max(1e-12)
                .log10();
            let decay_mellow_db = atk_ratio_db - tail_ratio_db;
            assert!(
                decay_mellow_db > 0.8 && decay_mellow_db < 5.0,
                "Acoustic decay HF damping out of expected range at {sr} Hz: {decay_mellow_db:+.2} dB (atk={atk_ratio_db:+.2}, tail={tail_ratio_db:+.2})"
            );

            // 3. Acoustic -6 dBFS linearity guard (odd THD < -40 dB, two-tone IMD3 < -36 dB)
            let n_lin = ((sr * 0.40) as usize).max(16_384);
            let s_lin = n_lin / 2;
            let mut amp_thd = MetalAmp::new(sr);
            let mut out_thd = Vec::with_capacity(n_lin);
            let f0 = 300.0_f64;
            for n in 0..n_lin {
                let x = (0.50 * (std::f64::consts::TAU * f0 * n as f64 / sr).sin()) as f32;
                out_thd.push(amp_thd.process(x, &ctrl));
            }
            let st = &out_thd[s_lin..];
            let h1 = dft_mag(st, f0, sr).max(1e-12);
            let h3 = dft_mag(st, 3.0 * f0, sr);
            let h5 = dft_mag(st, 5.0 * f0, sr);
            let odd_thd_db = 20.0 * ((h3 * h3 + h5 * h5).sqrt() / h1).max(1e-12).log10();
            assert!(
                odd_thd_db < -40.0,
                "Acoustic odd THD failed at {sr} Hz: {odd_thd_db:.2} dB (limit -40 dB)"
            );

            let mut amp_imd = MetalAmp::new(sr);
            let mut out_imd = Vec::with_capacity(n_lin);
            let (f1, f2) = (330.0_f64, 554.37_f64);
            for n in 0..n_lin {
                let t = std::f64::consts::TAU * n as f64 / sr;
                let x = (0.25 * ((f1 * t).sin() + (f2 * t).sin())) as f32;
                out_imd.push(amp_imd.process(x, &ctrl));
            }
            let si = &out_imd[s_lin..];
            let fund = (dft_mag(si, f1, sr).powi(2) + dft_mag(si, f2, sr).powi(2)).sqrt();
            let imd_lo = dft_mag(si, 2.0 * f1 - f2, sr);
            let imd_hi = dft_mag(si, 2.0 * f2 - f1, sr);
            let imd3_db = 20.0
                * ((imd_lo.powi(2) + imd_hi.powi(2)).sqrt() / fund.max(1e-12))
                    .max(1e-12)
                    .log10();
            assert!(
                imd3_db < -36.0,
                "Acoustic IMD3 failed at {sr} Hz: {imd3_db:.2} dB (limit -36 dB)"
            );

            // 4. Denormal safety check on Acoustic & Clean after tiny excitation
            for ch in [AmpChannel::Acoustic, AmpChannel::Clean] {
                let mut amp_dn = MetalAmp::new(sr);
                let c = AmpControl {
                    channel: ch,
                    gain: 0.50,
                    boost: false,
                    ..AmpControl::default()
                };
                let _ = amp_dn.process(1e-18, &c);
                for _ in 0..4_096 {
                    let y = amp_dn.process(0.0, &c);
                    assert!(y.is_finite(), "Non-finite output on {ch:?} at {sr} Hz");
                    assert!(
                        !y.is_subnormal(),
                        "Subnormal float emitted on {ch:?} at {sr} Hz: {y:e}"
                    );
                }
            }
        }
    }

    #[test]
    fn high_sample_rate_rat_fuzz_and_clean_clarity_stay_finite_and_consistent() {
        for &sr in &[48_000.0_f64, 96_000.0, 192_000.0] {
            let mut amp = MetalAmp::new(sr);
            let ctrl = AmpControl {
                channel: AmpChannel::Rhythm,
                boost: true,
                boost_mode: BoostMode::RatFuzz,
                dual_amp: true,
                dual_voice: DualAmpVoice::CleanClarity,
                dual_blend: 0.45,
                oversample: true,
                ..AmpControl::default()
            };
            let mut energy = 0.0_f64;
            for n in 0..2048 {
                let x = 0.25 * (TAU * 164.81 * n as f32 / sr as f32).sin();
                let y = amp.process(x, &ctrl);
                assert!(y.is_finite(), "Non-finite output at {sr} Hz");
                energy += (y as f64) * (y as f64);
            }
            assert!(energy > 0.01, "Silent output at {sr} Hz");
        }
    }
}
