use std::collections::VecDeque;

/// Passes audio between two devices whose clocks differ slightly.
///
/// The reader asks for blocks. The lowest fill level of each second is steered
/// toward a small reserve by reading up to 0.3 % faster or slower. While the
/// level is close enough, samples pass through unchanged. Where sound is missing or
/// skipped, the edges are smoothed so that no click is heard.
pub struct DriftRing {
    channels: usize,
    buf: VecDeque<f32>,
    /// Position between the first two frames, 0..1.
    frac: f64,
    ratio: f64,
    reserve: usize,
    max_reserve: usize,
    slack: f64,
    primed: bool,
    lowest: usize,
    counted: usize,
    /// The next samples do not follow on from the last ones.
    jumped: bool,
    /// The same, but after the block being read now.
    skipped: bool,
    last: Vec<f32>,
    /// What is left of the step at the last jump, per channel.
    step: Vec<f32>,
    pub underruns: u32,
}

const WINDOW: usize = 48_000;
/// More than this above the reserve is dropped at once (50 ms).
const TOO_LATE: usize = 2400;
/// Steps fade by this much per frame, down to a tenth in 2 ms.
const SMOOTH: f32 = 0.976;

impl DriftRing {
    /// `reserve` is how many frames should be left after a read.
    pub fn new(channels: usize, reserve: usize) -> Self {
        Self {
            channels,
            buf: VecDeque::with_capacity(48_000 * channels),
            frac: 0.0,
            ratio: 1.0,
            reserve,
            max_reserve: reserve,
            slack: 240.0,
            primed: false,
            lowest: usize::MAX,
            counted: 0,
            jumped: false,
            skipped: false,
            last: vec![0.0; channels],
            step: vec![0.0; channels],
            underruns: 0,
        }
    }

    /// Lets the reserve grow up to `max` frames each time the reader runs dry.
    pub fn growing(mut self, max: usize) -> Self {
        self.max_reserve = max;
        self
    }

    /// How far the fill level may be from the reserve before it is steered (5 ms
    /// if not set). Steering shifts the sound in time, which some readers dislike.
    pub fn slack(mut self, frames: usize) -> Self {
        self.slack = frames as f64;
        self
    }

    pub fn frames(&self) -> usize {
        self.buf.len() / self.channels
    }

    pub fn clear(&mut self) {
        self.buf.clear();
        self.primed = false;
        self.frac = 0.0;
        self.ratio = 1.0;
        self.lowest = usize::MAX;
        self.counted = 0;
    }

    pub fn push(&mut self, samples: &[f32]) {
        self.buf.extend(samples);
        // The reader stopped: keep only the newest second.
        let max = 48_000 * self.channels;
        if self.buf.len() > max {
            let extra = self.buf.len() - max;
            self.buf.drain(..extra - extra % self.channels);
            self.jumped = true;
        }
    }

    /// Fills `out`, or writes silence and returns `false` when there is too little.
    pub fn pull(&mut self, out: &mut [f32]) -> bool {
        let enough = self.take(out);
        self.jumped |= !enough;
        for frame in out.chunks_exact_mut(self.channels) {
            for (ch, v) in frame.iter_mut().enumerate() {
                if self.jumped {
                    self.step[ch] = self.last[ch] - *v;
                }
                if self.step[ch] != 0.0 {
                    *v += self.step[ch];
                    self.step[ch] *= SMOOTH;
                    if self.step[ch].abs() < 1e-5 {
                        self.step[ch] = 0.0;
                    }
                }
                self.last[ch] = *v;
            }
            self.jumped = false;
        }
        // Sound comes back after silence with a step of its own.
        self.jumped = !enough | std::mem::take(&mut self.skipped);
        enough
    }

    fn take(&mut self, out: &mut [f32]) -> bool {
        let n = out.len() / self.channels;
        let exact = self.ratio == 1.0 && self.frac == 0.0;
        // Interpolating looks up to three frames ahead.
        let need = if exact { n } else { (self.frac + n as f64 * self.ratio).ceil() as usize + 3 };
        let start = if self.primed { 0 } else { self.reserve };
        if self.frames() < need + start {
            if self.primed {
                self.underruns += 1;
                self.reserve = (self.reserve + 240).min(self.max_reserve);
                self.primed = false;
                self.lowest = usize::MAX;
                self.counted = 0;
            }
            out.fill(0.0);
            return false;
        }
        if !self.primed {
            self.primed = true;
            let extra = self.frames() - need - start;
            self.buf.drain(..extra * self.channels);
        }

        if exact {
            for (o, v) in out.iter_mut().zip(self.buf.drain(..n * self.channels)) {
                *o = v;
            }
        } else {
            let mut pos = self.frac;
            for frame in out.chunks_exact_mut(self.channels) {
                let (i, t) = (pos as usize, pos.fract() as f32);
                for (ch, o) in frame.iter_mut().enumerate() {
                    let at = |k: usize| self.buf[(i + k) * self.channels + ch];
                    *o = cubic(at(0), at(1), at(2), at(3), t);
                }
                pos += self.ratio;
            }
            self.buf.drain(..pos as usize * self.channels);
            self.frac = pos.fract();
        }

        self.lowest = self.lowest.min(self.frames());
        self.counted += n;
        if self.counted >= WINDOW {
            self.steer();
        }
        true
    }

    fn steer(&mut self) {
        if self.lowest > self.reserve + self.slack as usize + TOO_LATE {
            let extra = self.lowest - self.reserve;
            self.buf.drain(..extra * self.channels);
            self.skipped = true;
            self.ratio = 1.0;
        } else {
            let off = self.lowest as f64 - self.reserve as f64;
            let off = off - off.clamp(-self.slack, self.slack);
            self.ratio = 1.0 + (off * 4e-6).clamp(-3e-3, 3e-3);
        }
        self.lowest = usize::MAX;
        self.counted = 0;
    }
}

/// Catmull-Rom between `b` and `c`.
fn cubic(a: f32, b: f32, c: f32, d: f32, t: f32) -> f32 {
    let (p, q, r) = (0.5 * (c - a), a - 2.5 * b + 2.0 * c - 0.5 * d, 0.5 * (d - a) + 1.5 * (b - c));
    ((r * t + q) * t + p) * t + b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passes_samples_unchanged_when_clocks_agree() {
        let mut ring = DriftRing::new(2, 480);
        let mut out = [0.0; 960];
        let mut sent = 0;
        let mut got = Vec::new();
        for _ in 0..500 {
            let block: Vec<f32> = (0..960)
                .map(|_| {
                    sent += 1;
                    sent as f32
                })
                .collect();
            ring.push(&block);
            if ring.pull(&mut out) {
                got.extend_from_slice(&out);
            }
        }
        // The start is eased in.
        assert!(got.iter().enumerate().skip(2400).all(|(i, v)| *v == (i + 1) as f32));
        assert_eq!(ring.underruns, 0);
    }

    #[test]
    fn follows_a_clock_that_runs_off() {
        for ppm in [-300.0, 300.0] {
            let mut ring = DriftRing::new(1, 480);
            let (mut due, mut worst) = (0.0, 0);
            let mut out = [0.0; 480];
            // Ten minutes.
            for i in 0..60_000 {
                due += 480.0 * (1.0 + ppm * 1e-6);
                let n = due as usize;
                due -= n as f64;
                ring.push(&vec![1.0; n]);
                ring.pull(&mut out);
                if i > 1000 {
                    worst = worst.max(ring.frames());
                    assert!(out.iter().all(|v| (*v - 1.0).abs() < 1e-3));
                }
            }
            assert_eq!(ring.underruns, 0, "{ppm} ppm");
            assert!(worst < 2400, "{ppm} ppm: {worst} frames behind");
        }
    }

    #[test]
    fn gaps_and_skips_do_not_click() {
        let mut ring = DriftRing::new(1, 240);
        let mut out = [0.0; 480];
        let (mut t, mut last, mut steepest) = (0, 0.0f32, 0.0f32);
        for i in 0..2000 {
            // The device stalls now and then, and later sends too much at once.
            let n = if i % 97 < 2 { 0 } else { 480 } + if i == 1000 { 9600 } else { 0 };
            let tone: Vec<f32> = (t..t + n).map(|k| (k as f32 * 0.02).sin()).collect();
            t += n;
            ring.push(&tone);
            ring.pull(&mut out);
            for v in out {
                steepest = steepest.max((v - last).abs());
                last = v;
            }
        }
        assert!(ring.underruns > 5);
        assert!(steepest < 0.06, "steps by {steepest}");
    }

    #[test]
    fn recovers_from_a_stall() {
        let mut ring = DriftRing::new(1, 480);
        let mut out = [0.0; 480];
        ring.push(&[1.0; 2000]);
        assert!(ring.pull(&mut out));
        while ring.pull(&mut out) {}
        assert_eq!(ring.underruns, 1);
        ring.push(&[1.0; 480]);
        assert!(!ring.pull(&mut out), "waits for its reserve again");
        ring.push(&[1.0; 480]);
        assert!(ring.pull(&mut out));
    }
}
