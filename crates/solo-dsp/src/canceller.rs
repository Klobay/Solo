//! Finds the sound the PC is playing inside the mic signal and subtracts it.
//!
//! A partitioned-block frequency-domain Kalman filter learns the path from the
//! left and right playback channels to the mic. The Kalman gain drops by itself
//! while the user talks, so no separate double-talk detector is needed.

use std::sync::Arc;

use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};

use crate::{delay::DelayEstimator, BLOCK, C32};

const FFT: usize = BLOCK * 2;
const BINS: usize = BLOCK + 1;
const CHANNELS: usize = 2;
/// Partitions of 10 ms each: the leak path may last up to 120 ms.
const PARTS: usize = 12;
/// Kept free before the estimated start of the leak path (5 ms).
const MARGIN: isize = 240;
/// How much the leak path is assumed to wander from block to block.
const TRANSITION: f32 = 0.9995;
const MAX_DELAY: usize = 48_000;

/// Starting guess for the squared error of the unknown leak path. It may be as
/// strong as the playback itself, and gets weaker with each partition.
fn uncertain(part: usize) -> f32 {
    10f32.powf(-0.2 * part as f32)
}

pub struct LeakCanceller {
    fwd: Arc<dyn RealToComplex<f32>>,
    inv: Arc<dyn ComplexToReal<f32>>,
    scratch: Vec<C32>,
    /// Playback spectra, newest first, indexed `[part][channel][bin]`.
    x: Vec<[Vec<C32>; CHANNELS]>,
    w: Vec<[Vec<C32>; CHANNELS]>,
    p: Vec<[Vec<f32>; CHANNELS]>,
    psi: Vec<f32>,
    prev: [Vec<f32>; CHANNELS],
    head: usize,
    ref_line: [DelayLine; CHANNELS],
    mic_line: DelayLine,
    delay: DelayEstimator,
    /// Playback delay minus mic delay currently applied, in samples.
    offset: isize,
    time: Vec<f32>,
    spec: Vec<C32>,
    err: Vec<C32>,
    /// Mic block after alignment, before subtraction.
    pub aligned: Vec<f32>,
    /// The part of the mic signal explained by playback.
    pub leak: Vec<f32>,
}

impl Default for LeakCanceller {
    fn default() -> Self {
        Self::new()
    }
}

impl LeakCanceller {
    pub fn new() -> Self {
        let mut planner = RealFftPlanner::<f32>::new();
        let fwd = planner.plan_fft_forward(FFT);
        let inv = planner.plan_fft_inverse(FFT);
        let n = fwd.get_scratch_len().max(inv.get_scratch_len());
        let zeros = || [vec![C32::default(); BINS], vec![C32::default(); BINS]];
        Self {
            fwd,
            inv,
            scratch: vec![C32::default(); n],
            x: (0..PARTS).map(|_| zeros()).collect(),
            w: (0..PARTS).map(|_| zeros()).collect(),
            p: (0..PARTS).map(|part| [vec![uncertain(part); BINS], vec![uncertain(part); BINS]]).collect(),
            psi: vec![1e-3; BINS],
            prev: [vec![0.0; BLOCK], vec![0.0; BLOCK]],
            head: 0,
            ref_line: [DelayLine::new(), DelayLine::new()],
            mic_line: DelayLine::new(),
            delay: DelayEstimator::new(),
            offset: 0,
            time: vec![0.0; FFT],
            spec: vec![C32::default(); BINS],
            err: vec![C32::default(); BINS],
            aligned: vec![0.0; BLOCK],
            leak: vec![0.0; BLOCK],
        }
    }

    /// Delay added to the mic so that playback is known before its leak arrives.
    pub fn mic_delay(&self) -> usize {
        (-self.offset).max(0) as usize
    }

    /// Estimated lag between playback and its leak, once it is known.
    pub fn lag_samples(&self) -> Option<isize> {
        self.delay.lag()
    }

    fn realign(&mut self, offset: isize) {
        self.offset = offset;
        for part in 0..PARTS {
            for ch in 0..CHANNELS {
                self.w[part][ch].fill(C32::default());
                self.x[part][ch].fill(C32::default());
                self.p[part][ch].fill(uncertain(part));
            }
        }
        self.prev.iter_mut().for_each(|p| p.fill(0.0));
    }

    /// Writes the mic signal without the leak to `out`.
    pub fn process(&mut self, mic: &[f32], playback: [&[f32]; CHANNELS], out: &mut [f32]) {
        debug_assert_eq!(mic.len(), BLOCK);
        if let Some(lag) = self.delay.push(mic, playback) {
            // Re-align only when the leak starts outside the comfortable part of
            // the filter, since that restarts learning.
            let start = lag - self.offset;
            if !(48..=60 * 48).contains(&start) {
                self.realign(lag - MARGIN);
            }
        }
        self.mic_line.process(mic, self.mic_delay(), &mut self.aligned);

        // Newest playback spectra go to the slot of the oldest ones.
        self.head = (self.head + PARTS - 1) % PARTS;
        let ref_delay = self.offset.max(0) as usize;
        for ch in 0..CHANNELS {
            let (old, new) = self.time.split_at_mut(BLOCK);
            old.copy_from_slice(&self.prev[ch]);
            self.ref_line[ch].process(playback[ch], ref_delay, new);
            self.prev[ch].copy_from_slice(new);
            let slot = &mut self.x[self.head][ch];
            self.fwd.process_with_scratch(&mut self.time, slot, &mut self.scratch).unwrap();
        }

        // Predicted leak.
        self.spec.fill(C32::default());
        for part in 0..PARTS {
            let x = &self.x[(self.head + part) % PARTS];
            for ch in 0..CHANNELS {
                for ((y, x), w) in self.spec.iter_mut().zip(&x[ch]).zip(&self.w[part][ch]) {
                    *y += x * w;
                }
            }
        }
        self.inverse();
        for i in 0..BLOCK {
            self.leak[i] = self.time[BLOCK + i];
            out[i] = self.aligned[i] - self.leak[i];
        }

        // Learn from what is left.
        self.time[..BLOCK].fill(0.0);
        self.time[BLOCK..].copy_from_slice(out);
        self.fwd.process_with_scratch(&mut self.time, &mut self.err, &mut self.scratch).unwrap();
        for (psi, e) in self.psi.iter_mut().zip(&self.err) {
            // Rise at once when the user starts talking, fall slowly after.
            let now = e.norm_sqr();
            let keep = if now > *psi { 0.5 } else { 0.9 };
            *psi = keep * *psi + (1.0 - keep) * now;
        }
        let mut denom: Vec<f32> = self.psi.iter().map(|p| 2.0 * p + 1e-7).collect();
        for part in 0..PARTS {
            let x = &self.x[(self.head + part) % PARTS];
            for ch in 0..CHANNELS {
                for ((d, x), p) in denom.iter_mut().zip(&x[ch]).zip(&self.p[part][ch]) {
                    *d += p * x.norm_sqr();
                }
            }
        }
        const A2: f32 = TRANSITION * TRANSITION;
        for part in 0..PARTS {
            for ch in 0..CHANNELS {
                let x = &self.x[(self.head + part) % PARTS][ch];
                let (w, p) = (&mut self.w[part][ch], &mut self.p[part][ch]);
                for k in 0..BINS {
                    let mu = p[k] / denom[k];
                    self.spec[k] = x[k].conj() * self.err[k] * mu;
                    let left = (1.0 - 0.5 * mu * x[k].norm_sqr()).max(0.0);
                    p[k] = A2 * left * p[k] + (1.0 - A2) * w[k].norm_sqr() + 1e-10;
                }
                // Keep the update causal within its partition.
                self.inverse();
                self.time[BLOCK..].fill(0.0);
                self.fwd.process_with_scratch(&mut self.time, &mut self.spec, &mut self.scratch).unwrap();
                for (w, g) in self.w[part][ch].iter_mut().zip(&self.spec) {
                    *w += g;
                }
            }
        }
    }

    /// `spec` to `time`, scaled.
    fn inverse(&mut self) {
        self.spec[0].im = 0.0;
        self.spec[BINS - 1].im = 0.0;
        self.inv.process_with_scratch(&mut self.spec, &mut self.time, &mut self.scratch).unwrap();
        self.time.iter_mut().for_each(|v| *v /= FFT as f32);
    }
}

struct DelayLine {
    buf: Vec<f32>,
    pos: usize,
}

impl DelayLine {
    fn new() -> Self {
        Self { buf: vec![0.0; MAX_DELAY + BLOCK], pos: 0 }
    }

    fn process(&mut self, input: &[f32], delay: usize, out: &mut [f32]) {
        let n = self.buf.len();
        for (o, &i) in out.iter_mut().zip(input) {
            self.buf[self.pos] = i;
            *o = self.buf[(self.pos + n - delay.min(MAX_DELAY)) % n];
            self.pos = (self.pos + 1) % n;
        }
    }
}
