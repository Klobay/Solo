//! Small jobs that differ between Windows and Linux.

use anyhow::Result;

/// VB-CABLE's home, where people can pay its author.
pub const CABLE_PAGE: &str = "https://vb-audio.com/Cable/";

#[cfg(target_os = "linux")]
mod os {
    use super::*;
    use std::io::{Read, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::process::Command;

    pub fn open(target: &str) {
        if let Err(e) = Command::new("xdg-open").arg(target).spawn() {
            log::warn!("cannot open {target}: {e}");
        }
    }

    pub fn open_sound_settings(_output: bool) {
        let found = ["pavucontrol", "gnome-control-center sound", "systemsettings kcm_pulseaudio", "xfce4-mixer"]
            .iter()
            .any(|line| {
                let mut words = line.split(' ');
                Command::new(words.next().unwrap()).args(words).spawn().is_ok()
            });
        if !found {
            log::warn!("no sound settings app found");
        }
    }

    pub fn restart_pc() {
        if let Err(e) = Command::new("systemctl").arg("reboot").spawn() {
            log::warn!("cannot restart: {e}");
        }
    }

    /// Whether the desktop shows tray icons. Right after sign-in it may not yet,
    /// and GNOME needs an extension for it.
    pub fn has_tray() -> bool {
        let ask = || -> zbus::Result<bool> {
            let bus = zbus::blocking::Connection::session()?;
            let dbus = zbus::blocking::fdo::DBusProxy::new(&bus)?;
            Ok(dbus.name_has_owner("org.kde.StatusNotifierWatcher".try_into()?)?)
        };
        ask().unwrap_or(false)
    }

    pub fn set_autostart(on: bool) -> Result<()> {
        let folder = dirs::config_dir().ok_or_else(|| anyhow::anyhow!("no config folder"))?.join("autostart");
        let file = folder.join("solo.desktop");
        if on {
            std::fs::create_dir_all(&folder)?;
            let exe = std::env::current_exe()?;
            let exe = exe.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"");
            std::fs::write(
                file,
                format!("[Desktop Entry]\nType=Application\nName=Solo\nExec=\"{exe}\" --hidden\nIcon=solo\nTerminal=false\n"),
            )?;
        } else if file.exists() {
            std::fs::remove_file(file)?;
        }
        Ok(())
    }

    /// Returns `false` when Solo already runs. That copy shows its window instead.
    pub fn claim_single_instance(show: impl Fn() + Send + 'static) -> bool {
        let folder = dirs::runtime_dir().unwrap_or_else(std::env::temp_dir);
        let path = folder.join(format!("solo-{}.sock", std::env::var("USER").unwrap_or_default()));
        if let Ok(mut other) = UnixStream::connect(&path) {
            let _ = other.write_all(b"show");
            return false;
        }
        // Left over from a crash.
        let _ = std::fs::remove_file(&path);
        let Ok(listener) = UnixListener::bind(&path) else { return true };
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut word = [0; 4];
                match stream.read_exact(&mut word) {
                    Ok(()) if &word == b"show" => show(),
                    // The installer makes room for a new version.
                    Ok(()) if &word == b"quit" => {
                        let _ = slint::quit_event_loop();
                    }
                    _ => {}
                }
            }
        });
        true
    }
}

#[cfg(windows)]
mod os {
    use super::*;
    use windows::core::{w, HSTRING, PCWSTR};
    use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, HWND, RECT};
    use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND};
    use windows::Win32::System::Registry::{RegDeleteKeyValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ};
    use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject, INFINITE};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_GETWORKAREA, SW_SHOWNORMAL};

    const RUN: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");

    fn shell(file: &str, args: &str) {
        let (file, args) = (HSTRING::from(file), HSTRING::from(args));
        // SAFETY: the strings outlive the call.
        unsafe { ShellExecuteW(Some(HWND::default()), w!("open"), &file, &args, None, SW_SHOWNORMAL) };
    }

    pub fn open(target: &str) {
        shell(target, "");
    }

    /// The classic window, on its Playback or Recording tab.
    pub fn open_sound_settings(output: bool) {
        shell("control.exe", if output { "mmsys.cpl,,0" } else { "mmsys.cpl,,1" });
    }

    /// Asks open programs to close first, so nothing unsaved is lost.
    pub fn restart_pc() {
        shell("shutdown.exe", "/r /t 0");
    }

    pub fn has_tray() -> bool {
        true
    }

    pub fn set_autostart(on: bool) -> Result<()> {
        // SAFETY: the value outlives the call, and its size in bytes includes the final zero.
        unsafe {
            if on {
                let line = format!("\"{}\" --hidden\0", std::env::current_exe()?.display());
                let line: Vec<u16> = line.encode_utf16().collect();
                let size = size_of_val(&line[..]) as u32;
                RegSetKeyValueW(HKEY_CURRENT_USER, RUN, w!("Solo"), REG_SZ.0, Some(line.as_ptr().cast()), size).ok()?;
            } else {
                let result = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, w!("Solo"));
                if result != ERROR_FILE_NOT_FOUND {
                    result.ok()?;
                }
            }
        }
        Ok(())
    }

    /// Rounds the corners of a window that draws its own frame. Windows 10 ignores it.
    pub fn round_corners(window: HWND) {
        let round = DWMWCP_ROUND;
        // SAFETY: the value outlives the call and has the size this attribute needs.
        unsafe {
            let size = size_of_val(&round) as u32;
            let _ = DwmSetWindowAttribute(window, DWMWA_WINDOW_CORNER_PREFERENCE, (&raw const round).cast(), size);
        }
    }

    /// The screen without the taskbar: left, top, right, bottom.
    pub fn work_area() -> Option<(i32, i32, i32, i32)> {
        let mut r = RECT::default();
        // SAFETY: Windows fills in the rectangle during the call.
        unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, Some((&raw mut r).cast()), Default::default()).ok()? };
        Some((r.left, r.top, r.right, r.bottom))
    }

    /// Returns `false` when Solo already runs. That copy shows its window instead.
    pub fn claim_single_instance(show: impl Fn() + Send + 'static) -> bool {
        // SAFETY: the event stays open for the life of the process.
        unsafe {
            let Ok(event) = CreateEventW(None, false, false, w!("Local\\SoloShowWindow")) else { return true };
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = SetEvent(event);
                return false;
            }
            let event = event.0 as usize;
            std::thread::spawn(move || loop {
                let event = windows::Win32::Foundation::HANDLE(event as *mut _);
                WaitForSingleObject(event, INFINITE);
                show();
            });
        }
        true
    }
}

pub use os::*;
