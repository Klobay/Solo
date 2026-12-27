//! Everything that touches the system's sound. All streams are 48 kHz `f32`
//! and block, so each one lives on its own thread.

use anyhow::Result;

#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod platform;
#[cfg(windows)]
#[path = "windows.rs"]
mod platform;

mod ring;

pub use platform::{init_thread, Control};
pub use ring::DriftRing;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub id: String,
    pub name: String,
}

pub trait Input {
    /// Fills `buf` with interleaved samples. Fails when the device is gone.
    fn read(&mut self, buf: &mut [f32]) -> Result<()>;
}

pub trait Output {
    fn write(&mut self, buf: &[f32]) -> Result<()>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VirtualMic {
    /// The name to choose in call apps.
    Ready(String),
    /// Windows without VB-CABLE, or Linux without a sound service.
    Missing,
}

/// What an input that some app records from really is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputKind {
    /// Solo's clean output.
    Solo,
    /// Carries whatever the PC plays: Stereo Mix, a monitor, a mixer app.
    Desktop,
    Microphone,
}

/// An app that is recording right now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recorder {
    /// Handle for `Control::use_solo`.
    pub id: u32,
    pub app: String,
    pub input: String,
    pub kind: InputKind,
}

/// Finds inputs that carry desktop sound by their name, in the languages
/// Realtek and Microsoft drivers ship with.
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub fn carries_desktop(name: &str) -> bool {
    const NAMES: [&str; 20] = [
        "stereo mix",
        "stereomix",
        "stereo-mix",
        "stereomisch",
        "what u hear",
        "what you hear",
        "wave out mix",
        "waveout mix",
        "mono mix",
        "rec. playback",
        "loopback",
        "mixage stéréo",
        "mixage stereo",
        "mezcla estéreo",
        "mezcla estereo",
        "missaggio stereo",
        "mixagem estéreo",
        "стерео микшер",
        "miks stereo",
        "sonar - stream",
    ];
    let name = name.to_lowercase();
    NAMES.iter().any(|n| name.contains(n))
}

#[cfg(test)]
mod tests {
    use super::carries_desktop;

    #[test]
    fn tells_desktop_inputs_from_mics() {
        for name in ["Stereo Mix (Realtek(R) Audio)", "What U Hear (Sound Blaster)", "Mixage stéréo (Realtek)"] {
            assert!(carries_desktop(name), "{name}");
        }
        for name in ["Microphone (USB Audio)", "Headset (WH-1000XM4)", "CABLE Output (VB-Audio Virtual Cable)"] {
            assert!(!carries_desktop(name), "{name}");
        }
    }
}
