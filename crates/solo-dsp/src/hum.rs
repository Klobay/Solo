//! Removes steady electric tones: mains hum and buzz, USB whine, coil whine.
//!
//! Such tones sit at one frequency for as long as the mic is on, also while the
//! user is silent. A voice never does. Each tone found gets a very narrow notch,
//! which adds no delay.
//!
//! The noise network copes with faint tones by itself, and many notches wear the
//! voice down. So only tones that are loud next to the voice are taken out here.

use std::sync::Arc;

use realfft::{RealFftPlanner, RealToComplex};

use crate::biquad::Biquad;

const FFT: usize = 16_384;
const HOP: usize = FFT / 2;
const HZ: f32 = 48_000.0 / FFT as f32;
/// Tones are searched from 40 Hz to 16 kHz.
const FIRST: usize = 14;
const LAST: usize = 5461;
/// A tone must be there in each spectrum of this many hops (2.4 s).
const HOPS: usize = 14;
/// Neighbours on each side that tell how loud the background is.
const AROUND: usize = 12;
/// How far a tone stands out from its neighbours, as a power ratio.
const STANDS_OUT: f32 = 16.0;
/// Tones further below the voice than this are left to the noise network.
const FAINT_DB: f32 = 22.0;
const MAX_NOTCHES: usize = 40;
const DEPTH_DB: f32 = -36.0;

struct Notch {
    hz: f32,
    /// Searches in a row that found it, falling once it is gone.
    seen: i32,
    depth_db: f32,
    filter: Biquad,
}

pub struct HumFilter {
    fft: Arc<dyn RealToComplex<f32>>,
    window: Vec<f32>,
    recent: Vec<f32>,
    fresh: usize,
    history: Vec<Vec<f32>>,
    next: usize,
    filled: usize,
    notches: Vec<Notch>,
    /// Loudest the mic has been lately, in dB.
    loud_db: f32,
}

impl HumFilter {
    pub fn new() -> Self {
        let window = (0..FFT).map(|i| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / FFT as f32).cos()).collect();
        Self {
            fft: RealFftPlanner::new().plan_fft_forward(FFT),
            window,
            recent: vec![0.0; FFT],
            fresh: 0,
            history: vec![vec![0.0; LAST + AROUND + 1]; HOPS],
            next: 0,
            filled: 0,
            notches: Vec::new(),
            loud_db: -60.0,
        }
    }

    pub fn process(&mut self, x: &mut [f32]) {
        let n = x.len();
        let now = crate::power_db(x);
        self.loud_db += if now > self.loud_db { 0.1 } else { 0.0005 } * (now - self.loud_db);
        self.recent.copy_within(n.., 0);
        self.recent[FFT - n..].copy_from_slice(x);
        self.fresh += n;
        if self.fresh >= HOP {
            self.fresh = 0;
            self.search();
        }
        for notch in &mut self.notches {
            let goal = if notch.seen >= 2 { DEPTH_DB } else { 0.0 };
            let step = (goal - notch.depth_db).clamp(-0.5, 0.5);
            if step != 0.0 {
                notch.depth_db += step;
                notch.tune();
            }
            notch.filter.run(x);
        }
        self.notches.retain(|n| n.seen > 0 || n.depth_db < 0.0);
    }

    fn search(&mut self) {
        let mut t: Vec<f32> = self.recent.iter().zip(&self.window).map(|(a, w)| a * w).collect();
        let mut spec = self.fft.make_output_vec();
        self.fft.process(&mut t, &mut spec).unwrap();
        // Digital silence says nothing about the tones.
        if spec[FIRST..LAST].iter().map(|c| c.norm_sqr()).sum::<f32>() < 1e-6 {
            return;
        }
        for (p, c) in self.history[self.next].iter_mut().zip(&spec) {
            *p = c.norm_sqr();
        }
        self.next = (self.next + 1) % HOPS;
        self.filled = (self.filled + 1).min(HOPS);
        if self.filled < HOPS {
            return;
        }
        let least: Vec<f32> =
            (0..self.history[0].len()).map(|k| self.history.iter().map(|h| h[k]).fold(f32::MAX, f32::min)).collect();

        self.notches.iter_mut().for_each(|n| n.seen = (n.seen - 1).min(8));
        // Power of a tone in the spectrum: its mean square times half the window's area squared.
        let faint = 10f32.powf((self.loud_db - FAINT_DB) / 10.0) * (FFT as f32 / 2.0).powi(2) / 2.0;
        let mut near = [0.0; 2 * AROUND + 1];
        for k in FIRST..LAST {
            if least[k] < least[k - 1] || least[k] < least[k + 1] {
                continue;
            }
            near.copy_from_slice(&least[k - AROUND..=k + AROUND]);
            near.sort_by(f32::total_cmp);
            if least[k] < faint.max(STANDS_OUT * near[AROUND]) {
                continue;
            }
            let [a, b, c] = [k - 1, k, k + 1].map(|k| (least[k] + 1e-20).ln());
            let hz = (k as f32 + 0.5 * (a - c) / (a - 2.0 * b + c).min(-1e-6)) * HZ;
            if let Some(n) = self.notches.iter_mut().find(|n| (n.hz - hz).abs() < 1.5 * HZ) {
                n.seen += 2;
                n.hz += 0.3 * (hz - n.hz);
                n.tune();
            } else if self.notches.len() < MAX_NOTCHES {
                self.notches.push(Notch::new(hz));
            }
        }
    }
}

impl Notch {
    fn new(hz: f32) -> Self {
        Self { hz, seen: 1, depth_db: 0.0, filter: Biquad::peak(hz, 10.0, 0.0) }
    }

    fn tune(&mut self) {
        // About 4 Hz wide at the bottom of the range and 0.3 % higher up.
        let width = (0.003 * self.hz).max(4.0);
        // A cut in `Biquad::peak` widens with its depth, so take that back here.
        let q = self.hz / width * 10f32.powf(-self.depth_db / 40.0);
        self.filter.retune(Biquad::peak(self.hz, q, self.depth_db));
    }
}
