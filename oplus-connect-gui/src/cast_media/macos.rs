use super::{
    FrameSender, MediaEvent, MediaInput, ReceiverConfig, ReceiverStatus, SignalingMessage,
};
use anyhow::Result;

/// Placeholder receiver until M2 implements the native macOS WebRTC + VideoToolbox stack.
pub struct MediaReceiver;

pub fn probe_config(_config: &ReceiverConfig) -> Result<()> {
    Err(crate::diagnostic::error(
        "diagnostics.cast.platform_unsupported",
    ))
}

pub fn spawn_receiver(
    _config: ReceiverConfig,
    _peer: u64,
    _frames: FrameSender,
) -> Result<MediaReceiver> {
    Err(crate::diagnostic::error(
        "diagnostics.cast.platform_unsupported",
    ))
}

impl MediaReceiver {
    pub fn send(&self, _message: SignalingMessage) -> Result<()> {
        Err(crate::diagnostic::error(
            "diagnostics.cast.platform_unsupported",
        ))
    }

    pub fn try_outgoing(&mut self) -> Option<SignalingMessage> {
        None
    }

    pub fn try_event(&mut self) -> Option<MediaEvent> {
        None
    }

    pub fn status(&self) -> ReceiverStatus {
        ReceiverStatus::default()
    }

    pub(crate) fn send_input(&self, _input: MediaInput) -> Result<()> {
        Err(crate::diagnostic::error(
            "diagnostics.cast.platform_unsupported",
        ))
    }

    pub fn stop(&self) -> Result<()> {
        Ok(())
    }
}
