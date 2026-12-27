//! Measures the engine on recordings:
//! `cargo run --release --example bench -- <voice.wav> <playback.wav> <scenario>`
use solo_dsp::*;

fn load(path: &str) -> (Vec<f32>, Vec<f32>) {
    let mut r = hound::WavReader::open(path).unwrap();
    let ch = r.spec().channels as usize;
    assert_eq!(r.spec().sample_rate, 48_000);
    let x: Vec<f32> = r.samples::<i16>().map(|s| s.unwrap() as f32 / 32768.0).collect();
    (x.iter().step_by(ch).copied().collect(), x.iter().skip(ch - 1).step_by(ch).copied().collect())
}
fn energy(x: &[f32]) -> f64 {
    x.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() + 1e-12
}
struct Rng(u32);
impl Rng {
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0 as f32 / u32::MAX as f32 * 2.0 - 1.0
    }
}
fn fir(x: &[f32], h: &[(usize, f32)]) -> Vec<f32> {
    let mut y = vec![0.0; x.len()];
    for &(d, g) in h {
        for i in d..x.len() {
            y[i] += g * x[i - d];
        }
    }
    y
}
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (voice10, _) = load(&a[1]);
    let (l, r) = load(&a[2]);
    let secs = 20;
    let n = secs * 48_000;
    let get = |x: &[f32]| (0..n).map(|i| x[i % x.len()]).collect::<Vec<_>>();
    let (l, r) = (get(&l), get(&r));
    // Silence first, then voice from 6 s on.
    let voice: Vec<f32> =
        (0..n).map(|i| if i < 6 * 48_000 { 0.0 } else { voice10[(i - 6 * 48_000) % voice10.len()] }).collect();
    let mut rng = Rng(7);
    let mut leak = vec![0.0; n];
    let mut add = |x: &[f32], h: &[(usize, f32)]| fir(x, h).iter().zip(&mut leak).for_each(|(a, b)| *b += a);
    match a[3].as_str() {
        // Faint electrical bleed: short path, uneven channels.
        "cable" => {
            add(&l, &[(1200, 0.02), (1201, -0.012), (1205, 0.003)]);
            add(&r, &[(1200, 0.008), (1202, -0.004)]);
        }
        "loudcable" => {
            add(&l, &[(1200, 0.25), (1201, -0.1)]);
            add(&r, &[(1200, 0.12), (1203, 0.05)]);
        }
        "far" => {
            add(&l, &[(9000, 0.1)]);
            add(&r, &[(9001, 0.1)]);
        }
        "speakers" => {
            let mut h = vec![(1500usize, 0.2f32), (1560, -0.08)];
            for i in 0..400 {
                let d = 1600 + i * 11;
                h.push((d, 0.03 * rng.next() * (-(i as f32) / 120.0).exp()));
            }
            let sat = |x: &[f32]| x.iter().map(|v| (v * 2.0).tanh() / 2.0).collect::<Vec<_>>();
            add(&sat(&l), &h);
            h.iter_mut().for_each(|v| v.0 += 37);
            add(&sat(&r), &h);
        }
        "drift" => {
            for i in 2000..n {
                let p = i as f64 * (1.0 - 30e-6) - 1200.0;
                let k = p as usize;
                let f = (p - k as f64) as f32;
                leak[i] = 0.05 * (l[k] * (1.0 - f) + l[k + 1] * f);
            }
        }
        "none" => {}
        _ => panic!(),
    }
    if a.get(4).is_some_and(|v| v == "change") {
        for v in &mut leak[12 * 48_000..] {
            *v *= 0.4;
        }
    }
    let mic: Vec<f32> = (0..n).map(|i| voice[i] + leak[i] + 0.0003 * rng.next()).collect();

    for mode in std::env::var("MODES").unwrap_or("linear,blocked,full".into()).split(',') {
        let mut c = LeakCanceller::new();
        let mut p = Processor::new(mode == "full").unwrap();
        p.set_params(Params { voice: VoiceStyle::Natural, ..Default::default() });
        let mut out = vec![0.0; n];
        let t = std::time::Instant::now();
        for b in 0..n / BLOCK {
            let s = b * BLOCK..(b + 1) * BLOCK;
            if mode == "linear" {
                c.process(&mic[s.clone()], [&l[s.clone()], &r[s.clone()]], &mut out[s]);
            } else {
                p.process(&mic[s.clone()], &l[s.clone()], &r[s.clone()], &mut out[s]);
            }
        }
        let cpu = t.elapsed().as_secs_f64() / secs as f64 * 100.0;
        let d = if mode == "linear" { c.mic_delay() } else { p.delay() };
        let red = |from: usize, to: usize| {
            10.0 * (energy(&leak[from * 4800..to * 4800]) / energy(&out[from * 4800..to * 4800])).log10()
        };
        // Voice kept: compare with the voice passed through the same stages without any leak.
        let mut q = Processor::new(mode == "full").unwrap();
        q.set_params(Params { voice: VoiceStyle::Natural, ..Default::default() });
        let zero = [0.0; BLOCK];
        let mut clean = vec![0.0; n];
        if mode == "linear" {
            for i in d..n {
                clean[i] = voice[i - d];
            }
        } else {
            for b in 0..n / BLOCK {
                let s = b * BLOCK..(b + 1) * BLOCK;
                q.process(&voice[s.clone()], &zero, &zero, &mut clean[s]);
            }
        }
        let dq = if mode == "linear" { d } else { q.delay() };
        let from = 7 * 48_000;
        let m = n - 4800;
        let errs: Vec<f32> = (from..m).map(|i| out[i + d] - clean[i + dq]).collect();
        let before = 10.0 * (energy(&voice[from..m]) / energy(&leak[from..m])).log10();
        println!("{:9} {:8} leak cut: 0.5-1s {:5.1} dB, 4-6s {:5.1} dB | voice vs leftover: {:5.1} -> {:5.1} dB | delay {:4.1} ms cpu {:.1}%",
            a[3], mode, red(5, 10), red(40, 60), before, 10.0 * (energy(&clean[from + dq..m + dq]) / energy(&errs)).log10(), (d + BLOCK) as f32 / 48.0, cpu);
        if let Some(dir) = a.get(4).filter(|v| v.starts_with('/')) {
            let spec = &hound::WavSpec {
                channels: 1,
                sample_rate: 48_000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            };
            let save = |name: &str, x: &[f32]| {
                let mut w = hound::WavWriter::create(format!("{dir}/{}_{name}.wav", a[3]), *spec).unwrap();
                x.iter().for_each(|v| w.write_sample((v.clamp(-1.0, 1.0) * 32767.0) as i16).unwrap());
            };
            save(mode, &out);
            save("raw", &mic);
            save("voice", &voice);
        }
    }
}
