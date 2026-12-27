//! Runs the sound engine on the system's devices.
//!
//! Four threads: `watch` decides which devices to use, `tap` listens to what the
//! PC plays, `voice` reads the mic and cleans it, `out` feeds the virtual mic.
//! Each stream reopens by itself when its device changes or fails.

use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use solo_dsp::{Meters, Params, Processor, BLOCK};

use crate::audio::{self, Control, Device, DriftRing, VirtualMic};

const PREVIEW_SECONDS: usize = 5;
const METER_QUEUE: usize = 200;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Config {
    pub params: Params,
    /// `None` follows the system default.
    pub microphone: Option<String>,
    pub speaker: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    pub microphone: Link,
    pub speaker: Link,
    pub virtual_mic: Option<VirtualMic>,
    /// Desktop sound is being sent into Solo's own device.
    pub sound_goes_to_solo: bool,
    /// The noise network could not be loaded.
    pub noise_unavailable: bool,
    pub delay_ms: u32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Link {
    #[default]
    Starting,
    On(String),
    Failed(String),
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Preview {
    #[default]
    Idle,
    /// Share of the recording done, 0 to 1.
    Recording(f32),
    PlayingBefore,
    PlayingAfter,
}

/// What a leak measurement found.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Leak {
    None,
    /// Loudness of the desktop sound in the mic, in dBFS.
    Found(f32),
    /// Nothing could be heard playing, so there is no answer.
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MicLevel {
    /// Nobody has talked yet.
    Unknown,
    Good,
    Quiet,
    TooLoud,
}

#[derive(Default)]
struct Targets {
    microphone: Option<Device>,
    speaker: Option<Device>,
}

#[derive(Default)]
struct Take {
    phase: Preview,
    before: Vec<f32>,
    after: Vec<f32>,
}

struct Shared {
    stop: AtomicBool,
    config: Mutex<Config>,
    targets: Mutex<Targets>,
    /// Bumped when the device of a stream changes.
    mic_change: AtomicU32,
    speaker_change: AtomicU32,
    out_ready: AtomicBool,
    status: Mutex<Status>,
    meters: Mutex<VecDeque<Meters>>,
    playback: Mutex<DriftRing>,
    clean: Mutex<DriftRing>,
    take: Mutex<Take>,
    cancel_preview: AtomicBool,
    leak_log: Mutex<Option<Vec<f32>>>,
    /// Recent speech level and time of the last overload.
    speech: Mutex<(Option<f32>, Option<Instant>)>,
}

/// A panic in one audio thread must not take the others down with it.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub struct Engine {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
}

impl Engine {
    pub fn start(config: Config) -> Self {
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            config: Mutex::new(config),
            targets: Default::default(),
            mic_change: AtomicU32::new(0),
            speaker_change: AtomicU32::new(0),
            out_ready: AtomicBool::new(false),
            status: Default::default(),
            meters: Mutex::new(VecDeque::with_capacity(METER_QUEUE)),
            playback: Mutex::new(DriftRing::new(2, BLOCK)),
            clean: Mutex::new(DriftRing::new(1, BLOCK / 2).growing(4 * BLOCK)),
            take: Default::default(),
            cancel_preview: AtomicBool::new(false),
            leak_log: Default::default(),
            speech: Default::default(),
        });
        let spawn = |name: &str, run: fn(&Shared)| {
            let shared = shared.clone();
            thread::Builder::new()
                .name(format!("solo-{name}"))
                .spawn(move || {
                    audio::init_thread();
                    run(&shared)
                })
                .expect("cannot start a thread")
        };
        let threads = vec![spawn("watch", watch), spawn("tap", tap), spawn("voice", voice), spawn("out", out)];
        Self { shared, threads }
    }

    pub fn configure(&self, change: impl FnOnce(&mut Config)) {
        change(&mut lock(&self.shared.config));
    }

    pub fn status(&self) -> Status {
        lock(&self.shared.status).clone()
    }

    /// Levels of the blocks processed since the last call, 10 ms each.
    pub fn take_meters(&self) -> Vec<Meters> {
        lock(&self.shared.meters).drain(..).collect()
    }

    pub fn preview(&self) -> Preview {
        lock(&self.shared.take).phase
    }

    /// Records five seconds, then plays them back without and with Solo.
    pub fn start_preview(&self) {
        {
            let mut take = lock(&self.shared.take);
            if take.phase != Preview::Idle {
                return;
            }
            *take = Take { phase: Preview::Recording(0.0), ..Default::default() };
        }
        self.shared.cancel_preview.store(false, Relaxed);
        let shared = self.shared.clone();
        thread::spawn(move || {
            audio::init_thread();
            if let Err(e) = play_preview(&shared) {
                log::warn!("preview: {e:#}");
            }
            *lock(&shared.take) = Take::default();
        });
    }

    pub fn cancel_preview(&self) {
        self.shared.cancel_preview.store(true, Relaxed);
    }

    /// Plays a short sound and measures how much of it reaches the mic.
    /// Takes about four seconds, so call it from a worker thread.
    pub fn leak_probe(&self) -> impl FnOnce() -> Leak + Send + 'static {
        let shared = self.shared.clone();
        move || {
            audio::init_thread();
            *lock(&shared.leak_log) = Some(Vec::new());
            if let Err(e) = play_test_sound(&shared) {
                log::warn!("test sound: {e:#}");
            }
            thread::sleep(Duration::from_millis(200));
            judge_leak(lock(&shared.leak_log).take().unwrap_or_default())
        }
    }

    pub fn mic_level(&self) -> MicLevel {
        let (speech, overload) = *lock(&self.shared.speech);
        if overload.is_some_and(|t| t.elapsed() < Duration::from_secs(30)) {
            return MicLevel::TooLoud;
        }
        match speech {
            None => MicLevel::Unknown,
            Some(db) if db < -50.0 => MicLevel::Quiet,
            Some(_) => MicLevel::Good,
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.shared.stop.store(true, Relaxed);
        self.cancel_preview();
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

impl Shared {
    fn stopping(&self) -> bool {
        self.stop.load(Relaxed)
    }

    /// Sleeps in short steps so that quitting is never slow.
    fn rest(&self, time: Duration) {
        let end = Instant::now() + time;
        while !self.stopping() && Instant::now() < end {
            thread::sleep(Duration::from_millis(50));
        }
    }
}

/// Keeps the choice of devices up to date and the virtual mic in place.
fn watch(shared: &Shared) {
    let mut control: Option<Control> = None;
    let mut made_mic = false;
    while !shared.stopping() {
        let result = (|| {
            if control.is_none() {
                control = Some(Control::new()?);
            }
            let c = control.as_mut().unwrap();
            let virtual_mic = c.prepare_virtual_mic()?;
            made_mic = true;
            shared.out_ready.store(matches!(virtual_mic, VirtualMic::Ready(_)), Relaxed);
            let to_solo = c.sound_goes_to_solo()?;
            {
                let mut status = lock(&shared.status);
                status.virtual_mic = Some(virtual_mic);
                status.sound_goes_to_solo = to_solo;
            }
            let (wanted_mic, wanted_speaker) = {
                let config = lock(&shared.config);
                (config.microphone.clone(), config.speaker.clone())
            };
            let mic = c.pick_microphone(wanted_mic.as_deref());
            let speaker = c.pick_speaker(wanted_speaker.as_deref());
            let mut targets = lock(&shared.targets);
            let mut status = lock(&shared.status);
            if let Err(e) = &mic {
                status.microphone = Link::Failed(e.to_string());
            }
            if let Err(e) = &speaker {
                status.speaker = Link::Failed(e.to_string());
            }
            if targets.microphone != mic.as_ref().ok().cloned() {
                targets.microphone = mic.ok();
                shared.mic_change.fetch_add(1, Relaxed);
            }
            if targets.speaker != speaker.as_ref().ok().cloned() {
                targets.speaker = speaker.ok();
                shared.speaker_change.fetch_add(1, Relaxed);
            }
            anyhow::Ok(())
        })();
        if let Err(e) = result {
            log::warn!("devices: {e:#}");
            control = None;
            let mut status = lock(&shared.status);
            status.microphone = Link::Failed(e.to_string());
            #[cfg(target_os = "linux")]
            if !solo_needs::sound_service_present() {
                status.virtual_mic = Some(VirtualMic::Missing);
            }
        }
        // React quickly to a new choice in the window, otherwise look every two seconds.
        let seen = lock(&shared.config).clone();
        for _ in 0..20 {
            shared.rest(Duration::from_millis(100));
            let now = lock(&shared.config);
            if shared.stopping() || now.microphone != seen.microphone || now.speaker != seen.speaker {
                break;
            }
        }
    }
    if made_mic {
        if let Some(mut c) = control {
            let _ = c.remove_virtual_mic();
        }
    }
}

/// Opens a stream for the current target and hands it to `run` until the device
/// changes, fails or the engine stops.
fn keep_open<S>(
    shared: &Shared,
    change: &AtomicU32,
    target: impl Fn(&Targets) -> Option<Device>,
    report: impl Fn(&mut Status, Link),
    open: impl Fn(&mut Control, &Device) -> anyhow::Result<S>,
    mut run: impl FnMut(&mut S) -> anyhow::Result<()>,
) {
    while !shared.stopping() {
        let seen = change.load(Relaxed);
        let Some(device) = target(&lock(&shared.targets)) else {
            shared.rest(Duration::from_millis(100));
            continue;
        };
        let result = Control::new().and_then(|mut c| open(&mut c, &device)).and_then(|mut stream| {
            report(&mut lock(&shared.status), Link::On(device.name.clone()));
            while !shared.stopping() && change.load(Relaxed) == seen {
                run(&mut stream)?;
            }
            Ok(())
        });
        if let Err(e) = result {
            log::warn!("{}: {e:#}", device.name);
            report(&mut lock(&shared.status), Link::Failed(format!("{} stopped responding", device.name)));
            shared.rest(Duration::from_millis(700));
        }
    }
}

fn tap(shared: &Shared) {
    let mut buf = vec![0.0; BLOCK * 2];
    keep_open(
        shared,
        &shared.speaker_change,
        |t| t.speaker.clone(),
        |s, link| s.speaker = link,
        |c, d| {
            lock(&shared.playback).clear();
            c.open_playback_tap(d)
        },
        |stream| {
            let t = Instant::now();
            stream.read(&mut buf)?;
            if t.elapsed() > Duration::from_millis(16) { log::debug!("tap waited {:?}", t.elapsed()); }
            lock(&shared.playback).push(&buf);
            Ok(())
        },
    );
}

fn voice(shared: &Shared) {
    let mut processor = build_processor(shared);
    let mut crashes = 0;
    let mut mic = vec![0.0; BLOCK];
    let mut played = vec![0.0; BLOCK * 2];
    let (mut left, mut right) = (vec![0.0; BLOCK], vec![0.0; BLOCK]);
    let mut out = vec![0.0; BLOCK];
    let mut blocks = 0u64;
    let mut dump = std::env::var("SOLO_DUMP").ok().map(|p| std::io::BufWriter::new(std::fs::File::create(p).unwrap()));
    keep_open(
        shared,
        &shared.mic_change,
        |t| t.microphone.clone(),
        |s, link| s.microphone = link,
        |c, d| c.open_microphone(d),
        |stream| {
            stream.read(&mut mic)?;
            lock(&shared.playback).pull(&mut played);
            for (i, frame) in played.chunks_exact(2).enumerate() {
                left[i] = frame[0];
                right[i] = frame[1];
            }
            let params = lock(&shared.config).params;
            processor.set_params(params);
            let result = catch_unwind(AssertUnwindSafe(|| processor.process(&mic, &left, &right, &mut out)));
            let meters = result.unwrap_or_else(|_| {
                // The call goes on with the plain mic while the engine restarts.
                log::error!("the sound engine crashed, restarting it");
                crashes += 1;
                processor = if crashes < 3 { build_processor(shared) } else { Processor::new(false).unwrap() };
                if params.muted {
                    out.fill(0.0);
                } else {
                    out.copy_from_slice(&mic);
                }
                Meters { mic: solo_dsp::power_db(&mic), ..Default::default() }
            });
            lock(&shared.clean).push(&out);
            if let Some(f) = &mut dump {
                use std::io::Write;
                let mut v = Vec::new();
                for i in 0..BLOCK { for x in [mic[i], left[i], right[i], out[i]] { v.extend(((x * 32767.0) as i16).to_le_bytes()); } }
                let _ = f.write_all(&v);
            }
            record(shared, &mic, &out);
            note(shared, meters);
            blocks += 1;
            if blocks % 100 == 0 {
                let ring = |r: &Mutex<DriftRing>| {
                    let r = lock(r);
                    (r.frames(), r.underruns)
                };
                let (lag, rings) = (processor.leak_lag(), (ring(&shared.playback), ring(&shared.clean)));
                log::debug!("{meters:?} lag {lag:?} waiting and ran dry: playback, voice {rings:?}");
            }
            let delay = (processor.delay() + BLOCK) as u32 / 48;
            let mut status = lock(&shared.status);
            status.delay_ms = delay;
            Ok(())
        },
    );
}

fn build_processor(shared: &Shared) -> Processor {
    Processor::new(true).unwrap_or_else(|e| {
        log::error!("noise removal is not available: {e:#}");
        lock(&shared.status).noise_unavailable = true;
        Processor::new(false).expect("needs no files")
    })
}

fn record(shared: &Shared, mic: &[f32], out: &[f32]) {
    let mut take = lock(&shared.take);
    if let Preview::Recording(_) = take.phase {
        let goal = PREVIEW_SECONDS * 48_000;
        if take.before.len() < goal {
            take.before.extend_from_slice(mic);
            take.after.extend_from_slice(out);
            take.phase = Preview::Recording(take.before.len() as f32 / goal as f32);
        }
    }
}

fn note(shared: &Shared, m: Meters) {
    {
        let mut speech = lock(&shared.speech);
        if m.voice > -60.0 && m.voice > m.leak + 6.0 {
            let level = speech.0.get_or_insert(m.voice);
            // Follow the loud parts of words.
            let k = if m.voice > *level { 0.1 } else { 0.002 };
            *level += k * (m.voice - *level);
        }
        if m.clipped {
            speech.1 = Some(Instant::now());
        }
    }
    if let Some(log) = lock(&shared.leak_log).as_mut() {
        if m.playback > -50.0 {
            log.push(m.leak);
        }
    }
    let mut queue = lock(&shared.meters);
    if queue.len() == METER_QUEUE {
        queue.pop_front();
    }
    queue.push_back(m);
}

fn out(shared: &Shared) {
    let mut buf = vec![0.0; BLOCK];
    while !shared.stopping() {
        if !shared.out_ready.load(Relaxed) {
            shared.rest(Duration::from_millis(100));
            continue;
        }
        let result = Control::new().and_then(|mut c| c.open_virtual_mic()).and_then(|mut stream| {
            lock(&shared.clean).clear();
            while !shared.stopping() {
                lock(&shared.clean).pull(&mut buf);
                stream.write(&buf)?;
            }
            Ok(())
        });
        if let Err(e) = result {
            log::warn!("virtual mic: {e:#}");
            shared.rest(Duration::from_millis(700));
        }
    }
}

fn speaker(shared: &Shared) -> anyhow::Result<Box<dyn audio::Output>> {
    let device = lock(&shared.targets).speaker.clone().ok_or_else(|| anyhow::anyhow!("no speaker"))?;
    Control::new()?.open_speaker(&device)
}

fn play_preview(shared: &Shared) -> anyhow::Result<()> {
    let stopped = || shared.stopping() || shared.cancel_preview.load(Relaxed);
    let started = Instant::now();
    while lock(&shared.take).before.len() < PREVIEW_SECONDS * 48_000 {
        if stopped() {
            return Ok(());
        }
        anyhow::ensure!(started.elapsed() < Duration::from_secs(10), "the mic sends nothing");
        thread::sleep(Duration::from_millis(30));
    }
    let mut speaker = speaker(shared)?;
    let (before, after) = {
        let mut take = lock(&shared.take);
        (std::mem::take(&mut take.before), std::mem::take(&mut take.after))
    };
    for (phase, sound) in [(Preview::PlayingBefore, before), (Preview::PlayingAfter, after)] {
        lock(&shared.take).phase = phase;
        for block in sound.chunks_exact(BLOCK) {
            if stopped() {
                return Ok(());
            }
            speaker.write(block)?;
        }
        for _ in 0..30 {
            speaker.write(&[0.0; BLOCK])?;
        }
    }
    Ok(())
}

fn play_test_sound(shared: &Shared) -> anyhow::Result<()> {
    let mut speaker = speaker(shared)?;
    for block in test_sound().chunks(BLOCK) {
        if shared.stopping() {
            break;
        }
        speaker.write(block)?;
    }
    Ok(())
}

/// Three seconds of soft bell notes. Their overtones cover the voice range.
fn test_sound() -> Vec<f32> {
    let mut x = vec![0.0f32; 3 * 48_000 + 48 * 10];
    let notes = [392.0, 493.9, 587.3, 784.0, 587.3, 493.9, 659.3, 784.0, 987.8, 784.0, 587.3, 392.0];
    for (n, f) in notes.iter().enumerate() {
        for i in 0..36_000 {
            let Some(v) = x.get_mut(n * 11_000 + i) else { break };
            let t = i as f32 / 48_000.0;
            let attack = (t * 200.0).min(1.0);
            for (h, a) in [(1.0, 0.10), (2.0, 0.05), (3.01, 0.035), (5.03, 0.02), (8.1, 0.012)] {
                *v += attack * a * (-t * (4.0 + h)).exp() * (std::f32::consts::TAU * f * h * t).sin();
            }
        }
    }
    let n = x.len();
    for (i, v) in x[n - 4800..].iter_mut().enumerate() {
        *v *= 1.0 - i as f32 / 4800.0;
    }
    x
}

fn judge_leak(log: Vec<f32>) -> Leak {
    // The first second is spent learning.
    if log.len() < 150 {
        return Leak::Unknown;
    }
    let mut tail = log[100..].to_vec();
    tail.sort_by(f32::total_cmp);
    let typical = tail[tail.len() * 3 / 4];
    if typical > -65.0 {
        Leak::Found(typical)
    } else {
        Leak::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn judges_leaks() {
        assert_eq!(judge_leak(vec![-30.0; 50]), Leak::Unknown);
        assert_eq!(judge_leak(vec![-85.0; 300]), Leak::None);
        assert_eq!(judge_leak(vec![-50.0; 300]), Leak::Found(-50.0));
    }

    #[test]
    fn test_sound_is_soft_and_ends_quietly() {
        let x = test_sound();
        let peak = x.iter().fold(0.0f32, |a, v| a.max(v.abs()));
        assert!((0.05..0.6).contains(&peak), "{peak}");
        assert!(x.last().unwrap().abs() < 1e-3);
    }
}
