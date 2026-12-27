//! Looks for new versions among the project's GitHub releases.

use std::path::PathBuf;

use anyhow::{ensure, Context, Result};
use semver::Version;
use serde::Deserialize;
use solo_needs::fetch;

/// `owner/name` of the repository with the releases, set when building.
const REPO: Option<&str> = option_env!("SOLO_REPO");
/// Another address to rehearse updates with, set when building.
const API: &str = match option_env!("SOLO_API") {
    Some(url) => url,
    None => "https://api.github.com",
};
/// How the installer for this system is called in a release.
const INSTALLER: &str = if cfg!(windows) { "-setup.exe" } else { "-linux-setup" };

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub version: Version,
    pub page: String,
    pub installer: Option<Installer>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Installer {
    url: String,
    name: String,
    sha256: String,
}

#[derive(Deserialize)]
struct Answer {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
    /// `sha256:<hex>`, computed by GitHub on upload.
    digest: Option<String>,
}

pub fn configured() -> bool {
    REPO.is_some_and(|r| !r.is_empty())
}

pub fn current() -> Version {
    env!("CARGO_PKG_VERSION").parse().expect("Cargo checks the version")
}

/// The newest release, if it is newer than this version.
pub fn check() -> Result<Option<Release>> {
    let repo = REPO.context("this build has no update source")?;
    check_at(&format!("{API}/repos/{repo}/releases/latest"), &current())
}

fn check_at(url: &str, current: &Version) -> Result<Option<Release>> {
    let mut answer = match fetch::agent().get(url).header("Accept", "application/vnd.github+json").call() {
        Ok(answer) => answer,
        // The project has no release yet.
        Err(fetch::Error::StatusCode(404)) => return Ok(None),
        Err(e) => return Err(e).context("no answer from GitHub"),
    };
    let answer: Answer = answer.body_mut().read_json().context("GitHub sent something unexpected")?;
    let version: Version = answer.tag_name.trim_start_matches('v').parse().context("odd version number")?;
    if version <= *current {
        return Ok(None);
    }
    let installer = answer.assets.into_iter().find(|a| a.name.ends_with(INSTALLER)).and_then(|a| {
        let sha256 = a.digest?.strip_prefix("sha256:")?.to_lowercase();
        Some(Installer { url: a.browser_download_url, name: a.name, sha256 })
    });
    Ok(Some(Release { version, page: answer.html_url, installer }))
}

/// Downloads the installer and checks it against the checksum GitHub published.
pub fn download(installer: &Installer, progress: impl FnMut(f32)) -> Result<PathBuf> {
    let safe = installer.name.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c));
    ensure!(safe, "The release has an odd file name");
    clean_up();
    let folder = download_folder().context("There is no home folder")?;
    std::fs::create_dir_all(&folder)?;
    let path = folder.join(&installer.name);
    fetch::download(&installer.url, &installer.sha256, &path, progress)?;
    #[cfg(unix)]
    std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
    Ok(path)
}

/// Only this user can write here, so nobody can swap a file after the check.
fn download_folder() -> Option<PathBuf> {
    if cfg!(windows) {
        Some(std::env::temp_dir().join("solo-update"))
    } else {
        dirs::cache_dir().map(|cache| cache.join("solo").join("update"))
    }
}

/// Removes the installer of an earlier update.
pub fn clean_up() {
    if let Some(folder) = download_folder().filter(|f| f.exists()) {
        if let Err(e) = std::fs::remove_dir_all(folder) {
            log::warn!("cannot remove an old update: {e}");
        }
    }
}

/// The setup program that came with this copy of Solo. Copies from a package
/// manager have none, and are updated and removed there.
pub fn own_setup() -> Option<PathBuf> {
    let name = if cfg!(windows) { "uninstall.exe" } else { "uninstall" };
    let path = std::env::current_exe().ok()?.with_file_name(name);
    path.is_file().then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// Serves the answers in order, one per connection.
    fn serve(answers: Vec<(u16, Vec<u8>)>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for (status, body) in answers {
                let (mut s, _) = listener.accept().unwrap();
                let _ = s.read(&mut [0; 4096]);
                let head =
                    format!("HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                s.write_all(head.as_bytes()).unwrap();
                s.write_all(&body).unwrap();
            }
        });
        url
    }

    fn release(tag: &str) -> Vec<u8> {
        format!(
            r#"{{"tag_name":"{tag}","html_url":"https://example.org/r","assets":[
                {{"name":"solo.deb","browser_download_url":"x","digest":null}},
                {{"name":"Solo-setup.exe","browser_download_url":"u","digest":"sha256:AB"}},
                {{"name":"Solo-linux-setup","browser_download_url":"u","digest":"sha256:AB"}}]}}"#
        )
        .into_bytes()
    }

    #[test]
    fn finds_only_newer_versions() {
        let now = Version::new(1, 2, 0);
        for (tag, newer) in [("v1.10.0", true), ("v1.2.0", false), ("1.1.9", false), ("v1.2.0-beta.1", false)] {
            let found = check_at(&serve(vec![(200, release(tag))]), &now).unwrap();
            assert_eq!(found.is_some(), newer, "{tag}");
            if let Some(r) = found {
                assert_eq!(r.installer.unwrap().sha256, "ab");
            }
        }
    }

    #[test]
    fn handles_missing_releases_and_nonsense() {
        let now = Version::new(1, 0, 0);
        assert_eq!(check_at(&serve(vec![(404, vec![])]), &now).unwrap(), None);
        assert!(check_at(&serve(vec![(500, vec![])]), &now).is_err());
        assert!(check_at(&serve(vec![(200, b"<html>".to_vec())]), &now).is_err());
    }

    #[test]
    fn keeps_only_intact_downloads() {
        let body = b"installer".to_vec();
        let good = fetch::sha256(&body);
        let get = |sha256: String, name: &str| {
            let url = serve(vec![(200, body.clone())]);
            download(&Installer { url, name: name.into(), sha256 }, |_| {})
        };
        let path = get(good.clone(), "Solo-1-setup.exe").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), body);
        assert!(get("00".into(), "Solo-2-setup.exe").is_err());
        assert!(get(good, "../evil-setup.exe").is_err());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
