mod approvals;
pub use approvals::PendingApproval;
mod devices;
mod history_list;
use crate::i18n::{Locale, Message};
pub(crate) use devices::{HubDevice, LocalDeviceInfo};
use gpui_kit::SharedString;
use history_list::HistoryList;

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
    pub char_count: usize,
    pub source: ClipboardSource,
    pub timestamp: DateTime<Local>,
    pub is_favorite: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotificationRecord {
    pub id: SharedString,
    pub key: SharedString,
    pub label: SharedString,
    pub title: SharedString,
    pub content: SharedString,
    #[serde(skip)]
    pub icon: Option<std::sync::Arc<crate::icons::NotificationIcon>>,
    pub timestamp: DateTime<Local>,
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
pub struct FileTransferItem {
    pub id: String,
    pub device_id: String,
    /// `"outgoing"` (PC → phone) or `"incoming"` (phone → PC).
    pub direction: String,
    /// `"waiting"`, `"sending"`, `"receiving"`, `"done"`, `"failed"`, or `"cancelled"`.
    pub state: String,
    pub files: Vec<String>,
    pub total_bytes: u64,
    pub transferred_bytes: u64,
    #[serde(default)]
    pub destination_dir: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    pub timestamp: u64,
}

impl FileTransferItem {
    pub fn is_active(&self) -> bool {
        matches!(self.state.as_str(), "waiting" | "sending" | "receiving")
    }

    pub fn can_cancel(&self) -> bool {
        self.direction == "outgoing" && matches!(self.state.as_str(), "waiting" | "sending")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileTransfersSnapshot {
    pub ready: bool,
    #[serde(default)]
    pub ready_device_ids: Vec<String>,
    pub download_dir: String,
    #[serde(default)]
    pub transfers: Vec<FileTransferItem>,
}

#[derive(Debug)]
pub struct DaemonPollSnapshot {
    pub status: Result<DaemonStatus, String>,
    pub devices: Result<Vec<DeviceInfo>, String>,
    pub devices_requested_at: std::time::Instant,
    pub remote: Result<Option<RemoteDevicePayload>, String>,
    pub discovered_devices: Result<Vec<DiscoveredDevice>, String>,
    pub file_transfers: Result<FileTransfersSnapshot, String>,
}

#[derive(Debug)]
pub enum AppEvent {
    DaemonPolled(Box<DaemonPollSnapshot>),
    DiscoveredDevices(Vec<DiscoveredDevice>),
    IpcMessage(serde_json::Value),
    Notification(NotificationRecord),
    TabletShareRequest { device: DeviceInfo, mode: u8 },
    PhoneCastRequest { device: DeviceInfo },
    Toast(String),
    DaemonStartup(Result<(), String>),
    EventStreamDisconnected,
    CastChanged { generation: u64, event: CastEvent },
}

pub struct AppState {
    pub cast: CastViewState,
    // Devices seen so far, connected first; persisted beside ksc.bin.
    pub known_devices: Vec<DeviceInfo>,
    pub known_devices_dirty: bool,
    // Nearby peers discovered on the LAN via active SDP; ephemeral (not persisted).
    pub discovered_devices: Vec<DiscoveredDevice>,
    pub discovery_refreshing: bool,
    pub clipboard_history: Vec<ClipboardRecord>,
    pub notification_history: Vec<NotificationRecord>,
    pub file_transfers: Vec<FileTransferItem>,
    pub file_share_ready: bool,
    pub file_share_ready_devices: Vec<String>,
    pub file_transfer_filter: FileTransferFilter,
    pub file_transfer_target: Option<String>,
    pub download_dir: Option<String>,
    clipboard_list: HistoryList,
    notification_list: HistoryList,
    pub connection_request: Option<PendingApproval>,
    pub active_tab: NavTab,
    /// Orthogonal modal overlay state — opening Settings never overwrites `active_tab`.
    pub settings_open: bool,
    pub settings_tab: SettingsTab,
    pub language_menu_open: bool,
    /// Selected device bubble in the Devices hub.
    pub selected_device_id: Option<String>,
    pub device_actions_collapsed: bool,
    /// Inline two-step confirmation key (e.g. clear clipboard/notifications).
    pub confirm_action: Option<&'static str>,
    // Consumed once by RootView for the floating pill toast.
    pub toast_message: Option<Message>,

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
    pub last_copied_id: Option<SharedString>,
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
            clipboard_history: Vec::new(),
            notification_history: Vec::new(),
            file_transfers: Vec::new(),
            file_share_ready: false,
            file_share_ready_devices: Vec::new(),
            file_transfer_filter: FileTransferFilter::All,
            file_transfer_target: None,
            download_dir: None,
            clipboard_list: HistoryList::default(),
            notification_list: HistoryList::default(),
            connection_request: None,
            active_tab: NavTab::DeviceDetail,
            settings_open: false,
            settings_tab: SettingsTab::General,
            language_menu_open: false,
            selected_device_id: None,
            device_actions_collapsed: false,
            confirm_action: None,
            toast_message: None,
            daemon_running: false,
            daemon_starting: false,
            connect_pending: None,
            daemon_startup_failures: 0,
            search_query: String::new(),
            clipboard_filter: ClipboardFilter::All,
            last_copied_id: None,
            cast_audio: true,
            cast_input: true,
            cast_h265: true,
            expand_cast_settings: crate::persisted::ExpandCastSettings::default(),
            expand_cast_settings_feedback: None,
        }
    }

    pub fn set_toast(&mut self, message: impl Into<Message>) {
        self.toast_message = Some(message.into());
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

        let record = ClipboardRecord {
            id: Uuid::new_v4().to_string().into(),
            content: content.into(),
            char_count: content.chars().count(),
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
        self.set_toast("history.clipboard_cleared");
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
        self.notification_history.insert(0, record);
        if self.notification_history.len() > 200 {
            self.notification_history.truncate(200);
        }
    }

    pub fn delete_notification_record(&mut self, id: &str) {
        self.notification_history.retain(|r| r.id.as_str() != id);
        self.notification_list.invalidate();
    }

    pub fn delete_notification_by_key(&mut self, key: &str) {
        self.notification_history.retain(|r| r.key.as_str() != key);
        self.notification_list.invalidate();
    }

    pub fn clear_notifications(&mut self) {
        self.notification_history.clear();
        self.notification_list.invalidate();
        self.set_toast("history.notifications_cleared");
    }

    pub fn upsert_file_transfer(&mut self, item: FileTransferItem) -> bool {
        if let Some(existing) = self.file_transfers.iter_mut().find(|t| t.id == item.id) {
            if *existing == item {
                return false;
            }
            *existing = item;
            return true;
        }
        self.file_transfers.insert(0, item);
        self.file_transfers.truncate(50);
        true
    }

    pub fn is_file_share_ready(&self, device_id: &str) -> bool {
        self.file_share_ready_devices
            .iter()
            .any(|id| id.eq_ignore_ascii_case(device_id))
    }

    pub fn resolved_file_transfer_target(&self) -> Option<&DeviceInfo> {
        if let Some(target_id) = self.file_transfer_target.as_deref()
            && let Some(device) = self
                .known_devices
                .iter()
                .find(|d| d.is_connected && d.device_id.eq_ignore_ascii_case(target_id))
        {
            return Some(device);
        }
        self.known_devices
            .iter()
            .find(|d| d.is_connected && self.is_file_share_ready(&d.device_id))
            .or_else(|| self.known_devices.iter().find(|d| d.is_connected))
    }

    pub fn reconcile_file_transfers(
        &mut self,
        snapshot: Result<FileTransfersSnapshot, String>,
    ) -> bool {
        let Ok(snapshot) = snapshot else {
            let mut changed = false;
            if self.file_share_ready {
                self.file_share_ready = false;
                changed = true;
            }
            if !self.file_share_ready_devices.is_empty() {
                self.file_share_ready_devices.clear();
                changed = true;
            }
            return changed;
        };
        let mut changed = false;
        if self.file_share_ready != snapshot.ready {
            self.file_share_ready = snapshot.ready;
            changed = true;
        }
        if self.file_share_ready_devices != snapshot.ready_device_ids {
            self.file_share_ready_devices = snapshot.ready_device_ids;
            changed = true;
        }
        let next_dir = (!snapshot.download_dir.is_empty()).then_some(snapshot.download_dir);
        if self.download_dir != next_dir {
            self.download_dir = next_dir;
            changed = true;
        }
        if self.file_transfers != snapshot.transfers {
            self.file_transfers = snapshot.transfers;
            self.file_transfers.truncate(50);
            changed = true;
        }
        changed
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
            id: key.into(),
            key: key.into(),
            label: "抖音".into(),
            title: "标题".into(),
            content: "内容".into(),
            icon,
            timestamp: Local::now(),
        }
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
        assert!(serialized.get("icon_base64").is_none());
        assert!(serialized.get("icon").is_none());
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
        state.delete_notification_record("last");
        assert!(pixels.upgrade().is_none());
    }

    #[test]
    fn new_key_without_icon_has_no_inherited_icon() {
        let mut state = AppState::new();
        state.add_notification_record(record("first", None));
        assert!(state.notification_history[0].icon.is_none());
    }
}

#[cfg(test)]
mod file_transfer_state_tests {
    use super::*;

    fn transfer(id: &str, state: &str, transferred: u64) -> FileTransferItem {
        FileTransferItem {
            id: id.into(),
            device_id: "dev-1".into(),
            direction: "outgoing".into(),
            state: state.into(),
            files: vec!["photo.png".into()],
            total_bytes: 1000,
            transferred_bytes: transferred,
            destination_dir: None,
            error: None,
            timestamp: 1,
        }
    }

    #[test]
    fn upsert_orders_newest_first_updates_in_place_and_caps_at_50() {
        let mut state = AppState::new();
        assert!(state.upsert_file_transfer(transfer("t1", "waiting", 0)));
        assert!(state.upsert_file_transfer(transfer("t2", "waiting", 0)));
        assert_eq!(state.file_transfers[0].id, "t2");
        assert_eq!(state.file_transfers[1].id, "t1");

        assert!(!state.upsert_file_transfer(transfer("t1", "waiting", 0)));
        assert!(state.upsert_file_transfer(transfer("t1", "sending", 500)));
        assert_eq!(state.file_transfers[1].state, "sending");
        assert_eq!(state.file_transfers[1].transferred_bytes, 500);

        for i in 0..60 {
            state.upsert_file_transfer(transfer(&format!("bulk-{i}"), "done", 1000));
        }
        assert_eq!(state.file_transfers.len(), 50);
    }

    #[test]
    fn reconcile_updates_readiness_download_dir_and_list() {
        let mut state = AppState::new();
        let snap = FileTransfersSnapshot {
            ready: true,
            ready_device_ids: vec!["dev-1".into()],
            download_dir: "/home/user/Downloads/OPlusConnect".into(),
            transfers: vec![transfer("t1", "done", 1000)],
        };
        assert!(state.reconcile_file_transfers(Ok(snap.clone())));
        assert!(state.file_share_ready);
        assert!(state.is_file_share_ready("DEV-1"));
        assert!(!state.is_file_share_ready("dev-2"));
        assert_eq!(
            state.download_dir.as_deref(),
            Some("/home/user/Downloads/OPlusConnect")
        );
        assert_eq!(state.file_transfers.len(), 1);
        assert!(!state.reconcile_file_transfers(Ok(snap)));
        assert!(state.reconcile_file_transfers(Err("daemon unavailable".into())));
        assert!(!state.file_share_ready);
        assert!(!state.is_file_share_ready("dev-1"));
        assert!(!state.reconcile_file_transfers(Err("daemon unavailable".into())));
    }

    #[test]
    fn resolved_target_prefers_explicit_then_ready_then_connected() {
        let mut state = AppState::new();
        let make_dev = |id: &str, connected: bool| DeviceInfo {
            device_id: id.into(),
            device_name: id.into(),
            device_type: "phone".into(),
            is_connected: connected,
            ..DeviceInfo::default()
        };
        state.known_devices = vec![make_dev("dev-1", true), make_dev("dev-2", true)];
        state.file_share_ready_devices = vec!["dev-2".into()];

        assert_eq!(
            state
                .resolved_file_transfer_target()
                .map(|d| d.device_id.as_str()),
            Some("dev-2")
        );

        state.file_transfer_target = Some("DEV-1".into());
        assert_eq!(
            state
                .resolved_file_transfer_target()
                .map(|d| d.device_id.as_str()),
            Some("dev-1")
        );

        state.known_devices[0].is_connected = false;
        assert_eq!(
            state
                .resolved_file_transfer_target()
                .map(|d| d.device_id.as_str()),
            Some("dev-2")
        );
    }
}
