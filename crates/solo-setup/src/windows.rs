use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use std::{fs, thread};

use anyhow::{bail, Context, Result};
use windows::core::{w, Interface, HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, ERROR_FILE_NOT_FOUND, HWND};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, IPersistFile, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::Registry::{
    RegDeleteKeyValueW, RegDeleteTreeW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_DWORD, REG_SZ,
};
use windows::Win32::System::Threading::{OpenEventW, SYNCHRONIZATION_SYNCHRONIZE};
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};

pub const PROGRAM: &str = "solo.exe";
pub const UNINSTALLER: &str = "uninstall.exe";

const ENTRY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Solo");
const RUN: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const NO_WINDOW: u32 = 0x0800_0000;

pub fn install_folder() -> Result<PathBuf> {
    Ok(dirs::data_local_dir().context("There is no user folder")?.join("Programs").join("Solo"))
}

fn shortcut() -> Result<PathBuf> {
    Ok(dirs::data_dir().context("There is no user folder")?.join(r"Microsoft\Windows\Start Menu\Programs\Solo.lnk"))
}

/// Every running Solo holds this event, see `system.rs` in the app.
fn is_running() -> bool {
    // SAFETY: plain calls. The handle is closed right away.
    unsafe {
        match OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, false, w!("Local\\SoloShowWindow")) {
            Ok(event) => CloseHandle(event).is_ok(),
            Err(_) => false,
        }
    }
}

/// Waits until Solo no longer runs. An update finds it closing by itself;
/// otherwise it is ended. Windows also locks the file a little longer.
pub fn stop_solo(folder: &Path) -> Result<()> {
    let program = folder.join(PROGRAM);
    for attempt in 0..60 {
        let free = || !program.exists() || fs::OpenOptions::new().append(true).open(&program).is_ok();
        if !is_running() && free() {
            return Ok(());
        }
        if attempt % 10 == 9 {
            let _ = Command::new("taskkill").args(["/F", "/IM", PROGRAM]).creation_flags(NO_WINDOW).status();
        }
        thread::sleep(Duration::from_millis(200));
    }
    bail!("Close Solo, then try again")
}

fn set_text(name: PCWSTR, value: &str) -> Result<()> {
    let value: Vec<u16> = value.encode_utf16().chain([0]).collect();
    let size = size_of_val(&value[..]) as u32;
    // SAFETY: the value outlives the call, and its size includes the final zero.
    unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, ENTRY, name, REG_SZ.0, Some(value.as_ptr().cast()), size).ok()? };
    Ok(())
}

fn set_number(name: PCWSTR, value: u32) -> Result<()> {
    // SAFETY: the value outlives the call and is four bytes long.
    unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, ENTRY, name, REG_DWORD.0, Some((&raw const value).cast()), 4).ok()? };
    Ok(())
}

/// Adds Solo to the Start menu and to the list of installed apps.
pub fn register(folder: &Path) -> Result<()> {
    let program = folder.join(PROGRAM);
    let uninstaller = folder.join(UNINSTALLER);
    let size: u64 = fs::read_dir(folder)?.flatten().filter_map(|f| f.metadata().ok()).map(|m| m.len()).sum();
    set_text(w!("DisplayName"), "Solo")?;
    set_text(w!("DisplayVersion"), env!("CARGO_PKG_VERSION"))?;
    set_text(w!("DisplayIcon"), &program.to_string_lossy())?;
    set_text(w!("InstallLocation"), &folder.to_string_lossy())?;
    set_text(w!("UninstallString"), &format!("\"{}\"", uninstaller.display()))?;
    set_text(w!("QuietUninstallString"), &format!("\"{}\" --silent", uninstaller.display()))?;
    set_number(w!("EstimatedSize"), (size / 1024) as u32)?;
    set_number(w!("NoModify"), 1)?;
    set_number(w!("NoRepair"), 1)?;

    let link = shortcut()?;
    fs::create_dir_all(link.parent().unwrap())?;
    // SAFETY: plain COM calls. The strings outlive them.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let shell: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        shell.SetPath(&HSTRING::from(program.as_path()))?;
        shell.SetWorkingDirectory(&HSTRING::from(folder))?;
        shell.cast::<IPersistFile>()?.Save(&HSTRING::from(link.as_path()), true)?;
    }
    Ok(())
}

pub fn unregister() -> Result<()> {
    let _ = fs::remove_file(shortcut()?);
    // SAFETY: plain registry calls on Solo's own entries.
    unsafe {
        for result in [RegDeleteTreeW(HKEY_CURRENT_USER, ENTRY), RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, w!("Solo"))]
        {
            if result != ERROR_FILE_NOT_FOUND {
                result.ok()?;
            }
        }
    }
    Ok(())
}

/// A running program cannot be deleted, but it can be moved. Windows clears the
/// folder for temporary files on its own.
pub fn remove_uninstaller(path: &Path) {
    if fs::remove_file(path).is_err() {
        let name = format!("solo-uninstall-{}.exe", std::process::id());
        if let Err(e) = fs::rename(path, std::env::temp_dir().join(name)) {
            log::warn!("cannot move the uninstaller away: {e}");
        }
    }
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
