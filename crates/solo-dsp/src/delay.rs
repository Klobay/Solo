//! Measures how long playback takes to show up in the mic.

use std::sync::Arc;

use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};

use crate::C32;

/// 48 kHz to 8 kHz.
const DECIMATE: usize = 6;
const FFT: usize = 8192;
const HALF: usize = FFT / 2;
/// The mic is shifted by this much here so that negative lags are seen (150 ms).
/// They are common on Windows: sound that leaks inside the PC gets to the mic input
/// before the copy of the playback gets here.
const EARLY: usize = 1200;

pub struct DelayEstimator {
    lowpass: Vec<f32>,
    hist: [Vec<f32>; 2],
    far: Vec<f32>,
    near: Vec<f32>,
    fresh: usize,
    fwd: Arc<dyn RealToComplex<f32>>,
    inv: Arc<dyn ComplexToReal<f32>>,
    cross: Vec<C32>,
    power: Vec<f32>,
    candidate: Option<isize>,
    lag: Option<isize>,
}

impl DelayEstimator {
    pub fn new() -> Self {
        let mut planner = RealFftPlanner::new();
        // Hann-windowed sinc, 3.6 kHz cutoff.
        let n = 73;
        let fc = 3600.0 / 48_000.0;
        let mut lowpass: Vec<f32> = (0..n)
            .map(|i| {
                let t = i as f32 - (n - 1) as f32 / 2.0;
                let pi = std::f32::consts::PI;
                let sinc = if t == 0.0 { 2.0 * fc } else { (2.0 * pi * fc * t).sin() / (pi * t) };
                sinc * (0.5 - 0.5 * (2.0 * pi * i as f32 / (n - 1) as f32).cos())
            })
            .collect();
        let sum: f32 = lowpass.iter().sum();
        lowpass.iter_mut().for_each(|v| *v /= sum);
        Self {
            hist: [vec![0.0; n - 1], vec![0.0; n - 1]],
            lowpass,
            far: vec![0.0; FFT],
            near: vec![0.0; FFT],
            fresh: 0,
            fwd: planner.plan_fft_forward(FFT),
            inv: planner.plan_fft_inverse(FFT),
            cross: vec![C32::default(); HALF + 1],
            power: vec![0.0; HALF + 1],
            candidate: None,
            lag: None,
        }
    }

    pub fn lag(&self) -> Option<isize> {
        self.lag
    }

    /// Returns the lag in 48 kHz samples each time a new, repeated measurement exists.
    pub fn push(&mut self, mic: &[f32], playback: [&[f32]; 2]) -> Option<isize> {
        let mono: Vec<f32> = playback[0].iter().zip(playback[1]).map(|(l, r)| 0.5 * (l + r)).collect();
        let far = decimate(&self.lowpass, &mut self.hist[0], &mono);
        let near = decimate(&self.lowpass, &mut self.hist[1], mic);
        shift_in(&mut self.far, &far);
        shift_in(&mut self.near, &near);
        self.fresh += far.len();
        if self.fresh < HALF {
            return None;
        }
        self.fresh = 0;

        let energy = self.far[HALF..].iter().map(|v| v * v).sum::<f32>() / HALF as f32;
        if energy < 1e-7 {
            return None;
        }
        let mut far = self.far.clone();
        let mut near = vec![0.0; FFT];
        near[HALF..].copy_from_slice(&self.near[HALF - EARLY..FFT - EARLY]);
        let mut xf = self.fwd.make_output_vec();
        let mut nf = self.fwd.make_output_vec();
        self.fwd.process(&mut far, &mut xf).unwrap();
        self.fwd.process(&mut near, &mut nf).unwrap();
        for k in 0..=HALF {
            self.cross[k] = self.cross[k] * 0.8 + nf[k] * xf[k].conj() * 0.2;
            self.power[k] = self.power[k] * 0.8 + xf[k].norm_sqr() * 0.2;
        }
        let floor = self.power.iter().sum::<f32>() / (HALF + 1) as f32 * 1e-2 + 1e-9;
        let mut h: Vec<C32> = self.cross.iter().zip(&self.power).map(|(c, p)| c / (p + floor)).collect();
        h[0] = C32::default();
        h[HALF] = C32::default();
        let mut time = vec![0.0; FFT];
        self.inv.process(&mut h, &mut time).unwrap();

        let time = &time[..HALF];
        let (peak, value) =
            time.iter().enumerate().map(|(i, v)| (i, v.abs())).max_by(|a, b| a.1.total_cmp(&b.1)).unwrap();
        let rms = (time.iter().map(|v| v * v).sum::<f32>() / HALF as f32).sqrt();
        if value < 7.0 * rms {
            self.candidate = None;
            return None;
        }
        let lag = (peak as isize - EARLY as isize) * DECIMATE as isize;
        let agrees = self.candidate.is_some_and(|c| (c - lag).abs() <= 96);
        self.candidate = Some(lag);
        if agrees {
            self.lag = Some(lag);
            return Some(lag);
        }
        None
    }
}

fn decimate(taps: &[f32], hist: &mut Vec<f32>, x: &[f32]) -> Vec<f32> {
    hist.extend_from_slice(x);
    let out =
        (0..x.len() / DECIMATE).map(|i| hist[i * DECIMATE..].iter().zip(taps).map(|(a, b)| a * b).sum()).collect();
    hist.drain(..x.len());
    out
}

fn shift_in(buf: &mut [f32], new: &[f32]) {
    let n = buf.len();
    buf.copy_within(new.len().., 0);
    buf[n - new.len()..].copy_from_slice(new);
}
