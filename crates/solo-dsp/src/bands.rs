//! Splits sound into 24 bands and puts it back together.
//!
//! The windows overlap by only 2.5 ms, which is all the delay this adds.

use std::sync::Arc;

use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};

use crate::{BLOCK, C32};

pub const OVERLAP: usize = 120;
pub const BANDS: usize = 24;
const FFT: usize = BLOCK + OVERLAP;
const BINS: usize = FFT / 2 + 1;

fn window() -> Vec<f32> {
    let mut window = vec![1.0f32; FFT];
    for i in 0..OVERLAP {
        let v = (std::f32::consts::FRAC_PI_2 * (i as f32 + 0.5) / OVERLAP as f32).sin();
        window[i] = v;
        window[FFT - 1 - i] = v;
    }
    window
}

/// First bin of each band. Bands widen with frequency, from one 80 Hz bin up to
/// 20 kHz and above.
pub fn edges() -> Vec<usize> {
    let mut edges = vec![0usize];
    for b in 1..BANDS {
        let f = 80.0 * (20_000.0f32 / 80.0).powf(b as f32 / (BANDS - 1) as f32);
        edges.push(((f / 80.0).round() as usize).max(edges[b - 1] + 1).min(BINS - (BANDS - b)));
    }
    edges.push(BINS);
    edges
}

/// Mean power per bin in band `b`.
pub fn power(spec: &[C32], edges: &[usize], b: usize) -> f32 {
    let bins = &spec[edges[b]..edges[b + 1]];
    bins.iter().map(|c| c.norm_sqr()).sum::<f32>() / bins.len() as f32
}

/// Applies one gain per band, blending between the band centres.
pub fn shape(spec: &mut [C32], edges: &[usize], gain: &[f32; BANDS]) {
    let centre = |b: usize| (edges[b] + edges[b + 1] - 1) as f32 / 2.0;
    let mut b = 0;
    for (k, v) in spec.iter_mut().enumerate() {
        while b + 1 < BANDS - 1 && k as f32 > centre(b + 1) {
            b += 1;
        }
        let t = ((k as f32 - centre(b)) / (centre(b + 1) - centre(b))).clamp(0.0, 1.0);
        *v *= gain[b] * (1.0 - t) + gain[b + 1] * t;
    }
}

pub struct Analysis {
    fft: Arc<dyn RealToComplex<f32>>,
    window: Vec<f32>,
    recent: Vec<f32>,
}

impl Analysis {
    pub fn new() -> Self {
        Self { fft: RealFftPlanner::new().plan_fft_forward(FFT), window: window(), recent: vec![0.0; FFT] }
    }

    pub fn push(&mut self, x: &[f32]) -> Vec<C32> {
        self.recent.copy_within(BLOCK.., 0);
        self.recent[OVERLAP..].copy_from_slice(x);
        let mut t: Vec<f32> = self.recent.iter().zip(&self.window).map(|(a, w)| a * w).collect();
        let mut out = self.fft.make_output_vec();
        self.fft.process(&mut t, &mut out).unwrap();
        out
    }
}

pub struct Synthesis {
    fft: Arc<dyn ComplexToReal<f32>>,
    window: Vec<f32>,
    tail: Vec<f32>,
}

impl Synthesis {
    pub fn new() -> Self {
        Self { fft: RealFftPlanner::new().plan_fft_inverse(FFT), window: window(), tail: vec![0.0; OVERLAP] }
    }

    pub fn pull(&mut self, mut spec: Vec<C32>, out: &mut [f32]) {
        spec[0].im = 0.0;
        spec[BINS - 1].im = 0.0;
        let mut time = vec![0.0; FFT];
        self.fft.process(&mut spec, &mut time).unwrap();
        for (t, w) in time.iter_mut().zip(&self.window) {
            *t *= w / FFT as f32;
        }
        for (t, tail) in time.iter_mut().zip(&self.tail) {
            *t += tail;
        }
        out.copy_from_slice(&time[..BLOCK]);
        self.tail.copy_from_slice(&time[BLOCK..]);
    }
}
