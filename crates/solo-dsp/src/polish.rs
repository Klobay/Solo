//! Second pass after the noise network.
//!
//! The network leaves a faint, uneven rest of the noise. It is far below the
//! voice, but a quiet mic needs a lot of gain, and then it is heard as static
//! between and behind words. This stage learns how loud the voice is in each band
//! and pushes everything far below it further down.

use crate::bands::{self, Analysis, Synthesis, BANDS, OVERLAP};

/// Bands this far under their usual speech level start to close.
const RANGE_DB: f32 = 26.0;
/// Turned down by this many dB for each dB below the range.
const SLOPE: f32 = 1.5;
/// While the user is silent every band closes, whatever is in it.
const PAUSE_DB: f32 = 32.0;

pub struct Polish {
    input: Analysis,
    result: Synthesis,
    edges: Vec<usize>,
    /// Usual level of each band while the user talks, in dB.
    speech_db: [f32; BANDS],
    /// Usual level of the whole voice, in dB.
    voice_db: f32,
    heard: f32,
    /// Blocks left before a pause counts as one.
    hold: u32,
    gain_db: [f32; BANDS],
}

impl Polish {
    pub fn new() -> Self {
        Self {
            input: Analysis::new(),
            result: Synthesis::new(),
            edges: bands::edges(),
            speech_db: [-60.0; BANDS],
            voice_db: -45.0,
            heard: 0.0,
            hold: 0,
            gain_db: [0.0; BANDS],
        }
    }

    pub const fn delay() -> usize {
        OVERLAP
    }

    /// `depth_db` is the most a band may be turned down. `own` tells that `x` can
    /// be the user's voice.
    pub fn process(&mut self, x: &mut [f32], depth_db: f32, own: bool) {
        let now = crate::power_db(x);
        let mut spec = self.input.push(x);
        // Follow the loud parts of words up quickly and forget them slowly.
        if own && now > self.voice_db - 20.0 {
            let k = if now > self.voice_db { 0.1 } else { 0.004 };
            self.voice_db += k * (now - self.voice_db);
            self.heard = (self.heard + 0.01).min(1.0);
        } else {
            // A much quieter voice, or another mic: find it again.
            self.voice_db = (self.voice_db - 0.004).max(-60.0);
        }
        let talking = now > self.voice_db - PAUSE_DB;
        self.hold = if talking { 12 } else { self.hold.saturating_sub(1) };

        for b in 0..BANDS {
            let level = 10.0 * (bands::power(&spec, &self.edges, b) + 1e-12).log10();
            if own && now > self.voice_db - 12.0 {
                let k = if level > self.speech_db[b] { 0.06 } else { 0.006 };
                self.speech_db[b] += k * (level - self.speech_db[b]);
            }
            let under = (self.speech_db[b] - RANGE_DB - level).max(0.0);
            let want = if self.hold == 0 { -depth_db } else { -(SLOPE * under).min(depth_db) };
            let want = want * self.heard;
            // Open within one block for the start of a word, close gently.
            let k = if want > self.gain_db[b] { 0.8 } else { 0.25 };
            self.gain_db[b] += k * (want - self.gain_db[b]);
        }
        let gain = self.gain_db.map(|g| 10f32.powf(g / 20.0));
        bands::shape(&mut spec, &self.edges, &gain);
        self.result.pull(spec, x);
    }
}
