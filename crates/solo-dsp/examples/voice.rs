//! Runs only the voice styles over a recording: `voice <in.wav> <out dir>`
use solo_dsp::*;
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let mut r = hound::WavReader::open(&a[1]).unwrap();
    let x: Vec<f32> = r.samples::<i16>().map(|s| s.unwrap() as f32 / 32768.0).collect();
    // A cheap mic: thin, boxy, dull and quiet.
    let (mut lp, mut hp) = (0.0f32, 0.0f32);
    let cheap: Vec<f32> = x
        .iter()
        .map(|&v| {
            lp += 0.35 * (v - lp);
            hp += 0.04 * (lp - hp);
            (lp - hp) * 0.25
        })
        .collect();
    for (name, src) in [("good", &x), ("cheap", &cheap)] {
        for style in [VoiceStyle::Natural, VoiceStyle::Clear, VoiceStyle::Studio] {
            let mut v = Voice::new();
            v.set_style(style);
            let spec = hound::WavSpec {
                channels: 1,
                sample_rate: 48_000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            };
            let mut w = hound::WavWriter::create(format!("{}/{name}_{style:?}.wav", a[2]), spec).unwrap();
            for _ in 0..2 {
                for c in src.chunks_exact(BLOCK) {
                    let mut b = c.to_vec();
                    v.process(&mut b);
                    b.iter().for_each(|s| w.write_sample((s * 32767.0) as i16).unwrap());
                }
            }
        }
    }
}
