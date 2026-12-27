//! Turns engine data into what the window shows. No I/O here.

use solo_dsp::Meters;

use crate::audio::{InputKind, Recorder, VirtualMic};
use crate::engine::{Leak, Link, MicLevel, Status};
use crate::settings::Settings;

pub const COLUMNS: usize = 44;
/// Blocks per bar: 60 ms.
const PER_BAR: usize = 6;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Bar {
    pub total: f32,
    pub voice: f32,
    /// 0 silence, 1 noise, 2 desktop sound
    pub kind: i32,
    /// Whether callers hear the noise or desktop sound.
    pub passes: bool,
}

/// The last seconds of the mic, as bars.
pub struct Bars {
    pub row: [Bar; COLUMNS],
    waiting: Vec<Meters>,
}

impl Default for Bars {
    fn default() -> Self {
        Self { row: [Bar::default(); COLUMNS], waiting: Vec::new() }
    }
}

/// -60 to 0 dBFS becomes 0 to 1.
fn height(db: f32) -> f32 {
    ((db + 60.0) / 60.0).clamp(0.0, 1.0)
}

impl Bars {
    /// Returns whether the picture changed.
    pub fn add(&mut self, meters: Vec<Meters>, block_leak: bool, remove_noise: bool) -> bool {
        self.waiting.extend(meters);
        let mut changed = false;
        while self.waiting.len() >= PER_BAR {
            let group: Vec<Meters> = self.waiting.drain(..PER_BAR).collect();
            let top = |f: fn(&Meters) -> f32| group.iter().map(f).fold(-100.0, f32::max);
            let (mic, leak, voice, noise) = (top(|m| m.mic), top(|m| m.leak), top(|m| m.voice), top(|m| m.noise));
            // With noise removal off the "voice" still holds the noise.
            let talking = voice > -52.0 && voice > leak - 12.0;
            let voice = if talking { height(voice).max(0.06) } else { 0.0 };
            let kind = if leak > -62.0 && leak > noise - 6.0 {
                2
            } else if noise > -64.0 || (!remove_noise && mic > -64.0) {
                1
            } else {
                0
            };
            let extra = match kind {
                2 => height(leak).max(0.08) * if talking { 0.45 } else { 1.0 },
                1 if !talking => height(mic).max(0.06),
                _ => 0.0,
            };
            let passes = (kind == 2 && !block_leak) || (kind == 1 && !remove_noise);
            self.row.copy_within(1.., 0);
            self.row[COLUMNS - 1] = Bar { total: (voice + extra).min(1.0), voice, kind, passes };
            changed = true;
        }
        changed
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// Show what Solo still needs.
    SetUp,
    /// The system's output or input devices.
    OutputSettings,
    InputSettings,
    BlockLeak,
    /// Move this recorder to the Solo Microphone.
    UseSolo(u32),
    LeakCheck,
    Unmute,
    Settings,
}

impl Action {
    pub fn label(&self) -> &'static str {
        match self {
            Action::SetUp => "Set Up",
            Action::OutputSettings | Action::InputSettings => "Open",
            Action::BlockLeak => "Block",
            Action::UseSolo(_) => "Switch to Solo",
            Action::LeakCheck => "Show Me",
            Action::Unmute => "Unmute",
            Action::Settings => "Settings",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Headline {
    pub title: String,
    pub text: String,
    pub warns: bool,
    pub action: Option<Action>,
}

/// Windows adds the maker in brackets, which only makes sentences long.
fn short(name: &str) -> &str {
    name.split(" (").next().unwrap_or(name)
}

const CAN_SWITCH: bool = cfg!(target_os = "linux");

fn switch(r: &Recorder) -> Option<Action> {
    CAN_SWITCH.then_some(Action::UseSolo(r.id))
}

pub fn headline(status: &Status, settings: &Settings, muted: bool, recorders: &[Recorder]) -> Headline {
    let say = |title: &str, text: String, warns: bool, action: Option<Action>| Headline {
        title: title.into(),
        text,
        warns,
        action,
    };
    let solo = match &status.virtual_mic {
        Some(VirtualMic::Missing) => {
            let text = "Your call app cannot hear Solo yet.".into();
            return say("Finish Setting Up", text, true, Some(Action::SetUp));
        }
        Some(VirtualMic::Ready(name)) => short(name),
        None => "Solo",
    };
    match &status.microphone {
        Link::Failed(why) => return say("No Sound from Your Mic", format!("{why}."), true, None),
        Link::Starting => return say("Starting…", String::new(), false, None),
        Link::On(_) => {}
    }
    if status.sound_goes_to_solo {
        let text = "Your PC plays into the call. Pick your headset as output.".into();
        return say("Callers Hear Your Desktop", text, true, Some(Action::OutputSettings));
    }
    if let Some(r) = recorders.iter().find(|r| r.kind == InputKind::Desktop) {
        let text = format!("{} records from {}.", r.app, r.input);
        return say("Callers Hear Your Desktop", text, true, Some(switch(r).unwrap_or(Action::LeakCheck)));
    }
    if muted {
        return say("Your Mic Is Muted", "Nobody can hear you.".into(), false, Some(Action::Unmute));
    }
    let user = recorders.iter().find(|r| r.kind == InputKind::Solo);
    if let (None, Some(r)) = (user, recorders.iter().find(|r| r.kind == InputKind::Microphone)) {
        let text = format!("In its voice settings, choose {solo}.");
        return say(&format!("{} Skips Solo", r.app), text, true, switch(r));
    }
    let text = match user {
        Some(r) => format!("{} is using {solo}.", r.app),
        None => format!("In your call app, choose {solo}."),
    };
    if status.noise_unavailable && settings.remove_noise {
        return say("Callers Hear Your Room", "Noise removal could not start. Restart Solo.".into(), true, None);
    }
    if settings.block_leak && matches!(status.speaker, Link::Failed(_)) {
        let text = "Solo cannot listen to your headset.".into();
        return say("Desktop Sound Is Not Blocked", text, true, Some(Action::Settings));
    }
    let title = if !settings.block_leak {
        "Callers Hear Your Desktop"
    } else if !settings.remove_noise {
        "Callers Hear Your Room"
    } else {
        "Callers Hear Only You"
    };
    say(title, text, false, None)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Check {
    /// 0 fine, 1 problem, 2 no answer
    pub state: i32,
    pub title: String,
    pub detail: String,
    pub action: Option<Action>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Report {
    pub title: String,
    pub text: String,
    pub leaks: bool,
    pub checks: Vec<Check>,
}

/// Everything the leak check found, worst first in the title.
pub fn report(status: &Status, settings: &Settings, recorders: &[Recorder], leak: Leak, level: MicLevel) -> Report {
    let mut checks = Vec::new();
    let mut add = |state: i32, title: String, detail: String, action: Option<Action>| {
        checks.push(Check { state, title, detail, action })
    };
    let solo = match &status.virtual_mic {
        Some(VirtualMic::Ready(name)) => short(name).to_string(),
        _ => {
            add(1, "Setup".into(), "Your call app cannot hear Solo yet.".into(), Some(Action::SetUp));
            "Solo".into()
        }
    };
    if status.sound_goes_to_solo {
        let detail = "Your PC plays into the call. Pick your headset as output.".into();
        add(1, "Sound Output".into(), detail, Some(Action::OutputSettings));
    }
    let mut seen: Vec<(&str, InputKind)> = Vec::new();
    for r in recorders {
        if seen.contains(&(&r.app, r.kind)) {
            continue;
        }
        seen.push((&r.app, r.kind));
        match r.kind {
            InputKind::Solo => add(0, r.app.clone(), format!("Uses {solo}."), None),
            InputKind::Desktop => {
                add(1, r.app.clone(), format!("Records from {}. Choose {solo} instead.", r.input), switch(r))
            }
            InputKind::Microphone => {
                add(1, r.app.clone(), format!("Uses your mic directly. Choose {solo} instead."), switch(r))
            }
        }
    }
    if recorders.is_empty() {
        add(2, "Call App".into(), "No call is running. Join one and check again.".into(), None);
    }
    match leak {
        Leak::None => add(0, "Headset or Speakers".into(), "Their sound does not reach your mic.".into(), None),
        Leak::Found(db) => {
            let how = if db > -45.0 { "Clearly audible" } else { "Faintly audible" };
            if settings.block_leak {
                add(0, "Headset or Speakers".into(), format!("{how} in your mic. Solo removes it."), None);
            } else {
                let detail = format!("{how} in your mic, and blocking is off.");
                add(1, "Headset or Speakers".into(), detail, Some(Action::BlockLeak));
            }
        }
        Leak::Unknown => {
            add(2, "Headset or Speakers".into(), "The test sound did not play.".into(), None);
        }
    }
    match level {
        MicLevel::Good => add(0, "Mic Level".into(), "Good.".into(), None),
        MicLevel::Quiet if settings.voice > 0 => add(0, "Mic Level".into(), "Quiet. Solo raises it.".into(), None),
        MicLevel::Quiet => add(2, "Mic Level".into(), "Quiet. The Clear voice raises it.".into(), None),
        MicLevel::TooLoud => {
            let detail = "So loud that it distorts. Turn it down.".into();
            add(1, "Mic Level".into(), detail, Some(Action::InputSettings));
        }
        MicLevel::Unknown => add(2, "Mic Level".into(), "Say something, then check again.".into(), None),
    }

    let desktop = recorders.iter().find(|r| r.kind == InputKind::Desktop);
    let direct = recorders.iter().find(|r| r.kind == InputKind::Microphone);
    let (title, text, leaks) = if checks[0].action == Some(Action::SetUp) {
        ("Finish Setting Up".into(), "Your call app cannot hear Solo yet.".into(), true)
    } else if status.sound_goes_to_solo {
        ("Leak Found".to_string(), "Your PC uses Solo's cable as its speaker.".to_string(), true)
    } else if let Some(r) = desktop {
        ("Leak Found".into(), format!("{} listens to an input that records everything your PC plays.", r.app), true)
    } else if let Some(r) = direct {
        let text = format!("Solo cleans your mic, but {} does not listen to it yet.", r.app);
        (format!("{} Skips Solo", r.app), text, true)
    } else {
        match leak {
            Leak::Found(_) if settings.block_leak => {
                let text = "Your headset or speakers reach your mic. Callers do not hear it.";
                ("Leak Found and Blocked".into(), text.into(), false)
            }
            Leak::Found(_) => ("Leak Found".into(), "Your headset or speakers reach your mic.".into(), true),
            _ => ("No Leaks Found".into(), "Callers hear you, and nothing from your PC.".into(), false),
        }
    };
    Report { title, text, leaks, checks }
}

/// Getting what Solo needs, as the setup page shows it.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Getting {
    #[default]
    Idle,
    Downloading(f32),
    Installing,
    Restart,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum StepAction {
    Get,
    Restart,
    UseSolo(u32),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    /// 0 done, 1 to do, 2 waiting for the step before
    pub state: i32,
    pub title: String,
    pub detail: String,
    pub action: Option<StepAction>,
    pub label: &'static str,
    /// Below 0 when nothing is going on.
    pub progress: f32,
}

/// Whether something has to be installed before call apps can hear Solo.
pub fn needs_something(status: &Status) -> bool {
    status.virtual_mic == Some(VirtualMic::Missing)
}

pub fn steps(status: &Status, recorders: &[Recorder], getting: &Getting) -> Vec<Step> {
    let ready = matches!(status.virtual_mic, Some(VirtualMic::Ready(_)));
    let step = |state, title: &str, detail: String| Step {
        state,
        title: title.into(),
        detail,
        action: None,
        label: "",
        progress: -1.0,
    };
    let (name, what) = if cfg!(windows) {
        ("VB-CABLE", "Carries your clean voice to other apps.")
    } else {
        ("PipeWire Sound Service", "Carries your clean voice to other apps.")
    };
    let mut first = step(if ready { 0 } else { 1 }, name, what.into());
    if !ready {
        first.action = Some(StepAction::Get);
        (first.label, first.progress) = match getting {
            Getting::Idle => ("Get", -1.0),
            Getting::Downloading(done) => ("Downloading", *done),
            Getting::Installing => {
                if cfg!(windows) {
                    first.detail = "In the VB-CABLE window, click Install Driver.".into();
                }
                ("Installing", 1.0)
            }
            Getting::Restart => {
                first.action = Some(StepAction::Restart);
                first.detail = "Installed. Restart your PC to finish.".into();
                ("Restart", -1.0)
            }
            Getting::Failed(why) => {
                first.detail = format!("{why}.");
                ("Try Again", -1.0)
            }
        };
    }
    let mic = match &status.microphone {
        Link::On(name) => step(0, "Microphone", format!("{}.", short(name))),
        // Without a sound service the reason would only be a riddle.
        Link::Failed(_) if !ready => step(2, "Microphone", "Comes after the step above.".into()),
        Link::Failed(why) => step(1, "Microphone", format!("{why}. Plug one in, then wait a moment.")),
        Link::Starting => step(2, "Microphone", "Looking for it.".into()),
    };
    let solo = match &status.virtual_mic {
        Some(VirtualMic::Ready(name)) => short(name),
        _ if cfg!(windows) => "CABLE Output",
        _ => "Solo Microphone",
    };
    let app = match recorders.iter().find(|r| r.kind == InputKind::Solo) {
        Some(r) => step(0, "Call App", format!("{} is using {solo}.", r.app)),
        None => {
            let other = recorders.first();
            let detail = match other {
                Some(r) => format!("In {}, choose {solo} as input device.", r.app),
                None => format!("Join a call and choose {solo} as input device. In Discord: Settings, Voice & Video."),
            };
            let mut app = step(if ready { 1 } else { 2 }, "Call App", detail);
            if let (true, true, Some(r)) = (CAN_SWITCH, ready, other) {
                (app.action, app.label) = (Some(StepAction::UseSolo(r.id)), "Switch");
            }
            app
        }
    };
    vec![first, mic, app]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready() -> Status {
        Status {
            microphone: Link::On("Mic".into()),
            speaker: Link::On("Headset".into()),
            virtual_mic: Some(VirtualMic::Ready("Solo Microphone".into())),
            ..Default::default()
        }
    }

    fn app(kind: InputKind) -> Recorder {
        Recorder { id: 7, app: "Discord".into(), input: "Stereo Mix".into(), kind }
    }

    #[test]
    fn headline_names_the_worst_problem() {
        let s = Settings::default();
        let title = |status: &Status, muted, recorders: &[Recorder]| headline(status, &s, muted, recorders).title;
        assert_eq!(title(&ready(), false, &[]), "Callers Hear Only You");
        assert_eq!(title(&ready(), true, &[]), "Your Mic Is Muted");
        assert_eq!(title(&ready(), false, &[app(InputKind::Microphone)]), "Discord Skips Solo");
        assert_eq!(title(&ready(), true, &[app(InputKind::Desktop)]), "Callers Hear Your Desktop");
        let missing = Status { virtual_mic: Some(VirtualMic::Missing), ..ready() };
        assert_eq!(title(&missing, false, &[]), "Finish Setting Up");
        let deaf = Status { speaker: Link::Failed("gone".into()), ..ready() };
        assert_eq!(title(&deaf, false, &[app(InputKind::Solo)]), "Desktop Sound Is Not Blocked");
        let into_call = Status { sound_goes_to_solo: true, ..ready() };
        assert_eq!(title(&into_call, false, &[]), "Callers Hear Your Desktop");
    }

    #[test]
    fn one_app_on_solo_is_enough() {
        let both = [app(InputKind::Microphone), app(InputKind::Solo)];
        let h = headline(&ready(), &Settings::default(), false, &both);
        assert_eq!((h.title.as_str(), h.warns), ("Callers Hear Only You", false));
    }

    #[test]
    fn report_never_claims_success_with_an_open_problem() {
        let off = Settings { block_leak: false, ..Default::default() };
        for (status, settings, recorders, leak) in [
            (ready(), Settings::default(), vec![app(InputKind::Desktop)], Leak::None),
            (ready(), Settings::default(), vec![app(InputKind::Microphone)], Leak::Found(-50.0)),
            (ready(), off, vec![app(InputKind::Solo)], Leak::Found(-50.0)),
            (Status { sound_goes_to_solo: true, ..ready() }, Settings::default(), vec![], Leak::None),
            (Status { virtual_mic: None, ..ready() }, Settings::default(), vec![], Leak::None),
        ] {
            let r = report(&status, &settings, &recorders, leak, MicLevel::Good);
            assert!(r.leaks, "{r:?}");
            assert!(r.checks.iter().any(|c| c.state == 1), "{r:?}");
        }
        let fine = report(&ready(), &Settings::default(), &[app(InputKind::Solo)], Leak::None, MicLevel::Good);
        assert_eq!(fine.title, "No Leaks Found");
        assert!(fine.checks.iter().all(|c| c.state == 0));
    }

    #[test]
    fn steps_follow_what_happens() {
        let missing = Status { virtual_mic: Some(VirtualMic::Missing), ..ready() };
        let states = |s: &Status, r: &[Recorder], g| steps(s, r, &g).iter().map(|s| s.state).collect::<Vec<_>>();
        assert_eq!(states(&missing, &[], Getting::Idle), [1, 0, 2]);
        assert_eq!(states(&ready(), &[app(InputKind::Microphone)], Getting::Idle), [0, 0, 1]);
        assert_eq!(states(&ready(), &[app(InputKind::Solo)], Getting::Idle), [0, 0, 0]);
        let first = |g| steps(&missing, &[], &g).remove(0);
        assert_eq!(first(Getting::Downloading(0.4)).progress, 0.4);
        assert_eq!(first(Getting::Restart).action, Some(StepAction::Restart));
        assert_eq!(first(Getting::Failed("No".into())).label, "Try Again");
        // Once the device shows up, an old failure no longer matters.
        assert_eq!(steps(&ready(), &[], &Getting::Failed("No".into()))[0].action, None);
    }

    #[test]
    fn bars_show_the_leak_only_where_it_is_heard() {
        let quiet = Meters {
            mic: -90.0,
            leak: -100.0,
            voice: -100.0,
            noise: -100.0,
            out: -100.0,
            playback: -100.0,
            clipped: false,
        };
        let leak = Meters { mic: -40.0, leak: -40.0, playback: -20.0, ..quiet };
        let mut bars = Bars::default();
        assert!(bars.add(vec![leak; PER_BAR], true, true));
        let last = COLUMNS - 1;
        assert_eq!((bars.row[last].kind, bars.row[last].passes), (2, false));
        bars.add(vec![leak; PER_BAR], false, true);
        assert!(bars.row[last].passes);
        bars.add(vec![Meters { mic: -20.0, voice: -20.0, out: -18.0, ..quiet }; PER_BAR], true, true);
        assert!(bars.row[last].voice > 0.5);
        assert!(!bars.add(vec![quiet; PER_BAR - 1], true, true));
    }
}
