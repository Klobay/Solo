use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;
use std::{fs, thread};

use anyhow::{bail, Context, Result};

pub const PROGRAM: &str = "solo";
pub const UNINSTALLER: &str = "uninstall";

fn data() -> Result<PathBuf> {
    dirs::data_dir().context("There is no home folder")
}

pub fn install_folder() -> Result<PathBuf> {
    Ok(data()?.join("solo"))
}

fn link() -> Result<PathBuf> {
    Ok(dirs::home_dir().context("There is no home folder")?.join(".local/bin/solo"))
}

/// Asks a running Solo to quit and waits until it did.
pub fn stop_solo(_folder: &Path) -> Result<()> {
    let folder = dirs::runtime_dir().unwrap_or_else(std::env::temp_dir);
    let socket = folder.join(format!("solo-{}.sock", std::env::var("USER").unwrap_or_default()));
    for _ in 0..40 {
        let Ok(mut solo) = UnixStream::connect(&socket) else { return Ok(()) };
        let _ = solo.write_all(b"quit");
        thread::sleep(Duration::from_millis(200));
    }
    bail!("Close Solo, then try again")
}

/// Adds Solo to the app menu.
pub fn register(folder: &Path) -> Result<()> {
    let quoted = |name: &str| format!("\"{}\"", folder.join(name).display());
    let entry = format!(
        "[Desktop Entry]\nType=Application\nName=Solo\nGenericName=Clean microphone\n\
         Comment=Keeps desktop sound and noise out of your calls\nExec={}\nIcon=solo\nTerminal=false\n\
         Categories=AudioVideo;Audio;\nKeywords=microphone;noise;discord;call;voice;\nStartupWMClass=solo\n\
         Actions=uninstall;\n\n[Desktop Action uninstall]\nName=Uninstall Solo\nExec={}\n",
        quoted(PROGRAM),
        quoted(UNINSTALLER)
    );
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(folder.join(UNINSTALLER), fs::Permissions::from_mode(0o755))?;
    let icon = data()?.join("icons/hicolor/scalable/apps/solo.svg");
    let menu = data()?.join("applications/solo.desktop");
    let link = link()?;
    for file in [&icon, &menu, &link] {
        fs::create_dir_all(file.parent().unwrap())?;
    }
    fs::copy(folder.join("solo.svg"), icon)?;
    fs::write(menu, entry)?;
    let _ = fs::remove_file(&link);
    std::os::unix::fs::symlink(folder.join(PROGRAM), link)?;
    Ok(())
}

pub fn unregister() -> Result<()> {
    let data = data()?;
    let mut files = vec![data.join("icons/hicolor/scalable/apps/solo.svg"), data.join("applications/solo.desktop")];
    files.extend(dirs::config_dir().map(|c| c.join("autostart/solo.desktop")));
    // Only a link that is ours.
    let link = link()?;
    if fs::read_link(&link).is_ok_and(|to| to == install_folder().unwrap_or_default().join(PROGRAM)) {
        files.push(link);
    }
    for file in files {
        let _ = fs::remove_file(file);
    }
    Ok(())
}

/// A running program can be deleted here.
pub fn remove_uninstaller(path: &Path) {
    let _ = fs::remove_file(path);
}
