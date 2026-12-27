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
    for (mic_late, playback_late) in [(14_000, 0), (0, 480)] {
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
    assert!((power_db(&out[SECOND..]) - power_db(&mic[SECOND..])).abs() < 1.5);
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
