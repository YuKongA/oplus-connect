mod daemon;
mod events;
mod files;
mod notifications;
mod recipient;
mod services;
pub(crate) mod settings;
mod sharing;
mod toast;
mod window;

use crate::i18n::{Locale, Message, tr};
use crate::state::*;
use crate::{
    IN_PROCESS_DAEMON, TOKIO_RT, cast_media, cast_session, cast_settings, client::DaemonClient,
    diagnostic, expand_cast_session, file_clipboard, icons, kms_session, kms_settings, persisted,
    state, theme, tray::TrayCommand, views,
};
use events::{DownloadDirSync, PollGuard};
use gpui_kit::*;
use services::AppServices;
use std::time::{Duration, Instant};
use toast::Toast;
use tokio::sync::mpsc;
use tracing::{info, warn};
pub use window::run_windows;

pub struct RootView {
    pub state: AppState,
    focus_handle: FocusHandle,
    toast: Entity<Toast>,
    regions: views::WorkspaceRegions,
    pub kms: kms_session::KmsViewState,
    pub expand_cast: expand_cast_session::ExpandCastViewState,
    sessions: sharing::Sessions,
    poll_guard: PollGuard,
    download_dir_sync: DownloadDirSync,
    blocklist_sync_pending: Option<Vec<String>>,
    blocklist_sync_in_flight: bool,
    blocklist_sync_toast_failed: bool,
    blocklist_sync_retry: notifications::SyncRetry,
    notification_actions: notifications::NotificationActions,
    notification_action_retry: notifications::SyncRetry,
    services: AppServices,
    recipient: Option<recipient::RecipientPicker>,
    _window_closed: Subscription,
    settings_window: Option<settings::SettingsWindow>,
}

impl RootView {
    fn from_state(state: AppState, services: AppServices, cx: &mut Context<Self>) -> Self {
        // The cast window carries the app's own close button, so closing it
        // must end the cast instead of leaving a session with no picture.
        let weak = cx.entity().downgrade();
        let window_closed = cx.on_window_closed(move |app, window_id| {
            // Closing the cast window from inside a RootView update re-enters
            // the same entity borrow, so react on the next effect instead.
            let weak = weak.clone();
            app.defer(move |app| {
                let _ = weak.update(app, |view, cx| {
                    if view
                        .settings_window
                        .as_ref()
                        .is_some_and(|s| s.window.window_id() == window_id)
                    {
                        view.close_settings_controls(cx);
                    }
                    if view
                        .recipient
                        .as_ref()
                        .is_some_and(|p| p.window.window_id() == window_id)
                    {
                        view.recipient = None;
                    }
                    if view.sessions.window_closed(window_id, &mut view.state.cast) {
                        cx.notify();
                    }
                });
            });
        });
        Self {
            state,
            services,
            focus_handle: cx.focus_handle(),
            toast: cx.new(|_| Toast::default()),
            regions: views::WorkspaceRegions::new(cx),
            kms: Default::default(),
            expand_cast: Default::default(),
            sessions: Default::default(),
            poll_guard: PollGuard::default(),
            download_dir_sync: DownloadDirSync::default(),
            blocklist_sync_pending: None,
            blocklist_sync_in_flight: false,
            blocklist_sync_toast_failed: false,
            blocklist_sync_retry: Default::default(),
            notification_actions: Default::default(),
            notification_action_retry: Default::default(),
            _window_closed: window_closed,
            settings_window: None,
            recipient: None,
        }
    }

    pub(crate) fn toast(&self, cx: &mut Context<Self>, message: impl Into<Message>) {
        self.toast
            .update(cx, |toast, cx| toast.show(message.into(), cx));
    }

    fn flush_known_devices(&mut self) {
        if self.state.known_devices_dirty && self.services.devices.submit(&self.state.known_devices)
        {
            self.state.known_devices_dirty = false;
        }
    }

    pub fn forget_device(&mut self, device_id: String, cx: &mut Context<Self>) {
        if !self.state.forget_device(&device_id) {
            return;
        }
        self.flush_known_devices();
        self.toast(cx, "device.forgotten");
        cx.notify();
    }

    pub fn trigger_device_discovery(&mut self, cx: &mut Context<Self>) {
        if self.state.discovery_refreshing {
            return;
        }
        self.state.discovery_refreshing = true;
        self.toast(cx, "devices.scanning");
        cx.notify();
        cx.spawn(async move |this, app| {
            let result = DaemonClient::new().trigger_discovery().await;
            if let Err(error) = result {
                let _ = this.update(app, |view, cx| {
                    view.state.discovery_refreshing = false;
                    view.toast(
                        cx,
                        Message::with_detail("devices.scan_failed", error.to_string()),
                    );
                    cx.notify();
                });
                return;
            }
            app.background_executor()
                .timer(Duration::from_millis(1200))
                .await;
            let _ = this.update(app, |view, cx| {
                view.state.discovery_refreshing = false;
                cx.notify();
            });
        })
        .detach();
    }
}

pub(crate) fn summarize_transfer_files(files: &[String], locale: Locale) -> String {
    match files.len() {
        0 => locale.text("file_share.files_fallback").to_string(),
        1 => files[0].clone(),
        n => tr!(
            locale,
            "file_share.files_and_more",
            first = files[0],
            rest = n - 1,
            count = n
        ),
    }
}

struct ApprovalPending;
impl EventEmitter<ApprovalPending> for RootView {}
