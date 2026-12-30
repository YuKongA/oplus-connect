use super::*;

// 25 × 400 ms ≈ 10 s without a single successful /status reply.
const STARTUP_MAX_ATTEMPTS: u8 = 25;
// A transient IPC failure is not evidence that an established daemon stopped.
const DAEMON_MAX_CONSECUTIVE_FAILURES: u8 = 3;
const DOWNLOAD_DIR_MAX_RETRIES: u8 = 3;

#[derive(Default, PartialEq, Eq)]
enum DirectoryPhase {
    #[default]
    Pending,
    Applying,
    Superseded,
    Synced,
}

pub(super) struct DirectoryRequest {
    pub(super) setting: Option<String>,
    pub(super) notify_error: bool,
}

#[derive(Default)]
pub(super) struct DownloadDirSync {
    phase: DirectoryPhase,
    settled_at: Option<Instant>,
    retries_remaining: u8,
    notify_error: bool,
}

impl DownloadDirSync {
    // The persisted setting is the queue's only slot. Never start a second
    // writer, including when a new daemon connects during an old request.
    pub(super) fn arm_retries(&mut self, notify_error: bool) {
        self.phase = match self.phase {
            DirectoryPhase::Applying | DirectoryPhase::Superseded => DirectoryPhase::Superseded,
            _ => DirectoryPhase::Pending,
        };
        self.retries_remaining = DOWNLOAD_DIR_MAX_RETRIES;
        self.notify_error = notify_error;
    }

    pub(super) fn begin(&mut self, setting: Option<&str>) -> Option<DirectoryRequest> {
        if self.phase != DirectoryPhase::Pending {
            return None;
        }
        self.phase = DirectoryPhase::Applying;
        Some(DirectoryRequest {
            setting: setting.map(str::to_owned),
            notify_error: std::mem::take(&mut self.notify_error),
        })
    }

    /// Only a current reply can confirm the setting or consume a retry.
    pub(super) fn finish(&mut self, succeeded: bool, now: Instant) -> bool {
        self.settled_at = Some(now);
        if self.phase == DirectoryPhase::Superseded {
            self.phase = DirectoryPhase::Pending;
            return false;
        }
        if succeeded {
            self.phase = DirectoryPhase::Synced;
        } else {
            self.phase = DirectoryPhase::Pending;
            self.retries_remaining = self.retries_remaining.saturating_sub(1);
        }
        true
    }

    pub(super) fn pending(&self) -> bool {
        self.phase == DirectoryPhase::Pending
    }

    fn should_retry(&self, now: Instant) -> bool {
        // Keep reconciling after a long outage without hammering a failing RPC.
        self.pending()
            && (self.retries_remaining > 0
                || self
                    .settled_at
                    .is_some_and(|last| now.duration_since(last) >= Duration::from_secs(30)))
    }

    fn accepts_poll(
        &mut self,
        requested_at: Instant,
        previous: Option<&str>,
        reported: Option<&str>,
    ) -> bool {
        if matches!(
            self.phase,
            DirectoryPhase::Applying | DirectoryPhase::Superseded
        ) || self.settled_at.is_some_and(|last| requested_at <= last)
        {
            return false;
        }
        // A timed-out server handler may still mutate the folder *after* a
        // successful newer write. Compare against the last effective path, not
        // the optional override: a reset resolves to the daemon's own default.
        if self.phase == DirectoryPhase::Synced && reported.is_some() && reported != previous {
            self.arm_retries(false);
        }
        true
    }
}

#[derive(Default)]
pub(super) struct PollGuard {
    consecutive_status_failures: u8,
}

impl PollGuard {
    // None means that this observation is inconclusive.
    fn observe_status(&mut self, running: Option<bool>) -> Option<bool> {
        match running {
            Some(running) => {
                self.consecutive_status_failures = 0;
                Some(running)
            }
            None => {
                self.consecutive_status_failures =
                    self.consecutive_status_failures.saturating_add(1);
                (self.consecutive_status_failures >= DAEMON_MAX_CONSECUTIVE_FAILURES)
                    .then_some(false)
            }
        }
    }
}

// A request begun before a share started can contain an older device list, even
// if its response arrives after a device-initiated share request was handled.
fn current_device_snapshot(
    devices: Result<Vec<DeviceInfo>, String>,
    requested_at: Instant,
    share_started_at: Option<Instant>,
) -> Option<Vec<DeviceInfo>> {
    devices
        .ok()
        .filter(|_| share_started_at.is_none_or(|started_at| requested_at > started_at))
}

fn device_missing(devices: &[DeviceInfo], device_id: &str) -> bool {
    !devices
        .iter()
        .any(|device| device.device_id.eq_ignore_ascii_case(device_id) && device.is_connected)
}

impl RootView {
    /// Both transports report the same transition. Format only the first
    /// terminal observation, not every progress tick or historical snapshot.
    fn update_transfers(
        &mut self,
        cx: &mut Context<Self>,
        apply: impl FnOnce(
            &mut TransferLog,
            &mut dyn FnMut(&oplus_connect_daemon::file_share::FileTransferRecord),
        ) -> TransferChange,
    ) {
        let change = apply(&mut self.state.transfers, &mut |item| {
            let locale = Locale::current(cx);
            let message = match item.state.as_str() {
                "done" if item.direction == "outgoing" => tr!(
                    locale,
                    "file_share.sent_done",
                    files = summarize_transfer_files(&item.files, locale)
                )
                .into(),
                "done" => tr!(
                    locale,
                    "file_share.saved_done",
                    files = summarize_transfer_files(&item.files, locale),
                    dest = item
                        .destination_dir
                        .as_deref()
                        .unwrap_or("Downloads/OPlusConnect")
                )
                .into(),
                "failed" => Message::with_detail(
                    "file_share.transfer_failed",
                    item.error
                        .as_deref()
                        .unwrap_or(locale.text("file_share.status_failed")),
                ),
                "cancelled" => Message::from("file_share.transfer_cancelled"),
                _ => return,
            };
            self.toast
                .update(cx, |toast, cx| toast.show_completion(message, cx));
        });
        if self.state.active_tab == NavTab::FileTransfer {
            self.regions.transfers_changed(change, cx);
        }
    }

    pub(super) fn handle_app_event(&mut self, event: AppEvent, cx: &mut Context<Self>) -> bool {
        match event {
            AppEvent::DaemonPolled(poll) => {
                let DaemonPollSnapshot {
                    status,
                    devices,
                    devices_requested_at,
                    remote,
                    discovered_devices,
                    transfers_requested_at,
                    mut file_transfers,
                } = *poll;
                let mut changed = false;
                let share_started_at = if self.sharing_active() {
                    self.sessions.share_started_at
                } else {
                    None
                };
                let current_poll =
                    share_started_at.is_none_or(|started_at| devices_requested_at > started_at);
                let running = if current_poll {
                    let observation =
                        status.as_ref().ok().map(|st| st.running).or_else(|| {
                            (self.state.daemon_running && devices.is_ok()).then_some(true)
                        });
                    self.poll_guard.observe_status(observation)
                } else {
                    None
                };
                if status.is_ok() {
                    // /status is the only proof that startup finished.
                    self.state.daemon_startup_failures = 0;
                    if self.state.daemon_starting {
                        self.state.daemon_starting = false;
                        changed = true;
                    }
                } else {
                    if self.state.daemon_starting {
                        self.state.daemon_startup_failures =
                            self.state.daemon_startup_failures.saturating_add(1);
                        if self.state.daemon_startup_failures >= STARTUP_MAX_ATTEMPTS {
                            self.state.daemon_starting = false;
                            self.toast(cx, "daemon.startup_timeout");
                            changed = true;
                        }
                    }
                }
                if let Some(running) = running
                    && self.state.daemon_running != running
                {
                    self.state.daemon_running = running;
                    self.download_dir_sync.arm_retries(false);
                    self.state.download_dir = None;
                    if running {
                        self.sync_notification_blocklist_to_daemon(cx);
                        if self.notification_actions.has_pending() {
                            self.notification_action_retry.arm();
                            self.flush_notification_actions(cx);
                        }
                    }
                    changed = true;
                }
                if running == Some(false) && self.kms.active() {
                    self.stop_kms(cx);
                    changed = true;
                }
                if running == Some(false) && self.expand_cast.active() {
                    self.stop_expand_cast(cx);
                    changed = true;
                }

                let snapshot =
                    current_device_snapshot(devices, devices_requested_at, share_started_at);
                let complete = snapshot.is_some();
                if current_poll {
                    changed |= self.state.reconcile_devices(snapshot, remote);
                }
                if let Ok(discovered) = discovered_devices {
                    changed |= self.state.reconcile_discovered_devices(discovered);
                }
                if let Ok(snapshot) = &mut file_transfers {
                    let items = std::mem::take(&mut snapshot.transfers);
                    self.update_transfers(cx, |log, notify| {
                        log.reconcile(items, transfers_requested_at, notify)
                    });
                }
                let accept_dir = self.state.daemon_running
                    && self.download_dir_sync.accepts_poll(
                        transfers_requested_at,
                        self.state.download_dir.as_deref(),
                        file_transfers
                            .as_ref()
                            .ok()
                            .map(|snapshot| snapshot.download_dir.as_str()),
                    );
                changed |= self.state.reconcile_file_share(file_transfers, accept_dir);
                if self.state.daemon_running && self.download_dir_sync.should_retry(Instant::now())
                {
                    self.push_download_dir_to_daemon(cx);
                }
                if self.state.daemon_running
                    && self.blocklist_sync_pending.is_some()
                    && self.blocklist_sync_retry.should_retry(Instant::now())
                {
                    self.flush_blocklist_sync(cx);
                }
                if self.state.daemon_running
                    && self.notification_actions.has_pending()
                    && self.notification_action_retry.should_retry(Instant::now())
                {
                    self.flush_notification_actions(cx);
                }
                // Only a complete list proves absence. The newer remote response
                // may already have reconnected a peer that was missing from it.
                if complete {
                    if self.expand_cast.active()
                        && device_missing(&self.state.known_devices, &self.expand_cast.device_id)
                    {
                        self.stop_expand_cast(cx);
                        changed = true;
                    }
                    if self.kms.active()
                        && device_missing(&self.state.known_devices, &self.kms.device_id)
                    {
                        self.stop_kms(cx);
                        changed = true;
                    }
                    if self.state.cast.active()
                        && device_missing(&self.state.known_devices, &self.state.cast.device_id)
                    {
                        self.abort_cast(cx);
                        changed = true;
                    }
                }

                if self
                    .state
                    .connect_pending
                    .as_deref()
                    .is_some_and(|pending| !device_missing(&self.state.known_devices, pending))
                {
                    self.state.connect_pending = None;
                    self.toast(cx, "device.connected");
                    changed = true;
                }
                changed
            }
            AppEvent::DiscoveredDevices(devices) => {
                self.state.reconcile_discovered_devices(devices)
            }
            AppEvent::PhoneCastRequest { device } => {
                let device_id = device.device_id.clone();
                let known_changed = self.state.remember_connected_device(device);
                if self.state.cast.active() && self.state.cast.device_id == device_id {
                    return known_changed;
                }
                if self.state.cast.active() || self.kms.active() || self.expand_cast.active() {
                    self.toast(cx, "session.cast.incoming_busy");
                    return true;
                }
                self.toast(cx, "session.cast.incoming");
                self.start_cast(device_id, cx);
                true
            }
            AppEvent::TabletShareRequest { device, mode } => {
                let device_id = device.device_id.clone();
                let known_changed = self.state.remember_connected_device(device);
                let duplicate = if mode == 0 {
                    self.kms.active() && self.kms.device_id == device_id
                } else {
                    self.expand_cast.active()
                        && self.expand_cast.device_id == device_id
                        && self.expand_cast.mode == Some(mode)
                };
                if duplicate {
                    return known_changed;
                }
                if self.kms.active() || self.expand_cast.active() || self.state.cast.active() {
                    self.toast(cx, "session.screen.incoming_busy");
                    return true;
                }
                if mode == 0 {
                    self.toast(cx, "session.kms.incoming");
                    self.start_kms(device_id, cx);
                } else if mode == 1 && !cfg!(target_os = "linux") {
                    self.toast(cx, "session.screen.extend_unsupported");
                } else {
                    self.toast(
                        cx,
                        if mode == 1 {
                            "session.screen.incoming_extend"
                        } else {
                            "session.screen.incoming_mirror"
                        },
                    );
                    self.start_expand_cast_with_mode(device_id, Some(mode), cx);
                }
                true
            }
            AppEvent::Notification(record) => self.handle_notification(record, cx),
            AppEvent::NotificationSnapshot {
                records,
                requested_at,
            } => self.handle_notification_snapshot(records, requested_at, cx),
            AppEvent::Transfer(record) => {
                self.update_transfers(cx, |log, notify| log.apply_event(record, notify));
                false
            }
            AppEvent::IpcMessage(val) => {
                let req_data = if val
                    .get("payload")
                    .and_then(|p| p.get("event"))
                    .and_then(|e| e.as_str())
                    == Some("onConnectRequested")
                {
                    val.get("payload").and_then(|p| p.get("data"))
                } else if val.get("event").and_then(|e| e.as_str()) == Some("onConnectRequested") {
                    val.get("data")
                } else {
                    None
                };

                if let Some(data) = req_data {
                    let req = ConnectionRequest {
                        device_name: data["device_name"]
                            .as_str()
                            .map(str::trim)
                            .filter(|name| !name.is_empty())
                            .unwrap_or_default()
                            .to_string(),
                        device_type: data["device_type"].as_str().unwrap_or_default().to_string(),
                        connect_type: data["connect_type"].as_str().unwrap_or("wlan").to_string(),
                        device_address: data["device_address"]
                            .as_str()
                            .unwrap_or_default()
                            .to_string(),
                        device_lan_address: data["device_lan_address"]
                            .as_str()
                            .map(str::to_string)
                            .filter(|address| !address.is_empty()),
                        connection_id: data["connection_id"]
                            .as_str()
                            .unwrap_or_default()
                            .to_string(),
                    };
                    info!("Incoming connection approval request: {:?}", req);
                    if !self.state.receive_approval(req) {
                        return false;
                    }
                    self.prepare_approval(cx);
                    cx.emit(ApprovalPending);
                    return true;
                }

                let event_type = val
                    .get("event")
                    .and_then(|e| e.as_str())
                    .unwrap_or_default();
                match event_type {
                    "clipboard_callback" => {
                        if let Some(content) = val.get("content").and_then(|c| c.as_str()) {
                            return self.state.add_clipboard_record(
                                content,
                                val["source"].as_str() == Some("local"),
                                val["device_id"].as_str(),
                                val["device_name"].as_str(),
                            );
                        }
                    }
                    "notification_deleted" => {
                        if let Some(key) = val["data"]["key"].as_str() {
                            self.state.delete_notification_by_key(key);
                            return true;
                        }
                    }
                    "connect_failed" | "connect_connected" => {
                        let data = &val["data"];
                        if !data["device_id"]
                            .as_str()
                            .is_some_and(|id| self.state.take_pending_connect(id))
                        {
                            return false;
                        }
                        if event_type == "connect_failed" {
                            let message = if let Some(error) = diagnostic::reverse_reason(data) {
                                diagnostic::message(diagnostic::context(
                                    "device.connection_failed",
                                    error,
                                ))
                            } else {
                                "device.connection_failed_unknown".into()
                            };
                            self.toast(cx, message);
                        } else {
                            self.toast(cx, "device.connected");
                        }
                        return true;
                    }
                    "connect_request_expired" | "connect_request_resolved" => {
                        let data = &val["data"];
                        let (Some(address), Some(id)) = (
                            data["device_address"].as_str(),
                            data["connection_id"].as_str(),
                        ) else {
                            return false;
                        };
                        let closed = self.state.close_approval(address, id);
                        if closed && event_type == "connect_request_expired" {
                            self.toast(cx, "device.request_expired");
                        }
                        return closed;
                    }
                    "disconnect_callback" => {
                        let Some(id) = val["data"]["device_id"].as_str() else {
                            return false;
                        };
                        if id.eq_ignore_ascii_case(&self.state.cast.device_id) {
                            self.abort_cast(cx);
                        }
                        if id.eq_ignore_ascii_case(&self.kms.device_id) {
                            self.stop_kms(cx);
                        }
                        if id.eq_ignore_ascii_case(&self.expand_cast.device_id) {
                            self.stop_expand_cast(cx);
                        }
                        self.state.mark_device_disconnected(id);
                        self.toast(cx, "device.disconnected");
                        return true;
                    }
                    _ => {}
                }
                false
            }
            AppEvent::Toast(msg) => {
                self.toast(cx, msg);
                true
            }
            AppEvent::DaemonStartup(result) => {
                if let Err(error) = result {
                    self.state.daemon_starting = false;
                    self.state.daemon_running = false;
                    self.toast(cx, Message::with_detail("daemon.startup_failed", error));
                    true
                } else {
                    // Keep showing the startup status until /status answers.
                    false
                }
            }
            AppEvent::EventStreamConnected => {
                // A fast daemon restart can reconnect before the poller ever
                // observes daemon_running = false; resync on every reconnect.
                if self.state.daemon_running {
                    self.sync_notification_blocklist_to_daemon(cx);
                    if self.notification_actions.has_pending() {
                        self.notification_action_retry.arm();
                        self.flush_notification_actions(cx);
                    }
                }
                false
            }
            AppEvent::EventStreamDisconnected => {
                let closed = self.state.connection_request.take().is_some();
                if self.state.connect_pending.take().is_some() {
                    self.toast(cx, "device.connection_unconfirmed");
                    return true;
                }
                closed
            }
            AppEvent::CastChanged { generation, event } => {
                if generation != self.state.cast.generation || !self.state.cast.active() {
                    return false;
                }
                if self.state.cast.phase == CastPhase::Stopping
                    && !matches!(event, CastEvent::Closed | CastEvent::Error(_))
                {
                    return false;
                }
                match event {
                    CastEvent::Phase(phase) => {
                        self.state.cast.phase = phase;
                        self.state.cast.detail = match phase {
                            CastPhase::Probing => "session.cast.probing",
                            CastPhase::Starting => "session.cast.starting",
                            CastPhase::Waiting => "session.cast.waiting",
                            CastPhase::Negotiating => "session.cast.negotiating",
                            _ => "session.cast.changed",
                        }
                        .into();
                    }
                    CastEvent::Displaying { width, height } => {
                        self.state.cast.phase = CastPhase::Displaying;
                        self.state.cast.detail = Message::Resolution { width, height };
                    }
                    CastEvent::Error(error) if self.state.cast.phase != CastPhase::Stopping => {
                        self.fail_cast(error, cx);
                    }
                    CastEvent::Closed | CastEvent::Error(_) => {
                        self.sessions.finish_cast(cx);
                        self.state.cast.phase = CastPhase::Idle;
                        self.state.cast.detail = "session.cast.stopped".into();
                    }
                }
                true
            }
        }
    }
}
#[cfg(test)]
mod polling_tests {
    use super::{
        DAEMON_MAX_CONSECUTIVE_FAILURES, DOWNLOAD_DIR_MAX_RETRIES, DownloadDirSync, PollGuard,
        current_device_snapshot, device_missing,
    };
    use crate::state::{AppState, DeviceInfo};
    use std::time::{Duration, Instant};

    fn device(id: &str, device_type: &str, connected: bool) -> DeviceInfo {
        DeviceInfo {
            device_id: id.into(),
            device_type: device_type.into(),
            is_connected: connected,
            ..Default::default()
        }
    }

    fn tablet(id: &str, connected: bool) -> DeviceInfo {
        device(id, "tablet", connected)
    }

    #[test]
    fn keyboard_mouse_sharing_accepts_only_tablets() {
        assert!(!device("phone-1", "phone", true).kms_capable());
        assert!(tablet("tablet-1", true).kms_capable());
        assert!(!device("unknown-1", "unknown", true).kms_capable());
        assert!(!device("empty-1", "", true).kms_capable());
    }

    #[test]
    fn status_failure_is_transient_but_repeated_failure_stops_sharing() {
        let mut guard = PollGuard::default();
        assert_eq!(guard.observe_status(Some(true)), Some(true));
        assert_eq!(guard.observe_status(None), None);
        assert_eq!(guard.observe_status(Some(true)), Some(true));
        for _ in 1..DAEMON_MAX_CONSECUTIVE_FAILURES {
            assert_eq!(guard.observe_status(None), None);
        }
        assert_eq!(guard.observe_status(None), Some(false));
        assert_eq!(guard.observe_status(Some(true)), Some(true));
        assert_eq!(guard.observe_status(None), None);
        assert_eq!(guard.observe_status(Some(false)), Some(false));
        assert_eq!(guard.observe_status(None), None);
    }

    #[test]
    fn stale_snapshot_cannot_stop_new_share_or_mark_device_offline() {
        let start = Instant::now();
        let before = start - Duration::from_millis(1);
        let after = start + Duration::from_millis(1);
        let mut state = AppState::new();
        state.remember_connected_device(tablet("tablet-1", true));

        // The request began before the share but its empty response arrived later.
        let stale = current_device_snapshot(Ok(vec![]), before, Some(start));
        assert!(stale.is_none());
        assert!(state.known_devices[0].is_connected);
        assert!(current_device_snapshot(Ok(vec![]), start, Some(start)).is_none());
        assert!(current_device_snapshot(Err("unavailable".into()), after, Some(start)).is_none());

        let connected =
            current_device_snapshot(Ok(vec![tablet("tablet-1", true)]), after, Some(start))
                .unwrap();
        assert!(!device_missing(&connected, "tablet-1"));
        state.reconcile_devices(Some(connected), Ok(None));
        assert!(state.known_devices[0].is_connected);

        // A fresh snapshot is authoritative, including an explicitly offline
        // entry or an empty list; genuine disconnects must stop the share.
        let offline =
            current_device_snapshot(Ok(vec![tablet("tablet-1", false)]), after, Some(start))
                .unwrap();
        assert!(device_missing(&offline, "tablet-1"));
        let missing = current_device_snapshot(Ok(vec![]), after, Some(start)).unwrap();
        assert!(device_missing(&missing, "tablet-1"));
        state.reconcile_devices(Some(missing.clone()), Ok(None));
        assert!(!state.known_devices[0].is_connected);

        // A later share must not accept a snapshot from the preceding one.
        let restarted = after + Duration::from_millis(1);
        assert!(current_device_snapshot(Ok(missing), after, Some(restarted)).is_none());
        assert!(current_device_snapshot(Ok(vec![]), before, None).is_some());
    }

    #[test]
    fn download_dir_sync_coalesces_and_repairs_a_late_daemon_write() {
        let daemon = oplus_connect_daemon::file_share::FileShareRegistry::new();
        let workspace = tempfile::tempdir().unwrap();
        let [first, second, last] =
            ["first", "second", "last"].map(|name| workspace.path().join(name));
        let mut sync = DownloadDirSync::default();
        let now = Instant::now();
        sync.arm_retries(true);
        let delayed = sync.begin(first.to_str()).unwrap();
        for newer in [&second, &last] {
            sync.arm_retries(true);
            assert!(sync.begin(newer.to_str()).is_none());
        }
        assert!(!sync.should_retry(now));
        assert!(!sync.accepts_poll(now, None, first.to_str()));
        assert!(!sync.finish(false, now)); // The first caller timed out.
        let latest = sync.begin(last.to_str()).unwrap();
        assert!(latest.notify_error);
        let applied = daemon
            .set_download_dir(latest.setting.map(Into::into))
            .unwrap();
        assert!(sync.finish(true, now));
        assert!(!sync.accepts_poll(now, applied.to_str(), first.to_str()));
        let later = now + Duration::from_secs(1);
        assert!(sync.accepts_poll(later, applied.to_str(), daemon.download_dir().to_str()));
        assert!(!sync.should_retry(later));

        daemon
            .set_download_dir(delayed.setting.map(Into::into))
            .unwrap();
        assert!(sync.accepts_poll(later, applied.to_str(), daemon.download_dir().to_str()));
        assert!(sync.should_retry(later));
        let correction = sync.begin(last.to_str()).unwrap();
        assert!(!correction.notify_error);
        daemon
            .set_download_dir(correction.setting.map(Into::into))
            .unwrap();
        assert!(sync.finish(true, later));
        assert_eq!(daemon.download_dir(), last);
        assert!(!sync.should_retry(later));
    }

    #[test]
    fn download_dir_sync_rearms_on_reconnect_and_backs_off_until_recovery() {
        let mut sync = DownloadDirSync::default();
        let now = Instant::now();
        sync.arm_retries(false);
        sync.begin(None).unwrap();
        sync.arm_retries(false); // Reconnected before the old reply arrived.
        assert!(sync.begin(None).is_none());
        assert!(!sync.finish(true, now));
        for _ in 0..DOWNLOAD_DIR_MAX_RETRIES {
            assert!(sync.should_retry(now));
            sync.begin(None).unwrap();
            assert!(sync.finish(false, now));
        }
        assert!(!sync.should_retry(now));
        let later = now + Duration::from_secs(60);
        assert!(sync.should_retry(later));
        let reset = sync.begin(None).unwrap();
        assert!(reset.setting.is_none());
        assert!(sync.finish(true, later));
        let next = later + Duration::from_secs(1);
        assert!(sync.accepts_poll(next, Some("/daemon-default"), Some("/daemon-default")));
        assert!(!sync.should_retry(next));
        assert!(sync.accepts_poll(next, Some("/daemon-default"), Some("/old")));
        assert!(sync.should_retry(next));
    }

    #[test]
    fn cast_window_size_fits_visible_display_without_sidebars() {
        let chrome_w = super::views::cast_window::CAST_BEZEL_PAD_X * 2.0;
        let chrome_h =
            super::views::cast_window::CAST_TOP_BAR_HEIGHT + crate::cast_input::NAV_BAR_HEIGHT;
        // Typical MacBook visible frame (excluding menu bar + Dock): 1512x860.
        let visible = super::size(super::px(1512.0), super::px(860.0));
        let portrait = super::super::sharing::cast_window_size(718, 1560, Some(visible));
        assert!(f32::from(portrait.height) <= 860.0);
        let video_h = f32::from(portrait.height) - chrome_h;
        let expected_w = (video_h * 718.0 / 1560.0).round() + chrome_w;
        assert!((f32::from(portrait.width) - expected_w).abs() <= 1.0);

        // Landscape phone rotated on the same display must also fit width and preserve aspect.
        let landscape = super::super::sharing::cast_window_size(1560, 718, Some(visible));
        assert!(f32::from(landscape.width) <= 1512.0);
        assert!(f32::from(landscape.height) <= 860.0);
        let land_video_h = f32::from(landscape.height) - chrome_h;
        let expected_land_w = (land_video_h * 1560.0 / 718.0).round() + chrome_w;
        assert!((f32::from(landscape.width) - expected_land_w).abs() <= 1.0);
    }
}
