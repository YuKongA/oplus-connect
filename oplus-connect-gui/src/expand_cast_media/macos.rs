use super::{MediaSender, SenderConfig};
use anyhow::Result;

/// Placeholder sender until M4 implements ScreenCaptureKit + VideoToolbox + str0m.
pub fn spawn_sender(_config: SenderConfig) -> Result<MediaSender> {
    Err(crate::diagnostic::error(
        "diagnostics.expand.platform_unsupported",
    ))
}
