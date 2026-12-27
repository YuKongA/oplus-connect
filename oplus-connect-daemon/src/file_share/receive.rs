//! Phone → PC OPPO Share file receiver.
//!
//! Driven by `init.connected` (client cert/key + phone IP) and
//! `websocket.request { method: "serverstart", ip, port }` messages arriving
//! over the authenticated `app:oshare.win.agent` Panta win channel.

use std::collections::HashSet;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use rustls::pki_types::ServerName;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tracing::{info, warn};

use super::protocol::{
    DownloadFileInfo, Envelope, EnvelopeKind, Status, TaskName, WsMessage, WsStream, version,
};
use super::tls::{OshareIdentity, build_client_connector, clear_server_pin};
use super::{FileShareRegistry, FileTransferRecord};

const MAX_CHUNK: usize = 16 << 20;
const MAX_IN_MEMORY: u64 = 16 << 20;
const MAX_DOWNLOAD_FILE_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MAX_ZIP_ENTRIES: usize = 10_000;
const MAX_ZIP_TOTAL_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MAX_HEADER_LINE: usize = 8192;
const MAX_RESPONSE_HEADERS: usize = 100;
const WS_IDLE_TIMEOUT: Duration = Duration::from_secs(120);
const HTTP_HEAD_TIMEOUT: Duration = Duration::from_secs(30);
const HTTP_IO_TIMEOUT: Duration = Duration::from_secs(60);

struct IdentitySlot {
    generation: u64,
    peer_ip: IpAddr,
    identity: Option<OshareIdentity>,
}

static IDENTITIES: LazyLock<Mutex<std::collections::HashMap<String, IdentitySlot>>> =
    LazyLock::new(Default::default);
static ACTIVE_RECEIVES: LazyLock<Mutex<HashSet<(String, u16)>>> = LazyLock::new(Default::default);

/// Default destination directory: `OPLUS_DOWNLOAD_DIR` or `~/Downloads/OPlusConnect`.
pub fn default_download_dir() -> PathBuf {
    if let Some(custom) = std::env::var_os("OPLUS_DOWNLOAD_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(custom);
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join("Downloads").join("OPlusConnect")
}

/// Bidi overrides and zero-width characters that can spoof file extensions.
fn is_invisible_format(c: char) -> bool {
    matches!(
        c,
        '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}'
    )
}

/// Produces a sanitized, deduplicated file path strictly inside `dir`.
pub fn safe_target_path(dir: &Path, raw_name: &str) -> PathBuf {
    let base = raw_name.rsplit(['/', '\\']).next().unwrap_or("").trim();
    let cleaned: String = base
        .chars()
        .filter(|&c| !c.is_control() && c != '/' && c != '\\' && !is_invisible_format(c))
        .collect();
    let base = if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "received-file".to_string()
    } else {
        cleaned
    };
    let mut candidate = dir.join(&base);
    let (stem, ext) = match base.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
        _ => (base.clone(), String::new()),
    };
    let mut n = 1usize;
    while candidate.symlink_metadata().is_ok() {
        candidate = dir.join(format!("{stem} ({n}){ext}"));
        n += 1;
    }
    candidate
}

pub fn attach_session(device_id: &str, peer_ip: IpAddr, generation: u64) {
    let key = device_id.to_ascii_lowercase();
    let mut guard = IDENTITIES.lock().unwrap_or_else(|p| p.into_inner());
    let preserved = guard
        .get(&key)
        .filter(|slot| slot.generation == 0 && slot.peer_ip == peer_ip)
        .and_then(|slot| slot.identity.clone());
    guard.insert(
        key,
        IdentitySlot {
            generation,
            peer_ip,
            identity: preserved,
        },
    );
}

/// Handles one decoded win-channel JSON message from the authenticated phone at `peer_ip`.
pub fn on_win_message(
    registry: &Arc<FileShareRegistry>,
    device_id: &str,
    peer_ip: IpAddr,
    text: &str,
) {
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return;
    };
    match value["api"].as_str() {
        Some("init.connected") => {
            let result = &value["result"];
            let info = OshareIdentity {
                ip: result["ip"].as_str().unwrap_or_default().to_string(),
                port: result["port"].as_u64().unwrap_or(0) as u16,
                ca_pem: result["caCert"].as_str().unwrap_or_default().to_string(),
                cert_pem: result["clientCert"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
                key_pem: result["clientPriKey"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
            };
            if info.ip.parse::<IpAddr>().ok() != Some(peer_ip) {
                warn!(
                    "file_share: init.connected reported IP {:?} != authenticated peer {}; ignoring",
                    info.ip, peer_ip
                );
                return;
            }
            info!(
                "file_share: OPPO Share identity received from {} (port {}, cert {}B)",
                info.ip,
                info.port,
                info.cert_pem.len()
            );
            let key = device_id.to_ascii_lowercase();
            let mut guard = IDENTITIES.lock().unwrap_or_else(|p| p.into_inner());
            let entry = guard.entry(key).or_insert(IdentitySlot {
                generation: 0,
                peer_ip,
                identity: None,
            });
            entry.peer_ip = peer_ip;
            entry.identity = Some(info);
        }
        Some("websocket.request") if value["body"]["method"] == "serverstart" => {
            let ip = value["body"]["ip"].as_str().unwrap_or_default().to_string();
            let port = value["body"]["port"].as_u64().unwrap_or(0) as u16;
            let key = device_id.to_ascii_lowercase();
            let Some(identity) = IDENTITIES
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&key)
                .filter(|slot| slot.peer_ip == peer_ip)
                .and_then(|slot| slot.identity.clone())
            else {
                warn!("file_share: serverstart from {} before init.connected", ip);
                return;
            };
            if ip != identity.ip || port == 0 {
                warn!(
                    "file_share: serverstart targets {}:{} != authenticated phone {}; ignoring",
                    ip, port, identity.ip
                );
                return;
            }
            {
                let mut active = ACTIVE_RECEIVES.lock().unwrap_or_else(|p| p.into_inner());
                if !active.insert((ip.clone(), port)) {
                    return; // phone may retransmit serverstart
                }
            }
            info!(
                "file_share: phone started share server at {}:{}, connecting",
                ip, port
            );
            let registry = Arc::clone(registry);
            let device_id = device_id.to_string();
            tokio::spawn(async move {
                if let Err(error) =
                    receive_session(&registry, &device_id, &identity, &ip, port).await
                {
                    warn!(
                        "file_share: receive session {}:{} failed: {}",
                        ip, port, error
                    );
                }
                ACTIVE_RECEIVES
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .remove(&(ip.clone(), port));
                clear_server_pin(&ip, port);
            });
        }
        _ => {}
    }
}

pub fn detach_session(device_id: &str, generation: u64) {
    let key = device_id.to_ascii_lowercase();
    let mut guard = IDENTITIES.lock().unwrap_or_else(|p| p.into_inner());
    if guard
        .get(&key)
        .is_some_and(|slot| slot.generation == generation)
    {
        guard.remove(&key);
    }
}

async fn connect_tls(
    identity: &OshareIdentity,
    ip: &str,
    port: u16,
    alpn_http1: bool,
) -> Result<tokio_rustls::client::TlsStream<TcpStream>, String> {
    let tcp = tokio::time::timeout(Duration::from_secs(10), TcpStream::connect((ip, port)))
        .await
        .map_err(|_| format!("timed out connecting to phone share server {ip}:{port}"))?
        .map_err(|e| format!("cannot connect to {ip}:{port}: {e}"))?;
    let name = ServerName::try_from("localhost")
        .map_err(|e| format!("invalid SNI: {e}"))?
        .to_owned();
    let connector = build_client_connector(identity, ip, port, alpn_http1)?;
    tokio::time::timeout(Duration::from_secs(10), connector.connect(name, tcp))
        .await
        .map_err(|_| format!("TLS handshake timed out with {ip}:{port}"))?
        .map_err(|e| format!("TLS handshake failed with {ip}:{port}: {e}"))
}

/// Server-start retransmits are coalesced by ACTIVE_RECEIVES. Every accepted
/// offer (including a peer retry) is a new local download attempt.
fn incoming_record(device_id: &str, offer: &DownloadFileInfo, dir: &Path) -> FileTransferRecord {
    let names = offer
        .files
        .iter()
        .filter(|f| !f.is_folder)
        .map(|f| f.name.clone())
        .collect();
    let mut record = FileTransferRecord::new(
        format!("in-{}", uuid::Uuid::new_v4()),
        device_id.to_owned(),
        "incoming",
        "receiving",
        names,
        offer.total_size.max(0) as u64,
        Some(dir.display().to_string()),
    );
    record.remote_task_id = Some(offer.task_id.clone());
    record
}

async fn receive_session(
    registry: &Arc<FileShareRegistry>,
    device_id: &str,
    identity: &OshareIdentity,
    ip: &str,
    port: u16,
) -> Result<(), String> {
    let stream = connect_tls(identity, ip, port, false).await?;
    let mut ws = tokio::time::timeout(
        HTTP_HEAD_TIMEOUT,
        WsStream::connect_client(stream, &format!("{ip}:{port}"), "/websocket"),
    )
    .await
    .map_err(|_| "WebSocket upgrade timed out".to_string())?
    .map_err(|e| format!("WebSocket connect failed: {e}"))?;
    info!("file_share: connected to phone WebSocket {}:{}", ip, port);

    let ver = Envelope::new(
        EnvelopeKind::Action,
        0,
        TaskName::VersionNegotiation,
        json!({"version": version::DEFAULT_DEVICE, "protocolVersion": version::LOCAL}),
    );
    ws.send_text(&ver.encode())
        .await
        .map_err(|e| format!("cannot send versionNegotiation: {e}"))?;

    while let Some(msg) = tokio::time::timeout(WS_IDLE_TIMEOUT, ws.recv())
        .await
        .map_err(|_| "WebSocket idle timeout waiting for phone".to_string())?
        .map_err(|e| format!("WebSocket read failed: {e}"))?
    {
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
            (EnvelopeKind::Action, TaskName::DownloadRequest | TaskName::SendRequest) => {
                let task_id = env.body["taskId"].as_str().unwrap_or_default().to_string();
                let ack = Envelope::new(
                    EnvelopeKind::Ack,
                    env.id,
                    env.task,
                    json!({"taskId": task_id}),
                );
                ws.send_text(&ack.encode())
                    .await
                    .map_err(|e| format!("cannot ack file offer: {e}"))?;

                let offer: DownloadFileInfo = if env.body["isMessageSend"] == "true" {
                    let mid = env.body["messageId"].as_str().unwrap_or_default();
                    let encoded_task = utf8_percent_encode(&task_id, NON_ALPHANUMERIC);
                    let encoded_mid = utf8_percent_encode(mid, NON_ALPHANUMERIC);
                    let path = format!("/bigmessage?taskId={encoded_task}&messageId={encoded_mid}");
                    let body = https_get_bytes(identity, ip, port, &path).await?;
                    serde_json::from_slice(&body)
                        .map_err(|e| format!("malformed /bigmessage offer: {e}"))?
                } else {
                    serde_json::from_value(env.body.clone())
                        .map_err(|e| format!("malformed offer body: {e}"))?
                };

                info!(
                    "file_share: incoming offer task={} from {:?}: {} file(s), {}B",
                    offer.task_id,
                    offer.sender_name,
                    offer.files.len(),
                    offer.total_size
                );

                let dir = registry.download_dir();
                tokio::fs::create_dir_all(&dir)
                    .await
                    .map_err(|e| format!("cannot create download dir {}: {e}", dir.display()))?;

                let mut record = incoming_record(device_id, &offer, &dir);
                registry.record_update(record.clone());

                let mut ok = true;
                let mut saved_names: Vec<String> = Vec::new();
                let mut received: u64 = 0;
                let mut last_error: Option<String> = None;
                let mut last_emit = Instant::now();

                for file in &offer.files {
                    if file.is_folder {
                        continue;
                    }
                    let encoded_task =
                        utf8_percent_encode(&offer.task_id, NON_ALPHANUMERIC).to_string();
                    let encoded_id =
                        utf8_percent_encode(&file.file_id, NON_ALPHANUMERIC).to_string();
                    let path = format!("/download?taskId={encoded_task}&fileId={encoded_id}");
                    let safe_id: String = offer
                        .task_id
                        .chars()
                        .filter(|c| c.is_ascii_alphanumeric())
                        .take(64)
                        .collect();
                    let part =
                        dir.join(format!(".{safe_id}-{}.part", uuid::Uuid::new_v4().simple()));

                    let outcome = async {
                        let (n, is_zip) =
                            https_get_to_file(identity, ip, port, &path, &part).await?;
                        if is_zip {
                            let part_clone = part.clone();
                            let dir_clone = dir.clone();
                            let saved = tokio::task::spawn_blocking(move || {
                                extract_zip(&part_clone, &dir_clone)
                            })
                            .await
                            .map_err(|e| format!("zip worker panicked: {e}"))??;
                            let _ = tokio::fs::remove_file(&part).await;
                            Ok::<Vec<(PathBuf, u64)>, String>(saved)
                        } else {
                            let target = safe_target_path(&dir, &file.name);
                            tokio::fs::rename(&part, &target).await.map_err(|e| {
                                format!("cannot finalize {}: {e}", target.display())
                            })?;
                            Ok(vec![(target, n)])
                        }
                    }
                    .await;
                    if outcome.is_err() {
                        let _ = tokio::fs::remove_file(&part).await;
                    }

                    match outcome {
                        Ok(saved) => {
                            for (saved_path, bytes) in saved {
                                info!("file_share: saved {} ({}B)", saved_path.display(), bytes);
                                received = received.saturating_add(bytes);
                                saved_names.push(
                                    saved_path
                                        .file_name()
                                        .map(|s| s.to_string_lossy().into_owned())
                                        .unwrap_or_default(),
                                );
                            }
                            if last_emit.elapsed() >= Duration::from_millis(200) {
                                last_emit = Instant::now();
                                record.transferred_bytes = received;
                                registry.record_update(record.clone());
                            }
                        }
                        Err(err) => {
                            let _ = tokio::fs::remove_file(&part).await;
                            ok = false;
                            warn!("file_share: download {} failed: {}", file.name, err);
                            last_error = Some(err);
                        }
                    }
                }

                record.transferred_bytes = received;
                if ok {
                    record.state = "done".to_string();
                    if !saved_names.is_empty() {
                        record.files = saved_names.clone();
                    }
                    notify_received(&saved_names, &dir.to_string_lossy());
                } else {
                    record.state = "failed".to_string();
                    record.error = last_error;
                }
                registry.record_update(record);

                let status = Envelope::new(
                    EnvelopeKind::Action,
                    0,
                    TaskName::Status,
                    json!({
                        "taskId": offer.task_id,
                        "type": if ok { Status::Success.code() } else { Status::Failure.code() }
                    }),
                );
                let _ = ws.send_text(&status.encode()).await;
            }
            _ => {}
        }
    }
    Ok(())
}

fn notify_received(files: &[String], dest_dir: &str) {
    if files.is_empty() {
        return;
    }
    let summary = "Files received from phone".to_string();
    let body = if files.len() == 1 {
        format!("Saved {} to {}", files[0], dest_dir)
    } else {
        format!("Saved {} files to {}", files.len(), dest_dir)
    };
    #[cfg(target_os = "linux")]
    {
        let _ = std::thread::Builder::new()
            .name("oplus-file-notify".into())
            .spawn(move || {
                let _ = notify_rust::Notification::new()
                    .appname("OPLUS Connect")
                    .summary(&summary)
                    .body(&body)
                    .show();
            });
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (summary, body);
    }
}

async fn https_request(
    identity: &OshareIdentity,
    ip: &str,
    port: u16,
    path: &str,
) -> Result<
    (
        u16,
        Vec<(String, String)>,
        BufReader<tokio_rustls::client::TlsStream<TcpStream>>,
    ),
    String,
> {
    let mut stream = connect_tls(identity, ip, port, true).await?;
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {ip}:{port}\r\nConnection: close\r\nAccept: */*\r\n\r\n"
    );
    tokio::time::timeout(HTTP_HEAD_TIMEOUT, stream.write_all(req.as_bytes()))
        .await
        .map_err(|_| "HTTPS request write timed out".to_string())?
        .map_err(|e| format!("HTTPS write failed: {e}"))?;
    let mut reader = BufReader::new(stream);
    let (status, headers) = tokio::time::timeout(HTTP_HEAD_TIMEOUT, async {
        let mut line = String::new();
        read_line_limited(&mut reader, &mut line).await?;
        let status: u16 = line
            .split_whitespace()
            .nth(1)
            .and_then(|c| c.parse().ok())
            .unwrap_or(0);
        let mut headers = Vec::new();
        loop {
            line.clear();
            let n = read_line_limited(&mut reader, &mut line).await?;
            if n == 0 || line == "\r\n" || line == "\n" {
                break;
            }
            if headers.len() >= MAX_RESPONSE_HEADERS {
                return Err("too many HTTP response headers".to_string());
            }
            if let Some((k, v)) = line.trim_end().split_once(':') {
                headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
            }
        }
        Ok::<(u16, Vec<(String, String)>), String>((status, headers))
    })
    .await
    .map_err(|_| "HTTPS response header timed out".to_string())??;
    if status != 200 {
        return Err(format!("HTTP {status} for {path}"));
    }
    Ok((status, headers, reader))
}

async fn read_line_limited<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    line: &mut String,
) -> Result<usize, String> {
    let n = tokio::time::timeout(
        HTTP_IO_TIMEOUT,
        (&mut *reader).take(MAX_HEADER_LINE as u64).read_line(line),
    )
    .await
    .map_err(|_| "HTTP read timed out".to_string())?
    .map_err(|e| format!("HTTP read error: {e}"))?;
    if n >= MAX_HEADER_LINE && !line.ends_with('\n') {
        return Err("HTTP response line too long".to_string());
    }
    Ok(n)
}

async fn copy_with_idle_timeout<
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
>(
    reader: &mut R,
    writer: &mut W,
) -> Result<u64, String> {
    let mut buf = vec![0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = tokio::time::timeout(HTTP_IO_TIMEOUT, reader.read(&mut buf))
            .await
            .map_err(|_| "HTTP body read timed out".to_string())?
            .map_err(|e| format!("body copy failed: {e}"))?;
        if n == 0 {
            break;
        }
        writer
            .write_all(&buf[..n])
            .await
            .map_err(|e| format!("body write failed: {e}"))?;
        total += n as u64;
    }
    Ok(total)
}

async fn copy_body<R: tokio::io::AsyncBufRead + Unpin, W: tokio::io::AsyncWrite + Unpin>(
    reader: &mut R,
    headers: &[(String, String)],
    writer: &mut W,
    max: Option<u64>,
) -> Result<u64, String> {
    let max = max.unwrap_or(u64::MAX);
    let header_val = |key: &str| {
        headers
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    };
    let mut total = 0u64;
    if header_val("transfer-encoding").is_some_and(|v| v.to_ascii_lowercase().contains("chunked")) {
        let mut line = String::new();
        loop {
            line.clear();
            read_line_limited(reader, &mut line).await?;
            let chunk_hex = line.trim().split(';').next().unwrap_or("0");
            let n = usize::from_str_radix(chunk_hex, 16)
                .map_err(|e| format!("invalid chunk size {chunk_hex:?}: {e}"))?;
            if n == 0 {
                break;
            }
            if n > MAX_CHUNK {
                return Err(format!("chunk size {n} exceeds limit"));
            }
            if total.saturating_add(n as u64) > max {
                return Err(format!("response exceeds {max} byte limit"));
            }
            let mut limited = (&mut *reader).take(n as u64);
            let copied = copy_with_idle_timeout(&mut limited, writer).await?;
            if copied != n as u64 {
                return Err("chunk body read failed: unexpected EOF".to_string());
            }
            total += copied;
            let mut crlf = [0u8; 2];
            tokio::time::timeout(HTTP_IO_TIMEOUT, reader.read_exact(&mut crlf))
                .await
                .map_err(|_| "chunk CRLF read timed out".to_string())?
                .map_err(|e| format!("chunk CRLF read failed: {e}"))?;
        }
    } else if let Some(len) = header_val("content-length").and_then(|v| v.parse::<u64>().ok()) {
        if len > max {
            return Err(format!("response of {len} bytes exceeds {max} byte limit"));
        }
        let mut limited = reader.take(len);
        total = copy_with_idle_timeout(&mut limited, writer).await?;
        if total != len {
            return Err(format!("short HTTP body: {total}/{len}"));
        }
    } else {
        let mut limited = reader.take(max.saturating_add(1));
        total = copy_with_idle_timeout(&mut limited, writer).await?;
        if total > max {
            return Err(format!("response exceeds {max} byte limit"));
        }
    }
    writer
        .flush()
        .await
        .map_err(|e| format!("flush failed: {e}"))?;
    Ok(total)
}

async fn https_get_bytes(
    identity: &OshareIdentity,
    ip: &str,
    port: u16,
    path: &str,
) -> Result<Vec<u8>, String> {
    let (_, headers, mut reader) = https_request(identity, ip, port, path).await?;
    let mut out = Vec::new();
    copy_body(&mut reader, &headers, &mut out, Some(MAX_IN_MEMORY)).await?;
    Ok(out)
}

async fn https_get_to_file(
    identity: &OshareIdentity,
    ip: &str,
    port: u16,
    path: &str,
    target: &Path,
) -> Result<(u64, bool), String> {
    let (_, headers, mut reader) = https_request(identity, ip, port, path).await?;
    let is_zip = headers
        .iter()
        .any(|(k, v)| k == "content-type" && v.to_ascii_lowercase().contains("zip"));
    let _ = tokio::fs::remove_file(target).await;
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(target)
        .await
        .map_err(|e| format!("cannot create {}: {e}", target.display()))?;
    let n = copy_body(
        &mut reader,
        &headers,
        &mut file,
        Some(MAX_DOWNLOAD_FILE_BYTES),
    )
    .await?;
    Ok((n, is_zip))
}

/// Extracts OPPO Share's custom download ZIP archive (whose local header extra
/// field carries `{"fileId":...}` JSON, rejected by strict zip libraries).
pub fn extract_zip(zip_path: &Path, dir: &Path) -> Result<Vec<(PathBuf, u64)>, String> {
    use std::io::{Read, Seek, SeekFrom, Write};

    let mut file = std::fs::File::open(zip_path).map_err(|e| format!("cannot open zip: {e}"))?;
    let mut saved = Vec::new();
    let mut entries = 0usize;
    let mut total_extracted = 0u64;

    loop {
        let mut header = [0u8; 30];
        if file.read_exact(&mut header).is_err() || &header[..4] != b"PK\x03\x04" {
            break;
        }
        entries += 1;
        if entries > MAX_ZIP_ENTRIES {
            return Err(format!("zip exceeds {MAX_ZIP_ENTRIES} entries"));
        }
        let u16le = |o: usize| u16::from_le_bytes([header[o], header[o + 1]]) as u64;
        let u32le = |o: usize| {
            u32::from_le_bytes([header[o], header[o + 1], header[o + 2], header[o + 3]]) as u64
        };
        let (flags, method, csize, usize_, name_len, extra_len) = (
            u16le(6),
            u16le(8),
            u32le(18),
            u32le(22),
            u16le(26),
            u16le(28),
        );
        if flags & 8 != 0 {
            return Err("zip data descriptors are not supported".to_string());
        }
        if usize_ > MAX_ZIP_TOTAL_BYTES
            || total_extracted.saturating_add(usize_) > MAX_ZIP_TOTAL_BYTES
        {
            return Err(format!(
                "zip uncompressed size exceeds {MAX_ZIP_TOTAL_BYTES} byte limit"
            ));
        }
        let mut raw_name = vec![0u8; name_len as usize];
        file.read_exact(&mut raw_name)
            .map_err(|e| format!("zip entry name read failed: {e}"))?;
        file.seek(SeekFrom::Current(extra_len as i64))
            .map_err(|e| format!("zip extra seek failed: {e}"))?;
        let name = String::from_utf8_lossy(&raw_name).into_owned();
        let data_start = file
            .stream_position()
            .map_err(|e| format!("zip position error: {e}"))?;
        if name.ends_with('/') {
            file.seek(SeekFrom::Start(data_start + csize))
                .map_err(|e| format!("zip directory skip failed: {e}"))?;
            continue;
        }
        let target = safe_target_path(dir, &name);
        let mut out = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .map_err(|e| format!("cannot create {}: {e}", target.display()))?;
        let limited = (&mut file).take(csize);
        let max_entry_bytes = usize_.min(MAX_ZIP_TOTAL_BYTES.saturating_sub(total_extracted));
        let copy_result = match method {
            0 => {
                let mut reader = limited.take(max_entry_bytes.saturating_add(1));
                std::io::copy(&mut reader, &mut out)
                    .map_err(|e| format!("zip stored copy failed: {e}"))
            }
            8 => {
                let mut decoder = flate2::read::DeflateDecoder::new(limited)
                    .take(max_entry_bytes.saturating_add(1));
                std::io::copy(&mut decoder, &mut out)
                    .map_err(|e| format!("zip deflate failed: {e}"))
            }
            other => Err(format!("unsupported zip compression method {other}")),
        };
        let written = match copy_result {
            Ok(n) => n,
            Err(error) => {
                drop(out);
                let _ = std::fs::remove_file(&target);
                return Err(error);
            }
        };
        if let Err(error) = out.flush() {
            drop(out);
            let _ = std::fs::remove_file(&target);
            return Err(format!("zip output flush failed: {error}"));
        }
        if written != usize_ || total_extracted.saturating_add(written) > MAX_ZIP_TOTAL_BYTES {
            drop(out);
            let _ = std::fs::remove_file(&target);
            return Err(format!(
                "{name}: wrote {written} of {usize_} declared bytes"
            ));
        }
        total_extracted += written;
        file.seek(SeekFrom::Start(data_start + csize))
            .map_err(|e| format!("zip next-entry seek failed: {e}"))?;
        saved.push((target, written));
    }

    if saved.is_empty() {
        return Err("no files found in zip archive".to_string());
    }
    Ok(saved)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_remote_ids_are_independent_attempts_across_devices_and_retries() {
        let offer = DownloadFileInfo {
            task_id: "123".into(),
            ..Default::default()
        };
        let registry = FileShareRegistry::new();
        for id in ["phone", "tablet", "phone"] {
            let mut record = incoming_record(id, &offer, Path::new("/downloads"));
            registry.record_update(record.clone());
            record.state = "done".into();
            registry.record_update(record);
        }
        let records = registry.list_transfers();
        assert_eq!(
            records
                .iter()
                .map(|r| r.id.as_str())
                .collect::<HashSet<_>>()
                .len(),
            3
        );
        assert_eq!(
            records
                .iter()
                .map(|r| r.device_id.as_str())
                .collect::<Vec<_>>(),
            ["phone", "tablet", "phone"]
        );
        assert!(records.iter().all(|r| r.revision == 2
            && r.remote_task_id.as_deref() == Some("123")
            && r.state == "done"));
    }

    #[test]
    fn sanitizes_traversal_and_bidi_filenames() {
        let dir = tempfile::tempdir().unwrap();
        let p1 = safe_target_path(dir.path(), "../../etc/passwd");
        assert!(p1.starts_with(dir.path()));
        assert_eq!(p1.file_name().unwrap(), "passwd");

        let p2 = safe_target_path(dir.path(), "invoice\u{202e}fdp.exe");
        assert_eq!(p2.file_name().unwrap(), "invoicefdp.exe");

        let p3 = safe_target_path(dir.path(), "   ");
        assert_eq!(p3.file_name().unwrap(), "received-file");

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/nonexistent/target", dir.path().join("broken.txt"))
                .unwrap();
            let p4 = safe_target_path(dir.path(), "broken.txt");
            assert_eq!(p4.file_name().unwrap(), "broken (1).txt");
        }
    }

    #[test]
    fn extracts_phone_style_zip_with_json_extra_field() {
        let extra = br#"{"fileId":"1"}"#;
        let mut z = b"PK\x03\x04\x0a\x00\x00\x08\x00\x00\x00\x00\x00\x00".to_vec();
        z.extend_from_slice(&0u32.to_le_bytes());
        z.extend_from_slice(&2u32.to_le_bytes());
        z.extend_from_slice(&2u32.to_le_bytes());
        z.extend_from_slice(&5u16.to_le_bytes());
        z.extend_from_slice(&(extra.len() as u16).to_le_bytes());
        z.extend_from_slice(b"a.txt");
        z.extend_from_slice(extra);
        z.extend_from_slice(b"hi");
        z.extend_from_slice(b"PK\x01\x02");

        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("offer.zip");
        std::fs::write(&zip_path, &z).unwrap();
        let saved = extract_zip(&zip_path, dir.path()).unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(std::fs::read(&saved[0].0).unwrap(), b"hi");
    }

    #[tokio::test]
    async fn chunked_body_decodes_and_enforces_limits() {
        let raw = b"5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
        let mut reader = BufReader::new(&raw[..]);
        let mut out = Vec::new();
        let n = copy_body(
            &mut reader,
            &[("transfer-encoding".into(), "chunked".into())],
            &mut out,
            None,
        )
        .await
        .unwrap();
        assert_eq!((n, out.as_slice()), (11, b"hello world".as_slice()));

        let mut reader = BufReader::new(&raw[..]);
        assert!(
            copy_body(
                &mut reader,
                &[("transfer-encoding".into(), "chunked".into())],
                &mut Vec::new(),
                Some(8)
            )
            .await
            .is_err()
        );
    }
}
