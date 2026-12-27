use std::path::PathBuf;
use std::{fs, io};

use serde::{Deserialize, Serialize};
use solo_dsp::{Params, VoiceStyle};

use crate::engine::Config;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub block_leak: bool,
    pub remove_noise: bool,
    /// Gentle, balanced, full.
    pub noise_strength: u8,
    /// Natural, clear, studio.
    pub voice: u8,
    pub microphone: Option<String>,
    pub speaker: Option<String>,
    pub autostart: bool,
    pub keep_running: bool,
    /// System, light, dark.
    pub appearance: u8,
    pub less_motion: bool,
    pub auto_update: bool,
    /// Unix time of the last automatic update check.
    pub last_check: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            block_leak: true,
            remove_noise: true,
            noise_strength: 2,
            voice: 1,
            microphone: None,
            speaker: None,
            autostart: false,
            keep_running: true,
            appearance: 0,
            less_motion: false,
            auto_update: true,
            last_check: 0,
        }
    }
}

impl Settings {
    /// Falls back to the defaults when the file is missing or damaged.
    pub fn load() -> Self {
        let text = path().and_then(|p| fs::read_to_string(p).ok());
        text.map(|t| Self::parse(&t)).unwrap_or_default()
    }

    fn parse(text: &str) -> Self {
        serde_json::from_str(text).unwrap_or_else(|e| {
            log::warn!("settings file is damaged, using defaults: {e}");
            Self::default()
        })
    }

    pub fn save(&self) {
        let write = || -> io::Result<()> {
            let path = path().ok_or(io::ErrorKind::NotFound)?;
            fs::create_dir_all(path.parent().unwrap())?;
            // Written beside the old file and swapped, so a crash leaves one of them whole.
            let new = path.with_extension("new");
            fs::write(&new, serde_json::to_string_pretty(self)?)?;
            fs::rename(new, path)
        };
        if let Err(e) = write() {
            log::error!("could not save settings: {e}");
        }
    }

    pub fn engine_config(&self, muted: bool) -> Config {
        Config {
            params: Params {
                block_leak: self.block_leak,
                remove_noise: self.remove_noise,
                noise_limit_db: match self.noise_strength {
                    0 => 14.0,
                    1 => 30.0,
                    _ => 100.0,
                },
                voice: match self.voice {
                    0 => VoiceStyle::Natural,
                    1 => VoiceStyle::Clear,
                    _ => VoiceStyle::Studio,
                },
                muted,
            },
            microphone: self.microphone.clone(),
            speaker: self.speaker.clone(),
        }
    }
}

fn path() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("solo").join("settings.json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_old_and_damaged_files() {
        let old = Settings::parse(r#"{"voice": 2, "gone": true}"#);
        assert_eq!(old, Settings { voice: 2, ..Default::default() });
        assert_eq!(Settings::parse("{ nope"), Settings::default());
    }

    #[test]
    fn round_trips() {
        let s = Settings { speaker: Some("x".into()), appearance: 2, ..Default::default() };
        assert_eq!(Settings::parse(&serde_json::to_string(&s).unwrap()), s);
    }
}
