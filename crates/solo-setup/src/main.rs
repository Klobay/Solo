//! Installs, updates and removes Solo, for the current user only.
//!
//! With files attached (see `payload`) this program installs them. Without, it
//! is the uninstaller that lies next to Solo.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

slint::include_modules!();

mod payload;
#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod system;
#[cfg(windows)]
#[path = "windows.rs"]
mod system;

use std::cell::RefCell;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::rc::Rc;
use std::time::Duration;

use anyhow::{Context, Result};
use payload::Payload;
use slint::winit_030::WinitWindowAccessor;

/// Everything `install` puts into Solo's folder, apart from the uninstaller.
const FILES: [&str; 4] = [system::PROGRAM, "LICENSE.txt", "THIRD-PARTY.txt", "solo.svg"];

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Install,
    /// Started by Solo itself: no questions, and the new version opens at the end.
    Update,
    Uninstall,
    /// The download was cut off.
    Damaged,
}

fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("solo_setup=info,solo_needs=info"))
        .init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |flag: &str| args.iter().any(|a| a == flag);
    let own = std::env::current_exe()?;
    let has_payload = matches!(Payload::open(&own), Ok(Some(_)));
    let uninstaller = own.file_name().is_some_and(|n| n.to_string_lossy().starts_with("uninstall"));
    let mode = match (has_payload, uninstaller) {
        (true, _) if has("--update") => Mode::Update,
        (true, _) => Mode::Install,
        (false, true) => Mode::Uninstall,
        (false, false) => Mode::Damaged,
    };
    if has("--silent") {
        return match mode {
            Mode::Uninstall => uninstall(false, |_| {}),
            Mode::Damaged => anyhow::bail!("The installer is damaged"),
            _ => install(|_| {}).map(|_| ()),
        };
    }
    window(mode)
}

/// Returns the installed program.
fn install(progress: impl Fn(f32)) -> Result<PathBuf> {
    let folder = system::install_folder()?;
    let mut payload = Payload::open(&std::env::current_exe()?)?.context("The installer is damaged")?;
    #[cfg(target_os = "linux")]
    if !solo_needs::libraries_present() {
        solo_needs::install_libraries()?;
    }
    system::stop_solo(&folder)?;
    fs::create_dir_all(&folder).with_context(|| format!("Cannot create {}", folder.display()))?;
    payload.unpack(&folder, |p| progress(p * 0.95))?;
    // An update started from the old uninstaller's folder may still hold it.
    let uninstaller = folder.join(system::UNINSTALLER);
    if uninstaller.exists() {
        system::remove_uninstaller(&uninstaller);
    }
    payload.write_program(&uninstaller)?;
    system::register(&folder)?;
    progress(1.0);
    Ok(folder.join(system::PROGRAM))
}

fn uninstall(with_settings: bool, progress: impl Fn(f32)) -> Result<()> {
    let folder = system::install_folder()?;
    system::stop_solo(&folder)?;
    progress(0.3);
    system::unregister()?;
    for file in FILES {
        let _ = fs::remove_file(folder.join(file));
    }
    progress(0.7);
    system::remove_uninstaller(&folder.join(system::UNINSTALLER));
    // Fails, and leaves the folder, when someone keeps files of their own there.
    let _ = fs::remove_dir(&folder);
    if with_settings {
        if let Some(config) = dirs::config_dir() {
            let _ = fs::remove_file(config.join("solo").join("settings.json"));
            let _ = fs::remove_dir(config.join("solo"));
        }
    }
    progress(1.0);
    Ok(())
}

/// What the main button does next.
#[derive(Clone, PartialEq)]
enum Next {
    Work,
    Open(PathBuf),
    Close,
}

fn window(mode: Mode) -> Result<()> {
    slint::BackendSelector::new()
        .renderer_name("software".into())
        .with_winit_window_attributes_hook(|attributes| {
            #[cfg(windows)]
            let attributes = {
                use slint::winit_030::winit::platform::windows::WindowAttributesExtWindows;
                attributes.with_undecorated_shadow(true)
            };
            attributes
        })
        .select()?;
    let _ = slint::set_xdg_app_id("solo");
    let ui = SetupWindow::new()?;
    ui.set_own_frame(cfg!(windows));
    let next = Rc::new(RefCell::new(Next::Work));
    let version = env!("CARGO_PKG_VERSION");
    match mode {
        Mode::Install => {
            ui.set_heading("Solo".into());
            ui.set_text("Callers hear you, and nothing else from your PC.".into());
            ui.set_action("Install".into());
            ui.set_fine_print(format!("Version {version}. For your account only, no password needed.").into());
        }
        Mode::Update => {}
        Mode::Uninstall => {
            ui.set_heading("Uninstall Solo?".into());
            ui.set_text("Your call app will need your real microphone again.".into());
            ui.set_action("Uninstall".into());
            ui.set_second_action("Cancel".into());
            ui.set_danger(true);
            ui.set_asks_settings(true);
        }
        Mode::Damaged => {
            fail(&ui, "The installer is damaged. Please download it again.");
            ui.set_action("Close".into());
            *next.borrow_mut() = Next::Close;
        }
    }

    let weak = ui.as_weak();
    let button = next.clone();
    ui.on_act(move || {
        let ui = weak.unwrap();
        let what = button.borrow().clone();
        match what {
            Next::Work => work(&ui, mode, button.clone()),
            Next::Open(program) => {
                open(&program);
                let _ = slint::quit_event_loop();
            }
            Next::Close => {
                let _ = slint::quit_event_loop();
            }
        }
    });
    let close = || {
        let _ = slint::quit_event_loop();
    };
    ui.on_second(close);
    let weak = ui.as_weak();
    // Stopping halfway would leave a broken copy behind.
    ui.on_dismiss(move || {
        if weak.unwrap().get_phase() != 1 {
            close();
        }
    });
    let weak = ui.as_weak();
    ui.window().on_close_requested(move || {
        weak.unwrap().invoke_dismiss();
        slint::CloseRequestResponse::KeepWindowShown
    });
    let weak = ui.as_weak();
    ui.on_drag(move || {
        weak.unwrap().window().with_winit_window(|w| w.drag_window());
    });

    ui.show()?;
    let weak = ui.as_weak();
    slint::Timer::single_shot(Duration::from_millis(1), move || {
        let ui = weak.unwrap();
        #[cfg(windows)]
        if let Some(handle) = window_handle(ui.window()) {
            system::round_corners(handle);
        }
        if mode == Mode::Update {
            ui.invoke_act();
        }
    });
    slint::run_event_loop_until_quit()?;
    Ok(())
}

fn fail(ui: &SetupWindow, why: &str) {
    ui.set_phase(3);
    ui.set_heading("That Did Not Work".into());
    ui.set_text(why.into());
    ui.set_action("Try Again".into());
    ui.set_danger(false);
    ui.set_second_action("".into());
}

/// Installs, updates or removes on another thread while the window shows how far it is.
fn work(ui: &SetupWindow, mode: Mode, next: Rc<RefCell<Next>>) {
    ui.set_phase(1);
    ui.set_progress(0.0);
    ui.set_fine_print("".into());
    ui.set_heading(
        match mode {
            Mode::Uninstall => "Uninstalling Solo",
            Mode::Update => "Updating Solo",
            _ => "Installing Solo",
        }
        .into(),
    );
    ui.set_text(if mode == Mode::Update { "Solo opens again by itself." } else { "This takes a few seconds." }.into());

    let weak = ui.as_weak();
    let progress = move |share: f32| {
        let _ = weak.upgrade_in_event_loop(move |ui| ui.set_progress(share));
    };
    let with_settings = ui.get_delete_settings();
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let result = match mode {
            Mode::Uninstall => uninstall(with_settings, progress).map(|()| None),
            _ => install(progress).map(Some),
        };
        // Lets the bar reach its end.
        std::thread::sleep(Duration::from_millis(450));
        let _ = send.send(result);
    });

    let weak = ui.as_weak();
    let timer = Rc::new(slint::Timer::default());
    let keep = timer.clone();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(50), move || {
        let Ok(result) = receive.try_recv() else { return };
        keep.stop();
        let ui = weak.unwrap();
        match result {
            Ok(program) => {
                if let (Mode::Update, Some(program)) = (mode, &program) {
                    open(program);
                    let _ = slint::quit_event_loop();
                    return;
                }
                ui.set_phase(2);
                ui.set_danger(false);
                ui.set_second_action("".into());
                *next.borrow_mut() = match program {
                    Some(program) => {
                        ui.set_heading("Solo Is Installed".into());
                        ui.set_text("Solo now helps you connect it to your call app.".into());
                        ui.set_action("Open Solo".into());
                        Next::Open(program)
                    }
                    None => {
                        ui.set_heading("Solo Is Uninstalled".into());
                        ui.set_text("Now choose your microphone in your call app.".into());
                        if cfg!(windows) {
                            ui.set_fine_print("VB-CABLE stays. You can remove it in the Windows settings.".into());
                        }
                        ui.set_action("Done".into());
                        Next::Close
                    }
                };
            }
            Err(e) => {
                log::error!("{e:#}");
                fail(&ui, &format!("{e}."));
            }
        }
    });
}

fn open(program: &PathBuf) {
    if let Err(e) = Command::new(program).spawn() {
        log::error!("cannot open Solo: {e}");
    }
}

#[cfg(windows)]
fn window_handle(window: &slint::Window) -> Option<windows::Win32::Foundation::HWND> {
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    window
        .with_winit_window(|w| match w.window_handle().ok()?.as_raw() {
            RawWindowHandle::Win32(h) => Some(windows::Win32::Foundation::HWND(h.hwnd.get() as *mut _)),
            _ => None,
        })
        .flatten()
}
