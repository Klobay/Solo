//! The voice styles: tone correction, steady loudness and peak control.

use std::f32::consts::PI;

use crate::BLOCK;

const FS: f32 = 48_000.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum VoiceStyle {
    Natural,
    #[default]
    Clear,
    Studio,
}

/// Octave bands whose balance is compared with a well-recorded voice.
const BANDS: [f32; 8] = [125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 12500.0];
/// Long-term speech spectrum with some presence, in dB relative to 500 Hz.
const TARGET: [f32; 8] = [-4.0, -1.5, 0.0, -7.0, -11.0, -13.0, -18.0, -23.0];
const SPEECH_LEVEL_DB: f32 = -20.0;
const LOOKAHEAD: usize = 72;
const CEILING: f32 = 0.89;

pub struct Voice {
    style: VoiceStyle,
    highpass: Biquad,
    meters: [Biquad; BANDS.len()],
    band_db: [f32; BANDS.len()],
    tone_db: [f32; BANDS.len()],
    tone: [Biquad; BANDS.len()],
    heard: f32,
    floor_db: f32,
    env: f32,
    ess_split: Biquad,
    ess_env: f32,
    /// Speech level before the compressor, and after it.
    talk_db: f32,
    level_db: f32,
    gain_db: f32,
    gain: f32,
    limiter: Limiter,
}

impl Default for Voice {
    fn default() -> Self {
        Self::new()
    }
}

impl Voice {
    pub fn new() -> Self {
        Self {
            style: VoiceStyle::default(),
            highpass: Biquad::highpass(75.0, 0.707),
            meters: BANDS.map(|f| Biquad::bandpass(f, 1.41)),
            band_db: TARGET.map(|t| t - 25.0),
            tone_db: [0.0; BANDS.len()],
            tone: BANDS.map(|f| Biquad::peak(f, 1.0, 0.0)),
            heard: 0.0,
            floor_db: -70.0,
            env: 0.0,
            ess_split: Biquad::bandpass(6500.0, 1.0),
            ess_env: 0.0,
            talk_db: SPEECH_LEVEL_DB - 10.0,
            level_db: SPEECH_LEVEL_DB - 10.0,
            gain_db: 0.0,
            gain: 1.0,
            limiter: Limiter::new(),
        }
    }

    pub fn set_style(&mut self, style: VoiceStyle) {
        self.style = style;
    }

    /// Delay added by this stage, in samples.
    pub const fn delay() -> usize {
        LOOKAHEAD
    }

    pub fn process(&mut self, x: &mut [f32]) {
        self.highpass.run(x);
        let in_db = crate::power_db(x);
        // The background level follows quiet moments quickly and loud ones slowly.
        let k = if in_db < self.floor_db { 0.2 } else { 0.0005 };
        self.floor_db += k * (in_db - self.floor_db);
        let speech = in_db > (self.floor_db + 12.0).max(-68.0);

        self.correct_tone(x, speech);
        if speech {
            follow(&mut self.talk_db, crate::power_db(x), self.heard);
        }
        if self.style != VoiceStyle::Natural {
            self.compress(x);
        }
        if self.style == VoiceStyle::Studio {
            self.soften_s(x);
        }
        self.steady(x, speech);
        self.limiter.run(x);
    }

    fn correct_tone(&mut self, x: &mut [f32], speech: bool) {
        let limit = match self.style {
            VoiceStyle::Natural => 0.0,
            VoiceStyle::Clear => 3.5,
            VoiceStyle::Studio => 7.0,
        };
        let mut copy = [0.0; BLOCK];
        for (i, meter) in self.meters.iter_mut().enumerate() {
            copy.copy_from_slice(x);
            meter.run(&mut copy);
            if speech {
                self.band_db[i] += 0.01 * (crate::power_db(&copy) - self.band_db[i]);
            }
        }
        if speech {
            self.heard = (self.heard + 0.01).min(4.0);
        }
        // Compare the shape only, so loudness does not matter.
        let trust = (self.heard / 2.0).min(1.0);
        let offset = (0..5).map(|i| self.band_db[i] - TARGET[i]).sum::<f32>() / 5.0;
        for i in 0..BANDS.len() {
            let missing = TARGET[i] + offset - self.band_db[i];
            // A band this empty was never recorded. Boosting it would only add hiss.
            let missing = if missing > 24.0 { 0.0 } else { missing };
            let want = (0.6 * missing).clamp(-limit, limit) * trust;
            let step = (want - self.tone_db[i]).clamp(-0.05, 0.05);
            if step.abs() > 1e-3 {
                self.tone_db[i] += step;
                self.tone[i].retune(Biquad::peak(BANDS[i], 1.0, self.tone_db[i]));
            }
            if self.tone_db[i].abs() > 1e-3 {
                self.tone[i].run(x);
            }
        }
    }

    /// Soft-knee compressor working around the talker's own level.
    fn compress(&mut self, x: &mut [f32]) {
        let (ratio, below) = if self.style == VoiceStyle::Studio { (3.0, 4.0) } else { (2.0, 2.0) };
        let threshold = self.talk_db - below;
        let (attack, release) = (coef(0.005), coef(0.12));
        for v in x {
            let p = *v * *v;
            let k = if p > self.env { attack } else { release };
            self.env += k * (p - self.env);
            let over = 10.0 * (self.env + 1e-10).log10() - threshold;
            let over = if over > 3.0 { over } else { (over + 3.0).max(0.0).powi(2) / 12.0 };
            *v *= db(-over * (1.0 - 1.0 / ratio));
        }
    }

    /// De-esser: ducks 5 to 8 kHz when it stands out.
    fn soften_s(&mut self, x: &mut [f32]) {
        let (attack, release) = (coef(0.001), coef(0.06));
        for v in x {
            let s = self.ess_split.tick(*v);
            let p = s * s;
            let k = if p > self.ess_env { attack } else { release };
            self.ess_env += k * (p - self.ess_env);
            let over = 10.0 * (self.ess_env + 1e-10).log10() - (self.talk_db - 10.0);
            if over > 0.0 {
                *v -= s * (1.0 - db(-0.7 * over));
            }
        }
    }

    /// Slowly brings speech to the same loudness, whoever talks and however close.
    fn steady(&mut self, x: &mut [f32], speech: bool) {
        if speech {
            follow(&mut self.level_db, crate::power_db(x), self.heard);
        }
        let want = match self.style {
            VoiceStyle::Natural => 0.0,
            _ => (SPEECH_LEVEL_DB - self.level_db).clamp(-15.0, 32.0),
        };
        self.gain_db += 0.02 * (want - self.gain_db);
        let target = db(self.gain_db);
        let step = (target - self.gain) / x.len() as f32;
        for v in x {
            self.gain += step;
            *v *= self.gain;
        }
    }
}

/// Tracks the level of speech. Learns fast at first and ignores the soft ends of words.
fn follow(level: &mut f32, now: f32, heard: f32) {
    if now > *level - 15.0 || heard < 0.5 {
        let k = if heard < 1.0 { 0.04 } else { 0.008 };
        *level += k * (now - *level);
    }
}

fn db(v: f32) -> f32 {
    10f32.powf(v / 20.0)
}

fn coef(seconds: f32) -> f32 {
    1.0 - (-1.0 / (seconds * FS)).exp()
}

struct Limiter {
    line: [f32; LOOKAHEAD],
    pos: usize,
    gain: f32,
    hold: usize,
    goal: f32,
}

impl Limiter {
    fn new() -> Self {
        Self { line: [0.0; LOOKAHEAD], pos: 0, gain: 1.0, hold: 0, goal: 1.0 }
    }

    fn run(&mut self, x: &mut [f32]) {
        let attack = coef(LOOKAHEAD as f32 / FS / 5.0);
        let release = coef(0.08);
        for v in x {
            let need = (CEILING / v.abs().max(1e-9)).min(1.0);
            if need <= self.goal {
                self.goal = need;
                self.hold = LOOKAHEAD;
            } else if self.hold > 0 {
                self.hold -= 1;
            } else {
                self.goal = 1.0;
            }
            let k = if self.goal < self.gain { attack } else { release };
            self.gain += k * (self.goal - self.gain);
            let out = std::mem::replace(&mut self.line[self.pos], *v);
            self.pos = (self.pos + 1) % LOOKAHEAD;
            *v = (out * self.gain).clamp(-0.98, 0.98);
        }
    }
}

#[derive(Clone, Copy)]
struct Biquad {
    b: [f32; 3],
    a: [f32; 2],
    z: [f32; 2],
}

impl Biquad {
    fn new(b: [f32; 3], a: [f32; 3]) -> Self {
        Self { b: b.map(|v| v / a[0]), a: [a[1] / a[0], a[2] / a[0]], z: [0.0; 2] }
    }

    fn angle(f: f32, q: f32) -> (f32, f32) {
        let w = 2.0 * PI * f / FS;
        (w.cos(), w.sin() / (2.0 * q))
    }

    fn highpass(f: f32, q: f32) -> Self {
        let (c, a) = Self::angle(f, q);
        Self::new([(1.0 + c) / 2.0, -1.0 - c, (1.0 + c) / 2.0], [1.0 + a, -2.0 * c, 1.0 - a])
    }

    fn bandpass(f: f32, q: f32) -> Self {
        let (c, a) = Self::angle(f, q);
        Self::new([a, 0.0, -a], [1.0 + a, -2.0 * c, 1.0 - a])
    }

    fn peak(f: f32, q: f32, gain_db: f32) -> Self {
        let (c, a) = Self::angle(f, q);
        let g = 10f32.powf(gain_db / 40.0);
        Self::new([1.0 + a * g, -2.0 * c, 1.0 - a * g], [1.0 + a / g, -2.0 * c, 1.0 - a / g])
    }

    /// Takes new coefficients but keeps the running state, to avoid clicks.
    fn retune(&mut self, to: Self) {
        self.b = to.b;
        self.a = to.a;
    }

    fn tick(&mut self, x: f32) -> f32 {
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        y
    }

    fn run(&mut self, x: &mut [f32]) {
        for v in x {
            *v = self.tick(*v);
        }
    }
}
