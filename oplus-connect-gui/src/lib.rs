mod app;
pub mod assets;
pub mod cast_input;
pub mod cast_media;
pub mod cast_session;
pub mod cast_settings;
pub mod client;
mod diagnostic;
pub mod expand_cast_media;
pub mod expand_cast_session;
pub mod file_clipboard;
pub mod i18n;
pub mod icons;
pub mod kms_capture;
pub mod kms_input;
pub mod kms_session;
pub mod kms_settings;
mod output_geometry;
mod persisted;
pub(crate) use app::summarize_transfer_files;
pub use app::{RootView, run_windows};
pub mod state;
pub mod theme;
pub mod tray;
pub mod views;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod webrtc_net;

rust_i18n::i18n!("locales", fallback = "en");

/// Version shown in the title bar and settings.
pub const APP_VERSION: &str = concat!("v", env!("CARGO_PKG_VERSION"));

use std::{sync::LazyLock, time::Duration};
use tokio::runtime::Runtime;
use tracing::info;

pub static TOKIO_RT: LazyLock<Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("Failed to initialize Tokio runtime")
});

type DaemonStartup = tokio::task::JoinHandle<Option<oplus_connect_daemon::DaemonHandle>>;
static IN_PROCESS_DAEMON: std::sync::Mutex<Option<DaemonStartup>> = std::sync::Mutex::new(None);

pub fn shutdown_in_process_daemon() {
    TOKIO_RT.block_on(async {
        tokio::join!(
            cast_session::shutdown(),
            kms_session::shutdown(),
            expand_cast_session::shutdown()
        );
        let startup = IN_PROCESS_DAEMON
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        if let Some(startup) = startup
            && let Ok(Some(h)) = startup.await
        {
            info!("Dropping in-process daemon handle and waiting for server cleanup...");
            drop(h);
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    });
}
