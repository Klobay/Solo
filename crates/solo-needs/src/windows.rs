use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use windows::core::{w, HSTRING};
use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD};
use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use crate::{fetch, Outcome};

/// VB-Audio's own download. The checksum pins the exact package that Solo runs
/// with administrator rights. Both can be replaced to rehearse, when building.
const CABLE_URL: &str = match option_env!("SOLO_CABLE_URL") {
    Some(url) => url,
    None => "https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack46.zip",
};
const CABLE_SHA256: &str = match option_env!("SOLO_CABLE_SHA256") {
    Some(hash) => hash,
    None => "bc44e8974191a5a2427d6c979e2dab08dbb09925f3f435dfa2f0ba3e45b6eb90",
};

/// Downloads VB-CABLE and runs its installer. `present` tells whether the cable
/// works yet. `progress` goes from 0 to 1 while downloading and stays there.
pub fn install_cable(present: impl Fn() -> bool, progress: impl FnMut(f32)) -> Result<Outcome> {
    let folder = std::env::temp_dir().join(format!("solo-cable-{}", std::process::id()));
    std::fs::create_dir_all(&folder)?;
    let result = download_and_run(&folder, present, progress);
    let _ = std::fs::remove_dir_all(&folder);
    result
}

fn download_and_run(folder: &Path, present: impl Fn() -> bool, progress: impl FnMut(f32)) -> Result<Outcome> {
    let package = folder.join("cable.zip");
    fetch::download(CABLE_URL, CABLE_SHA256, &package, progress)?;
    zip::ZipArchive::new(std::fs::File::open(&package)?)?.extract(folder).context("The package is damaged")?;
    let setup = folder.join(if needs_32_bit() { "VBCABLE_Setup.exe" } else { "VBCABLE_Setup_x64.exe" });
    // VB-Audio's own window stays visible on purpose. Its licence does not allow
    // making VB-CABLE part of another program's installation.
    let code = run_as_admin(&setup)?;
    log::info!("the VB-CABLE installer ended with {code}");
    // Windows needs a moment to show new devices, and sometimes a restart.
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(10) {
        if present() {
            return Ok(Outcome::Ready);
        }
        // The window was closed without installing.
        if start.elapsed() > Duration::from_secs(3) && !driver_registered() {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    if driver_registered() {
        return Ok(Outcome::Restart);
    }
    bail!("VB-CABLE is not installed yet")
}

fn needs_32_bit() -> bool {
    std::env::var_os("ProgramFiles(x86)").is_none()
}

/// The cable's driver is known to Windows, even if its devices do not show yet.
fn driver_registered() -> bool {
    let key = w!(r"SYSTEM\CurrentControlSet\Services\VBAudioVACMME");
    // SAFETY: no buffers are passed, so this only asks whether the value exists.
    unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, key, w!("Type"), RRF_RT_REG_DWORD, None, None, None) }.is_ok()
}

fn run_as_admin(program: &Path) -> Result<u32> {
    let file = HSTRING::from(program);
    let folder = HSTRING::from(program.parent().unwrap_or(Path::new("")));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: windows::core::PCWSTR(file.as_ptr()),
        lpDirectory: windows::core::PCWSTR(folder.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: the strings outlive the call, and the handle is closed exactly once.
    unsafe {
        if let Err(e) = ShellExecuteExW(&mut info) {
            if e.code() == ERROR_CANCELLED.to_hresult() {
                bail!("Windows needs your permission for this");
            }
            return Err(e).context("The installer did not start");
        }
        let mut code = 0;
        if !info.hProcess.is_invalid() {
            WaitForSingleObject(info.hProcess, INFINITE);
            let _ = GetExitCodeProcess(info.hProcess, &mut code);
            let _ = CloseHandle(info.hProcess);
        }
        Ok(code)
    }
}
