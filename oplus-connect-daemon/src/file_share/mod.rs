//! Native O+ Connect (OPPO Share) bidirectional file transfer engine.
//!
//! Coordinates the `app:oshare.win.agent` Panta win channel with:
//! - [`receive`]: Phone → PC mutual-TLS WebSocket + HTTPS downloads.
//! - [`send`]: PC → Phone self-signed TLS WebSocket + HTTPS server (TCP 46890).

pub mod protocol;
pub mod receive;
pub mod send;
pub mod tls;

use std::collections::VecDeque;
use std::net::IpAddr;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

static NEXT_SESSION_GENERATION: AtomicU64 = AtomicU64::new(1);
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::state::AppState;

pub const MAX_TRANSFER_HISTORY: usize = 50;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileTransferRecord {
    /// Local attempt identity. Never reuse a remote offer ID as a registry key.
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_task_id: Option<String>,
    pub device_id: String,
    /// `"outgoing"` (PC → phone) or `"incoming"` (phone → PC).
    pub direction: String,
    /// `"waiting"`, `"sending"`, `"receiving"`, `"done"`, `"failed"`, or `"cancelled"`.
    pub state: String,
    pub files: Vec<String>,
    pub total_bytes: u64,
    pub transferred_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub destination_dir: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub timestamp: u64,
    /// Ordered per task under the registry lock. Older daemons omit this field.
    #[serde(default)]
    pub revision: u64,
}

impl FileTransferRecord {
    pub fn is_active(&self) -> bool {
        matches!(self.state.as_str(), "waiting" | "sending" | "receiving")
    }

    pub fn can_cancel(&self) -> bool {
        self.direction == "outgoing" && matches!(self.state.as_str(), "waiting" | "sending")
    }

    /// Both IPC transports carry the same revision. Older peers still have a
    /// monotonic state machine, even when two updates share a timestamp.
    pub fn supersedes(&self, previous: &Self) -> bool {
        if !previous.is_active() || (self.state == "waiting" && previous.state != "waiting") {
            return false;
        }
        if self.revision != 0 && previous.revision != 0 {
            return self.revision > previous.revision;
        }
        !self.is_active()
            || self.transferred_bytes > previous.transferred_bytes
            || (self.transferred_bytes == previous.transferred_bytes
                && self.state != previous.state)
    }

    pub fn new(
        id: String,
        device_id: String,
        direction: &str,
        state: &str,
        files: Vec<String>,
        total_bytes: u64,
        destination_dir: Option<String>,
    ) -> Self {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        Self {
            id,
            remote_task_id: None,
            device_id,
            direction: direction.to_string(),
            state: state.to_string(),
            files,
            total_bytes,
            transferred_bytes: 0,
            destination_dir,
            error: None,
            timestamp,
            revision: 0,
        }
    }
}

type EventBroadcaster = Arc<dyn Fn(&str) + Send + Sync>;

/// Validates a user-configured receive folder path for both daemon IPC and GUI persistence.
pub fn validate_download_dir(dir: &Path) -> Result<(), String> {
    if dir.as_os_str().is_empty() {
        return Err("Download directory must not be empty".into());
    }
    if !dir.is_absolute() {
        return Err("Download directory must be an absolute path".into());
    }
    if dir
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err("Download directory must not contain '..'".into());
    }
    if dir.to_string_lossy().chars().any(|c| c.is_control()) {
        return Err("Download directory contains control characters".into());
    }
    if let Ok(metadata) = std::fs::metadata(dir)
        && !metadata.is_dir()
    {
        return Err("Download directory path is not a directory".into());
    }
    Ok(())
}

#[derive(Default)]
struct TransferBook {
    active: Vec<FileTransferRecord>,
    history: VecDeque<FileTransferRecord>,
}

impl TransferBook {
    fn record(&mut self, record: &mut FileTransferRecord) -> bool {
        // Serialize admission with the version assignment. Copies from the
        // workers are observations, not authoritative version numbers.
        record.revision = 0;
        if let Some(i) = self.active.iter().position(|r| r.id == record.id) {
            let previous = &self.active[i];
            if !record.supersedes(previous) {
                return false;
            }
            record.transferred_bytes = record.transferred_bytes.max(previous.transferred_bytes);
            record.revision = previous.revision + 1;
            if record.is_active() {
                self.active[i] = record.clone();
                return true;
            }
            self.active.remove(i);
        } else {
            if self.history.iter().any(|r| r.id == record.id) {
                return false;
            }
            record.revision = 1;
            if record.is_active() {
                self.active.insert(0, record.clone());
                return true;
            }
        }
        self.history.push_front(record.clone());
        self.history.truncate(MAX_TRANSFER_HISTORY);
        true
    }
}

#[derive(Default)]
struct DownloadDirectory {
    applied: u64,
    path: Option<PathBuf>,
}

impl DownloadDirectory {
    fn resolved(&self) -> PathBuf {
        self.path
            .clone()
            .unwrap_or_else(receive::default_download_dir)
    }
}

/// Process-wide registry owned by `AppState` tracking the active OPPO Share
/// link and recent file transfers.
pub struct FileShareRegistry {
    transfers: Mutex<TransferBook>,
    broadcaster: Mutex<Option<EventBroadcaster>>,
    download_dir: Mutex<DownloadDirectory>,
    next_request: AtomicU64,
}

impl Default for FileShareRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl FileShareRegistry {
    pub fn new() -> Self {
        Self {
            transfers: Mutex::default(),
            broadcaster: Mutex::new(None),
            download_dir: Mutex::default(),
            next_request: AtomicU64::new(1),
        }
    }

    /// Overrides the phone → PC receive folder; `None` restores env/default.
    /// Returns the resolved effective receive folder.
    pub fn set_download_dir(&self, dir: Option<PathBuf>) -> Result<PathBuf, String> {
        self.apply_download_dir(self.request_order(), dir)?
            .ok_or_else(|| "Download folder update superseded".into())
    }

    // Shared by both sockets. Allocate before spawning or reading the request:
    // a timed-out client's handler can still be running when the GUI retries.
    pub(crate) fn request_order(&self) -> u64 {
        self.next_request.fetch_add(1, Ordering::Relaxed)
    }

    pub(crate) fn apply_download_dir(
        &self,
        order: u64,
        dir: Option<PathBuf>,
    ) -> Result<Option<PathBuf>, String> {
        if let Some(ref dir) = dir {
            validate_download_dir(dir)?;
        }
        let mut folder = self.download_dir.lock().unwrap_or_else(|p| p.into_inner());
        if order < folder.applied {
            return Ok(None);
        }
        folder.applied = order;
        folder.path = dir;
        Ok(Some(folder.resolved()))
    }

    /// Resolved receive folder: IPC setting, then `OPLUS_DOWNLOAD_DIR`, then default.
    pub fn download_dir(&self) -> PathBuf {
        self.download_dir
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .resolved()
    }

    pub fn set_broadcaster(&self, broadcaster: EventBroadcaster) {
        *self.broadcaster.lock().unwrap_or_else(|p| p.into_inner()) = Some(broadcaster);
    }

    /// Attaches an authenticated Panta `app:oshare.win.agent` session.
    /// Dropping the returned guard detaches the session cleanly.
    pub async fn register_session(
        self: &Arc<Self>,
        device_id: String,
        peer_ip: IpAddr,
        local_ip: IpAddr,
        win_tx: mpsc::UnboundedSender<String>,
        broadcaster: Option<EventBroadcaster>,
    ) -> Result<FileShareSessionGuard, String> {
        if let Some(b) = broadcaster {
            self.set_broadcaster(b);
        }
        let _ = send::ensure_server_started().await?;
        let generation = NEXT_SESSION_GENERATION.fetch_add(1, Ordering::Relaxed);
        send::attach_link(generation, device_id.clone(), peer_ip, local_ip, win_tx);
        receive::attach_session(&device_id, peer_ip, generation);
        Ok(FileShareSessionGuard {
            device_id,
            generation,
        })
    }

    /// Processes an incoming decoded UTF-8 JSON win-channel message from the phone.
    pub fn on_win_message(self: &Arc<Self>, device_id: &str, peer_ip: IpAddr, text: &str) {
        receive::on_win_message(self, device_id, peer_ip, text);
    }

    /// Queues local files or folders for transfer to the connected phone.
    pub async fn send_paths(
        self: &Arc<Self>,
        device_id: Option<&str>,
        paths: &[PathBuf],
        staged_images: bool,
    ) -> Result<String, String> {
        send::queue_paths(Arc::clone(self), device_id, paths, staged_images).await
    }

    /// Cancels an active outgoing transfer task.
    pub fn cancel_transfer(&self, task_id: &str) -> Result<(), String> {
        send::cancel_task(task_id)
    }

    /// Returns whether an active OPPO Share session is ready for sending.
    pub fn is_ready(&self, device_id: Option<&str>) -> bool {
        send::is_ready_for(device_id)
    }

    /// Returns all device IDs with an active OPPO Share file-transfer channel.
    pub fn ready_device_ids(&self) -> Vec<String> {
        send::ready_device_ids()
    }

    /// All live transfers followed by the most recent completions, newest first.
    pub fn list_transfers(&self) -> Vec<FileTransferRecord> {
        let book = self.transfers.lock().unwrap_or_else(|p| p.into_inner());
        book.active.iter().chain(&book.history).cloned().collect()
    }

    /// Both IPC transports use the version assigned in the same critical section.
    pub fn record_update(&self, mut record: FileTransferRecord) {
        if self.commit_transfer(&mut record) {
            self.broadcast_transfer(record);
        }
    }

    fn commit_transfer(&self, record: &mut FileTransferRecord) -> bool {
        self.transfers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .record(record)
    }

    fn broadcast_transfer(&self, record: FileTransferRecord) {
        let payload = serde_json::json!({
            "event": "file_transfer_update",
            "data": record,
        })
        .to_string();
        if let Some(broadcaster) = self
            .broadcaster
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
        {
            broadcaster(&payload);
        }
    }
}

pub struct FileShareSessionGuard {
    device_id: String,
    generation: u64,
}

impl Drop for FileShareSessionGuard {
    fn drop(&mut self) {
        send::detach_link(&self.device_id, self.generation);
        receive::detach_session(&self.device_id, self.generation);
    }
}

/// Compatibility wrapper used by the legacy `GET /send_file` UDS route.
pub struct FileShareManager {
    state: AppState,
}

impl FileShareManager {
    pub fn new(state: AppState) -> Self {
        Self { state }
    }

    pub async fn send_file_to_device(
        &self,
        local_path: &str,
        device_id: Option<String>,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        if self.state.get_active_device().await.is_none() {
            return Err("No active device to receive file".into());
        }
        let path = PathBuf::from(local_path);
        if !path.exists() {
            return Err("File or folder does not exist".into());
        }
        let task_id = self
            .state
            .file_share
            .send_paths(device_id.as_deref(), &[path], false)
            .await
            .map_err(std::io::Error::other)?;
        Ok(task_id)
    }

    pub async fn list_device_downloads(
        &self,
        _serial: Option<String>,
    ) -> Result<Vec<String>, Box<dyn std::error::Error + Send + Sync>> {
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_live_task_retains_its_revision_across_history_eviction() {
        let registry = FileShareRegistry::new();
        let mut large = FileTransferRecord::new(
            "large".into(),
            "peer".into(),
            "outgoing",
            "waiting",
            vec![],
            100,
            None,
        );
        registry.record_update(large.clone());
        large.state = "sending".into();
        registry.record_update(large.clone());
        for n in 0..=MAX_TRANSFER_HISTORY {
            let mut small = large.clone();
            small.id = n.to_string();
            small.state = "done".into();
            registry.record_update(small);
        }
        let snapshot = registry.list_transfers();
        assert_eq!(snapshot.len(), MAX_TRANSFER_HISTORY + 1);
        assert!(snapshot[0].can_cancel());
        assert_eq!(snapshot[0].revision, 2);
        large.state = "done".into();
        registry.record_update(large);
        let final_list = registry.list_transfers();
        assert_eq!(final_list.len(), MAX_TRANSFER_HISTORY);
        assert_eq!(final_list[0].id, "large");
        assert_eq!(final_list[0].revision, 3);
    }

    #[test]
    fn late_progress_cannot_reopen_or_rewind_a_transfer() {
        let registry = FileShareRegistry::new();
        let mut item = FileTransferRecord::new(
            "a".into(),
            "phone".into(),
            "outgoing",
            "sending",
            vec![],
            100,
            None,
        );
        item.transferred_bytes = 90;
        registry.record_update(item.clone());
        item.transferred_bytes = 30;
        registry.record_update(item.clone());
        assert_eq!(registry.list_transfers()[0].transferred_bytes, 90);
        let mut ended = item.clone();
        ended.state = "cancelled".into();
        registry.record_update(ended);
        item.transferred_bytes = 100;
        registry.record_update(item);
        let final_item = &registry.list_transfers()[0];
        assert_eq!(final_item.state, "cancelled");
        assert_eq!(final_item.transferred_bytes, 90);
        assert_eq!(final_item.revision, 2);
    }

    #[test]
    fn download_dir_override_validates_and_resolves() {
        let registry = FileShareRegistry::new();
        let fallback = registry.download_dir();
        for invalid in ["", "   ", "relative/path", "/tmp/bad\npath", "/tmp/../etc"] {
            assert!(
                registry
                    .set_download_dir(Some(PathBuf::from(invalid)))
                    .is_err(),
                "expected {invalid:?} to be rejected"
            );
        }
        let regular_file = std::env::temp_dir().join(format!(
            "oplus-connect-not-a-dir-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::write(&regular_file, b"file").unwrap();
        assert!(
            registry
                .set_download_dir(Some(regular_file.clone()))
                .is_err()
        );
        let _ = std::fs::remove_file(&regular_file);
        assert_eq!(registry.download_dir(), fallback);

        let custom = std::env::temp_dir().join("oplus-connect-custom-downloads ");
        assert_eq!(
            registry.set_download_dir(Some(custom.clone())).unwrap(),
            custom
        );
        assert_eq!(registry.download_dir(), custom);

        #[cfg(unix)]
        {
            let target_dir = std::env::temp_dir().join(format!(
                "oplus-connect-symlink-target-{}",
                uuid::Uuid::new_v4().simple()
            ));
            let link_dir = std::env::temp_dir().join(format!(
                "oplus-connect-symlink-dir-{}",
                uuid::Uuid::new_v4().simple()
            ));
            std::fs::create_dir_all(&target_dir).unwrap();
            std::os::unix::fs::symlink(&target_dir, &link_dir).unwrap();
            assert_eq!(
                registry.set_download_dir(Some(link_dir.clone())).unwrap(),
                link_dir
            );
            let _ = std::fs::remove_file(&link_dir);
            let _ = std::fs::remove_dir(&target_dir);
        }

        assert_eq!(registry.set_download_dir(None).unwrap(), fallback);
        assert_eq!(registry.download_dir(), fallback);
    }
}
