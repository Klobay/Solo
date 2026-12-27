//! The voice styles: tone, density, air and steady loudness.
//!
//! Every style comes out equally loud, so choosing one changes the sound and not
//! the volume.

use crate::{biquad::Biquad, BLOCK};

const FS: f32 = 48_000.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum VoiceStyle {
    Natural,
    #[default]
    Clear,
    Studio,
}

/// Octave bands whose balance is compared with the style's own. A well-recorded
/// voice measures about -3, 0.5, 0, -3.5, -6, -8, -12 and -16 dB in them.
const BANDS: [f32; 8] = [125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 12500.0];

/// What makes up a style.
struct Recipe {
    /// Long-term balance of the voice in dB. Only the shape counts.
    target: [f32; BANDS.len()],
    /// How far the tone is moved toward the target, and the most it may move.
    follow: f32,
    limit_db: f32,
    /// Compressor: ratio, and how far under the talker's level it starts.
    ratio: f32,
    below_db: f32,
    /// How strongly sharp S sounds are held back, 0 to 1.
    deess: f32,
    /// Adds the top end that cheap mics do not record.
    air: bool,
    /// Tape-like rounding of peaks, 0 for none.
    drive: f32,
}

const NATURAL: Recipe = Recipe {
    target: [0.0; 8],
    follow: 0.0,
    limit_db: 0.0,
    ratio: 1.0,
    below_db: 0.0,
    deess: 0.0,
    air: false,
    drive: 0.0,
};
/// Leaner low end and forward consonants, for being understood.
const CLEAR: Recipe = Recipe {
    target: [-7.0, -3.5, -1.5, -3.5, -4.5, -5.5, -10.5, -16.0],
    follow: 0.8,
    limit_db: 7.0,
    ratio: 2.0,
    below_db: 4.0,
    deess: 0.5,
    air: false,
    drive: 0.0,
};
/// Close and full with an open top, like a large studio mic.
const STUDIO: Recipe = Recipe {
    target: [0.0, 1.0, -1.0, -4.0, -5.5, -6.0, -9.5, -13.0],
    follow: 0.85,
    limit_db: 12.0,
    ratio: 3.5,
    below_db: 7.0,
    deess: 0.8,
    air: true,
    drive: 1.6,
};

/// Loudness of speech after this stage.
const SPEECH_LEVEL_DB: f32 = -17.0;
const MOST_GAIN_DB: f32 = 36.0;
const LOOKAHEAD: usize = 72;
const CEILING: f32 = 0.89;

pub struct Voice {
    style: VoiceStyle,
    highpass: Biquad,
    recorded: BandMeter,
    corrected: BandMeter,
    tone_db: [f32; BANDS.len()],
    tone: [Biquad; BANDS.len()],
    heard: f32,
    floor_db: f32,
    env: f32,
    ess_split: Biquad,
    ess_env: f32,
    air: Air,
    drive: f32,
    /// Speech level before the compressor.
    talk_db: f32,
    /// Hears loudness like people do.
    ear: [Biquad; 2],
    /// Loudness after the compressor.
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
            highpass: Biquad::highpass(70.0, 0.707),
            recorded: BandMeter::new(),
            corrected: BandMeter::new(),
            tone_db: [0.0; BANDS.len()],
            tone: BANDS.map(|f| Biquad::peak(f, 1.0, 0.0)),
            heard: 0.0,
            floor_db: -70.0,
            env: 0.0,
            ess_split: Biquad::bandpass(6500.0, 1.0),
            ess_env: 0.0,
            air: Air::new(),
            drive: 0.0,
            talk_db: SPEECH_LEVEL_DB - 10.0,
            ear: [Biquad::highpass(60.0, 0.5), Biquad::high_shelf(1500.0, 0.707, 4.0)],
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

    /// `own` tells that `x` can be the user's voice and not something left over.
    pub fn process(&mut self, x: &mut [f32], own: bool) {
        let recipe = match self.style {
            VoiceStyle::Natural => &NATURAL,
            VoiceStyle::Clear => &CLEAR,
            VoiceStyle::Studio => &STUDIO,
        };
        self.highpass.run(x);
        let in_db = crate::power_db(x);
        // The background level follows quiet moments quickly and loud ones slowly.
        let k = if in_db < self.floor_db { 0.2 } else { 0.0005 };
        self.floor_db += k * (in_db - self.floor_db);
        let speech = own && in_db > (self.floor_db + 12.0).max(-68.0);

        let offset = self.correct_tone(x, speech, recipe);
        if speech {
            follow(&mut self.talk_db, crate::power_db(x), self.heard);
        }
        self.compress(x, recipe);
        self.soften_s(x, recipe);
        // Compared with the band as recorded: what is missing there is made anew.
        let last = BANDS.len() - 1;
        let goal_db = recipe.target[last] + offset;
        let missing = if recipe.air { goal_db - self.recorded.db[last] } else { 0.0 };
        self.air.run(x, speech, goal_db, missing);
        self.steady(x, speech);
        self.round(x, recipe.drive);
        self.limiter.run(x);
    }

    /// Returns how loud the voice is compared with the target.
    fn correct_tone(&mut self, x: &mut [f32], speech: bool, recipe: &Recipe) -> f32 {
        if speech {
            self.heard = (self.heard + 0.01).min(4.0);
        }
        self.recorded.listen(x, speech, self.heard);
        for (filter, db) in self.tone.iter_mut().zip(&self.tone_db) {
            if db.abs() > 1e-3 {
                filter.run(x);
            }
        }
        self.corrected.listen(x, speech, self.heard);

        let trust = (self.heard / 2.0).min(1.0);
        let offset = (0..5).map(|i| self.recorded.db[i] - recipe.target[i]).sum::<f32>() / 5.0;
        if !speech {
            return offset;
        }
        for i in 0..BANDS.len() {
            let missing = recipe.target[i] + offset - self.recorded.db[i];
            // A band this empty was never recorded. Boosting it would only add hiss.
            let missing = if missing > 26.0 { 0.0 } else { missing };
            let change = (recipe.follow * missing).clamp(-recipe.limit_db, recipe.limit_db) * trust;
            // The filters overlap, so steer by the result and not by the setting.
            // The last term keeps neighbours from working against each other.
            let error = self.recorded.db[i] + change - self.corrected.db[i] - 0.1 * self.tone_db[i];
            let most = recipe.limit_db + 3.0;
            let next = (self.tone_db[i] + (0.01 * error).clamp(-0.12, 0.12)).clamp(-most, most);
            self.tone_db[i] = next;
            self.tone[i].retune(Biquad::peak(BANDS[i], 1.0, next));
        }
        offset
    }

    /// Soft-knee compressor working around the talker's own level.
    fn compress(&mut self, x: &mut [f32], recipe: &Recipe) {
        let threshold = self.talk_db - recipe.below_db;
        let (attack, release) = (coef(0.005), coef(0.1));
        for v in x {
            let p = *v * *v;
            let k = if p > self.env { attack } else { release };
            self.env += k * (p - self.env);
            let over = 10.0 * (self.env + 1e-10).log10() - threshold;
            let over = if over > 3.0 { over } else { (over + 3.0).max(0.0).powi(2) / 12.0 };
            *v *= db(-over * (1.0 - 1.0 / recipe.ratio));
        }
    }

    /// De-esser: ducks 5 to 8 kHz when it stands out.
    fn soften_s(&mut self, x: &mut [f32], recipe: &Recipe) {
        let (attack, release) = (coef(0.001), coef(0.06));
        for v in x {
            let s = self.ess_split.tick(*v);
            let p = s * s;
            let k = if p > self.ess_env { attack } else { release };
            self.ess_env += k * (p - self.ess_env);
            let over = 10.0 * (self.ess_env + 1e-10).log10() - (self.talk_db - 9.0);
            if over > 0.0 {
                *v -= s * (1.0 - db(-recipe.deess * over));
            }
        }
    }

    /// Slowly brings speech to the same loudness, whoever talks and however close.
    fn steady(&mut self, x: &mut [f32], speech: bool) {
        let mut heard = [0.0; BLOCK];
        heard.copy_from_slice(x);
        self.ear.iter_mut().for_each(|f| f.run(&mut heard));
        // Silence holds the gain where it is, so the background never swells up.
        if speech {
            // Loud syllables make up the loudness, so average power and not decibels.
            let now = crate::power_db(&heard);
            if now > self.level_db - 15.0 || self.heard < 0.5 {
                let k = learn(self.heard, 0.006);
                let power = |db: f32| 10f32.powf(db / 10.0);
                let mean = power(self.level_db) + k * (power(now) - power(self.level_db));
                self.level_db = 10.0 * (mean + 1e-10).log10();
            }
            let want = (SPEECH_LEVEL_DB - self.level_db).clamp(-15.0, MOST_GAIN_DB);
            // Music that is still being learned looks like a voice for a moment, so
            // trust the level only after a while.
            let want = want * (self.heard / 1.5).min(1.0);
            self.gain_db += 0.05 * (want - self.gain_db);
        }
        let target = db(self.gain_db);
        let step = (target - self.gain) / x.len() as f32;
        for v in x {
            self.gain += step;
            *v *= self.gain;
        }
    }

    /// Rounds peaks softly, which adds a little warmth.
    fn round(&mut self, x: &mut [f32], drive: f32) {
        for v in x {
            self.drive += 0.0005 * (drive - self.drive);
            if self.drive > 0.01 {
                *v = (self.drive * *v).tanh() / self.drive;
            }
        }
    }
}

/// Long-term level of speech in each band.
struct BandMeter {
    filters: [Biquad; BANDS.len()],
    db: [f32; BANDS.len()],
}

impl BandMeter {
    fn new() -> Self {
        Self { filters: BANDS.map(|f| Biquad::bandpass(f, 1.41)), db: STUDIO.target.map(|t| t - 25.0) }
    }

    fn listen(&mut self, x: &[f32], speech: bool, heard: f32) {
        let k = learn(heard, 0.01);
        let mut band = [0.0; BLOCK];
        for (filter, db) in self.filters.iter_mut().zip(&mut self.db) {
            band.copy_from_slice(x);
            filter.run(&mut band);
            if speech {
                *db += k * (crate::power_db(&band) - *db);
            }
        }
    }
}

/// Makes new highs out of the 3 to 6 kHz range, for mics that record none.
struct Air {
    source: Biquad,
    top: [Biquad; 2],
    level_db: f32,
    gain: f32,
}

impl Air {
    fn new() -> Self {
        Self {
            source: Biquad::bandpass(4500.0, 1.0),
            top: [Biquad::highpass(8500.0, 0.54), Biquad::highpass(8500.0, 1.31)],
            level_db: -60.0,
            gain: 0.0,
        }
    }

    /// `missing` tells how far the top is below `goal_db`.
    fn run(&mut self, x: &mut [f32], speech: bool, goal_db: f32, missing: f32) {
        let mut made = [0.0; BLOCK];
        for (m, v) in made.iter_mut().zip(&*x) {
            // Folding the wave over doubles its frequencies and keeps its loudness.
            *m = self.source.tick(*v).abs();
        }
        self.top.iter_mut().for_each(|f| f.run(&mut made));
        if speech {
            self.level_db += 0.01 * (crate::power_db(&made) - self.level_db);
        }
        let amount = ((missing - 4.0) / 8.0).clamp(0.0, 1.0);
        let goal = amount * db((goal_db - 2.0 - self.level_db).min(9.0));
        for (v, m) in x.iter_mut().zip(made) {
            self.gain += 0.0001 * (goal - self.gain);
            *v += self.gain * m;
        }
    }
}

/// How much one block counts: a plain average at first, slow tracking later.
/// `heard` grows by 0.01 with each block of speech.
fn learn(heard: f32, slowest: f32) -> f32 {
    (0.01 / heard.max(0.01)).max(slowest)
}

/// Tracks the level of speech. Learns fast at first and ignores the soft ends of words.
fn follow(level: &mut f32, now: f32, heard: f32) {
    if now > *level - 15.0 || heard < 0.5 {
        let k = learn(heard, 0.008);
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
