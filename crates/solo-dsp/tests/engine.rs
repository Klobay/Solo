use solo_dsp::*;

struct Rng(u32);
impl Rng {
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0 as f32 / u32::MAX as f32 * 2.0 - 1.0
    }
}

/// Coloured noise whose level moves, a stand-in for music or speech.
fn sound(n: usize, seed: u32, level: f32) -> Vec<f32> {
    let (mut rng, mut lp) = (Rng(seed), 0.0);
    (0..n)
        .map(|i| {
            lp += 0.3 * (rng.next() - lp);
            let t = i as f32 / 48_000.0;
            lp * level * (0.6 + 0.4 * (t * (7.0 + seed as f32 % 5.0)).sin())
        })
        .collect()
}

/// Turns a steady sound into bursts, like words with gaps.
fn pauses(x: &mut [f32]) {
    for (i, v) in x.iter_mut().enumerate() {
        if i % SECOND > 30_000 {
            *v *= 0.001;
        }
    }
}

fn delayed(x: &[f32], by: usize, gain: f32) -> Vec<f32> {
    (0..x.len()).map(|i| if i < by { 0.0 } else { x[i - by] * gain }).collect()
}

fn run(p: &mut Processor, mic: &[f32], l: &[f32], r: &[f32]) -> (Vec<f32>, Meters) {
    let mut out = vec![0.0; mic.len()];
    let mut m = Meters::default();
    for i in (0..mic.len()).step_by(BLOCK) {
        let s = i..i + BLOCK;
        m = p.process(&mic[s.clone()], &l[s.clone()], &r[s.clone()], &mut out[s]);
    }
    (out, m)
}

fn processor(params: Params) -> Processor {
    let mut p = Processor::new(params.remove_noise).unwrap();
    p.set_params(params);
    p
}

const PLAIN: Params =
    Params { block_leak: true, remove_noise: false, noise_limit_db: 100.0, voice: VoiceStyle::Natural, muted: false };
const SECOND: usize = 48_000;

#[test]
fn removes_stereo_leak() {
    let n = 4 * SECOND;
    let (l, r) = (sound(n, 3, 0.4), sound(n, 9, 0.4));
    let mic: Vec<f32> = delayed(&l, 1100, 0.1).iter().zip(delayed(&r, 1103, 0.04)).map(|(a, b)| a + b).collect();
    let (out, meters) = run(&mut processor(PLAIN), &mic, &l, &r);
    let cut = power_db(&mic[3 * SECOND..]) - power_db(&out[3 * SECOND..]);
    assert!(cut > 30.0, "only {cut:.1} dB removed");
    assert!((meters.leak - meters.mic).abs() < 3.0, "leak meter is off: {meters:?}");
}

#[test]
fn finds_leaks_that_arrive_late_or_early() {
    for (mic_late, playback_late) in [(14_000, 0), (0, 480), (0, 2752), (0, 6000)] {
        let n = 8 * SECOND;
        let l = sound(n, 5, 0.4);
        let mic = delayed(&l, mic_late, 0.1);
        let l = delayed(&l, playback_late, 1.0);
        let (out, _) = run(&mut processor(PLAIN), &mic, &l, &l);
        let cut = power_db(&mic[6 * SECOND..]) - power_db(&out[6 * SECOND..]);
        assert!(cut > 25.0, "mic late {mic_late}, playback late {playback_late}: {cut:.1} dB");
    }
}

#[test]
fn leaves_the_voice_alone_when_nothing_plays() {
    let voice = sound(2 * SECOND, 11, 0.5);
    let quiet = vec![0.0; voice.len()];
    let mut c = LeakCanceller::new();
    let mut out = vec![0.0; BLOCK];
    for x in voice.chunks_exact(BLOCK) {
        c.process(x, [&quiet[..BLOCK], &quiet[..BLOCK]], &mut out);
        assert_eq!(x, &out[..], "canceller changed the voice");
    }
}

#[test]
fn keeps_the_voice_while_music_leaks() {
    let n = 6 * SECOND;
    let (mut voice, music) = (sound(n, 11, 0.4), sound(n, 5, 0.4));
    pauses(&mut voice);
    let mic: Vec<f32> = voice.iter().zip(delayed(&music, 1200, 0.3)).map(|(a, b)| a + b).collect();
    let mut c = LeakCanceller::new();
    let mut left = Vec::new();
    let mut out = vec![0.0; BLOCK];
    for i in (0..n).step_by(BLOCK) {
        let s = i..i + BLOCK;
        c.process(&mic[s.clone()], [&music[s.clone()], &music[s.clone()]], &mut out);
        left.extend(out.iter().zip(&voice[s]).map(|(o, v)| o - v));
    }
    let ratio = power_db(&voice[4 * SECOND..]) - power_db(&left[4 * SECOND..]);
    assert!(ratio > 22.0, "voice is only {ratio:.1} dB above what is left");
}

#[test]
fn blocking_off_lets_the_leak_through() {
    let l = sound(2 * SECOND, 3, 0.4);
    let mic = delayed(&l, 1100, 0.1);
    let (out, _) = run(&mut processor(Params { block_leak: false, ..PLAIN }), &mic, &l, &l);
    assert!(power_db(&out[SECOND..]) > power_db(&mic[SECOND..]) - 1.5);
}

#[test]
fn mute_is_silent_and_output_never_clips() {
    let loud: Vec<f32> = sound(2 * SECOND, 3, 6.0);
    let quiet = vec![0.0; loud.len()];
    for style in [VoiceStyle::Natural, VoiceStyle::Clear, VoiceStyle::Studio] {
        let (out, _) = run(&mut processor(Params { voice: style, ..PLAIN }), &loud, &quiet, &quiet);
        assert!(out.iter().all(|v| v.abs() < 1.0));
    }
    let (out, _) = run(&mut processor(Params { muted: true, ..PLAIN }), &loud, &quiet, &quiet);
    assert!(out[SECOND..].iter().all(|v| *v == 0.0));
}

#[test]
fn styles_bring_quiet_and_loud_voices_to_one_level() {
    let quiet = vec![0.0; 12 * SECOND];
    let levels: Vec<f32> = [0.05, 0.6]
        .iter()
        .map(|&g| {
            let mut x = sound(12 * SECOND, 3, g);
            pauses(&mut x);
            let (out, _) = run(&mut processor(Params { voice: VoiceStyle::Studio, ..PLAIN }), &x, &quiet, &quiet);
            power_db(&out[10 * SECOND..])
        })
        .collect();
    assert!((levels[0] - levels[1]).abs() < 3.0, "{levels:?}");
}

#[test]
fn survives_invalid_input() {
    let mut p = processor(PLAIN);
    let mut out = vec![0.0; BLOCK];
    p.process(&[f32::NAN; BLOCK], &[f32::INFINITY; BLOCK], &[0.0; BLOCK], &mut out);
    assert!(out.iter().all(|v| *v == 0.0));
    p.process(&[0.1; BLOCK], &[0.0; BLOCK], &[0.0; BLOCK], &mut out);
    assert!(out.iter().all(|v| v.is_finite()));
}

#[test]
fn noise_network_removes_hiss() {
    let mut rng = Rng(3);
    let hiss: Vec<f32> = (0..2 * SECOND).map(|_| rng.next() * 0.02).collect();
    let quiet = vec![0.0; hiss.len()];
    let (out, _) = run(&mut processor(Params { remove_noise: true, ..PLAIN }), &hiss, &quiet, &quiet);
    let cut = power_db(&hiss[SECOND..]) - power_db(&out[SECOND..]);
    assert!(cut > 25.0, "only {cut:.1} dB removed");
}

/// Two seconds of words and two of silence, over and over. The words are from
/// President Kennedy's inaugural address, which is in the public domain.
fn talking(n: usize, level: f32) -> Vec<f32> {
    let words: Vec<f32> = hound::WavReader::new(&include_bytes!("voice.wav")[..])
        .unwrap()
        .samples::<i16>()
        .map(|s| s.unwrap() as f32 / 32768.0 * level)
        .collect();
    let at = |i: usize| words.get(i).copied().unwrap_or(0.0);
    (0..n)
        .map(|i| {
            // Recorded at 24 kHz.
            let i = i % (4 * SECOND);
            0.5 * (at(i / 2) + at(i.div_ceil(2)))
        })
        .collect()
}

#[test]
fn no_static_between_words_in_any_style() {
    let n = 12 * SECOND;
    let mut rng = Rng(5);
    // A quiet cheap mic with hiss and mains buzz.
    let mic: Vec<f32> = talking(n, 0.12)
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let t = i as f32 / SECOND as f32;
            let buzz: f32 = (1..20).map(|k| (std::f32::consts::TAU * 50.0 * k as f32 * t).sin() / k as f32).sum();
            v + buzz * 0.002 + rng.next() * 0.002
        })
        .collect();
    let quiet = vec![0.0; n];
    // Level of the last pause, and of the words before it.
    let levels = |x: &[f32]| {
        let (words, pause) = x[n - 4 * SECOND..].split_at(2 * SECOND);
        (power_db(words), power_db(&pause[SECOND..]))
    };
    let (words, pause) = levels(&mic);
    assert!(words - pause < 25.0, "the test needs an audible background, {words:.1} and {pause:.1} dB");
    for voice in [VoiceStyle::Natural, VoiceStyle::Clear, VoiceStyle::Studio] {
        let (out, _) = run(&mut processor(Params { voice, remove_noise: true, ..PLAIN }), &mic, &quiet, &quiet);
        let (words, pause) = levels(&out);
        assert!(words > -25.0, "{voice:?}: the voice is gone, {words:.1} dB");
        assert!(words - pause > 45.0, "{voice:?}: words {words:.1} dB, pause {pause:.1} dB");
    }
}

#[test]
fn styles_differ_in_tone_and_not_in_loudness() {
    let n = 20 * SECOND;
    let mic = talking(n, 0.3);
    let quiet = vec![0.0; n];
    // Loudness, and how much of it is bass.
    let heard: Vec<(f32, f32)> = [VoiceStyle::Natural, VoiceStyle::Clear, VoiceStyle::Studio]
        .iter()
        .map(|&voice| {
            let (out, _) = run(&mut processor(Params { voice, ..PLAIN }), &mic, &quiet, &quiet);
            let out = &out[n - 8 * SECOND..];
            let mut low = 0.0;
            let bass: Vec<f32> = out
                .iter()
                .map(|v| {
                    low += 0.02 * (v - low);
                    low
                })
                .collect();
            (power_db(out), power_db(&bass) - power_db(out))
        })
        .collect();
    let [natural, clear, studio] = heard[..] else { unreachable!() };
    assert!((natural.0 - clear.0).abs() < 2.5 && (natural.0 - studio.0).abs() < 2.5, "loudness {heard:?}");
    assert!(studio.1 > clear.1 + 3.0, "studio is not fuller than clear: {heard:?}");
}

#[test]
fn silence_does_not_raise_the_gain() {
    let mut p = processor(Params { voice: VoiceStyle::Studio, ..PLAIN });
    let voice = talking(12 * SECOND, 0.5);
    let mut rng = Rng(9);
    let mut hiss = |n: usize| -> Vec<f32> { (0..n).map(|_| rng.next() * 0.0005).collect() };
    let mic: Vec<f32> = voice.iter().zip(hiss(voice.len())).map(|(a, b)| a + b).collect();
    run(&mut p, &mic, &vec![0.0; mic.len()], &vec![0.0; mic.len()]);
    let pause = hiss(20 * SECOND);
    let quiet = vec![0.0; pause.len()];
    let (out, _) = run(&mut p, &pause, &quiet, &quiet);
    let rise = power_db(&out[19 * SECOND..]) - power_db(&out[SECOND..2 * SECOND]);
    assert!(rise < 1.5, "the background swells by {rise:.1} dB");
}
