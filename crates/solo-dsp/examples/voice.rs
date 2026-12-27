//! Runs a recording through the whole engine, once per voice style:
//! `voice <in.wav, 48 kHz mono 16 bit> <out dir>`
use solo_dsp::*;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let input: Vec<f32> =
        hound::WavReader::open(&args[1]).unwrap().samples::<i16>().map(|s| s.unwrap() as f32 / 32768.0).collect();
    let name = std::path::Path::new(&args[1]).file_stem().unwrap().to_string_lossy().into_owned();
    std::thread::scope(|scope| {
        for voice in [VoiceStyle::Natural, VoiceStyle::Clear, VoiceStyle::Studio] {
            let (input, path) = (&input, format!("{}/{name}_{voice:?}.wav", args[2]));
            scope.spawn(move || {
                let mut engine = Processor::new(true).unwrap();
                engine.set_params(Params { voice, ..Default::default() });
                let spec = hound::WavSpec {
                    channels: 1,
                    sample_rate: SAMPLE_RATE,
                    bits_per_sample: 16,
                    sample_format: hound::SampleFormat::Int,
                };
                let mut file = hound::WavWriter::create(path, spec).unwrap();
                let (quiet, mut out) = ([0.0; BLOCK], [0.0; BLOCK]);
                for block in input.chunks_exact(BLOCK) {
                    engine.process(block, &quiet, &quiet, &mut out);
                    out.iter().for_each(|s| file.write_sample((s * 32767.0) as i16).unwrap());
                }
            });
        }
    });
}
