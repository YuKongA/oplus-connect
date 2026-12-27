use crate::i18n::Locale;
use std::sync::mpsc::Receiver;
use tokio::sync::mpsc::UnboundedSender;

pub enum TrayCommand {
    ToggleMainWindow,
    ShowMainWindow,
    ApprovalPending,
    Quit,
}

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;

/// Starts the tray / menu bar service and forwards menu actions to GPUI.
pub fn start(commands: UnboundedSender<TrayCommand>, locale: Locale, updates: Receiver<Locale>) {
    #[cfg(target_os = "linux")]
    linux::start(commands, locale, updates);
    #[cfg(target_os = "macos")]
    macos::start(commands, locale, updates);
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (commands, locale, updates);
    }
}
