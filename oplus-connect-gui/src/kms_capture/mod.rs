//! Global desktop input capture for keyboard and mouse sharing.
//!
//! Only the configured left/right outer desktop boundary is armed. Dropping the
//! consumer or overflowing its bounded queue terminates capture; callers release
//! remote held input when this task ends as well as on `Deactivated`.

use std::time::Duration;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;

#[cfg(target_os = "linux")]
pub use linux::run;
#[cfg(target_os = "macos")]
pub use macos::run;

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub async fn run(
    _events: tokio::sync::mpsc::Sender<CaptureEvent>,
    _cancel: tokio::sync::watch::Receiver<bool>,
    _enabled: tokio::sync::watch::Receiver<bool>,
    _direction: crate::kms_settings::ExitDirection,
    _return_rx: tokio::sync::watch::Receiver<Option<ReturnRequest>>,
) -> anyhow::Result<()> {
    Err(crate::diagnostic::error(
        "diagnostics.kms.platform_unsupported",
    ))
}

/// Hand an active capture back to the host after prolonged input silence so the
/// local desktop always recovers. `OPLUS_CONNECT_KMS_IDLE_RELEASE_SECS=0` disables it.
pub(crate) fn capture_idle_release() -> Option<Duration> {
    let seconds = std::env::var("OPLUS_CONNECT_KMS_IDLE_RELEASE_SECS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(10);
    (seconds > 0).then(|| Duration::from_secs(seconds))
}

#[derive(Debug)]
pub enum CaptureEvent {
    Ready {
        width: u32,
        height: u32,
    },
    /// Target device entry edge, with Y normalized over the host desktop rectangle.
    Activated {
        activation: u64,
        pct_x: f64,
        pct_y: f64,
    },
    Motion {
        dx: f64,
        dy: f64,
    },
    /// Canonical button code (`0x110` left, `0x111` right, `0x112` middle,
    /// `0x113` back, `0x114` forward), not an Android button mask.
    Button {
        code: u32,
        pressed: bool,
    },
    /// Platform hardware key code (evdev on Linux, `CGKeyCode` on macOS).
    /// All keys, including Escape, belong to the device.
    Key {
        code: u32,
        pressed: bool,
    },
    /// Fractional wheel steps, positive right/down.
    Scroll {
        dx: f64,
        dy: f64,
    },
    Deactivated,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReturnRequest {
    pub activation: u64,
    pub pct_x: f64,
    pub pct_y: f64,
}
