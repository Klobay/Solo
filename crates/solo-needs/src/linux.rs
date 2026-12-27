use std::ffi::CString;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};

use crate::Outcome;

/// How each family of distributions names what Solo needs.
struct Manager {
    program: &'static str,
    install: &'static [&'static str],
    sound_service: &'static [&'static str],
    libraries: &'static [&'static str],
}

const MANAGERS: [Manager; 4] = [
    Manager {
        program: "apt-get",
        install: &["install", "-y"],
        sound_service: &["pipewire-pulse", "wireplumber"],
        libraries: &["libpulse0", "libfontconfig1"],
    },
    Manager {
        program: "dnf",
        install: &["install", "-y"],
        sound_service: &["pipewire-pulseaudio", "wireplumber"],
        libraries: &["pulseaudio-libs", "fontconfig"],
    },
    Manager {
        program: "pacman",
        install: &["-S", "--needed", "--noconfirm"],
        sound_service: &["pipewire-pulse", "wireplumber"],
        libraries: &["libpulse", "fontconfig"],
    },
    Manager {
        program: "zypper",
        install: &["--non-interactive", "install"],
        sound_service: &["pipewire-pulseaudio", "wireplumber"],
        libraries: &["libpulse0", "fontconfig"],
    },
];

fn in_path(program: &str) -> bool {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path).chain([PathBuf::from("/usr/bin")]).any(|dir| dir.join(program).is_file())
}

fn manager() -> Result<&'static Manager> {
    MANAGERS.iter().find(|m| in_path(m.program)).context("Solo does not know this system's package manager")
}

/// The system's own dialog asks for the password.
fn install(manager: &Manager, packages: &[&str]) -> Result<()> {
    if !in_path("pkexec") {
        let line = [&[manager.program], manager.install, packages].concat().join(" ");
        bail!("Run this in a terminal: sudo {line}");
    }
    let status = Command::new("pkexec").arg(manager.program).args(manager.install).args(packages).status()?;
    match status.code() {
        Some(0) => Ok(()),
        Some(126 | 127) => bail!("Your system needs your permission for this"),
        _ => bail!("{} could not install {}", manager.program, packages.join(" and ")),
    }
}

/// Whether a PulseAudio or PipeWire service answers.
pub fn sound_service_present() -> bool {
    let from_env = std::env::var("PULSE_SERVER").ok();
    let socket = match from_env.as_deref().map(|s| s.strip_prefix("unix:")) {
        Some(Some(path)) => PathBuf::from(path),
        // Another computer's service: trust the setting.
        Some(None) => return true,
        None => match std::env::var_os("XDG_RUNTIME_DIR") {
            Some(dir) => Path::new(&dir).join("pulse/native"),
            None => return false,
        },
    };
    UnixStream::connect(socket).is_ok()
}

pub fn install_sound_service() -> Result<Outcome> {
    let manager = manager()?;
    install(manager, manager.sound_service)?;
    let units = ["pipewire.socket", "pipewire-pulse.socket", "wireplumber.service"];
    let _ = Command::new("systemctl").args(["--user", "daemon-reload"]).status();
    let _ = Command::new("systemctl").args(["--user", "enable", "--now"]).args(units).status();
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(8) {
        if sound_service_present() {
            return Ok(Outcome::Ready);
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    Ok(Outcome::Restart)
}

/// The libraries Solo is linked to. Without them it does not even start.
pub fn libraries_present() -> bool {
    ["libpulse.so.0", "libpulse-simple.so.0", "libfontconfig.so.1"].iter().all(|name| {
        let name = CString::new(*name).expect("no zero inside");
        // SAFETY: loading these system libraries runs no code that Solo depends on.
        unsafe {
            let handle = libc::dlopen(name.as_ptr(), libc::RTLD_LAZY);
            if !handle.is_null() {
                libc::dlclose(handle);
            }
            !handle.is_null()
        }
    })
}

pub fn install_libraries() -> Result<()> {
    let manager = manager()?;
    install(manager, manager.libraries)
}
