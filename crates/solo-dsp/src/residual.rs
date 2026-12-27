//! Turns down what the canceller could not subtract, such as speaker distortion.
//!
//! Uses windows with a short overlap, so it adds only 2.5 ms.

use std::sync::Arc;

use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};

use crate::{BLOCK, C32};

const OVERLAP: usize = 120;
const FFT: usize = BLOCK + OVERLAP;
const BINS: usize = FFT / 2 + 1;
const BANDS: usize = 24;

pub struct ResidualSuppressor {
    fwd: Arc<dyn RealToComplex<f32>>,
    inv: Arc<dyn ComplexToReal<f32>>,
    window: Vec<f32>,
    err: Vec<f32>,
    leak: Vec<f32>,
    tail: Vec<f32>,
    edges: Vec<usize>,
    err_avg: [f32; BANDS],
    leak_avg: [f32; BANDS],
    cov: [f32; BANDS],
    var: [f32; BANDS],
    gain: [f32; BANDS],
}

impl ResidualSuppressor {
    pub fn new() -> Self {
        let mut planner = RealFftPlanner::new();
        let mut window = vec![1.0f32; FFT];
        for i in 0..OVERLAP {
            let v = (std::f32::consts::FRAC_PI_2 * (i as f32 + 0.5) / OVERLAP as f32).sin();
            window[i] = v;
            window[FFT - 1 - i] = v;
        }
        // Bands widen with frequency, from one 80 Hz bin up to 20 kHz and above.
        let mut edges = vec![0usize];
        for b in 1..BANDS {
            let f = 80.0 * (20_000.0f32 / 80.0).powf(b as f32 / (BANDS - 1) as f32);
            edges.push(((f / 80.0).round() as usize).max(edges[b - 1] + 1).min(BINS - (BANDS - b)));
        }
        edges.push(BINS);
        Self {
            fwd: planner.plan_fft_forward(FFT),
            inv: planner.plan_fft_inverse(FFT),
            window,
            err: vec![0.0; FFT],
            leak: vec![0.0; FFT],
            tail: vec![0.0; OVERLAP],
            edges,
            err_avg: [0.0; BANDS],
            leak_avg: [0.0; BANDS],
            cov: [0.0; BANDS],
            var: [1e-12; BANDS],
            gain: [1.0; BANDS],
        }
    }

    /// `x` holds the canceller output and is replaced by the result; `leak` is
    /// the subtracted estimate. With `active` off the signal is only delayed.
    pub fn process(&mut self, x: &mut [f32], leak: &[f32], active: bool) {
        for (buf, new) in [(&mut self.err, &*x), (&mut self.leak, leak)] {
            buf.copy_within(BLOCK.., 0);
            buf[OVERLAP..].copy_from_slice(new);
        }
        let mut ef = self.spectrum(&self.err);
        let yf = self.spectrum(&self.leak);

        for b in 0..BANDS {
            let range = self.edges[b]..self.edges[b + 1];
            let n = range.len() as f32;
            let pe = ef[range.clone()].iter().map(|c| c.norm_sqr()).sum::<f32>() / n;
            let py = yf[range].iter().map(|c| c.norm_sqr()).sum::<f32>() / n;
            // How much of the leak's loudness pattern is still in the output.
            let (de, dy) = (pe - self.err_avg[b], py - self.leak_avg[b]);
            self.err_avg[b] += 0.02 * de;
            self.leak_avg[b] += 0.02 * dy;
            self.cov[b] += 0.02 * (de * dy - self.cov[b]);
            self.var[b] += 0.02 * (dy * dy - self.var[b]);
            let ratio = (self.cov[b] / (self.var[b] + 1e-14) - 0.003).clamp(0.0, 1.0);
            let residual = 1.5 * ratio * py;
            let want = if active { (1.0 - residual / (pe + 1e-12)).clamp(0.003, 1.0).sqrt() } else { 1.0 };
            // Open fast for the voice, close gently.
            let k = if want > self.gain[b] { 0.7 } else { 0.4 };
            self.gain[b] += k * (want - self.gain[b]);
        }

        let centre = |b: usize| (self.edges[b] + self.edges[b + 1] - 1) as f32 / 2.0;
        let mut b = 0;
        for (k, v) in ef.iter_mut().enumerate() {
            while b + 1 < BANDS - 1 && k as f32 > centre(b + 1) {
                b += 1;
            }
            let t = ((k as f32 - centre(b)) / (centre(b + 1) - centre(b))).clamp(0.0, 1.0);
            *v *= self.gain[b] * (1.0 - t) + self.gain[b + 1] * t;
        }
        ef[0].im = 0.0;
        ef[BINS - 1].im = 0.0;
        let mut time = vec![0.0; FFT];
        self.inv.process(&mut ef, &mut time).unwrap();
        for (t, w) in time.iter_mut().zip(&self.window) {
            *t *= w / FFT as f32;
        }
        for i in 0..OVERLAP {
            time[i] += self.tail[i];
        }
        x.copy_from_slice(&time[..BLOCK]);
        self.tail.copy_from_slice(&time[BLOCK..]);
    }

    fn spectrum(&self, x: &[f32]) -> Vec<C32> {
        let mut t: Vec<f32> = x.iter().zip(&self.window).map(|(a, w)| a * w).collect();
        let mut out = self.fwd.make_output_vec();
        self.fwd.process(&mut t, &mut out).unwrap();
        out
    }
}
