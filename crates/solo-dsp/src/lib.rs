//! Solo's sound engine. Everything runs at 48 kHz in 10 ms blocks.

mod bands;
mod biquad;
mod canceller;
mod delay;
mod denoise;
mod hum;
mod polish;
mod processor;
mod residual;
mod voice;

pub use canceller::LeakCanceller;
pub use denoise::Denoiser;
pub use processor::{Meters, Params, Processor};
pub use voice::{Voice, VoiceStyle};

pub const SAMPLE_RATE: u32 = 48_000;
/// Samples per block (10 ms).
pub const BLOCK: usize = 480;

pub(crate) type C32 = realfft::num_complex::Complex<f32>;

/// Mean power of a block in dBFS, floored at -100.
pub fn power_db(x: &[f32]) -> f32 {
    let p = x.iter().map(|v| v * v).sum::<f32>() / x.len().max(1) as f32;
    (10.0 * (p + 1e-10).log10()).max(-100.0)
}
