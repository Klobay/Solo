//! Connects the window and the tray to the engine.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use slint::winit_030::{winit, WinitWindowAccessor};
use slint::{CloseRequestResponse, ComponentHandle, Global, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};

#[cfg(windows)]
use crate::audio::VirtualMic;
use crate::audio::{self, Control, Device, Recorder};
use crate::engine::{Engine, Leak, Link, Preview};
use crate::settings::Settings;
use crate::update::{self, Release};
use crate::view::{self, Action, Bars, Getting, Report, StepAction};
use crate::{system, App as Ui, Bar, CheckRow, MainWindow, Step, Theme, Tray, TrayPanel};

const DAY: u64 = 24 * 60 * 60;
/// How long the leak check listens, for its progress bar.
const CHECK_TIME: f32 = 4.0;
const OWN_FRAME: bool = cfg!(windows);

/// What the worker last saw on this PC.
#[derive(Clone, Default, PartialEq)]
struct Seen {
    microphones: Vec<Device>,
    speakers: Vec<Device>,
    recorders: Vec<Recorder>,
    tray: bool,
}

enum Job {
    UseSolo(u32),
}

#[derive(Clone, Default)]
enum Update {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Found(Release),
    Downloading(f32),
    Failed(String),
}

struct Models {
    bars: Rc<VecModel<Bar>>,
    steps: Rc<VecModel<Step>>,
    microphones: Rc<VecModel<SharedString>>,
    speakers: Rc<VecModel<SharedString>>,
    checks: Rc<VecModel<CheckRow>>,
}

pub struct App {
    window: MainWindow,
    /// Added once the desktop is ready for it.
    tray: RefCell<Option<Tray>>,
    panel: Option<TrayPanel>,
    panel_closed: Cell<Option<Instant>>,
    engine: Engine,
    settings: RefCell<Settings>,
    muted: Cell<bool>,
    seen: Arc<Mutex<Seen>>,
    jobs: Sender<Job>,
    models: Models,
    bars: RefCell<Bars>,
    subline_action: RefCell<Option<Action>>,
    report: RefCell<Report>,
    /// Since when a device has been failing.
    failing: Cell<Option<Instant>>,
    check_started: Cell<Option<Instant>>,
    leak: Cell<Option<Leak>>,
    update: RefCell<Update>,
    getting: RefCell<Getting>,
    /// The setup page opens by itself once.
    setup_offered: Cell<bool>,
    fast: Timer,
    slow: Timer,
}

thread_local! {
    static APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) };
}

/// Runs `f` on the window's thread, from any thread.
fn on_ui(f: impl FnOnce(&Rc<App>) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(app) = APP.with(|a| a.borrow().clone()) {
            f(&app);
        }
    });
}

/// Makes `model` equal to `new` and touches only the rows that differ, so that
/// the window redraws and animates nothing else.
fn sync<T: Clone + PartialEq + 'static>(model: &VecModel<T>, new: Vec<T>) {
    while model.row_count() > new.len() {
        model.remove(model.row_count() - 1);
    }
    for (i, value) in new.into_iter().enumerate() {
        match model.row_data(i) {
            None => model.push(value),
            Some(old) if old != value => model.set_row_data(i, value),
            _ => {}
        }
    }
}

fn model<T: Clone + 'static>() -> Rc<VecModel<T>> {
    Rc::new(VecModel::default())
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |t| t.as_secs())
}

/// Looks at devices and call apps every two seconds, away from the window's thread.
fn start_worker(seen: Arc<Mutex<Seen>>) -> Sender<Job> {
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        audio::init_thread();
        let mut control: Option<Control> = None;
        let mut tray = false;
        loop {
            tray = tray || system::has_tray();
            let look = |c: &mut Control| {
                anyhow::Ok(Seen {
                    microphones: c.microphones()?,
                    speakers: c.speakers()?,
                    recorders: c.recorders()?,
                    tray,
                })
            };
            if control.is_none() {
                control = Control::new().ok();
            }
            match control.as_mut().map(look) {
                Some(Ok(new)) => *seen.lock().unwrap() = new,
                Some(Err(e)) => {
                    log::warn!("looking for devices: {e:#}");
                    control = None;
                }
                None => {}
            }
            match receive.recv_timeout(Duration::from_secs(2)) {
                Ok(Job::UseSolo(id)) => {
                    if let Some(Err(e)) = control.as_mut().map(|c| c.use_solo(id)) {
                        log::warn!("switching an app to Solo: {e:#}");
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    });
    send
}

pub fn run(hidden: bool) -> Result<()> {
    // Drawing on the CPU needs a third of the memory of a graphics driver, and a
    // small window with few moving parts costs next to nothing.
    slint::BackendSelector::new()
        .renderer_name("software".into())
        .with_winit_window_attributes_hook(|attributes| {
            #[cfg(windows)]
            let attributes = {
                use winit::platform::windows::WindowAttributesExtWindows;
                attributes.with_undecorated_shadow(true)
            };
            attributes
        })
        .select()?;
    let _ = slint::set_xdg_app_id("solo");

    let settings = Settings::load();
    let seen = Arc::new(Mutex::new(Seen::default()));
    let app = Rc::new(App {
        window: MainWindow::new()?,
        tray: Default::default(),
        panel: if cfg!(windows) { Some(TrayPanel::new()?) } else { None },
        panel_closed: Cell::new(None),
        engine: Engine::start(settings.engine_config(false)),
        settings: RefCell::new(settings),
        muted: Cell::new(false),
        jobs: start_worker(seen.clone()),
        seen,
        models: Models { bars: model(), steps: model(), microphones: model(), speakers: model(), checks: model() },
        bars: Default::default(),
        subline_action: RefCell::new(None),
        report: Default::default(),
        failing: Cell::new(None),
        check_started: Cell::new(None),
        leak: Cell::new(None),
        update: Default::default(),
        getting: Default::default(),
        setup_offered: Cell::new(false),
        fast: Timer::default(),
        slow: Timer::default(),
    });
    APP.with(|a| *a.borrow_mut() = Some(app.clone()));

    app.connect();
    app.show_settings();
    app.show_update();
    app.tick_slow();
    app.slow.start(TimerMode::Repeated, Duration::from_millis(500), || on_app(App::tick_slow));
    if !hidden {
        app.show();
    }
    // By now the installer that may have started this version has ended.
    Timer::single_shot(Duration::from_secs(5), || {
        on_app(|a| {
            if !matches!(*a.update.borrow(), Update::Downloading(_)) {
                update::clean_up();
            }
        })
    });
    let result = slint::run_event_loop_until_quit();
    // Dropping the app stops the engine, which takes the virtual mic away again.
    APP.with(|a| a.borrow_mut().take());
    result.map_err(Into::into)
}

fn on_app(f: impl FnOnce(&Rc<App>)) {
    if let Some(app) = APP.with(|a| a.borrow().clone()) {
        f(&app);
    }
}

/// Shows the window from another thread, for a second start of Solo.
pub fn show_window() {
    on_ui(App::show);
}

impl App {
    fn ui(&self) -> Ui<'_> {
        Ui::get(&self.window)
    }

    fn connect(self: &Rc<Self>) {
        let ui = self.ui();
        ui.set_version(update::current().to_string().into());
        ui.set_bars(ModelRc::from(self.models.bars.clone()));
        ui.set_steps(ModelRc::from(self.models.steps.clone()));
        ui.set_microphones(ModelRc::from(self.models.microphones.clone()));
        ui.set_speakers(ModelRc::from(self.models.speakers.clone()));
        ui.set_can_uninstall(update::own_setup().is_some());
        ui.set_checks(ModelRc::from(self.models.checks.clone()));
        self.window.set_own_frame(OWN_FRAME);
        self.show_bars();

        ui.on_subline_clicked(|| {
            on_app(|a| {
                let action = a.subline_action.borrow().clone();
                a.act(action)
            })
        });
        ui.on_set_block_leak(|on| on_app(|a| a.change(|s| s.block_leak = on)));
        ui.on_set_remove_noise(|on| on_app(|a| a.change(|s| s.remove_noise = on)));
        ui.on_set_voice(|i| on_app(|a| a.change(|s| s.voice = i as u8)));
        ui.on_set_noise_strength(|i| on_app(|a| a.change(|s| s.noise_strength = i as u8)));
        ui.on_set_microphone(|i| {
            on_app(|a| {
                let id = pick(&a.seen.lock().unwrap().microphones, i);
                a.change(|s| s.microphone = id)
            })
        });
        ui.on_set_speaker(|i| {
            on_app(|a| {
                let id = pick(&a.seen.lock().unwrap().speakers, i);
                a.change(|s| s.speaker = id)
            })
        });
        ui.on_set_keep_running(|on| on_app(|a| a.change(|s| s.keep_running = on)));
        ui.on_set_appearance(|i| on_app(|a| a.change(|s| s.appearance = i as u8)));
        ui.on_set_less_motion(|on| on_app(|a| a.change(|s| s.less_motion = on)));
        ui.on_set_auto_update(|on| on_app(|a| a.change(|s| s.auto_update = on)));
        ui.on_set_autostart(|on| {
            on_app(|a| match system::set_autostart(on) {
                Ok(()) => a.change(|s| s.autostart = on),
                Err(e) => log::error!("open at sign-in: {e:#}"),
            })
        });
        ui.on_preview_clicked(|| {
            on_app(|a| match a.engine.preview() {
                Preview::Idle => a.engine.start_preview(),
                _ => a.engine.cancel_preview(),
            })
        });
        ui.on_open_leak_check(|| {
            on_app(|a| {
                a.window.set_page(1);
                a.start_check();
            })
        });
        ui.on_start_check(|| on_app(App::start_check));
        ui.on_check_action(|i| {
            on_app(|a| {
                let action = a.report.borrow().checks.get(i as usize).and_then(|c| c.action.clone());
                a.act(action)
            })
        });
        ui.on_update_clicked(|| on_app(App::update_clicked));
        ui.on_open_notes(|| {
            on_app(|a| {
                if let Update::Found(release) = &*a.update.borrow() {
                    system::open(&release.page);
                }
            })
        });
        ui.on_step_action(|i| on_app(|a| a.step_clicked(i as usize)));
        ui.on_steps_link_clicked(|| system::open(system::CABLE_PAGE));
        if cfg!(windows) {
            ui.set_steps_note("VB-CABLE is donationware by VB-Audio (www.vb-cable.com), with its own licence.".into());
            ui.set_steps_link("Website".into());
        }
        ui.on_uninstall(|| {
            let started = update::own_setup().map(|setup| std::process::Command::new(setup).spawn());
            if let Some(Err(e)) = started {
                log::error!("uninstall: {e}");
            }
        });

        let window = self.window.as_weak();
        ui.on_drag(move || {
            window.unwrap().window().with_winit_window(|w| w.drag_window());
        });
        let window = self.window.as_weak();
        ui.on_minimize(move || window.unwrap().window().set_minimized(true));
        ui.on_close(|| on_app(App::close));
        self.window.window().on_close_requested(|| {
            on_app(App::close);
            CloseRequestResponse::KeepWindowShown
        });

        if let Some(panel) = &self.panel {
            panel.on_toggle_leak(|| on_app(|a| a.change(|s| s.block_leak = !s.block_leak)));
            panel.on_toggle_mute(|| on_app(App::toggle_mute));
            panel.on_open_solo(|| {
                on_app(|a| {
                    a.hide_panel();
                    a.show();
                })
            });
        }
    }

    fn add_tray(self: &Rc<Self>) {
        let tray = match Tray::new() {
            Ok(tray) => tray,
            Err(e) => return log::warn!("no tray icon: {e}"),
        };
        tray.on_open_solo(|| on_app(App::show));
        tray.on_toggle_leak(|| on_app(|a| a.change(|s| s.block_leak = !s.block_leak)));
        tray.on_toggle_mute(|| on_app(App::toggle_mute));
        tray.on_quit(|| {
            let _ = slint::quit_event_loop();
        });
        tray.on_icon_clicked(|| {
            on_app(|a| match &a.panel {
                Some(_) => a.toggle_panel(),
                None => a.show(),
            })
        });
        *self.tray.borrow_mut() = Some(tray);
        self.show_settings();
    }

    /// Changes the settings and passes them on to everything that uses them.
    fn change(self: &Rc<Self>, f: impl FnOnce(&mut Settings)) {
        f(&mut self.settings.borrow_mut());
        self.settings.borrow().save();
        self.apply();
        self.show_settings();
        self.tick_slow();
    }

    fn apply(&self) {
        let config = self.settings.borrow().engine_config(self.muted.get());
        self.engine.configure(|c| *c = config);
    }

    fn toggle_mute(self: &Rc<Self>) {
        self.muted.set(!self.muted.get());
        self.apply();
        self.show_settings();
        self.tick_slow();
    }

    fn act(self: &Rc<Self>, action: Option<Action>) {
        match action {
            Some(Action::SetUp) => self.window.set_page(3),
            Some(Action::OutputSettings) => system::open_sound_settings(true),
            Some(Action::InputSettings) => system::open_sound_settings(false),
            Some(Action::BlockLeak) => self.change(|s| s.block_leak = true),
            Some(Action::UseSolo(id)) => {
                let _ = self.jobs.send(Job::UseSolo(id));
            }
            Some(Action::LeakCheck) => self.ui().invoke_open_leak_check(),
            Some(Action::Settings) => self.window.set_page(2),
            Some(Action::Unmute) if self.muted.get() => self.toggle_mute(),
            Some(Action::Unmute) | None => {}
        }
    }

    fn show(self: &Rc<Self>) {
        // Old levels would rush through the bars.
        self.engine.take_meters();
        if let Err(e) = self.window.show() {
            log::error!("cannot show the window: {e}");
            return;
        }
        let window = self.window.window();
        window.set_minimized(false);
        window.with_winit_window(|w| w.focus_window());
        self.fast.start(TimerMode::Repeated, Duration::from_millis(30), || on_app(App::tick_fast));
        #[cfg(windows)]
        Timer::single_shot(Duration::from_millis(1), || {
            on_app(|a| {
                if let Some(handle) = window_handle(a.window.window()) {
                    system::round_corners(handle);
                }
            })
        });
        self.tick_slow();
    }

    fn close(self: &Rc<Self>) {
        if self.settings.borrow().keep_running {
            self.fast.stop();
            self.engine.cancel_preview();
            let _ = self.window.hide();
            self.window.set_page(0);
        } else {
            let _ = slint::quit_event_loop();
        }
    }

    fn show_settings(&self) {
        let s = self.settings.borrow();
        let ui = self.ui();
        ui.set_muted(self.muted.get());
        ui.set_block_leak(s.block_leak);
        ui.set_remove_noise(s.remove_noise);
        ui.set_voice(s.voice.min(2).into());
        ui.set_noise_strength(s.noise_strength.min(2).into());
        ui.set_autostart(s.autostart);
        ui.set_keep_running(s.keep_running);
        ui.set_appearance(s.appearance.min(2).into());
        ui.set_less_motion(s.less_motion);
        ui.set_auto_update(s.auto_update);
        let theme = Theme::get(&self.window);
        theme.set_appearance(s.appearance.into());
        theme.set_reduce_motion(s.less_motion);
        if let Some(tray) = &*self.tray.borrow() {
            tray.set_block_leak(s.block_leak);
            tray.set_muted(self.muted.get());
        }
        if let Some(panel) = &self.panel {
            panel.set_appearance(s.appearance.into());
            panel.set_reduce_motion(s.less_motion);
            panel.set_block_leak(s.block_leak);
            panel.set_muted(self.muted.get());
        }
    }

    /// Twice a second: words, lists and the report.
    fn tick_slow(self: &Rc<Self>) {
        let status = self.engine.status();
        let seen = self.seen.lock().unwrap().clone();
        if seen.tray && self.tray.borrow().is_none() {
            self.add_tray();
        }
        let ui = self.ui();
        ui.set_has_tray(seen.tray);
        {
            let s = self.settings.borrow();
            let h = view::headline(&status, &s, self.muted.get(), &seen.recorders);
            // Streams reopen within a second or two after a device change. No alarm for that.
            let failed = matches!(status.microphone, Link::Failed(_)) || matches!(status.speaker, Link::Failed(_));
            let since = failed.then(|| self.failing.get().unwrap_or_else(Instant::now));
            self.failing.set(since);
            let h = Some(h).filter(|_| since.is_none_or(|t| t.elapsed() > Duration::from_millis(2500)));
            if let Some(h) = h {
                if let Some(tray) = &*self.tray.borrow() {
                    tray.set_status(h.title.as_str().into());
                }
                if let Some(panel) = &self.panel {
                    panel.set_headline(h.title.as_str().into());
                    panel.set_subline(h.text.as_str().into());
                }
                ui.set_headline(h.title.into());
                ui.set_subline(h.text.into());
                ui.set_subline_warns(h.warns);
                ui.set_subline_action(h.action.as_ref().map_or("", Action::label).into());
                *self.subline_action.borrow_mut() = h.action;
            }

            let (names, current) = choices(&seen.microphones, s.microphone.as_deref(), &status.microphone);
            sync(&self.models.microphones, names);
            ui.set_microphone(current);
            let (names, current) = choices(&seen.speakers, s.speaker.as_deref(), &status.speaker);
            sync(&self.models.speakers, names);
            ui.set_speaker(current);
            let delay = match status.delay_ms {
                0 => String::new(),
                ms => format!("Cleaning takes {ms} ms."),
            };
            ui.set_delay(delay.into());

            let getting = self.getting.borrow();
            let steps = view::steps(&status, &seen.recorders, &getting);
            ui.set_steps_done(steps.iter().all(|s| s.state == 0));
            let rows = steps.into_iter().map(|s| Step {
                state: s.state,
                title: s.title.into(),
                detail: s.detail.into(),
                action: s.label.into(),
                progress: s.progress,
            });
            sync(&self.models.steps, rows.collect());

            if let (Some(leak), None) = (self.leak.get(), self.check_started.get()) {
                let report = view::report(&status, &s, &seen.recorders, leak, self.engine.mic_level());
                if *self.report.borrow() != report {
                    self.show_report(report);
                }
            }
        }
        if view::needs_something(&status) && self.window.window().is_visible() && !self.setup_offered.replace(true) {
            self.window.set_page(3);
        }
        self.check_daily();
    }

    /// While the window is open: bars and progress.
    fn tick_fast(self: &Rc<Self>) {
        let meters = self.engine.take_meters();
        let window = self.window.window();
        if !window.is_visible() || window.is_minimized() {
            return;
        }
        let changed = {
            let s = self.settings.borrow();
            self.bars.borrow_mut().add(meters, s.block_leak, s.remove_noise)
        };
        if changed && self.window.get_page() == 0 {
            self.show_bars();
        }
        let ui = self.ui();
        let (label, progress) = match self.engine.preview() {
            Preview::Idle => ("Record", -1.0),
            Preview::Recording(done) => ("Talk Now", done),
            Preview::PlayingBefore => ("Without Solo", -1.0),
            Preview::PlayingAfter => ("With Solo", -1.0),
        };
        ui.set_preview_label(label.into());
        ui.set_preview_progress(progress);
        if let Some(start) = self.check_started.get() {
            ui.set_check_progress((start.elapsed().as_secs_f32() / CHECK_TIME).min(1.0));
        }
    }

    fn show_bars(&self) {
        let bars = self.bars.borrow();
        let convert = |b: &view::Bar| Bar { total: b.total, voice: b.voice, kind: b.kind, passes: b.passes };
        sync(&self.models.bars, bars.row.iter().map(convert).collect());
    }

    fn start_check(self: &Rc<Self>) {
        if self.check_started.get().is_some() {
            return;
        }
        self.engine.cancel_preview();
        self.check_started.set(Some(Instant::now()));
        let ui = self.ui();
        ui.set_check_progress(0.0);
        ui.set_checking(true);
        ui.set_check_title("Looking for Leaks".into());
        ui.set_check_text("You will hear a short sound. Stay quiet until it ends.".into());
        let probe = self.engine.leak_probe();
        std::thread::spawn(move || {
            let leak = probe();
            on_ui(move |a| {
                a.check_started.set(None);
                a.leak.set(Some(leak));
                // Shown even when nothing changed since the last check.
                *a.report.borrow_mut() = Report::default();
                a.tick_slow();
                a.ui().set_checking(false);
            });
        });
    }

    fn show_report(&self, report: Report) {
        let ui = self.ui();
        ui.set_check_title(report.title.as_str().into());
        ui.set_check_text(report.text.as_str().into());
        ui.set_check_state(report.leaks.into());
        let rows = report.checks.iter().map(|c| CheckRow {
            state: c.state,
            title: c.title.as_str().into(),
            detail: c.detail.as_str().into(),
            action: c.action.as_ref().map_or("", Action::label).into(),
        });
        sync(&self.models.checks, rows.collect());
        *self.report.borrow_mut() = report;
    }

    // Setting up

    fn step_clicked(self: &Rc<Self>, i: usize) {
        let status = self.engine.status();
        let recorders = self.seen.lock().unwrap().recorders.clone();
        let step = view::steps(&status, &recorders, &self.getting.borrow()).into_iter().nth(i);
        match step.and_then(|s| s.action) {
            Some(StepAction::Get) => self.get_needed(),
            Some(StepAction::Restart) => system::restart_pc(),
            Some(StepAction::UseSolo(id)) => {
                let _ = self.jobs.send(Job::UseSolo(id));
            }
            None => {}
        }
    }

    fn set_getting(self: &Rc<Self>, state: Getting) {
        *self.getting.borrow_mut() = state;
        self.tick_slow();
    }

    /// Downloads and installs what call apps need to hear Solo.
    fn get_needed(self: &Rc<Self>) {
        if matches!(*self.getting.borrow(), Getting::Downloading(_) | Getting::Installing) {
            return;
        }
        self.set_getting(if cfg!(windows) { Getting::Downloading(0.0) } else { Getting::Installing });
        std::thread::spawn(|| {
            let state = match install_needed() {
                Ok(solo_needs::Outcome::Ready) => Getting::Idle,
                Ok(solo_needs::Outcome::Restart) => Getting::Restart,
                Err(e) => {
                    log::warn!("getting what is needed: {e:#}");
                    Getting::Failed(e.to_string())
                }
            };
            on_ui(move |a| a.set_getting(state));
        });
    }

    // Updates

    fn check_daily(self: &Rc<Self>) {
        let due = {
            let s = self.settings.borrow();
            s.auto_update && now().abs_diff(s.last_check) > DAY
        };
        if due && update::configured() && matches!(*self.update.borrow(), Update::Idle | Update::UpToDate) {
            self.check_updates(true);
        }
    }

    fn check_updates(self: &Rc<Self>, quietly: bool) {
        {
            let mut s = self.settings.borrow_mut();
            s.last_check = now();
            s.save();
        }
        self.set_update(Update::Checking);
        std::thread::spawn(move || {
            let next = match update::check() {
                Ok(Some(release)) => Update::Found(release),
                Ok(None) => Update::UpToDate,
                Err(e) => {
                    log::warn!("update check: {e:#}");
                    // Nobody asked, so a missing connection is no news.
                    if quietly {
                        Update::Idle
                    } else {
                        Update::Failed(
                            "GitHub did not answer. Check your internet connection, or try again later.".into(),
                        )
                    }
                }
            };
            on_ui(move |a| a.set_update(next));
        });
    }

    fn update_clicked(self: &Rc<Self>) {
        let state = self.update.borrow().clone();
        match state {
            Update::Checking | Update::Downloading(_) => {}
            Update::Found(Release { installer: Some(installer), .. }) if update::own_setup().is_some() => {
                self.set_update(Update::Downloading(0.0));
                std::thread::spawn(move || {
                    let mut shown = 0.0;
                    let file = update::download(&installer, |done| {
                        if done - shown > 0.01 {
                            shown = done;
                            on_ui(move |a| a.set_update(Update::Downloading(done)));
                        }
                    });
                    // It waits for this copy to close, then starts the new one.
                    let started = file.and_then(|f| Ok(std::process::Command::new(f).arg("--update").spawn()?));
                    match started {
                        Ok(_) => {
                            let _ = slint::quit_event_loop();
                        }
                        Err(e) => {
                            log::error!("update: {e:#}");
                            let text = format!("{e}. Nothing was changed.");
                            on_ui(move |a| a.set_update(Update::Failed(text)));
                        }
                    }
                });
            }
            Update::Found(release) => system::open(&release.page),
            Update::Idle | Update::UpToDate | Update::Failed(_) => self.check_updates(false),
        }
    }

    fn set_update(&self, state: Update) {
        *self.update.borrow_mut() = state;
        self.show_update();
    }

    fn show_update(&self) {
        let version = update::current();
        let this = format!("Solo {version}");
        let state = self.update.borrow();
        let (title, text, action) = match &*state {
            _ if !update::configured() => (this, "This build has nowhere to look for updates yet.".into(), "Check"),
            Update::Idle => (this, "Free updates come from GitHub.".to_string(), "Check"),
            Update::Checking => (this, "Looking for a newer version…".into(), "Checking"),
            Update::UpToDate => ("Solo Is Up to Date".into(), format!("You have version {version}."), "Check"),
            Update::Found(r) => {
                let direct = r.installer.is_some() && update::own_setup().is_some();
                let action = if direct { "Update" } else { "Download" };
                (format!("Solo {} Is Available", r.version), format!("You have version {version}."), action)
            }
            Update::Downloading(_) => ("Downloading".into(), "Solo restarts by itself.".into(), "Updating"),
            Update::Failed(why) => ("Update Failed".into(), why.clone(), "Try Again"),
        };
        let ui = self.ui();
        ui.set_update_title(title.into());
        ui.set_update_text(text.into());
        ui.set_update_action(action.into());
        ui.set_update_busy(!update::configured() || matches!(*state, Update::Checking | Update::Downloading(_)));
        ui.set_update_progress(if let Update::Downloading(done) = *state { done } else { -1.0 });
        ui.set_update_waiting(matches!(*state, Update::Found(_) | Update::Downloading(_)));
    }

    // The panel above the Windows taskbar

    fn toggle_panel(self: &Rc<Self>) {
        let Some(panel) = &self.panel else { return };
        // A click on the icon takes the focus from the open panel first, which closes it.
        let just_closed = self.panel_closed.get().is_some_and(|t| t.elapsed() < Duration::from_millis(300));
        if panel.window().is_visible() || just_closed {
            self.hide_panel();
            return;
        }
        if panel.show().is_err() {
            return;
        }
        let window = panel.window();
        window.on_winit_window_event(|_, event| {
            if matches!(event, winit::event::WindowEvent::Focused(false)) {
                on_app(App::hide_panel);
            }
            slint::winit_030::EventResult::Propagate
        });
        Timer::single_shot(Duration::from_millis(1), || {
            on_app(|a| {
                let Some(panel) = &a.panel else { return };
                let window = panel.window();
                #[cfg(windows)]
                {
                    if let Some(handle) = window_handle(window) {
                        system::round_corners(handle);
                    }
                    if let Some((_, _, right, bottom)) = system::work_area() {
                        let (size, gap) = (window.size(), (12.0 * window.scale_factor()) as i32);
                        let (x, y) = (right - size.width as i32 - gap, bottom - size.height as i32 - gap);
                        window.set_position(slint::PhysicalPosition::new(x, y));
                    }
                }
                window.with_winit_window(|w| {
                    #[cfg(windows)]
                    winit::platform::windows::WindowExtWindows::set_skip_taskbar(w, true);
                    w.focus_window();
                });
                panel.set_open(true);
            })
        });
    }

    fn hide_panel(self: &Rc<Self>) {
        let Some(panel) = &self.panel else { return };
        if panel.window().is_visible() {
            panel.set_open(false);
            let _ = panel.hide();
            self.panel_closed.set(Some(Instant::now()));
        }
    }
}

#[cfg(windows)]
fn window_handle(window: &slint::Window) -> Option<windows::Win32::Foundation::HWND> {
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    window
        .with_winit_window(|w| match w.window_handle().ok()?.as_raw() {
            RawWindowHandle::Win32(h) => Some(windows::Win32::Foundation::HWND(h.hwnd.get() as *mut _)),
            _ => None,
        })
        .flatten()
}

#[cfg(windows)]
fn install_needed() -> Result<solo_needs::Outcome> {
    audio::init_thread();
    let present = || Control::new().and_then(|mut c| c.prepare_virtual_mic()).is_ok_and(|v| v != VirtualMic::Missing);
    let mut shown = 0.0;
    solo_needs::install_cable(present, |done| {
        if done - shown > 0.02 || done >= 1.0 {
            shown = done;
            let state = if done < 1.0 { Getting::Downloading(done) } else { Getting::Installing };
            on_ui(move |a| a.set_getting(state));
        }
    })
}

#[cfg(target_os = "linux")]
fn install_needed() -> Result<solo_needs::Outcome> {
    solo_needs::install_sound_service()
}

/// Names for a device menu, whose first entry follows the system, and the current entry.
fn choices(devices: &[Device], wanted: Option<&str>, link: &Link) -> (Vec<SharedString>, i32) {
    let current = wanted.and_then(|id| devices.iter().position(|d| d.id == id));
    let automatic = match (current, link) {
        (None, Link::On(name)) => format!("Automatic ({name})").into(),
        _ => "Automatic".into(),
    };
    let names = std::iter::once(automatic).chain(devices.iter().map(|d| d.name.as_str().into())).collect();
    (names, current.map_or(0, |i| i as i32 + 1))
}

fn pick(devices: &[Device], entry: i32) -> Option<String> {
    let i = usize::try_from(entry).ok()?.checked_sub(1)?;
    devices.get(i).map(|d| d.id.clone())
}
