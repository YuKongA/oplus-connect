use crate::cast::control::CastRegistry;
use crate::expand_cast::control::ExpandCastRegistry;
use crate::file_share::FileShareRegistry;
use crate::kms::control::KmsRegistry;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use tokio::sync::{RwLock, broadcast};

static NEXT_LIFECYCLE_TOKEN: AtomicU64 = AtomicU64::new(1);

fn next_lifecycle_token() -> u64 {
    loop {
        let token = NEXT_LIFECYCLE_TOKEN.fetch_add(1, Ordering::Relaxed);
        if token != 0 {
            return token;
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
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
    pub connect_type: String, // "usb" or "wifi"
    pub ip_address: Option<String>,
    pub is_connected: bool,
    pub last_seen: u64,
}

/// Device discovered on the local network via SDP `QUERY` -> `ANNOUNCE`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredDevice {
    pub device_id: String,
    pub device_name: String,
    pub device_type: String,
    pub ip_address: String,
    pub port: u16,
    pub last_seen: u64,
}

/// SCP Sync field 4 and EPI tag 10 share the captured phone/tablet categories.
pub fn device_type_name(category: u64) -> &'static str {
    match category {
        8 => "phone",
        10 => "tablet",
        _ => "unknown",
    }
}

pub fn normalize_notification_package_name(name: &str) -> String {
    name.trim().to_ascii_lowercase()
}

/// Normalizes a phone notification's package: key segment 2, else pkgName.
pub fn normalize_notification_package(key: &str, pkg_name: &str) -> String {
    let from_key = key.split('|').nth(1).unwrap_or_default();
    let value = if from_key.trim().is_empty() {
        pkg_name
    } else {
        from_key
    };
    normalize_notification_package_name(value)
}

const MAX_NOTIFICATION_STORED: usize = 100;
const MAX_NOTIFICATION_BLOCKLIST: usize = 256;
const MAX_NOTIFICATION_PACKAGE_LEN: usize = 256;

fn notification_blocklist_path() -> std::path::PathBuf {
    crate::net_utils::config_dir()
        .join("oppo-connect")
        .join("notification-blocklist.json")
}

fn load_notification_blocklist_from(path: &std::path::Path) -> Vec<String> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => {
            tracing::warn!(
                "Cannot read notification blocklist {}: {error}",
                path.display()
            );
            return Vec::new();
        }
    };
    let value: serde_json::Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(error) => {
            tracing::warn!("Invalid notification blocklist {}: {error}", path.display());
            return Vec::new();
        }
    };
    let Some(items) = value.as_array() else {
        tracing::warn!(
            "Invalid notification blocklist {}: expected array",
            path.display()
        );
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut packages = Vec::new();
    for item in items {
        let raw = item
            .get("package")
            .and_then(|value| value.as_str())
            .or_else(|| item.as_str());
        let Some(raw) = raw else { continue };
        let package = normalize_notification_package_name(raw);
        if package.is_empty()
            || package.len() > MAX_NOTIFICATION_PACKAGE_LEN
            || package.chars().any(char::is_control)
            || !seen.insert(package.clone())
        {
            continue;
        }
        if packages.len() >= MAX_NOTIFICATION_BLOCKLIST {
            break;
        }
        packages.push(package);
    }
    packages
}

/// Loads the GUI-persisted blocklist so desktop notification blocking keeps
/// working after a daemon-only restart while the GUI is closed.
pub fn load_persisted_notification_blocklist() -> Vec<String> {
    let packages = load_notification_blocklist_from(&notification_blocklist_path());
    if !packages.is_empty() {
        tracing::info!(
            "Loaded {} persisted notification blocklist packages",
            packages.len()
        );
    }
    packages
}

/// Drops oldest blocked entries before visible ones. Returns desktop keys of
/// evicted visible notifications so live toasts can be closed.
fn prune_notifications(
    notifs: &mut Vec<NotificationItem>,
    blocked: &HashSet<String>,
) -> Vec<String> {
    let mut evicted_visible = Vec::new();
    while notifs.len() > MAX_NOTIFICATION_STORED {
        let evict = notifs
            .iter()
            .rposition(|n| blocked.contains(&AppState::notification_pkg(&n.key, &n.pkg)))
            .unwrap_or(notifs.len() - 1);
        let removed = notifs.remove(evict);
        if !blocked.contains(&AppState::notification_pkg(&removed.key, &removed.pkg)) {
            evicted_visible.push(removed.key);
        }
    }
    evicted_visible
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotificationItem {
    pub key: String,
    #[serde(default)]
    pub pkg: String,
    pub label: String,
    pub title: String,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    pub timestamp: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClipboardItem {
    pub r#type: String, // "text"
    pub source: String, // "local" or "remote"
    pub content: String,
    pub timestamp: u64,
    // Remote entries carry the peer that sent them; several devices can be
    // connected at once, so the source can no longer be inferred from a
    // single active device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
}

impl ClipboardItem {
    fn is_duplicate_of(&self, previous: &Self) -> bool {
        if self.content != previous.content {
            return false;
        }
        match (self.source.as_str(), previous.source.as_str()) {
            ("remote", "remote") => {
                match (self.device_id.as_deref(), previous.device_id.as_deref()) {
                    (Some(id), Some(previous_id)) => id.eq_ignore_ascii_case(previous_id),
                    (None, None) => true,
                    _ => false,
                }
            }
            ("remote", _) => false,
            _ => true,
        }
    }
}

#[derive(Clone)]
pub struct AppState {
    pub devices: Arc<RwLock<HashMap<String, DeviceInfo>>>,
    pub discovered_devices: Arc<Mutex<HashMap<String, DiscoveredDevice>>>,
    discovery_requested: Arc<AtomicBool>,
    pub active_device_id: Arc<RwLock<Option<String>>>,
    pub event_sender: broadcast::Sender<String>,
    pub notifications: Arc<Mutex<Vec<NotificationItem>>>,
    notification_blocklist: Arc<Mutex<HashSet<String>>>,
    pub clipboard_history: Arc<RwLock<Vec<ClipboardItem>>>,
    pub last_remote_clipboard: Arc<RwLock<Option<String>>>,
    // Drain callbacks in arrival order so a local echo follows its remote entry.
    pending_clipboard: Arc<Mutex<Option<VecDeque<ClipboardItem>>>>,
    // Authenticated data channels per device id. The SCP handshake socket is
    // closed by the phone right after SyncSecure, so only these channels prove
    // the connection is still alive.
    device_sessions: Arc<RwLock<HashMap<String, HashSet<u64>>>>,
    disconnect_requests: Arc<RwLock<HashSet<u64>>>,
    pending_removals: Arc<RwLock<HashMap<String, u64>>>,
    pub kms: Arc<KmsRegistry>,
    pub cast: Arc<CastRegistry>,
    pub expand_cast: Arc<ExpandCastRegistry>,
    pub file_share: Arc<FileShareRegistry>,
}

impl AppState {
    /// Startup constructor for real daemons; unit tests keep `new()` pure.
    pub fn new_with_persisted_blocklist() -> Self {
        let state = Self::new();
        let blocklist = load_persisted_notification_blocklist();
        if !blocklist.is_empty() {
            state.set_notification_blocklist(&blocklist);
        }
        state
    }

    pub fn new() -> Self {
        let (event_sender, _) = broadcast::channel(128);
        let file_share = Arc::new(FileShareRegistry::new());
        let tx = event_sender.clone();
        file_share.set_broadcaster(Arc::new(move |msg: &str| {
            let _ = tx.send(msg.to_string());
        }));

        Self {
            devices: Arc::new(RwLock::new(HashMap::new())),
            discovered_devices: Arc::new(Mutex::new(HashMap::new())),
            discovery_requested: Arc::new(AtomicBool::new(false)),
            active_device_id: Arc::new(RwLock::new(None)),
            event_sender,
            notifications: Arc::new(Mutex::new(Vec::new())),
            notification_blocklist: Arc::new(Mutex::new(HashSet::new())),
            clipboard_history: Arc::new(RwLock::new(Vec::new())),
            last_remote_clipboard: Arc::new(RwLock::new(None)),
            pending_clipboard: Arc::new(Mutex::new(None)),
            device_sessions: Arc::new(RwLock::new(HashMap::new())),
            disconnect_requests: Arc::new(RwLock::new(HashSet::new())),
            pending_removals: Arc::new(RwLock::new(HashMap::new())),
            kms: Arc::new(KmsRegistry::new()),
            cast: Arc::new(CastRegistry::new()),
            expand_cast: Arc::new(ExpandCastRegistry::new()),
            file_share,
        }
    }

    pub fn request_discovery(&self) {
        self.discovery_requested.store(true, Ordering::Release);
    }

    pub fn take_discovery_request(&self) -> bool {
        self.discovery_requested.swap(false, Ordering::AcqRel)
    }

    /// Records a peer seen via LAN SDP discovery. Returns `true` when the
    /// visible device list or any peer metadata changed.
    pub fn upsert_discovered_device(&self, mut device: DiscoveredDevice) -> bool {
        const MAX_DISCOVERED_DEVICES: usize = 64;

        device.device_id = device.device_id.to_ascii_uppercase();
        if device.device_id.is_empty() {
            return false;
        }
        let mut map = self
            .discovered_devices
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let changed = match map.get(&device.device_id) {
            Some(existing) => {
                existing.device_name != device.device_name
                    || existing.device_type != device.device_type
                    || existing.ip_address != device.ip_address
                    || existing.port != device.port
            }
            None => {
                if map.len() >= MAX_DISCOVERED_DEVICES
                    && let Some(oldest_id) = map
                        .iter()
                        .min_by_key(|(_, entry)| entry.last_seen)
                        .map(|(id, _)| id.clone())
                {
                    map.remove(&oldest_id);
                }
                true
            }
        };
        map.insert(device.device_id.clone(), device);
        changed
    }

    /// Expires nearby peers that have not responded within `max_age_secs`.
    pub fn prune_discovered_devices(&self, now_secs: u64, max_age_secs: u64) -> bool {
        let mut map = self
            .discovered_devices
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let before = map.len();
        map.retain(|_, device| now_secs.saturating_sub(device.last_seen) <= max_age_secs);
        map.len() != before
    }

    pub fn list_discovered_devices(&self) -> Vec<DiscoveredDevice> {
        let map = self
            .discovered_devices
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut list: Vec<DiscoveredDevice> = map.values().cloned().collect();
        list.sort_by(|left, right| {
            right
                .last_seen
                .cmp(&left.last_seen)
                .then_with(|| left.device_id.cmp(&right.device_id))
        });
        list
    }

    pub fn discovered_device_port(&self, device_id: &str) -> Option<u16> {
        let id = device_id.to_ascii_uppercase();
        let map = self
            .discovered_devices
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.get(&id).map(|device| device.port).filter(|&p| p != 0)
    }

    pub fn broadcast_discovered_devices(&self) {
        let event = serde_json::json!({
            "event": "discovered_devices_updated",
            "data": {
                "devices": self.list_discovered_devices(),
            },
        });
        self.broadcast_event(&event.to_string());
    }

    pub async fn get_active_device(&self) -> Option<DeviceInfo> {
        let active_id = self.active_device_id.read().await;
        if let Some(id) = active_id.as_ref() {
            let devs = self.devices.read().await;
            devs.get(id).cloned()
        } else {
            let devs = self.devices.read().await;
            devs.values().next().cloned()
        }
    }

    pub async fn upsert_device(&self, device: DeviceInfo) {
        let id = device.device_id.to_ascii_uppercase();
        // Serialize registration with delayed cleanup and data-session attach.
        let _sessions = self.device_sessions.write().await;
        self.pending_removals.write().await.remove(&id);
        let mut devs = self.devices.write().await;
        let active_id = devs.is_empty().then(|| id.clone());
        devs.insert(id, device);
        drop(devs);

        if let Some(id) = active_id {
            *self.active_device_id.write().await = Some(id);
        }
    }

    pub async fn remove_device(&self, device_id: &str) -> bool {
        let id = device_id.to_ascii_uppercase();
        if self.devices.write().await.remove(&id).is_none() {
            return false;
        }
        let mut active = self.active_device_id.write().await;
        if active.as_deref() == Some(id.as_str()) {
            *active = None;
        }
        true
    }

    /// Registers an authenticated data channel for `device_id`. Cancels any
    /// pending removal scheduled when the SCP handshake socket closed.
    /// Device ids are case-insensitive across SCP (`SyncSecure`) and panta
    /// (`AUTH_REQUEST`), so keys are normalized before every lookup.
    pub async fn attach_data_session(&self, device_id: &str) -> u64 {
        let device_id = device_id.to_ascii_uppercase();
        let token = next_lifecycle_token();
        let mut sessions = self.device_sessions.write().await;
        sessions.entry(device_id.clone()).or_default().insert(token);
        self.pending_removals.write().await.remove(&device_id);
        token
    }

    /// Drops one authenticated data channel for `device_id`. The device is only
    /// considered disconnected when the last data channel closes: the phone
    /// closes the SCP handshake socket right after `SyncSecure`, while clipboard
    /// and notifications keep flowing over the data channel.
    /// Returns true when the device was removed.
    pub async fn detach_data_session(&self, device_id: &str, token: u64) -> bool {
        let device_id = device_id.to_ascii_uppercase();
        let mut sessions = self.device_sessions.write().await;
        let Some(tokens) = sessions.get_mut(&device_id) else {
            return false;
        };
        if !tokens.remove(&token) {
            return false;
        }
        self.disconnect_requests.write().await.remove(&token);
        if !tokens.is_empty() {
            return false;
        }
        sessions.remove(&device_id);
        // Serialize removal with new attachments so an old close cannot remove
        // the replacement session's device.
        self.finish_disconnect(&device_id).await
    }

    /// Closes every data session active at the time of the request, not a later
    /// reconnect. The last detach removes the device and broadcasts its removal.
    pub async fn request_disconnect(&self, device_id: &str) {
        let sessions = self.device_sessions.read().await;
        if let Some(tokens) = sessions.get(&device_id.to_ascii_uppercase()) {
            self.disconnect_requests.write().await.extend(tokens);
        }
    }

    pub async fn take_disconnect_request(&self, token: u64) -> bool {
        self.disconnect_requests.write().await.remove(&token)
    }

    /// Schedules removal after the SCP handshake socket closes. The data channel
    /// may still be connecting, so removal waits briefly; `attach_data_session`
    /// cancels it. A handshake that never opens a data channel is cleaned up.
    pub async fn schedule_device_removal(&self, device_id: &str, delay: std::time::Duration) {
        let device_id = device_id.to_ascii_uppercase();
        let sessions = self.device_sessions.write().await;
        if sessions.contains_key(&device_id) {
            return;
        }
        let generation = next_lifecycle_token();
        self.pending_removals
            .write()
            .await
            .insert(device_id.clone(), generation);
        drop(sessions);
        let state = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            let sessions = state.device_sessions.write().await;
            if sessions.contains_key(&device_id) {
                return;
            }
            let mut pending = state.pending_removals.write().await;
            if pending.get(&device_id) != Some(&generation) {
                return;
            }
            pending.remove(&device_id);
            drop(pending);
            state.finish_disconnect(&device_id).await;
            drop(sessions);
        });
    }

    async fn finish_disconnect(&self, device_id: &str) -> bool {
        self.pending_removals.write().await.remove(device_id);
        if !self.remove_device(device_id).await {
            return false;
        }
        tracing::info!(
            "device {} disconnected: last data channel closed, removed from /devices",
            device_id
        );
        let event = serde_json::json!({
            "event": "disconnect_callback",
            "data": { "device_id": device_id }
        });
        self.broadcast_event(&event.to_string());
        true
    }

    pub fn broadcast_event(&self, event_json: &str) {
        let _ = self.event_sender.send(event_json.to_string());
        self.handle_internal_event(event_json);
    }

    /// Lowercase package name for a phone notification: key segment 2, else pkgName.
    pub fn notification_pkg(key: &str, pkg_name: &str) -> String {
        normalize_notification_package(key, pkg_name)
    }

    pub fn notification_blocked(&self, pkg: &str) -> bool {
        let pkg = pkg.trim().to_ascii_lowercase();
        !pkg.is_empty()
            && self
                .notification_blocklist
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .contains(&pkg)
    }

    /// Replaces the blocked package set. Stored notifications are kept hidden
    /// so unblocking restores them; returns the keys of matching notifications
    /// so callers can close their live desktop toasts.
    pub fn set_notification_blocklist(&self, packages: &[String]) -> Vec<String> {
        let normalized: HashSet<String> = packages
            .iter()
            .map(|pkg| pkg.trim().to_ascii_lowercase())
            .filter(|pkg| !pkg.is_empty())
            .collect();
        *self
            .notification_blocklist
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = normalized.clone();
        let notifs = self
            .notifications
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        notifs
            .iter()
            .filter(|item| normalized.contains(&Self::notification_pkg(&item.key, &item.pkg)))
            .map(|item| item.key.clone())
            .collect()
    }

    pub fn notification_blocklist(&self) -> Vec<String> {
        let mut list: Vec<String> = self
            .notification_blocklist
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .cloned()
            .collect();
        list.sort();
        list
    }

    fn handle_internal_event(&self, event_json: &str) {
        let Ok(val) = serde_json::from_str::<serde_json::Value>(event_json) else {
            return;
        };
        let event_type = val
            .get("event")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        match event_type {
            "notification_callback" => {
                if let Some(data) = val.get("data") {
                    let key = data
                        .get("key")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string();
                    let pkg = Self::notification_pkg(
                        &key,
                        data.get("pkg").and_then(|v| v.as_str()).unwrap_or_default(),
                    );
                    let label = data
                        .get("label")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string();
                    let title = data
                        .get("title")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string();
                    let content = data
                        .get("content")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string();
                    let icon = data
                        .get("icon")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string());
                    let timestamp = data
                        .get("timestamp")
                        .and_then(|v| v.as_u64())
                        .unwrap_or_else(|| {
                            std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .unwrap_or_default()
                                .as_secs()
                        });
                    if !key.is_empty() {
                        let item = NotificationItem {
                            key,
                            pkg,
                            label,
                            title,
                            content,
                            icon,
                            timestamp,
                        };
                        let mut evicted_desktop = Vec::new();
                        {
                            let mut notifs = self
                                .notifications
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            if let Some(pos) = notifs.iter().position(|n| n.key == item.key) {
                                notifs[pos] = item;
                            } else {
                                notifs.insert(0, item);
                                if notifs.len() > MAX_NOTIFICATION_STORED {
                                    let blocked = self
                                        .notification_blocklist
                                        .lock()
                                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                                        .clone();
                                    evicted_desktop = prune_notifications(&mut notifs, &blocked);
                                }
                            }
                        }
                        for key in &evicted_desktop {
                            #[cfg(any(unix, windows))]
                            crate::panta::close_desktop_notification(key);
                            tracing::debug!("Evicted stored notification [{}]", key);
                        }
                    }
                }
            }
            "notification_deleted" => {
                if let Some(data) = val.get("data")
                    && let Some(key) = data.get("key").and_then(|v| v.as_str())
                {
                    self.notifications
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .retain(|n| n.key != key);
                }
            }
            "clipboard_callback" => self.queue_clipboard_event(&val),
            _ => {}
        }
    }

    fn queue_clipboard_event(&self, val: &serde_json::Value) {
        let Some(content) = val["content"].as_str().filter(|text| !text.is_empty()) else {
            return;
        };
        let item = ClipboardItem {
            r#type: val["type"].as_str().unwrap_or("text").to_owned(),
            source: val["source"].as_str().unwrap_or("local").to_owned(),
            content: content.to_owned(),
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
            device_id: val["device_id"]
                .as_str()
                .filter(|id| !id.is_empty())
                .map(str::to_owned),
            device_name: val["device_name"]
                .as_str()
                .filter(|name| !name.is_empty())
                .map(str::to_owned),
        };

        let mut pending = self.pending_clipboard.lock().unwrap();
        if let Some(queue) = pending.as_mut() {
            queue.push_back(item);
            return;
        }
        *pending = Some(VecDeque::new());
        drop(pending);

        let pending = self.pending_clipboard.clone();
        let history = self.clipboard_history.clone();
        let remote_clipboard = self.last_remote_clipboard.clone();
        tokio::spawn(async move {
            let mut next = Some(item);
            while let Some(item) = next {
                if item.source == "remote" {
                    let mut remote_clipboard = remote_clipboard.write().await;
                    if remote_clipboard.as_deref() != Some(item.content.as_str()) {
                        *remote_clipboard = Some(item.content.clone());
                    }
                }
                let mut history = history.write().await;
                if !history
                    .first()
                    .is_some_and(|first| item.is_duplicate_of(first))
                {
                    history.insert(0, item);
                    history.truncate(100);
                }
                drop(history);

                let mut pending = pending.lock().unwrap();
                next = pending.as_mut().and_then(VecDeque::pop_front);
                if next.is_none() {
                    *pending = None;
                }
            }
        });
    }
}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static NEXT_TEST_FILE: AtomicU64 = AtomicU64::new(1);

    #[tokio::test]
    async fn device_removed_after_last_session_closes() {
        let state = AppState::new();
        let mut events = state.event_sender.subscribe();
        state
            .upsert_device(DeviceInfo {
                device_id: "3b161p013cm00000".into(),
                device_name: "一加 15T".into(),
                device_model: "PLZ110".into(),
                device_type: "phone".into(),
                brand: String::new(),
                os_version: String::new(),
                battery: 90,
                is_charging: false,
                connect_type: "wifi".into(),
                ip_address: Some("192.168.2.181".into()),
                is_connected: true,
                last_seen: 1,
            })
            .await;

        // Two control ports can serve the same device; closing one must keep it.
        let first = state.attach_data_session("3B161P013CM00000").await;
        let second = state.attach_data_session("3B161P013CM00000").await;
        assert!(!state.detach_data_session("3B161P013CM00000", first).await);
        assert!(state.devices.read().await.contains_key("3B161P013CM00000"));

        // The last close is the phone-side disconnect.
        assert!(state.detach_data_session("3B161P013CM00000", second).await);
        assert!(state.devices.read().await.is_empty());
        assert!(state.active_device_id.read().await.is_none());

        let event = tokio::time::timeout(tokio::time::Duration::from_millis(200), events.recv())
            .await
            .expect("disconnect callback broadcast")
            .expect("event channel open");
        let value: serde_json::Value = serde_json::from_str(&event).unwrap();
        assert_eq!(value["event"], "disconnect_callback");
        assert_eq!(value["data"]["device_id"], "3B161P013CM00000");
    }

    #[tokio::test]
    async fn scp_close_cleanup_is_cancelled_by_data_channel() {
        let state = AppState::new();
        state
            .upsert_device(DeviceInfo {
                device_id: "C77C702EC021".into(),
                device_name: "一加 15T".into(),
                device_model: "2B1488".into(),
                device_type: "phone".into(),
                brand: String::new(),
                os_version: String::new(),
                battery: 90,
                is_charging: false,
                connect_type: "wifi".into(),
                ip_address: Some("192.168.2.181".into()),
                is_connected: true,
                last_seen: 1,
            })
            .await;

        // The phone closes the SCP handshake socket right after SyncSecure.
        state
            .schedule_device_removal("C77C702EC021", tokio::time::Duration::from_millis(50))
            .await;
        tokio::time::sleep(tokio::time::Duration::from_millis(10)).await;

        // The data channel authenticates and keeps the device connected.
        // panta reports the id in lowercase while SCP uses uppercase.
        let token = state.attach_data_session("c77c702ec021").await;
        tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;
        assert!(state.devices.read().await.contains_key("C77C702EC021"));

        // Only the data channel ending disconnects the device.
        assert!(state.detach_data_session("c77c702ec021", token).await);
        assert!(state.devices.read().await.is_empty());
    }

    #[tokio::test]
    async fn handshake_without_data_channel_is_cleaned_up() {
        let state = AppState::new();
        state
            .upsert_device(DeviceInfo {
                device_id: "C77C702EC021".into(),
                device_name: "一加 15T".into(),
                device_model: "2B1488".into(),
                device_type: "phone".into(),
                brand: String::new(),
                os_version: String::new(),
                battery: 90,
                is_charging: false,
                connect_type: "wifi".into(),
                ip_address: Some("192.168.2.181".into()),
                is_connected: true,
                last_seen: 1,
            })
            .await;
        state
            .schedule_device_removal("C77C702EC021", tokio::time::Duration::from_millis(30))
            .await;

        tokio::time::sleep(tokio::time::Duration::from_millis(80)).await;
        assert!(state.devices.read().await.is_empty());
    }

    #[tokio::test]
    async fn new_registration_cancels_stale_cleanup_and_is_not_removed() {
        let state = AppState::new();
        let mut events = state.event_sender.subscribe();
        let mut device = DeviceInfo {
            device_id: "C77C702EC021".into(),
            device_name: "一加 15T".into(),
            device_model: "2B1488".into(),
            device_type: "phone".into(),
            brand: String::new(),
            os_version: String::new(),
            battery: 90,
            is_charging: false,
            connect_type: "wifi".into(),
            ip_address: Some("192.168.2.181".into()),
            is_connected: true,
            last_seen: 1,
        };
        state.upsert_device(device.clone()).await;
        state
            .schedule_device_removal("C77C702EC021", tokio::time::Duration::from_millis(30))
            .await;
        device.device_name = "一加 15T (reconnected)".into();
        device.last_seen = 2;
        state.upsert_device(device).await;

        tokio::time::sleep(tokio::time::Duration::from_millis(80)).await;
        let devices = state.devices.read().await;
        assert_eq!(devices.len(), 1);
        assert_eq!(
            devices["C77C702EC021"].device_name,
            "一加 15T (reconnected)"
        );
        assert!(matches!(
            events.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
        ));
    }

    #[tokio::test]
    async fn notification_events_update_state() {
        let state = AppState::new();
        let notif_evt = serde_json::json!({
            "event": "notification_callback",
            "data": {
                "key": "test_notif_1",
                "label": "TestApp",
                "title": "Hello",
                "content": "World",
                "icon": null,
                "timestamp": 1234567890,
            }
        });
        state.broadcast_event(&notif_evt.to_string());
        tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

        {
            let notifs = state
                .notifications
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            assert_eq!(notifs.len(), 1);
            assert_eq!(notifs[0].key, "test_notif_1");
            assert_eq!(notifs[0].title, "Hello");
            assert_eq!(notifs[0].content, "World");
        }

        let del_evt = serde_json::json!({
            "event": "notification_deleted",
            "data": {
                "key": "test_notif_1"
            }
        });
        state.broadcast_event(&del_evt.to_string());
        tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

        let notifs = state
            .notifications
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        assert_eq!(notifs.len(), 0);
    }

    #[test]
    fn persisted_notification_blocklist_is_normalized_and_bounded() {
        let path = std::env::temp_dir().join(format!(
            "oplus-connect-blocklist-{}-{}.json",
            std::process::id(),
            NEXT_TEST_FILE.fetch_add(1, Ordering::Relaxed)
        ));
        let apps = serde_json::json!([
            { "package": " COM.Example.Chat ", "label": "Chat" },
            { "package": "com.example.chat", "label": "Duplicate" },
            { "package": "bad\npkg" },
            { "package": "" },
            "com.example.string"
        ]);
        std::fs::write(&path, serde_json::to_vec(&apps).unwrap()).unwrap();
        assert_eq!(
            load_notification_blocklist_from(&path),
            vec!["com.example.chat", "com.example.string"]
        );
        let too_many: Vec<_> = (0..300)
            .map(|i| serde_json::json!({ "package": format!("com.example.{i}") }))
            .collect();
        std::fs::write(&path, serde_json::to_vec(&too_many).unwrap()).unwrap();
        let loaded = load_notification_blocklist_from(&path);
        assert_eq!(loaded.len(), MAX_NOTIFICATION_BLOCKLIST);
        assert_eq!(loaded[0], "com.example.0");
        assert_eq!(loaded[255], "com.example.255");
        std::fs::write(&path, b"not json").unwrap();
        assert!(load_notification_blocklist_from(&path).is_empty());
        std::fs::remove_file(path).unwrap();
    }

    #[tokio::test]
    async fn blocked_notification_burst_does_not_evict_visible_records() {
        let state = AppState::new();
        state.set_notification_blocklist(&["com.example.blocked".into()]);
        state.broadcast_event(
            &serde_json::json!({
                "event": "notification_callback",
                "data": {
                    "key": "0|com.example.visible|0|null|0",
                    "label": "Visible",
                    "title": "Keep",
                    "content": "",
                    "timestamp": 1,
                }
            })
            .to_string(),
        );
        for i in 0..150 {
            state.broadcast_event(
                &serde_json::json!({
                    "event": "notification_callback",
                    "data": {
                        "key": format!("0|com.example.blocked|{i}|null|0"),
                        "label": "Blocked",
                        "title": "Hidden",
                        "content": "",
                        "timestamp": i + 2,
                    }
                })
                .to_string(),
            );
        }
        let notifs = state
            .notifications
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(notifs.len(), 100);
        assert!(notifs.iter().any(|n| n.title == "Keep"));
        assert_eq!(
            notifs
                .iter()
                .filter(|n| n.pkg == "com.example.blocked")
                .count(),
            99
        );
    }

    #[tokio::test]
    async fn clipboard_events_update_history_and_remote() {
        let state = AppState::new();
        let clip_evt = serde_json::json!({
            "event": "clipboard_callback",
            "type": "text",
            "source": "remote",
            "content": "Copied from phone",
            "device_id": "c77c702ec021",
            "device_name": "一加 15T",
        });
        state.broadcast_event(&clip_evt.to_string());
        wait_for_clipboard_history(&state, "Copied from phone").await;

        let history = state.clipboard_history.read().await;
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].content, "Copied from phone");
        assert_eq!(history[0].source, "remote");
        assert_eq!(history[0].device_id.as_deref(), Some("c77c702ec021"));
        assert_eq!(history[0].device_name.as_deref(), Some("一加 15T"));
        drop(history);

        let remote = state.last_remote_clipboard.read().await;
        assert_eq!(remote.as_deref(), Some("Copied from phone"));
    }

    async fn wait_for_clipboard_history(state: &AppState, content: &str) {
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            loop {
                if state
                    .clipboard_history
                    .read()
                    .await
                    .first()
                    .is_some_and(|item| item.content == content)
                {
                    return;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("clipboard history did not receive the final entry");
    }

    #[tokio::test]
    async fn clipboard_history_deduplicates_only_consecutive_remote_senders() {
        let state = AppState::new();
        for device_id in [Some("A1"), Some("a1"), Some("B2"), Some("A1"), None, None] {
            state.broadcast_event(
                &serde_json::json!({
                    "event": "clipboard_callback",
                    "source": "remote",
                    "content": "shared text",
                    "device_id": device_id,
                    "device_name": "Same phone name",
                })
                .to_string(),
            );
        }
        state.broadcast_event(r#"{"event":"clipboard_callback","content":"finished"}"#);
        wait_for_clipboard_history(&state, "finished").await;

        let history = state.clipboard_history.read().await;
        let ids: Vec<_> = history[1..]
            .iter()
            .map(|item| item.device_id.as_deref())
            .collect();
        assert_eq!(ids, [None, Some("A1"), Some("B2"), Some("A1")]);
    }

    #[tokio::test]
    async fn clipboard_history_keeps_remote_copy_after_local_and_suppresses_local_echo() {
        let state = AppState::new();
        let local = r#"{"event":"clipboard_callback","content":"shared text"}"#;
        state.broadcast_event(local);
        state.broadcast_event(
            r#"{"event":"clipboard_callback","source":"remote","content":"shared text","device_id":"A1"}"#,
        );
        state.broadcast_event(local);
        state.broadcast_event(r#"{"event":"clipboard_callback","content":"finished"}"#);
        wait_for_clipboard_history(&state, "finished").await;

        let history = state.clipboard_history.read().await;
        let copies: Vec<_> = history[1..]
            .iter()
            .map(|item| (item.source.as_str(), item.content.as_str()))
            .collect();
        assert_eq!(
            copies,
            [("remote", "shared text"), ("local", "shared text")]
        );
    }
}
