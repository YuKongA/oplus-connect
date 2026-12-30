mod approvals;
pub use approvals::PendingApproval;
mod devices;
mod history_list;
mod transfers;
use oplus_connect_daemon::file_share::FileTransferRecord;
pub(crate) use transfers::{TransferChange, TransferLog};
mod transitions;
use crate::i18n::{Locale, Message};
pub(crate) use devices::{HubDevice, LocalDeviceInfo};
use gpui_kit::SharedString;
use history_list::HistoryList;
pub use transitions::{SwitchSprings, SwitchVisual, TransitionSpeed, UiTransitions};

use chrono::{DateTime, Local};
use oplus_connect_daemon::cast::control::CastLockStatus;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavTab {
    DeviceDetail,
    FileTransfer,
    Clipboard,
    Notifications,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsTab {
    #[default]
    General,
    Sharing,
    About,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileTransferFilter {
    All,
    Outgoing,
    Incoming,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardFilter {
    All,
    Favorites,
    Local,
    Remote,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotificationFilter {
    All,
    Apps,
    System,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClipboardSource {
    Local,
    Remote {
        device_id: Option<SharedString>,
        name: Option<SharedString>,
    },
}

#[derive(Debug, Clone)]
pub struct ClipboardRecord {
    pub id: SharedString,
    pub content: SharedString,
    pub preview: SharedString,
    pub char_count: usize,
    pub source: ClipboardSource,
    pub timestamp: DateTime<Local>,
    pub is_favorite: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotificationRecord {
    pub key: SharedString,
    #[serde(default)]
    pub pkg: SharedString,
    pub label: SharedString,
    pub title: SharedString,
    pub content: SharedString,
    #[serde(skip)]
    pub icon: Option<std::sync::Arc<crate::icons::NotificationIcon>>,
    pub timestamp: DateTime<Local>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockedNotificationApp {
    pub package: String,
    #[serde(default)]
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
}

impl std::fmt::Debug for BlockedNotificationApp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BlockedNotificationApp")
            .field("package", &self.package)
            .field("label", &self.label)
            .field("icon_len", &self.icon.as_ref().map(String::len))
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectionRequest {
    pub device_name: String,
    pub device_type: String,
    pub connect_type: String,
    pub device_address: String,
    pub device_lan_address: Option<String>,
    pub connection_id: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeviceKind {
    Phone,
    Tablet,
    Unknown,
}

impl From<&str> for DeviceKind {
    fn from(value: &str) -> Self {
        match value {
            "phone" => Self::Phone,
            "tablet" => Self::Tablet,
            _ => Self::Unknown,
        }
    }
}

impl DeviceKind {
    pub(crate) fn label(self, locale: Locale) -> &'static str {
        locale.text(match self {
            Self::Phone => "device.phone",
            Self::Tablet => "device.tablet",
            Self::Unknown => "device.generic",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct DeviceInfo {
    pub device_id: String,
    pub device_name: String,
    pub device_model: String,
    #[serde(default)]
    pub device_type: String,
    pub brand: String,
    pub os_version: String,
    pub battery: u8,
    pub is_charging: bool,
    pub connect_type: String,
    pub ip_address: Option<String>,
    pub is_connected: bool,
    pub last_seen: i64,
}

impl DeviceInfo {
    pub(crate) fn kind(&self) -> DeviceKind {
        DeviceKind::from(self.device_type.as_str())
    }

    pub(crate) fn reconnect_address(&self) -> Option<&str> {
        self.ip_address
            .as_deref()
            .map(str::trim)
            .filter(|address| !address.is_empty())
    }

    /// Only tablets expose keyboard/mouse sharing (KMS).
    pub fn kms_capable(&self) -> bool {
        self.kind() == DeviceKind::Tablet
    }
}

fn default_reverse_port() -> u16 {
    oplus_connect_daemon::reverse::REVERSE_SCP_PORT
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredDevice {
    pub device_id: String,
    pub device_name: String,
    pub device_type: String,
    pub ip_address: String,
    #[serde(default = "default_reverse_port")]
    pub port: u16,
    #[serde(default)]
    pub last_seen: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub active_devices: usize,
    pub daemon_version: String,
    pub running: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteDevicePayload {
    pub device_id: String,
    pub device_name: String,
    pub device_model: String,
    pub brand: String,
    pub device_type: String,
    pub os_version: String,
    pub battery_level: u8,
    pub battery_charging: bool,
    pub connect_type: String,
    pub lan_ip: String,
    pub local_ip: String,
    pub device_address: String,
    pub support_link_change: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CastStatus {
    pub device_id: String,
    pub local_addr: Option<std::net::SocketAddr>,
    pub status: Option<CastSessionStatus>,
    #[serde(default)]
    pub lock: CastLockStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CastSessionStatus {
    pub state: String,
    #[serde(default)]
    pub connection_ids: Vec<u64>,
    #[serde(default)]
    pub peer_roles: std::collections::HashMap<u64, String>,
    pub last_error: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExpandCastStatus {
    pub device_id: String,
    pub status: String,
    pub tablet_width: Option<u32>,
    pub tablet_height: Option<u32>,
    pub local_addr: Option<std::net::SocketAddr>,
    pub connection_id: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", content = "payload", rename_all = "snake_case")]
pub enum CastIncoming {
    Signaling(serde_json::Value),
    Control(serde_json::Value),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CastPhase {
    Idle,
    Probing,
    Starting,
    Waiting,
    Negotiating,
    Displaying,
    Stopping,
    Failed,
}

#[derive(Debug, Clone)]
pub struct CastViewState {
    pub device_id: String,
    pub generation: u64,
    pub phase: CastPhase,
    pub detail: Message,
}

impl Default for CastViewState {
    fn default() -> Self {
        Self {
            device_id: String::new(),
            generation: 0,
            phase: CastPhase::Idle,
            detail: "session.cast.idle".into(),
        }
    }
}

impl CastViewState {
    pub fn active(&self) -> bool {
        !matches!(self.phase, CastPhase::Idle | CastPhase::Failed)
    }

    pub fn accepts_frames(&self, generation: u64) -> bool {
        self.generation == generation && self.active() && self.phase != CastPhase::Stopping
    }
}

#[derive(Debug, Clone)]
pub enum CastEvent {
    Phase(CastPhase),
    Displaying { width: u32, height: u32 },
    Error(Message),
    Closed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileTransfersSnapshot {
    pub ready: bool,
    #[serde(default)]
    pub ready_device_ids: Vec<String>,
    pub download_dir: String,
    #[serde(default)]
    pub transfers: Vec<FileTransferRecord>,
}

#[derive(Debug)]
pub struct DaemonPollSnapshot {
    pub status: Result<DaemonStatus, String>,
    pub devices: Result<Vec<DeviceInfo>, String>,
    pub devices_requested_at: std::time::Instant,
    pub remote: Result<Option<RemoteDevicePayload>, String>,
    pub discovered_devices: Result<Vec<DiscoveredDevice>, String>,
    pub transfers_requested_at: std::time::Instant,
    pub file_transfers: Result<FileTransfersSnapshot, String>,
}

#[derive(Debug)]
pub enum AppEvent {
    DaemonPolled(Box<DaemonPollSnapshot>),
    DiscoveredDevices(Vec<DiscoveredDevice>),
    IpcMessage(serde_json::Value),
    Notification(NotificationRecord),
    NotificationSnapshot {
        records: Vec<NotificationRecord>,
        requested_at: std::time::Instant,
    },
    Transfer(FileTransferRecord),
    TabletShareRequest {
        device: DeviceInfo,
        mode: u8,
    },
    PhoneCastRequest {
        device: DeviceInfo,
    },
    Toast(String),
    DaemonStartup(Result<(), String>),
    EventStreamConnected,
    EventStreamDisconnected,
    CastChanged {
        generation: u64,
        event: CastEvent,
    },
}

pub struct AppState {
    pub cast: CastViewState,
    // Devices seen so far, connected first; persisted beside ksc.bin.
    pub known_devices: Vec<DeviceInfo>,
    pub known_devices_dirty: bool,
    // Nearby peers discovered on the LAN via active SDP; ephemeral (not persisted).
    pub discovered_devices: Vec<DiscoveredDevice>,
    pub discovery_refreshing: bool,
    pub ui_transitions: UiTransitions,
    hub: std::cell::OnceCell<Vec<HubDevice>>,
    pub clipboard_history: Vec<ClipboardRecord>,
    pub notification_history: Vec<NotificationRecord>,
    pub notification_blocklist: Vec<BlockedNotificationApp>,
    /// Set when a keyboard delete must be mirrored to the daemon.
    pub pending_notification_delete: Option<String>,
    pub blocked_apps_expanded: bool,
    pub blocked_icons: std::cell::RefCell<
        std::collections::HashMap<String, std::sync::Arc<crate::icons::NotificationIcon>>,
    >,
    pub(crate) transfers: TransferLog,
    pub(crate) transfer_filter: FileTransferFilter,
    pub file_share_ready: bool,
    pub file_share_ready_devices: Vec<String>,
    pub download_dir: Option<String>,
    /// Persisted receive-folder override; `None` keeps the daemon default.
    pub download_dir_setting: Option<String>,
    clipboard_list: HistoryList,
    notification_list: HistoryList,
    pub connection_request: Option<PendingApproval>,
    pub active_tab: NavTab,
    /// Orthogonal modal overlay state — opening Settings never overwrites `active_tab`.
    pub settings_open: bool,
    /// Selected device bubble in the Devices hub.
    pub selected_device_id: Option<String>,
    pub device_actions_collapsed: bool,
    /// Inline two-step confirmation key (e.g. clear clipboard/notifications).
    pub confirm_action: Option<&'static str>,

    pub daemon_running: bool,
    // Set until /status answers or startup fails/times out.
    pub daemon_starting: bool,
    // Target of the PC-initiated LAN connection waiting for the phone/user.
    // Multi-device: another connected peer must not make this look finished.
    pub connect_pending: Option<String>,
    // Bounds startup when a daemon exists but never answers IPC.
    pub daemon_startup_failures: u8,
    pub search_query: String,
    pub clipboard_filter: ClipboardFilter,
    /// Mirrors the settings page; the cast session reads these.
    pub cast_audio: bool,
    pub cast_input: bool,
    pub cast_h265: bool,
    pub expand_cast_settings: crate::persisted::ExpandCastSettings,
    pub expand_cast_settings_feedback: Option<Message>,
}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}

impl AppState {
    pub fn new() -> Self {
        Self {
            cast: CastViewState::default(),
            known_devices: Vec::new(),
            known_devices_dirty: false,
            discovered_devices: Vec::new(),
            discovery_refreshing: false,
            ui_transitions: UiTransitions::default(),
            hub: Default::default(),
            clipboard_history: Vec::new(),
            notification_history: Vec::new(),
            notification_blocklist: Vec::new(),
            pending_notification_delete: None,
            blocked_apps_expanded: false,
            blocked_icons: std::cell::RefCell::new(std::collections::HashMap::new()),
            transfers: TransferLog::default(),
            transfer_filter: FileTransferFilter::All,
            file_share_ready: false,
            file_share_ready_devices: Vec::new(),
            download_dir: None,
            download_dir_setting: None,
            clipboard_list: HistoryList::default(),
            notification_list: HistoryList::default(),
            connection_request: None,
            active_tab: NavTab::DeviceDetail,
            settings_open: false,
            selected_device_id: None,
            device_actions_collapsed: false,
            confirm_action: None,
            daemon_running: false,
            daemon_starting: false,
            connect_pending: None,
            daemon_startup_failures: 0,
            search_query: String::new(),
            clipboard_filter: ClipboardFilter::All,
            cast_audio: true,
            cast_input: true,
            cast_h265: true,
            expand_cast_settings: crate::persisted::ExpandCastSettings::default(),
            expand_cast_settings_feedback: None,
        }
    }

    /// Two-step inline confirmation: first click arms the key and returns
    /// `false`; a second click on the same key disarms and returns `true`.
    pub fn request_confirm(&mut self, key: &'static str) -> bool {
        if self.confirm_action == Some(key) {
            self.confirm_action = None;
            true
        } else {
            self.confirm_action = Some(key);
            false
        }
    }

    pub fn is_confirming(&self, key: &'static str) -> bool {
        self.confirm_action == Some(key)
    }

    pub fn clear_confirm(&mut self) {
        self.confirm_action = None;
    }

    pub(crate) fn take_pending_connect(&mut self, device_id: &str) -> bool {
        self.connect_pending
            .take_if(|pending| pending.eq_ignore_ascii_case(device_id))
            .is_some()
    }

    pub(crate) fn add_clipboard_record(
        &mut self,
        content: &str,
        is_local: bool,
        device_id: Option<&str>,
        device_name: Option<&str>,
    ) -> bool {
        let device_id = device_id.filter(|id| !id.is_empty());
        if content.trim().is_empty()
            || self.clipboard_history.first().is_some_and(|row| {
                row.content == content
                    && (is_local
                        || match (&row.source, device_id) {
                            (
                                ClipboardSource::Remote {
                                    device_id: Some(previous),
                                    ..
                                },
                                Some(id),
                            ) => previous.as_str().eq_ignore_ascii_case(id),
                            (
                                ClipboardSource::Remote {
                                    device_id: None, ..
                                },
                                None,
                            ) => true,
                            _ => false,
                        })
            })
        {
            return false;
        }
        let source = if is_local {
            ClipboardSource::Local
        } else {
            let name = device_name
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .or_else(|| {
                    let id = device_id?;
                    self.known_devices
                        .iter()
                        .find(|device| device.device_id.eq_ignore_ascii_case(id))
                        .map(|device| device.device_name.trim())
                        .filter(|name| !name.is_empty())
                });
            ClipboardSource::Remote {
                device_id: device_id.map(Into::into),
                name: name.map(Into::into),
            }
        };

        let content = SharedString::from(content);
        // Bound the single-line projection, not the text copied by the user.
        const PREVIEW_CHARS: usize = 512;
        let end = content
            .char_indices()
            .nth(PREVIEW_CHARS)
            .map_or(content.len(), |(i, _)| i);
        let prefix = &content[..end];
        let preview = if prefix.contains(['\r', '\n']) {
            prefix.replace(['\r', '\n'], " ").into()
        } else if end < content.len() {
            SharedString::from(prefix)
        } else {
            content.clone()
        };
        let record = ClipboardRecord {
            id: Uuid::new_v4().to_string().into(),
            char_count: content.chars().count(),
            content,
            preview,
            source,
            timestamp: Local::now(),
            is_favorite: false,
        };

        self.clipboard_history.insert(0, record);
        if self.clipboard_history.len() > 200 {
            self.clipboard_history.truncate(200);
        }
        self.clipboard_list.invalidate();
        true
    }

    pub fn toggle_clipboard_favorite(&mut self, id: &str) {
        if let Some(item) = self.clipboard_history.iter_mut().find(|r| r.id == id) {
            item.is_favorite = !item.is_favorite;
            self.clipboard_list.invalidate();
        }
    }

    pub fn delete_clipboard_record(&mut self, id: &str) {
        self.clipboard_history.retain(|r| r.id != id);
        self.clipboard_list.invalidate();
    }

    pub fn clear_clipboard_records(&mut self) {
        self.clipboard_history.retain(|r| r.is_favorite);
        self.clipboard_list.invalidate();
    }

    pub fn visible_notification_count(&self) -> usize {
        self.notification_history
            .iter()
            .filter(|record| !self.is_notification_blocked(&record.pkg))
            .count()
    }

    pub fn is_notification_blocked(&self, pkg: &str) -> bool {
        let pkg = oplus_connect_daemon::state::normalize_notification_package_name(pkg);
        !pkg.is_empty()
            && self
                .notification_blocklist
                .iter()
                .any(|blocked| blocked.package == pkg)
    }

    /// Blocked records stay in history but are hidden from the list so
    /// unblocking an app restores its notifications.
    pub fn refresh_notification_visibility(&mut self) {
        self.notification_list.invalidate();
    }

    pub fn add_notification_record(&mut self, mut record: NotificationRecord) {
        self.notification_list.invalidate_row(&record.key);
        if let Some(pos) = self
            .notification_history
            .iter()
            .position(|r| r.key == record.key)
        {
            let previous = self.notification_history.remove(pos);
            // A same-key update often carries only text. Keep the app icon the
            // phone sent with the original Add instead of dropping it.
            if record.icon.is_none() {
                record.icon = previous.icon;
            }
        }
        // Newest first; equal phone timestamps put the latest arrival above
        // earlier records from the same second.
        let position = self
            .notification_history
            .iter()
            .position(|r| r.timestamp <= record.timestamp)
            .unwrap_or(self.notification_history.len());
        self.notification_history.insert(position, record);
        // Blocked bursts must not push visible notifications out of history;
        // unblocking still restores the oldest blocked records that survive.
        while self.notification_history.len() > 200 {
            let evict = self
                .notification_history
                .iter()
                .rposition(|r| self.is_notification_blocked(&r.pkg))
                .unwrap_or(self.notification_history.len() - 1);
            self.notification_history.remove(evict);
        }
    }

    pub fn delete_notification_by_key(&mut self, key: &str) {
        self.notification_history.retain(|r| r.key.as_str() != key);
        self.notification_list.invalidate();
    }

    pub fn clear_notifications(&mut self) {
        self.notification_history.clear();
        self.notification_list.invalidate();
    }
}

#[cfg(test)]
mod clipboard_tests {
    use super::AppState;

    #[test]
    fn multiline_preview_is_bounded_at_unicode_boundaries_without_truncating_copy() {
        let mut state = AppState::new();
        let text = format!("a\n{}尾", "界".repeat(600));
        assert!(state.add_clipboard_record(&text, true, None, None));
        let row = &state.clipboard_history[0];
        assert_eq!(row.preview.as_str(), format!("a {}", "界".repeat(510)));
        assert_eq!(row.char_count, 603);
        assert_eq!(row.content.as_str(), text);
    }
}

#[cfg(test)]
mod cast_tests {
    use super::{CastPhase, CastViewState};

    #[test]
    fn stopped_and_old_generations_cannot_reopen_the_cast_window() {
        let mut state = CastViewState {
            generation: 7,
            phase: CastPhase::Negotiating,
            ..Default::default()
        };
        assert!(state.accepts_frames(7));
        assert!(!state.accepts_frames(6));
        for phase in [CastPhase::Stopping, CastPhase::Idle, CastPhase::Failed] {
            state.phase = phase;
            assert!(!state.accepts_frames(7));
        }
    }
}

#[cfg(test)]
mod notification_icon_tests {
    use super::*;
    use crate::icons::{NotificationIcon, NotificationIcons, TEST_PNG};
    use std::sync::Arc;

    fn record(key: &str, icon: Option<Arc<NotificationIcon>>) -> NotificationRecord {
        NotificationRecord {
            key: key.into(),
            pkg: "".into(),
            label: "抖音".into(),
            title: "标题".into(),
            content: "内容".into(),
            icon,
            timestamp: Local::now(),
        }
    }

    #[test]
    fn notification_history_is_sorted_newest_first() {
        let mut state = AppState::new();
        let make = |key: &str, ts: i64| NotificationRecord {
            key: key.into(),
            pkg: "com.example.app".into(),
            label: "App".into(),
            title: key.into(),
            content: "".into(),
            icon: None,
            timestamp: chrono::DateTime::from_timestamp(ts, 0)
                .unwrap()
                .with_timezone(&Local),
        };
        state.add_notification_record(make("middle", 100));
        state.add_notification_record(make("newest", 200));
        state.add_notification_record(make("oldest", 50));
        let keys: Vec<&str> = state
            .notification_history
            .iter()
            .map(|r| r.key.as_ref())
            .collect();
        assert_eq!(keys, vec!["newest", "middle", "oldest"]);
    }

    #[test]
    fn same_timestamp_keeps_latest_arrival_first() {
        let mut state = AppState::new();
        let timestamp = chrono::DateTime::from_timestamp(100, 0)
            .unwrap()
            .with_timezone(&Local);
        let record = |key: &str| NotificationRecord {
            key: key.into(),
            pkg: "com.example.app".into(),
            label: "App".into(),
            title: key.into(),
            content: "".into(),
            icon: None,
            timestamp,
        };
        state.add_notification_record(record("first"));
        state.add_notification_record(record("second"));
        let keys: Vec<&str> = state
            .notification_history
            .iter()
            .map(|r| r.key.as_ref())
            .collect();
        assert_eq!(keys, vec!["second", "first"]);
    }

    #[test]
    fn blocked_packages_are_normalized_and_excluded_from_visible_count() {
        let mut state = AppState::new();
        state.notification_blocklist = vec![BlockedNotificationApp {
            package: "com.example.chat".into(),
            label: "Chat".into(),
            icon: None,
        }];
        assert!(state.is_notification_blocked(" COM.Example.Chat "));
        assert!(!state.is_notification_blocked(""));
        let make = |key: &str, pkg: &str| NotificationRecord {
            key: key.into(),
            pkg: pkg.into(),
            label: "App".into(),
            title: key.into(),
            content: "".into(),
            icon: None,
            timestamp: Local::now(),
        };
        state.add_notification_record(make("chat-1", "com.example.chat"));
        state.add_notification_record(make("other-1", "com.example.other"));
        state.refresh_notification_visibility();
        let keys: Vec<&str> = state
            .notification_history
            .iter()
            .map(|r| r.key.as_ref())
            .collect();
        assert_eq!(keys, vec!["other-1", "chat-1"]);
        assert_eq!(state.visible_notification_count(), 1);
        state.notification_blocklist.clear();
        assert_eq!(state.visible_notification_count(), 2);
    }

    #[test]
    fn same_key_text_update_keeps_the_app_icon() {
        let mut state = AppState::new();
        let icon = NotificationIcons::default().decode(TEST_PNG).unwrap();
        state.add_notification_record(record("same", Some(icon.clone())));
        state.add_notification_record(record("same", None));

        assert_eq!(state.notification_history.len(), 1);
        assert!(Arc::ptr_eq(
            state.notification_history[0].icon.as_ref().unwrap(),
            &icon
        ));
        let serialized = serde_json::to_value(&state.notification_history[0]).unwrap();
        assert!(serialized.get("icon").is_none());
    }

    #[test]
    fn blocked_overflow_evicts_oldest_blocked_before_visible_records() {
        let mut state = AppState::new();
        state.notification_blocklist = vec![BlockedNotificationApp {
            package: "com.example.blocked".into(),
            label: "Blocked".into(),
            icon: None,
        }];
        let make = |key: &str, pkg: &str| NotificationRecord {
            key: key.into(),
            pkg: pkg.into(),
            label: "App".into(),
            title: key.into(),
            content: "".into(),
            icon: None,
            timestamp: Local::now(),
        };
        state.add_notification_record(make("visible", "com.example.visible"));
        for i in 0..250 {
            state.add_notification_record(make(&format!("blocked-{i}"), "com.example.blocked"));
        }
        assert_eq!(state.notification_history.len(), 200);
        assert!(
            state
                .notification_history
                .iter()
                .any(|record| record.key.as_str() == "visible")
        );
        assert_eq!(state.visible_notification_count(), 1);
    }

    #[test]
    fn shared_icons_survive_replacement_until_last_delete_or_clear() {
        let mut state = AppState::new();
        let mut icons = NotificationIcons::default();
        let original = icons.decode(TEST_PNG).unwrap();
        let pixels = Arc::downgrade(original.image());
        state.add_notification_record(record("a", Some(original)));
        state.add_notification_record(record("b", icons.decode(TEST_PNG)));

        let replacement = icons.decode(crate::icons::TEST_GIF).unwrap();
        let replacement_pixels = Arc::downgrade(replacement.image());
        state.add_notification_record(record("a", Some(replacement)));
        assert!(pixels.upgrade().is_some());
        state.delete_notification_by_key("b");
        assert!(pixels.upgrade().is_none());
        assert!(replacement_pixels.upgrade().is_some());
        state.clear_notifications();
        assert!(replacement_pixels.upgrade().is_none());
    }

    #[test]
    fn history_overflow_and_manual_delete_release_the_last_icon() {
        let mut state = AppState::new();
        let mut icons = NotificationIcons::default();
        let original = icons.decode(TEST_PNG).unwrap();
        let pixels = Arc::downgrade(original.image());
        state.add_notification_record(record("oldest", Some(original)));
        for i in 0..200 {
            state.add_notification_record(record(&i.to_string(), None));
        }
        assert_eq!(state.notification_history.len(), 200);
        assert!(pixels.upgrade().is_none());

        let next = icons.decode(TEST_PNG).unwrap();
        let pixels = Arc::downgrade(next.image());
        state.add_notification_record(record("last", Some(next)));
        state.delete_notification_by_key("last");
        assert!(pixels.upgrade().is_none());
    }

    #[test]
    fn new_key_without_icon_has_no_inherited_icon() {
        let mut state = AppState::new();
        state.add_notification_record(record("first", None));
        assert!(state.notification_history[0].icon.is_none());
    }
}
