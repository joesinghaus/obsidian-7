pub mod amp;
pub mod cab;
pub mod chorus;
pub mod compressor;
pub mod delay;
pub mod doubler;
pub mod fx_chain;
pub mod gate;
pub mod harmonizer;
pub mod looper;
pub mod mark_eq;
pub mod metronome;
pub mod oversampler;
pub mod phaser;
pub mod reverb;
pub mod sneap_eq;
pub mod svf;
pub mod tremolo;
pub mod tuner;
pub mod wah;

/// Flush tiny values (`|x| < 1e-24`, ~`-480 dBFS`) to exact `0.0` so recursive
/// filters, all-pass tanks, and envelope followers never stall on IEEE 754 subnormals.
#[inline(always)]
pub fn flush_denormal_f32(x: f32) -> f32 {
    if x.abs() < 1e-24 { 0.0 } else { x }
}

/// `f64` variant of [`flush_denormal_f32`] for high-precision ZDF SVF & polyphase states.
#[inline(always)]
pub fn flush_denormal_f64(x: f64) -> f64 {
    if x.abs() < 1e-24 { 0.0 } else { x }
}
