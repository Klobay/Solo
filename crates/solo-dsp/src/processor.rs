use crate::{
    bands, canceller::LeakCanceller, denoise::Denoiser, hum::HumFilter, polish::Polish, power_db,
    residual::ResidualSuppressor, Voice, VoiceStyle, BLOCK,
};

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Params {
    pub block_leak: bool,
    pub remove_noise: bool,
    /// Most the background may be turned down, in dB. 100 removes it fully.
    pub noise_limit_db: f32,
    pub voice: VoiceStyle,
    pub muted: bool,
}

impl Default for Params {
    fn default() -> Self {
        Self { block_leak: true, remove_noise: true, noise_limit_db: 100.0, voice: VoiceStyle::Clear, muted: false }
    }
}

/// Sound this far below the leak may be what blocking left over. It passes, but
/// the later stages must not take it for the user's voice and turn it up.
const LEFTOVER_DB: f32 = 10.0;

/// Levels of one block in dBFS.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Meters {
    pub mic: f32,
    /// Desktop sound found in the mic.
    pub leak: f32,
    /// Voice after cleaning, before the voice style.
    pub voice: f32,
    /// Everything the noise stage took out.
    pub noise: f32,
    pub out: f32,
    pub playback: f32,
    /// The mic hit full scale.
    pub clipped: bool,
}

pub struct Processor {
    params: Params,
    canceller: LeakCanceller,
    residual: ResidualSuppressor,
    hum: HumFilter,
    denoiser: Option<Denoiser>,
    polish: Polish,
    voice: Voice,
    clean: Vec<f32>,
    fade: f32,
}

impl Processor {
    /// `with_denoiser: false` skips loading the noise network.
    pub fn new(with_denoiser: bool) -> anyhow::Result<Self> {
        Ok(Self {
            params: Params::default(),
            canceller: LeakCanceller::new(),
            residual: ResidualSuppressor::new(),
            hum: HumFilter::new(),
            denoiser: if with_denoiser { Some(Denoiser::new()?) } else { None },
            polish: Polish::new(),
            voice: Voice::new(),
            clean: vec![0.0; BLOCK],
            fade: 1.0,
        })
    }

    pub fn set_params(&mut self, params: Params) {
        if params.noise_limit_db != self.params.noise_limit_db {
            if let Some(d) = &mut self.denoiser {
                d.set_limit_db(params.noise_limit_db);
            }
        }
        self.voice.set_style(params.voice);
        self.params = params;
    }

    /// Delay from input to output in samples, not counting the block itself.
    pub fn delay(&self) -> usize {
        let noise = match &self.denoiser {
            Some(d) if self.params.remove_noise => d.delay() + Polish::delay(),
            _ => 0,
        };
        self.canceller.mic_delay() + bands::OVERLAP + noise + Voice::delay()
    }

    pub fn leak_lag(&self) -> Option<isize> {
        self.canceller.lag_samples()
    }

    pub fn process(&mut self, mic: &[f32], left: &[f32], right: &[f32], out: &mut [f32]) -> Meters {
        // A broken driver may hand over NaN, which would stay in the filters forever.
        if [mic, left, right].iter().any(|x| x.iter().any(|v| !v.is_finite())) {
            out.fill(0.0);
            return Meters {
                mic: -100.0,
                leak: -100.0,
                voice: -100.0,
                noise: -100.0,
                out: -100.0,
                playback: -100.0,
                clipped: false,
            };
        }
        let mut meters = Meters {
            mic: power_db(mic),
            playback: power_db(left).max(power_db(right)),
            clipped: mic.iter().any(|v| v.abs() > 0.995),
            ..Default::default()
        };
        // Learning goes on while blocking is off, so turning it on works at once
        // and the leak stays visible.
        self.canceller.process(mic, [left, right], &mut self.clean);
        meters.leak = power_db(&self.canceller.leak);
        if !self.params.block_leak {
            self.clean.copy_from_slice(&self.canceller.aligned);
        }
        self.residual.process(&mut self.clean, &self.canceller.leak, self.params.block_leak);

        let before = power_db(&self.clean);
        meters.voice = before;
        meters.noise = -100.0;
        if let (true, Some(d)) = (self.params.remove_noise, &mut self.denoiser) {
            self.hum.process(&mut self.clean);
            if d.process(&mut self.clean).is_ok() {
                // With a milder setting some background is meant to stay.
                let depth = if self.params.noise_limit_db >= 100.0 { 30.0 } else { 0.0 };
                let own = power_db(&self.clean) > meters.leak - LEFTOVER_DB;
                self.polish.process(&mut self.clean, depth, own);
                meters.voice = power_db(&self.clean);
                let gone = 10f32.powf(before / 10.0) - 10f32.powf(meters.voice / 10.0);
                meters.noise = (10.0 * gone.max(1e-10).log10()).max(-100.0);
            }
        }
        let own = power_db(&self.clean) > meters.leak - LEFTOVER_DB;
        self.voice.process(&mut self.clean, own);
        if self.clean.iter().any(|v| !v.is_finite()) {
            log::error!("sound engine produced an invalid value, restarting its filters");
            self.canceller = LeakCanceller::new();
            self.residual = ResidualSuppressor::new();
            self.hum = HumFilter::new();
            self.polish = Polish::new();
            self.voice = Voice::new();
            self.voice.set_style(self.params.voice);
            self.clean.copy_from_slice(mic);
        }

        let goal = if self.params.muted { 0.0 } else { 1.0 };
        for (o, v) in out.iter_mut().zip(&self.clean) {
            self.fade += (goal - self.fade).clamp(-0.004, 0.004);
            *o = v * self.fade;
        }
        meters.out = power_db(out);
        meters
    }
}
