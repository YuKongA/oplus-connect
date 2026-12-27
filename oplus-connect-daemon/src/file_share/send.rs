//! PC → Phone OPPO Share TLS WebSocket + HTTPS file server.
//!
//! Runs a persistent self-signed TLS server on TCP `46890` (configurable via
//! `OPLUS_FILE_PORT`, ephemeral fallback if busy). Only the currently
//! authenticated phone's IP may connect.
//!
//! Sequence:
//! 1. User queues file(s) or folder(s) (or a temporary clipboard screenshot PNG).
//! 2. Daemon sends plain UTF-8 `websocket.request { method: "serverstart", ip, port }`
//!    over the `app:oshare.win.agent` Panta win channel.
//! 3. Phone dials `wss://<pc>:<port>/websocket`; we negotiate version 4 and send
//!    `action:0:sendRequest` with inline metadata plus `messageId`.
//! 4. Phone fetches `/bigmessage?taskId&messageId`, shows its accept prompt,
//!    pulls each item via `/download?taskId&fileId` (stored ZIP for regular files,
//!    `folder-stream` for directories), and reports final `status`.

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use getrandom::SysRng;
use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use rand_core::{Rng, UnwrapErr};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, OnceCell, mpsc};
use tracing::{debug, info, warn};

use super::protocol::{
    Envelope, EnvelopeKind, Status, TaskName, WsMessage, WsStream, read_http_head, version,
};
use super::tls::build_server_acceptor;
use super::{FileShareRegistry, FileTransferRecord};

pub const DEFAULT_FILE_PORT: u16 = 46890;
const MAX_FILE_SIZE: u64 = u32::MAX as u64 - 1024;
const CHUNK_SIZE: usize = 256 * 1024;
const ZIP64_LIMIT: u64 = 0xFFFF_FFFF;

#[derive(Clone)]
pub struct FolderEntry {
    pub rel: String,
    pub path: PathBuf,
    pub size: u64,
    pub dir: bool,
}

#[derive(Clone)]
pub struct ZipItem {
    pub zip_name: String,
    pub path: PathBuf,
    pub size: u64,
}

#[derive(Clone)]
pub struct SendFile {
    pub file_id: String,
    pub name: String,
    pub size: u64,
    pub mime_type: String,
    pub is_folder: bool,
    pub items: Vec<ZipItem>,
    pub folder: Vec<FolderEntry>,
}

impl SendFile {
    pub fn file(path: PathBuf, name: String, size: u64) -> Self {
        let mime_type = guess_mime(&name).to_string();
        let items = vec![ZipItem {
            zip_name: name.clone(),
            path,
            size,
        }];
        Self {
            file_id: uuid::Uuid::new_v4().to_string(),
            name,
            size,
            mime_type,
            is_folder: false,
            items,
            folder: Vec::new(),
        }
    }

    pub fn folder(path: PathBuf, name: String) -> Result<Self, String> {
        let folder = collect_folder(&path, &name)?;
        let size = folder.iter().map(|e| e.size).sum();
        Ok(Self {
            file_id: uuid::Uuid::new_v4().to_string(),
            name,
            size,
            mime_type: "application/octet-stream".to_string(),
            is_folder: true,
            items: Vec::new(),
            folder,
        })
    }

    pub fn label(&self) -> String {
        if self.is_folder {
            let count = self.folder.iter().filter(|e| !e.dir).count();
            if count == 1 {
                format!("{} (1 file)", self.name)
            } else {
                format!("{} ({} files)", self.name, count)
            }
        } else {
            self.name.clone()
        }
    }
}

fn guess_mime(name: &str) -> &'static str {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        "mp4" => "video/mp4",
        "pdf" => "application/pdf",
        "txt" | "log" | "md" => "text/plain",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
}

fn collect_folder(root: &Path, top: &str) -> Result<Vec<FolderEntry>, String> {
    const MAX_ENTRIES: usize = 100_000;
    fn walk(
        dir: &Path,
        prefix: &str,
        out: &mut Vec<FolderEntry>,
        depth: usize,
    ) -> Result<(), String> {
        if depth >= 64 {
            return Err(format!(
                "folder nesting exceeds 64 levels: {}",
                dir.display()
            ));
        }
        let mut dirs = Vec::new();
        let mut files = Vec::new();
        let entries = std::fs::read_dir(dir)
            .map_err(|e| format!("cannot read folder {}: {e}", dir.display()))?;
        for entry in entries {
            let entry = entry.map_err(|e| format!("cannot read directory entry: {e}"))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let rel = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            let meta = entry
                .path()
                .symlink_metadata()
                .map_err(|e| format!("cannot stat {}: {e}", entry.path().display()))?;
            if meta.file_type().is_symlink() {
                continue; // never follow symlinks out of the folder
            }
            if meta.is_dir() {
                dirs.push((rel, entry.path()));
            } else if meta.is_file() {
                if meta.len() > MAX_FILE_SIZE {
                    return Err(format!("{rel} exceeds the 4 GiB transfer limit"));
                }
                files.push(FolderEntry {
                    rel,
                    path: entry.path(),
                    size: meta.len(),
                    dir: false,
                });
            }
        }
        dirs.sort_by(|a, b| a.0.cmp(&b.0));
        files.sort_by(|a, b| a.rel.cmp(&b.rel));
        for (rel, path) in dirs {
            out.push(FolderEntry {
                rel: rel.clone(),
                path: path.clone(),
                size: 0,
                dir: true,
            });
            walk(&path, &rel, out, depth + 1)?;
            if out.len() > MAX_ENTRIES {
                return Err(format!("folder exceeds {MAX_ENTRIES} entries"));
            }
        }
        out.extend(files);
        if out.len() > MAX_ENTRIES {
            return Err(format!("folder exceeds {MAX_ENTRIES} entries"));
        }
        Ok(())
    }

    let mut out = Vec::new();
    walk(root, "", &mut out, 0)?;
    if !out.iter().any(|e| !e.dir) {
        return Err(format!("folder \"{top}\" has no files to send"));
    }
    Ok(out)
}

struct ActiveTask {
    // Only these daemon-created links are removed when a task ends. Never unlink
    // a pathname supplied in an IPC request, even if it passes validation.
    staging: Option<tempfile::TempDir>,
    device_id: String,
    peer_ip: IpAddr,
    generation: u64,
    files: Vec<SendFile>,
    registry: Arc<FileShareRegistry>,
}

#[derive(Default)]
struct SendQueue {
    tasks: HashMap<String, ActiveTask>,
    waiting: VecDeque<String>,
    messages: HashMap<String, (String, String)>,
    served: HashMap<String, u64>,
    cancels: HashMap<String, Arc<Notify>>,
}

static QUEUE: LazyLock<Mutex<SendQueue>> = LazyLock::new(Default::default);

fn queue() -> std::sync::MutexGuard<'static, SendQueue> {
    QUEUE.lock().unwrap_or_else(|p| p.into_inner())
}

struct ActiveLink {
    generation: u64,
    device_id: String,
    phone_ip: IpAddr,
    local_ip: IpAddr,
    win_tx: mpsc::UnboundedSender<String>,
}

static ACTIVE_LINKS: LazyLock<Mutex<HashMap<String, ActiveLink>>> = LazyLock::new(Default::default);
static SERVER_PORT: OnceCell<u16> = OnceCell::const_new();

fn is_authenticated_peer_ip(ip: IpAddr) -> bool {
    let guard = ACTIVE_LINKS.lock().unwrap_or_else(|p| p.into_inner());
    guard
        .values()
        .any(|link| !link.win_tx.is_closed() && link.phone_ip == ip)
}

pub fn attach_link(
    generation: u64,
    device_id: String,
    phone_ip: IpAddr,
    local_ip: IpAddr,
    win_tx: mpsc::UnboundedSender<String>,
) {
    let key = device_id.to_ascii_lowercase();
    ACTIVE_LINKS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(
            key,
            ActiveLink {
                generation,
                device_id,
                phone_ip,
                local_ip,
                win_tx,
            },
        );
}

pub fn detach_link(device_id: &str, generation: u64) {
    let key = device_id.to_ascii_lowercase();
    {
        let mut guard = ACTIVE_LINKS.lock().unwrap_or_else(|p| p.into_inner());
        if guard
            .get(&key)
            .is_some_and(|link| link.generation == generation)
        {
            guard.remove(&key);
        }
    }
    let orphaned: Vec<(String, Option<Arc<Notify>>)> = {
        let q = queue();
        q.tasks
            .iter()
            .filter(|(_, task)| {
                task.device_id.eq_ignore_ascii_case(device_id) && task.generation == generation
            })
            .map(|(task_id, _)| (task_id.clone(), q.cancels.get(task_id).cloned()))
            .collect()
    };
    for (task_id, notify) in orphaned {
        if let Some(n) = notify {
            n.notify_one();
        }
        finish_task(&task_id, "failed", Some("Phone disconnected".into()));
    }
}

pub fn is_ready_for(device_id: Option<&str>) -> bool {
    let guard = ACTIVE_LINKS.lock().unwrap_or_else(|p| p.into_inner());
    match device_id {
        Some(want) => guard
            .get(&want.to_ascii_lowercase())
            .is_some_and(|l| !l.win_tx.is_closed()),
        None => guard.values().any(|l| !l.win_tx.is_closed()),
    }
}

pub fn ready_device_ids() -> Vec<String> {
    let guard = ACTIVE_LINKS.lock().unwrap_or_else(|p| p.into_inner());
    let mut ids: Vec<String> = guard
        .values()
        .filter(|l| !l.win_tx.is_closed())
        .map(|l| l.device_id.clone())
        .collect();
    ids.sort();
    ids
}

pub const MAX_CLIPBOARD_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_SEND_PATHS: usize = 512;
const MAX_STAGED_TASKS: usize = 8;
const STAGE_PREFIX: &str = ".oplus-clipboard-";
const STAGE_SUFFIX_LEN: usize = 24;

/// The GUI and daemon each own a different private directory under the same
/// runtime root. This makes handoff independent of HTTP response delivery.
#[cfg(unix)]
pub fn new_clipboard_stage(root: &Path) -> std::io::Result<tempfile::TempDir> {
    use std::os::unix::fs::PermissionsExt;
    tempfile::Builder::new()
        .prefix(STAGE_PREFIX)
        .rand_bytes(STAGE_SUFFIX_LEN)
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in(root)
}

#[cfg(unix)]
fn private_stage(root: &Path, dir: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    dir.parent() == Some(root)
        && dir
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_prefix(STAGE_PREFIX))
            .is_some_and(|id| {
                id.len() == STAGE_SUFFIX_LEN && id.bytes().all(|b| b.is_ascii_alphanumeric())
            })
        && std::fs::symlink_metadata(dir).is_ok_and(|m| {
            m.is_dir() && m.uid() == crate::ipc::runtime::effective_uid() && m.mode() & 0o077 == 0
        })
}

#[cfg(unix)]
fn staged_image(path: &Path) -> Option<(&str, std::fs::Metadata)> {
    use std::os::unix::fs::MetadataExt;
    let name = path.file_name()?.to_str()?;
    let (stamp, ext) = name.strip_prefix("screenshot-")?.split_once('.')?;
    let (date, rest) = stamp.split_once('-')?;
    let time = if let Some((time, index)) = rest.split_once('-') {
        if index.starts_with('0')
            || !index.bytes().all(|b| b.is_ascii_digit())
            || !(1..MAX_SEND_PATHS).contains(&index.parse::<usize>().ok()?)
        {
            return None;
        }
        time
    } else {
        rest
    };
    if !matches!(ext, "png" | "jpg" | "gif" | "webp" | "bmp")
        || date.len() != 8
        || time.len() != 6
        || !date.bytes().chain(time.bytes()).all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let m = std::fs::symlink_metadata(path).ok()?;
    (m.is_file() && m.uid() == crate::ipc::runtime::effective_uid() && m.mode() & 0o077 == 0)
        .then_some((name, m))
}

/// Recover only our own abandoned stage entries after a process crash. Active
/// transfers have a much shorter, bounded lease; unknown entries are untouched.
#[cfg(unix)]
pub(crate) fn reap_clipboard_stages(root: &Path, now: std::time::SystemTime) {
    let Ok(dirs) = std::fs::read_dir(root) else {
        return;
    };
    for entry in dirs.flatten() {
        let dir = entry.path();
        if !private_stage(root, &dir)
            || !entry
                .metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|modified| {
                    now.duration_since(modified)
                        .is_ok_and(|age| age >= Duration::from_secs(24 * 3600))
                })
        {
            continue;
        }
        // Do not rely on wall time alone: a clock adjustment or resume from
        // suspend must not remove the links of an accepted transfer.
        if queue().tasks.values().any(|task| {
            task.staging
                .as_ref()
                .is_some_and(|stage| stage.path() == dir)
        }) {
            continue;
        }
        if let Ok(files) = std::fs::read_dir(&dir) {
            for file in files.flatten() {
                let path = file.path();
                if staged_image(&path).is_some() {
                    let _ = std::fs::remove_file(path);
                }
            }
            let _ = std::fs::remove_dir(dir);
        }
    }
}

/// Hard links preserve the exact staged bytes without copying the batch or
/// reserving up to 512 descriptors while we wait for the phone. On any failure,
/// dropping the private directory rolls back all links created so far.
#[cfg(unix)]
fn adopt_images(
    root: &Path,
    paths: &[PathBuf],
) -> Result<(Vec<SendFile>, tempfile::TempDir), String> {
    use std::os::unix::fs::MetadataExt;
    const INVALID: &str = "Invalid clipboard image batch";
    let source = paths.first().and_then(|p| p.parent()).ok_or(INVALID)?;
    if paths.len() > MAX_SEND_PATHS || !private_stage(root, source) {
        return Err(INVALID.into());
    }
    let stage = new_clipboard_stage(root).map_err(|e| e.to_string())?;
    let mut remaining = MAX_CLIPBOARD_BYTES as u64;
    let mut files = Vec::with_capacity(paths.len());
    for path in paths {
        if path.parent() != Some(source) {
            return Err(INVALID.into());
        }
        let (name, original) = staged_image(path).ok_or(INVALID)?;
        if original.nlink() != 1 || original.len() == 0 || original.len() > remaining {
            return Err(INVALID.into());
        }
        let target = stage.path().join(name);
        std::fs::hard_link(path, &target).map_err(|e| e.to_string())?;
        let (_, linked) = staged_image(&target).ok_or(INVALID)?;
        if (linked.dev(), linked.ino(), linked.len())
            != (original.dev(), original.ino(), original.len())
        {
            return Err(INVALID.into());
        }
        remaining -= linked.len();
        files.push(SendFile::file(target, name.into(), linked.len()));
    }
    Ok((files, stage))
}

/// Ensures the persistent TLS file server is running and returns its listening port.
pub async fn ensure_server_started() -> Result<u16, String> {
    SERVER_PORT.get_or_try_init(start_server).await.copied()
}

fn configured_file_port() -> u16 {
    std::env::var("OPLUS_FILE_PORT")
        .ok()
        .and_then(|v| v.parse::<u16>().ok())
        .filter(|&p| p > 0)
        .unwrap_or(DEFAULT_FILE_PORT)
}

async fn start_server() -> Result<u16, String> {
    let acceptor = build_server_acceptor()?;
    let desired = configured_file_port();
    let listener = match TcpListener::bind(("0.0.0.0", desired)).await {
        Ok(listener) => listener,
        Err(error) => {
            warn!(
                "file_share: port {} unavailable ({}), binding ephemeral port",
                desired, error
            );
            TcpListener::bind(("0.0.0.0", 0))
                .await
                .map_err(|e| format!("cannot bind file transfer server: {e}"))?
        }
    };
    let port = listener
        .local_addr()
        .map_err(|e| format!("cannot read local server port: {e}"))?
        .port();
    info!(
        "file_share: PC → phone TLS file server listening on 0.0.0.0:{}",
        port
    );

    tokio::spawn(async move {
        loop {
            let Ok((tcp, from)) = listener.accept().await else {
                break;
            };
            let peer_ip = from.ip();
            debug!("file_share: incoming TCP connect from {}", from);
            if !is_authenticated_peer_ip(peer_ip) {
                warn!(
                    "file_share: rejecting connection from {} (not an authenticated peer)",
                    from
                );
                continue;
            }
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                match tokio::time::timeout(Duration::from_secs(10), acceptor.accept(tcp)).await {
                    Ok(Ok(tls_stream)) => {
                        if let Err(error) = handle_connection(tls_stream, peer_ip).await {
                            warn!("file_share: server connection error: {}", error);
                        }
                    }
                    Ok(Err(error)) => warn!("file_share: TLS accept error: {}", error),
                    Err(_) => warn!("file_share: TLS accept timed out"),
                }
            });
        }
    });

    Ok(port)
}

/// Builds the plain-UTF-8 `websocket.request` JSON announcing our TLS file server.
pub fn serverstart_json(ip: &str, port: u16) -> String {
    let mut sid_bytes = [0u8; 4];
    UnwrapErr(SysRng).fill_bytes(&mut sid_bytes);
    let session_id = u32::from_be_bytes(sid_bytes);
    json!({
        "api": "websocket.request",
        "sessionId": session_id.to_string(),
        "header": {"clientVersion": "1.0.0", "apilevel": "1"},
        "body": {"method": "serverstart", "ip": ip, "port": port}
    })
    .to_string()
}

/// Validates and queues files/folders to send to the currently connected phone.
pub async fn queue_paths(
    registry: Arc<FileShareRegistry>,
    device_id: Option<&str>,
    paths: &[PathBuf],
    staged_images: bool,
) -> Result<String, String> {
    if staged_images && device_id.is_none() || device_id.is_some_and(|id| id.trim().is_empty()) {
        return Err("A file transfer recipient is required".into());
    }
    let port = ensure_server_started().await?;
    let (active_device_id, peer_ip, local_ip, generation, win_tx) = {
        let guard = ACTIVE_LINKS.lock().unwrap_or_else(|p| p.into_inner());
        let link = if let Some(want) = device_id {
            match guard
                .get(&want.to_ascii_lowercase())
                .filter(|l| !l.win_tx.is_closed())
            {
                Some(l) => l,
                None => {
                    return Err(
                        "Selected device does not have an active file transfer channel".into(),
                    );
                }
            }
        } else {
            match guard.values().find(|l| !l.win_tx.is_closed()) {
                Some(l) => l,
                None => {
                    return Err(
                        "OPPO Share channel is not ready yet; wait a moment or reconnect your phone"
                            .into(),
                    );
                }
            }
        };
        (
            link.device_id.clone(),
            link.phone_ip,
            link.local_ip,
            link.generation,
            link.win_tx.clone(),
        )
    };

    let (files, staging) = if staged_images {
        #[cfg(unix)]
        {
            let root =
                crate::ipc::runtime::default_runtime_dir().ok_or("No IPC runtime directory")?;
            let (files, stage) = adopt_images(&root, paths)?;
            (files, Some(stage))
        }
        #[cfg(not(unix))]
        return Err("Clipboard image staging requires Unix".into());
    } else {
        (collect_paths(paths)?, None)
    };
    if files.is_empty() {
        return Err("No files selected".into());
    }

    let mut rand_bytes = [0u8; 8];
    UnwrapErr(SysRng).fill_bytes(&mut rand_bytes);
    let task_id = (u64::from_be_bytes(rand_bytes) >> 1).to_string();

    {
        // Synchronize admission with detach_link, including a disconnect or
        // replacement while the selected paths were being prepared.
        let links = ACTIVE_LINKS.lock().unwrap_or_else(|p| p.into_inner());
        if !links
            .get(&active_device_id.to_ascii_lowercase())
            .is_some_and(|link| link.generation == generation && !link.win_tx.is_closed())
        {
            return Err("Phone disconnected before transfer could start".into());
        }
        let mut q = queue();
        if staged_images
            && q.tasks.values().filter(|t| t.staging.is_some()).count() >= MAX_STAGED_TASKS
        {
            return Err("Too many pending clipboard transfers".into());
        }
        q.tasks.insert(
            task_id.clone(),
            ActiveTask {
                staging,
                device_id: active_device_id.clone(),
                peer_ip,
                generation,
                files,
                registry: Arc::clone(&registry),
            },
        );
        q.waiting.push_back(task_id.clone());
        q.cancels.insert(task_id.clone(), Arc::new(Notify::new()));
    }

    emit_task(&task_id, "waiting", None);

    let announce = serverstart_json(&local_ip.to_string(), port);
    if win_tx.send(announce).is_err() {
        finish_task(&task_id, "failed", Some("Phone disconnected".into()));
        return Err("Phone disconnected before transfer could start".into());
    }
    info!(
        "file_share: queued outgoing task={} announcing {}:{}",
        task_id, local_ip, port
    );
    let watchdog_task_id = task_id.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(60)).await;
        let timed_out = {
            let mut q = queue();
            if let Some(pos) = q.waiting.iter().position(|t| t == &watchdog_task_id) {
                q.waiting.remove(pos);
                true
            } else {
                false
            }
        };
        if timed_out {
            warn!(
                "file_share: task={} timed out waiting for phone to connect to port {}",
                watchdog_task_id, port
            );
            finish_task(
                &watchdog_task_id,
                "failed",
                Some(format!(
                    "Phone did not connect to file transfer port {port} within 60 s (check firewall)"
                )),
            );
        } else if staged_images && queue().tasks.contains_key(&watchdog_task_id) {
            // A phone can claim the task but never answer the offer or finish
            // the download. Don't leave clipboard data on disk indefinitely.
            tokio::time::sleep(Duration::from_secs(59 * 60)).await;
            let cancel = queue().cancels.get(&watchdog_task_id).cloned();
            if let Some(cancel) = cancel {
                cancel.notify_one();
                finish_task(
                    &watchdog_task_id,
                    "failed",
                    Some("Clipboard transfer expired".into()),
                );
            }
        }
    });
    Ok(task_id)
}

fn collect_paths(paths: &[PathBuf]) -> Result<Vec<SendFile>, String> {
    let mut files = Vec::with_capacity(paths.len());
    for path in paths {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if name.is_empty() {
            return Err(format!(
                "Cannot send path without a filename: {}",
                path.display()
            ));
        }
        let meta = std::fs::metadata(path)
            .map_err(|e| format!("Cannot read \"{}\": {e}", path.display()))?;
        if meta.is_dir() {
            files.push(SendFile::folder(path.clone(), name)?);
        } else if meta.is_file() {
            if meta.len() > MAX_FILE_SIZE {
                return Err(format!("\"{name}\" exceeds the 4 GiB transfer limit"));
            }
            files.push(SendFile::file(path.clone(), name, meta.len()));
        } else {
            return Err(format!("\"{name}\" is not a regular file or folder"));
        }
    }
    Ok(files)
}

pub fn cancel_task(task_id: &str) -> Result<(), String> {
    let notify = {
        let q = queue();
        if !q.tasks.contains_key(task_id) {
            return Err("Transfer has already ended".into());
        }
        q.cancels.get(task_id).cloned()
    };
    if let Some(n) = notify {
        n.notify_one();
    }
    finish_task(task_id, "cancelled", None);
    Ok(())
}

fn emit_task(task_id: &str, state: &str, error: Option<String>) {
    let snapshot = {
        let q = queue();
        let Some(task) = q.tasks.get(task_id) else {
            return;
        };
        let total: u64 = task.files.iter().map(|f| f.size).sum();
        let served = q.served.get(task_id).copied().unwrap_or(0);
        let mut rec = FileTransferRecord::new(
            task_id.to_string(),
            task.device_id.clone(),
            "outgoing",
            state,
            task.files.iter().map(SendFile::label).collect(),
            total,
            None,
        );
        rec.transferred_bytes = served.min(total);
        rec.error = error;
        // Commit while the task is still in the queue. Otherwise a preempted
        // progress thread can recreate a finished task after history eviction.
        // Never invoke an external broadcaster under the queue lock.
        if !task.registry.commit_transfer(&mut rec) {
            return;
        }
        (Arc::clone(&task.registry), rec)
    };
    snapshot.0.broadcast_transfer(snapshot.1);
}

fn finish_task(task_id: &str, final_state: &str, error: Option<String>) {
    emit_task(task_id, final_state, error);
    let task = {
        let mut q = queue();
        q.served.remove(task_id);
        q.cancels.remove(task_id);
        q.waiting.retain(|t| t != task_id);
        q.messages.retain(|_, (t, _)| t != task_id);
        q.tasks.remove(task_id)
    };
    // Drop the staging directory outside the queue lock.
    drop(task);
}

async fn handle_connection(
    mut stream: tokio_rustls::server::TlsStream<TcpStream>,
    peer_ip: IpAddr,
) -> Result<(), String> {
    let head = tokio::time::timeout(Duration::from_secs(10), read_http_head(&mut stream))
        .await
        .map_err(|_| "HTTP request head timed out".to_string())?
        .map_err(|e| format!("HTTP request head read failed: {e}"))?;
    let head_str = String::from_utf8_lossy(&head);
    let request_line = head_str.lines().next().unwrap_or("");
    let path = request_line.split_whitespace().nth(1).unwrap_or("");
    debug!("file_share: HTTP request from phone: {}", request_line);

    let header = |name: &str| {
        head_str.lines().find_map(|line| {
            let (k, v) = line.split_once(':')?;
            k.trim()
                .eq_ignore_ascii_case(name)
                .then(|| v.trim().to_string())
        })
    };

    if path.starts_with("/websocket") {
        let key = header("sec-websocket-key")
            .ok_or_else(|| "WebSocket upgrade missing Sec-WebSocket-Key".to_string())?;
        let ws = WsStream::accept_server(stream, &key)
            .await
            .map_err(|e| format!("WebSocket accept failed: {e}"))?;
        return serve_websocket(ws, peer_ip).await;
    }

    if path.starts_with("/bigmessage") {
        let id = query_param(path, "messageId").unwrap_or_default();
        let body = {
            let q = queue();
            q.messages.get(&id).and_then(|(task_id, b)| {
                q.tasks
                    .get(task_id)
                    .filter(|task| task.peer_ip == peer_ip)
                    .map(|_| b.clone())
            })
        };
        let (status, body) = match body {
            Some(b) => ("200 OK", b),
            None => ("404 Not Found", String::new()),
        };
        let resp_head = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream
            .write_all(resp_head.as_bytes())
            .await
            .map_err(|e| format!("bigmessage head write failed: {e}"))?;
        stream
            .write_all(body.as_bytes())
            .await
            .map_err(|e| format!("bigmessage body write failed: {e}"))?;
        let _ = stream.flush().await;
        return Ok(());
    }

    if path.starts_with("/download") {
        return serve_download(stream, path, peer_ip).await;
    }

    let _ = stream
        .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
        .await;
    Ok(())
}

pub fn query_param(path: &str, key: &str) -> Option<String> {
    let query = path.split_once('?')?.1;
    query.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        (k == key).then(|| {
            percent_decode_str(v)
                .decode_utf8()
                .map(|s| s.into_owned())
                .unwrap_or_else(|_| v.to_string())
        })
    })
}

async fn serve_download(
    mut stream: tokio_rustls::server::TlsStream<TcpStream>,
    path: &str,
    peer_ip: IpAddr,
) -> Result<(), String> {
    let task_id = query_param(path, "taskId").unwrap_or_default();
    let file_id = query_param(path, "fileId").unwrap_or_default();
    let file = queue()
        .tasks
        .get(&task_id)
        .filter(|t| t.peer_ip == peer_ip)
        .and_then(|t| t.files.iter().find(|f| f.file_id == file_id))
        .cloned();
    let Some(file) = file else {
        let _ = stream
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await;
        return Ok(());
    };
    if file.is_folder {
        return serve_folder(stream, &task_id, &file).await;
    }

    info!(
        "file_share: serving {} ({}B) for task={}",
        file.name, file.size, task_id
    );
    let zip = ZipPlan::new(&file);
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/zip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        zip.total_len()
    );
    stream
        .write_all(head.as_bytes())
        .await
        .map_err(|e| format!("download head write failed: {e}"))?;
    emit_task(&task_id, "sending", None);

    let mut buf = vec![0u8; CHUNK_SIZE];
    let mut crcs = Vec::with_capacity(file.items.len());
    let mut last_emit = Instant::now();

    for item in &file.items {
        let mut f = tokio::fs::File::open(&item.path)
            .await
            .map_err(|e| format!("cannot open {}: {e}", item.zip_name))?;
        let actual_len = f
            .metadata()
            .await
            .map_err(|e| format!("cannot stat {}: {e}", item.zip_name))?
            .len();
        if actual_len != item.size {
            return Err(format!("{} changed size while sending", item.zip_name));
        }
        let crc = crc_of(&mut f, item.size, &mut buf).await?;
        f.seek(std::io::SeekFrom::Start(0))
            .await
            .map_err(|e| format!("seek failed: {e}"))?;
        stream
            .write_all(&local_header(
                item.zip_name.as_bytes(),
                &zip.extra,
                crc,
                item.size as u32,
            ))
            .await
            .map_err(|e| format!("zip header write failed: {e}"))?;

        let mut left = item.size;
        while left > 0 {
            let want = left.min(CHUNK_SIZE as u64) as usize;
            let got = f
                .read(&mut buf[..want])
                .await
                .map_err(|e| format!("file read failed: {e}"))?;
            if got == 0 {
                return Err(format!("{} truncated while sending", item.zip_name));
            }
            if !queue().tasks.contains_key(&task_id) {
                return Err("cancelled".to_string());
            }
            stream
                .write_all(&buf[..got])
                .await
                .map_err(|e| format!("socket write failed: {e}"))?;
            left -= got as u64;
            *queue().served.entry(task_id.clone()).or_default() += got as u64;
            if last_emit.elapsed() >= Duration::from_millis(250) {
                last_emit = Instant::now();
                emit_task(&task_id, "sending", None);
            }
        }
        crcs.push(crc);
    }

    stream
        .write_all(&zip.trailer(&file.items, &crcs))
        .await
        .map_err(|e| format!("zip trailer write failed: {e}"))?;
    stream
        .flush()
        .await
        .map_err(|e| format!("zip flush failed: {e}"))?;
    emit_task(&task_id, "sending", None);
    Ok(())
}

async fn serve_folder(
    mut stream: tokio_rustls::server::TlsStream<TcpStream>,
    task_id: &str,
    file: &SendFile,
) -> Result<(), String> {
    let manifest = folder_manifest(&file.folder);
    if manifest.len() > (32 << 20) {
        return Err("folder manifest exceeds 32 MiB limit".to_string());
    }
    let files: Vec<&FolderEntry> = file.folder.iter().filter(|e| !e.dir).collect();
    let total = 4u64 + manifest.len() as u64 + files.iter().map(|f| 8 + f.size).sum::<u64>();
    info!(
        "file_share: serving folder {}/ ({}B, {} files) for task={}",
        file.name,
        file.size,
        files.len(),
        task_id
    );
    let encoded_name = utf8_percent_encode(&file.name, NON_ALPHANUMERIC).to_string();
    let head = format!(
        "HTTP/1.1 200 OK\r\n\
         Content-Type: application/octet-stream\r\n\
         Oshare-Transfer-Type: folder-stream\r\n\
         Content-Disposition: attachment; filename=\"{encoded_name}\"\r\n\
         Content-Length: {total}\r\n\
         Connection: close\r\n\r\n"
    );
    stream
        .write_all(head.as_bytes())
        .await
        .map_err(|e| format!("folder head write failed: {e}"))?;
    stream
        .write_all(&(manifest.len() as u32).to_le_bytes())
        .await
        .map_err(|e| format!("manifest length write failed: {e}"))?;
    stream
        .write_all(&manifest)
        .await
        .map_err(|e| format!("manifest write failed: {e}"))?;
    emit_task(task_id, "sending", None);

    let mut buf = vec![0u8; CHUNK_SIZE];
    let mut last_emit = Instant::now();
    for (index, entry) in files.iter().enumerate() {
        let mut opts = tokio::fs::OpenOptions::new();
        opts.read(true);
        #[cfg(unix)]
        opts.custom_flags(libc::O_NOFOLLOW);
        let mut f = opts
            .open(&entry.path)
            .await
            .map_err(|e| format!("cannot open {}: {e}", entry.rel))?;
        let meta = f
            .metadata()
            .await
            .map_err(|e| format!("cannot stat {}: {e}", entry.rel))?;
        if !meta.is_file() {
            return Err(format!("{} is no longer a regular file", entry.rel));
        }
        let actual = meta.len();
        if actual != entry.size {
            return Err(format!("{} changed size while sending", entry.rel));
        }
        stream
            .write_all(&(index as u64).to_le_bytes())
            .await
            .map_err(|e| format!("file index write failed: {e}"))?;
        let mut left = entry.size;
        while left > 0 {
            let want = left.min(CHUNK_SIZE as u64) as usize;
            let got = f
                .read(&mut buf[..want])
                .await
                .map_err(|e| format!("folder file read failed: {e}"))?;
            if got == 0 {
                return Err(format!("{} truncated while sending", entry.rel));
            }
            if !queue().tasks.contains_key(task_id) {
                return Err("cancelled".to_string());
            }
            stream
                .write_all(&buf[..got])
                .await
                .map_err(|e| format!("folder file write failed: {e}"))?;
            left -= got as u64;
            *queue().served.entry(task_id.to_string()).or_default() += got as u64;
            if last_emit.elapsed() >= Duration::from_millis(250) {
                last_emit = Instant::now();
                emit_task(task_id, "sending", None);
            }
        }
    }
    stream
        .flush()
        .await
        .map_err(|e| format!("folder flush failed: {e}"))?;
    emit_task(task_id, "sending", None);
    Ok(())
}

pub fn folder_manifest(entries: &[FolderEntry]) -> Vec<u8> {
    let mut index = 0u64;
    let list: Vec<serde_json::Value> = entries
        .iter()
        .map(|e| {
            if e.dir {
                json!({"t": 0, "p": e.rel, "s": 0})
            } else {
                let v = json!({"t": 1, "p": e.rel, "s": e.size, "fileIndex": index});
                index += 1;
                v
            }
        })
        .collect();
    json!({ "entries": list }).to_string().into_bytes()
}

async fn crc_of(f: &mut tokio::fs::File, size: u64, buf: &mut [u8]) -> Result<u32, String> {
    let mut crc = flate2::Crc::new();
    let mut left = size;
    while left > 0 {
        let want = left.min(buf.len() as u64) as usize;
        let got = f
            .read(&mut buf[..want])
            .await
            .map_err(|e| format!("CRC read failed: {e}"))?;
        if got == 0 {
            return Err("file truncated during CRC pass".to_string());
        }
        crc.update(&buf[..got]);
        left -= got as u64;
    }
    Ok(crc.sum())
}

struct ZipPlan {
    extra: Vec<u8>,
    offsets: Vec<u64>,
    cd_offset: u64,
    cd_len: u64,
    end_len: u64,
}

impl ZipPlan {
    fn new(file: &SendFile) -> Self {
        let extra = format!("{{\"fileId\":\"{}\"}}", file.file_id).into_bytes();
        let mut offsets = Vec::with_capacity(file.items.len());
        let mut at = 0u64;
        for item in &file.items {
            offsets.push(at);
            at += 30 + item.zip_name.len() as u64 + extra.len() as u64 + item.size;
        }
        let cd_len = file
            .items
            .iter()
            .zip(&offsets)
            .map(|(i, &o)| central_len(i.zip_name.len(), o))
            .sum();
        let end_len = end_len(at, cd_len, file.items.len() as u64);
        Self {
            extra,
            offsets,
            cd_offset: at,
            cd_len,
            end_len,
        }
    }

    fn total_len(&self) -> u64 {
        self.cd_offset + self.cd_len + self.end_len
    }

    fn trailer(&self, items: &[ZipItem], crcs: &[u32]) -> Vec<u8> {
        let mut out = Vec::with_capacity((self.cd_len + self.end_len) as usize);
        for ((item, &crc), &offset) in items.iter().zip(crcs).zip(&self.offsets) {
            out.extend_from_slice(&central_entry(
                item.zip_name.as_bytes(),
                crc,
                item.size as u32,
                offset,
            ));
        }
        out.extend_from_slice(&end_records(
            self.cd_offset,
            self.cd_len,
            items.len() as u64,
        ));
        out
    }
}

fn local_header(name: &[u8], extra: &[u8], crc: u32, size: u32) -> Vec<u8> {
    let mut b = Vec::with_capacity(30 + name.len() + extra.len());
    b.extend_from_slice(b"PK\x03\x04");
    b.extend_from_slice(&[0x0a, 0x00]); // version needed
    b.extend_from_slice(&[0x00, 0x08]); // bit 11 = UTF-8 names
    b.extend_from_slice(&[0x00, 0x00]); // method 0 = stored
    b.extend_from_slice(&[0x00, 0x00, 0x00, 0x00]); // time/date
    b.extend_from_slice(&crc.to_le_bytes());
    b.extend_from_slice(&size.to_le_bytes());
    b.extend_from_slice(&size.to_le_bytes());
    b.extend_from_slice(&(name.len() as u16).to_le_bytes());
    b.extend_from_slice(&(extra.len() as u16).to_le_bytes());
    b.extend_from_slice(name);
    b.extend_from_slice(extra);
    b
}

fn central_len(name_len: usize, offset: u64) -> u64 {
    46 + name_len as u64 + if offset >= ZIP64_LIMIT { 12 } else { 0 }
}

fn central_entry(name: &[u8], crc: u32, size: u32, offset: u64) -> Vec<u8> {
    let zip64 = offset >= ZIP64_LIMIT;
    let mut b = Vec::with_capacity(central_len(name.len(), offset) as usize);
    b.extend_from_slice(b"PK\x01\x02");
    let ver: u16 = if zip64 { 45 } else { 10 };
    b.extend_from_slice(&ver.to_le_bytes());
    b.extend_from_slice(&ver.to_le_bytes());
    b.extend_from_slice(&[0x00, 0x08, 0x00, 0x00]);
    b.extend_from_slice(&[0x00, 0x00, 0x00, 0x00]);
    b.extend_from_slice(&crc.to_le_bytes());
    b.extend_from_slice(&size.to_le_bytes());
    b.extend_from_slice(&size.to_le_bytes());
    b.extend_from_slice(&(name.len() as u16).to_le_bytes());
    b.extend_from_slice(&(if zip64 { 12u16 } else { 0 }).to_le_bytes());
    b.extend_from_slice(&0u16.to_le_bytes());
    b.extend_from_slice(&0u16.to_le_bytes());
    b.extend_from_slice(&0u16.to_le_bytes());
    b.extend_from_slice(&0u32.to_le_bytes());
    b.extend_from_slice(&(if zip64 { 0xFFFF_FFFF } else { offset as u32 }).to_le_bytes());
    b.extend_from_slice(name);
    if zip64 {
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&8u16.to_le_bytes());
        b.extend_from_slice(&offset.to_le_bytes());
    }
    b
}

fn needs_zip64_end(cd_offset: u64, cd_len: u64, count: u64) -> bool {
    cd_offset >= ZIP64_LIMIT || cd_len >= ZIP64_LIMIT || count >= 0xFFFF
}

fn end_len(cd_offset: u64, cd_len: u64, count: u64) -> u64 {
    22 + if needs_zip64_end(cd_offset, cd_len, count) {
        56 + 20
    } else {
        0
    }
}

fn end_records(cd_offset: u64, cd_len: u64, count: u64) -> Vec<u8> {
    let mut b = Vec::new();
    let zip64 = needs_zip64_end(cd_offset, cd_len, count);
    if zip64 {
        let at = cd_offset + cd_len;
        b.extend_from_slice(b"PK\x06\x06");
        b.extend_from_slice(&44u64.to_le_bytes());
        b.extend_from_slice(&45u16.to_le_bytes());
        b.extend_from_slice(&45u16.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&count.to_le_bytes());
        b.extend_from_slice(&count.to_le_bytes());
        b.extend_from_slice(&cd_len.to_le_bytes());
        b.extend_from_slice(&cd_offset.to_le_bytes());
        b.extend_from_slice(b"PK\x06\x07");
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&at.to_le_bytes());
        b.extend_from_slice(&1u32.to_le_bytes());
    }
    let clamp16 = |v: u64| if zip64 { 0xFFFFu16 } else { v as u16 };
    let clamp32 = |v: u64| if zip64 { 0xFFFF_FFFFu32 } else { v as u32 };
    b.extend_from_slice(b"PK\x05\x06");
    b.extend_from_slice(&[0, 0, 0, 0]);
    b.extend_from_slice(&clamp16(count).to_le_bytes());
    b.extend_from_slice(&clamp16(count).to_le_bytes());
    b.extend_from_slice(&clamp32(cd_len).to_le_bytes());
    b.extend_from_slice(&clamp32(cd_offset).to_le_bytes());
    b.extend_from_slice(&0u16.to_le_bytes());
    b
}

async fn serve_websocket<S>(mut ws: WsStream<S>, peer_ip: IpAddr) -> Result<(), String>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    info!(
        "file_share: phone ({}) connected to PC file WebSocket",
        peer_ip
    );
    let ver = Envelope::new(
        EnvelopeKind::Action,
        0,
        TaskName::VersionNegotiation,
        json!({"version": version::DEFAULT_DEVICE, "protocolVersion": version::LOCAL}),
    );
    ws.send_text(&ver.encode())
        .await
        .map_err(|e| format!("cannot send versionNegotiation: {e}"))?;

    let next = {
        let mut q_guard = queue();
        let q = &mut *q_guard;
        // Drop stale entries first, then claim the first waiting task for this peer_ip.
        q.waiting.retain(|id| q.tasks.contains_key(id));
        if let Some(pos) = q
            .waiting
            .iter()
            .position(|id| q.tasks.get(id).is_some_and(|t| t.peer_ip == peer_ip))
        {
            let task_id = q.waiting.remove(pos).unwrap();
            let files = q.tasks.get(&task_id).unwrap().files.clone();
            let cancel = q
                .cancels
                .get(&task_id)
                .cloned()
                .unwrap_or_else(|| Arc::new(Notify::new()));
            Some((task_id, files, cancel))
        } else {
            None
        }
    };
    let Some((task_id, files, cancelled)) = next else {
        info!(
            "file_share: phone ({}) connected but no outgoing task is waiting",
            peer_ip
        );
        return Ok(());
    };

    let mut finished = false;
    let result: Result<(), String> = async {
        let first_name = files.first().map(|f| f.name.clone()).unwrap_or_default();
        let first_mime = files
            .first()
            .map(|f| f.mime_type.clone())
            .unwrap_or_else(|| "application/octet-stream".to_string());
        let total: u64 = files.iter().map(|f| f.size).sum();
        let message_id = uuid::Uuid::new_v4().to_string();
        let sender_id = format!("{}i1Tx", crate::net_utils::pdid());
        let sender_name = crate::net_utils::hostname();

        let mut offer = json!({
            "taskId": task_id,
            "senderId": sender_id,
            "senderName": sender_name,
            "fileName": first_name,
            "mimeType": first_mime,
            "fileCount": files.len(),
            "totalSize": total,
            "thumbnail": "",
            "file": files.iter().map(|f| json!({
                "name": f.name,
                "size": f.size,
                "mimeType": f.mime_type,
                "fileId": f.file_id,
                "isFolder": f.is_folder
            })).collect::<Vec<_>>(),
        });
        queue()
            .messages
            .insert(message_id.clone(), (task_id.clone(), offer.to_string()));
        offer["messageId"] = json!(message_id);

        let env = Envelope::new(EnvelopeKind::Action, 0, TaskName::SendRequest, offer);
        ws.send_text(&env.encode())
            .await
            .map_err(|e| format!("cannot send sendRequest: {e}"))?;
        info!(
            "file_share: sent sendRequest task={} ({} item(s), {}B)",
            task_id,
            files.len(),
            total
        );

        if !queue().tasks.contains_key(&task_id) {
            finished = true;
            return Ok(());
        }
        loop {
            let msg = tokio::select! {
                res = ws.recv() => match res.map_err(|e| format!("WebSocket read failed: {e}"))? {
                    Some(msg) => msg,
                    None => break,
                },
                _ = cancelled.notified() => {
                    let st = Envelope::new(
                        EnvelopeKind::Action,
                        0,
                        TaskName::Status,
                        json!({"taskId": task_id, "type": Status::Cancel.code(), "reason": "user interrupt"}),
                    );
                    let _ = ws.send_text(&st.encode()).await;
                    let _ = ws.send_close().await;
                    finished = true;
                    break;
                }
            };
            let text = match msg {
                WsMessage::Text(t) => t,
                WsMessage::Binary(b) => String::from_utf8_lossy(&b).into_owned(),
                WsMessage::Ping(p) => {
                    let _ = ws.send_pong(&p).await;
                    continue;
                }
                WsMessage::Pong(_) => continue,
                WsMessage::Close => break,
            };
            debug!(
                "file_share: ← ws {}",
                text.chars().take(400).collect::<String>()
            );
            let Ok(env) = Envelope::parse(&text) else {
                continue;
            };
            match (env.kind, env.task) {
                (EnvelopeKind::Action, TaskName::VersionNegotiation) => {
                    let ack = Envelope::new(
                        EnvelopeKind::Ack,
                        env.id,
                        TaskName::VersionNegotiation,
                        json!({"version": version::DEFAULT_DEVICE, "protocolVersion": version::LOCAL}),
                    );
                    ws.send_text(&ack.encode())
                        .await
                        .map_err(|e| format!("cannot ack versionNegotiation: {e}"))?;
                }
                (_, TaskName::Status) => {
                    let status_code = env.body["type"].as_i64().unwrap_or(0);
                    let reason = env.body["reason"].as_str().map(str::to_string);
                    if env.kind == EnvelopeKind::Action {
                        let ack = Envelope::new(
                            EnvelopeKind::Ack,
                            env.id,
                            TaskName::Status,
                            json!({"taskId": task_id}),
                        );
                        let _ = ws.send_text(&ack.encode()).await;
                    }
                    info!(
                        "file_share: phone reported status={} reason={:?} for task={}",
                        status_code, reason, task_id
                    );
                    if (1..=4).contains(&status_code) {
                        finished = true;
                        let (state, err) = match status_code {
                            1 => ("done", None),
                            3 => ("cancelled", reason),
                            4 => ("failed", Some(reason.unwrap_or_else(|| "Timed out on phone".into()))),
                            _ => ("failed", Some(reason.unwrap_or_else(|| "Transfer failed on phone".into()))),
                        };
                        finish_task(&task_id, state, err);
                        if status_code == 1 {
                            break;
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
    .await;

    if !finished {
        finish_task(
            &task_id,
            "failed",
            Some("Phone declined or disconnected".into()),
        );
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_zip_bytes(file: &SendFile) -> Vec<u8> {
        let plan = ZipPlan::new(file);
        let mut out = Vec::new();
        let mut crcs = Vec::new();
        for item in &file.items {
            let data = std::fs::read(&item.path).unwrap();
            let mut crc = flate2::Crc::new();
            crc.update(&data);
            out.extend_from_slice(&local_header(
                item.zip_name.as_bytes(),
                &plan.extra,
                crc.sum(),
                data.len() as u32,
            ));
            out.extend_from_slice(&data);
            crcs.push(crc.sum());
        }
        out.extend_from_slice(&plan.trailer(&file.items, &crcs));
        assert_eq!(out.len() as u64, plan.total_len());
        out
    }

    #[test]
    fn stored_zip_roundtrips_through_receiver_extractor() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("screenshot.png");
        std::fs::write(&src, b"fake png bytes").unwrap();
        let sf = SendFile::file(src, "screenshot.png".into(), 14);
        assert_eq!(sf.mime_type, "image/png");
        let zp = dir.path().join("out.zip");
        std::fs::write(&zp, build_zip_bytes(&sf)).unwrap();
        let out_dir = dir.path().join("extracted");
        std::fs::create_dir_all(&out_dir).unwrap();
        let extracted = super::super::receive::extract_zip(&zp, &out_dir).unwrap();
        assert_eq!(extracted.len(), 1);
        assert_eq!(std::fs::read(&extracted[0].0).unwrap(), b"fake png bytes");
    }

    #[test]
    fn folder_walk_matches_phone_order_and_skips_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Photos");
        std::fs::create_dir_all(root.join("2026/nov")).unwrap();
        std::fs::create_dir_all(root.join("empty")).unwrap();
        std::fs::write(root.join("a.txt"), b"A").unwrap();
        std::fs::write(root.join("2026/nov/b.txt"), b"BB").unwrap();
        std::fs::write(root.join("2026/z.txt"), b"").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("/etc/passwd", root.join("link")).unwrap();

        let sf = SendFile::folder(root.clone(), "Photos".into()).unwrap();
        let order: Vec<(&str, bool)> = sf.folder.iter().map(|e| (e.rel.as_str(), e.dir)).collect();
        assert_eq!(
            order,
            [
                ("2026", true),
                ("2026/nov", true),
                ("2026/nov/b.txt", false),
                ("2026/z.txt", false),
                ("empty", true),
                ("a.txt", false)
            ]
        );
        assert_eq!(sf.size, 3);
        let manifest: serde_json::Value =
            serde_json::from_slice(&folder_manifest(&sf.folder)).unwrap();
        let entries = manifest["entries"].as_array().unwrap();
        assert_eq!(entries[0], json!({"t": 0, "p": "2026", "s": 0}));
        assert_eq!(
            entries[2],
            json!({"t": 1, "p": "2026/nov/b.txt", "s": 2, "fileIndex": 0})
        );
        assert!(SendFile::folder(root.join("empty"), "empty".into()).is_err());
    }

    #[test]
    fn zip64_records_and_query_decode() {
        let off = 5u64 << 30;
        let entry = central_entry(b"F/x", 7, 3, off);
        assert_eq!(entry.len() as u64, central_len(3, off));
        assert_eq!(&entry[42..46], &[0xff; 4]);
        let end = end_records(off, 100, 2);
        assert_eq!(end.len() as u64, end_len(off, 100, 2));
        assert_eq!(&end[..4], b"PK\x06\x06");

        assert_eq!(
            query_param("/download?taskId=12&fileId=a%2Db", "fileId").as_deref(),
            Some("a-b")
        );
        assert_eq!(query_param("/download?taskId=12", "fileId"), None);
    }

    #[cfg(unix)]
    fn staged_file(dir: &Path, index: usize) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(format!("screenshot-20260203-010203-{index}.png"));
        std::fs::write(&path, b"original image").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        path
    }

    #[cfg(unix)]
    #[test]
    fn lost_response_does_not_remove_adopted_images() {
        let root = tempfile::tempdir().unwrap();
        let gui = new_clipboard_stage(root.path()).unwrap();
        let image = staged_file(gui.path(), 1);
        let (files, daemon) = adopt_images(root.path(), std::slice::from_ref(&image)).unwrap();
        drop(gui);
        assert!(!image.exists());
        let adopted = &files[0].items[0].path;
        assert_eq!(std::fs::read(adopted).unwrap(), b"original image");
        drop(daemon);
        assert!(!adopted.exists());
    }

    #[cfg(unix)]
    #[test]
    fn failed_adoption_rolls_back_only_its_own_links() {
        use std::os::unix::fs::MetadataExt;
        let root = tempfile::tempdir().unwrap();
        let gui = new_clipboard_stage(root.path()).unwrap();
        let first = staged_file(gui.path(), 1);
        let ordinary = staged_file(root.path(), 2);
        let link = gui.path().join("screenshot-20260203-010203-3.png");
        std::os::unix::fs::symlink(&ordinary, &link).unwrap();
        for bad in [&ordinary, &link, &first] {
            assert!(adopt_images(root.path(), &[first.clone(), bad.clone()]).is_err());
            assert_eq!(first.metadata().unwrap().nlink(), 1);
        }
        assert!(adopt_images(root.path(), std::slice::from_ref(&ordinary)).is_err());
        assert_eq!(std::fs::read(&ordinary).unwrap(), b"original image");
        assert!(link.is_symlink());
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn crash_cleanup_skips_recent_stages_and_unrelated_entries() {
        use std::time::SystemTime;
        let root = tempfile::tempdir().unwrap();
        let gui = new_clipboard_stage(root.path()).unwrap();
        let image = staged_file(gui.path(), 1);
        let ordinary = staged_file(root.path(), 2);
        let unrelated = gui.path().join("screenshot-123456789012345.png");
        std::fs::write(&unrelated, b"keep").unwrap();
        std::fs::set_permissions(&unrelated, image.metadata().unwrap().permissions()).unwrap();
        let link = gui.path().join("screenshot-20260203-010203-3.png");
        std::os::unix::fs::symlink(&ordinary, &link).unwrap();
        let now = SystemTime::now();
        reap_clipboard_stages(root.path(), now);
        assert!(image.exists());
        reap_clipboard_stages(root.path(), now + Duration::from_secs(25 * 3600));
        assert!(!image.exists());
        assert!(link.is_symlink());
        assert_eq!(std::fs::read(ordinary).unwrap(), b"original image");
        assert_eq!(std::fs::read(unrelated).unwrap(), b"keep");
    }

    #[test]
    fn multi_device_links_and_generation_guard() {
        let dev_a = format!("TEST-A-{}", uuid::Uuid::new_v4().simple());
        let dev_b = format!("TEST-B-{}", uuid::Uuid::new_v4().simple());
        let (tx_a1, _rx_a1) = mpsc::unbounded_channel();
        let (tx_a2, _rx_a2) = mpsc::unbounded_channel();
        let (tx_b1, _rx_b1) = mpsc::unbounded_channel();

        let ip_a: IpAddr = "10.0.0.11".parse().unwrap();
        let ip_b: IpAddr = "10.0.0.12".parse().unwrap();
        let local: IpAddr = "10.0.0.1".parse().unwrap();

        attach_link(101, dev_a.clone(), ip_a, local, tx_a1);
        attach_link(102, dev_b.clone(), ip_b, local, tx_b1);
        assert!(!is_ready_for(Some("")));
        assert!(is_ready_for(Some(&dev_a)));
        assert!(is_ready_for(Some(&dev_b)));

        // Reconnect for dev_a gets newer generation; dropping stale gen 101 must not detach gen 103.
        attach_link(103, dev_a.clone(), ip_a, local, tx_a2);
        detach_link(&dev_a, 101);
        assert!(is_ready_for(Some(&dev_a)));
        assert!(is_ready_for(Some(&dev_b)));

        detach_link(&dev_a, 103);
        detach_link(&dev_b, 102);
        assert!(!is_ready_for(Some(&dev_a)));
        assert!(!is_ready_for(Some(&dev_b)));
    }
}
