//! Turns down what the canceller could not subtract, such as speaker distortion.

use crate::bands::{self, Analysis, Synthesis, BANDS};

pub struct ResidualSuppressor {
    mic: Analysis,
    playback: Analysis,
    result: Synthesis,
    edges: Vec<usize>,
    err_avg: [f32; BANDS],
    leak_avg: [f32; BANDS],
    cov: [f32; BANDS],
    var: [f32; BANDS],
    gain: [f32; BANDS],
}

impl ResidualSuppressor {
    pub fn new() -> Self {
        Self {
            mic: Analysis::new(),
            playback: Analysis::new(),
            result: Synthesis::new(),
            edges: bands::edges(),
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
        let mut ef = self.mic.push(x);
        let yf = self.playback.push(leak);

        for b in 0..BANDS {
            let pe = bands::power(&ef, &self.edges, b);
            let py = bands::power(&yf, &self.edges, b);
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

        bands::shape(&mut ef, &self.edges, &self.gain);
        self.result.pull(ef, x);
    }
}
