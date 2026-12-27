//! Gets the things Solo cannot do without, straight from the people who make them:
//! VB-CABLE on Windows, the PipeWire sound service and two libraries on Linux.

pub mod fetch;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::*;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use self::windows::*;

/// How an installation ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Ready,
    /// Works after the PC restarts.
    Restart,
}
