use crate::ipc::protocol::{ApiResponse, ConnectionDecisionReq};
use crate::ipc::runtime::{BoundSocket, RuntimeDir};
use crate::kms::input::InputEvent;
use crate::state::AppState;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::task::JoinSet;
use tokio::time::{Duration, timeout};
use tracing::{debug, trace, warn};

#[derive(serde::Deserialize)]
struct FileSendReq {
    filepath: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct FilePathsSendReq {
    device_id: String,
    paths: Option<Vec<std::path::PathBuf>>,
    staged_images: Option<Vec<std::path::PathBuf>>,
    // Older clients send false for ordinary files. Never accept a request to
    // delete client-supplied paths, including from the old clipboard sender.
    #[serde(default)]
    cleanup_after_send: bool,
}

impl FilePathsSendReq {
    fn into_batch(self) -> Option<(String, Vec<std::path::PathBuf>, bool)> {
        if self.device_id.trim().is_empty() || self.cleanup_after_send {
            return None;
        }
        let (paths, staged) = match (self.paths, self.staged_images) {
            (Some(paths), None) => (paths, false),
            (None, Some(images)) => (images, true),
            _ => return None,
        };
        if paths.is_empty() || paths.len() > crate::file_share::send::MAX_SEND_PATHS {
            return None;
        }
        Some((self.device_id, paths, staged))
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct FileCancelReq {
    task_id: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct NotificationBlocklistReq {
    packages: Vec<String>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct NotificationDeleteReq {
    key: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DownloadDirReq {
    download_dir: Option<String>,
}

#[derive(serde::Deserialize)]
struct KmsStartReq {
    device_id: String,
    width: u32,
    height: u32,
    direction: u8,
}
#[derive(serde::Deserialize)]
struct KmsInputReq {
    device_id: String,
    connection_id: u64,
    event: InputEvent,
}

#[derive(serde::Deserialize)]
struct KmsReleaseReq {
    device_id: String,
    connection_id: u64,
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct KmsReceiveReq {
    device_id: String,
    connection_id: u64,
}

#[derive(serde::Deserialize)]
struct KmsDeviceReq {
    device_id: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CastDeviceReq {
    device_id: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CastStartReq {
    device_id: String,
    #[serde(default = "default_cast_audio_enabled")]
    audio_enabled: bool,
}

fn default_cast_audio_enabled() -> bool {
    true
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CastSendReq {
    device_id: String,
    connection_id: u64,
    payload: serde_json::Value,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CastReceiveReq {
    device_id: String,
    connection_id: u64,
    #[serde(default)]
    max: Option<usize>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CastConfigureReq {
    device_id: String,
    connection_id: u64,
    width: u32,
    fps: u32,
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ExpandCastDeviceReq {
    device_id: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ExpandCastStartReq {
    device_id: String,
    #[serde(default = "default_expand_cast_mode")]
    mode: u8,
}

fn default_expand_cast_mode() -> u8 {
    1
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ExpandCastSendReq {
    device_id: String,
    connection_id: u64,
    payload: serde_json::Value,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ExpandCastReceiveReq {
    device_id: String,
    connection_id: u64,
    #[serde(default)]
    max: Option<usize>,
}

#[derive(serde::Deserialize)]
struct DisconnectReq {
    device_id: String,
}

pub struct UdsHttpServer {
    state: AppState,
    socket: BoundSocket,
    cleanup_root: Option<std::path::PathBuf>,
}

impl UdsHttpServer {
    pub fn bind(state: AppState, directory: &Arc<RuntimeDir>, name: &str) -> std::io::Result<Self> {
        Ok(Self {
            state,
            socket: directory.bind(name)?,
            cleanup_root: (name == "dsprc-ipc").then(|| directory.path().to_owned()),
        })
    }

    pub async fn run(self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let mut clients = JoinSet::new();
        let mut sweep = tokio::time::interval(Duration::from_secs(3600));
        sweep.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = sweep.tick(), if self.cleanup_root.is_some() => {
                    let root = self.cleanup_root.clone().unwrap();
                    clients.spawn_blocking(move || {
                        crate::file_share::send::reap_clipboard_stages(&root, std::time::SystemTime::now());
                    });
                }
                accepted = self.socket.listener.accept() => {
                    let (stream, _) = accepted?;
                    while let Some(result) = clients.try_join_next() {
                        if let Err(error) = result {
                            warn!("HTTP client task failed: {}", error);
                        }
                    }
                    if let Err(error) = crate::ipc::runtime::verify_peer(&stream) {
                        warn!("Rejected IPC client: {}", error);
                        continue;
                    }
                    if clients.len() >= MAX_CLIENTS {
                        warn!(
                            "Rejected IPC client: {} connections already open",
                            clients.len()
                        );
                        continue;
                    }
                    let state = self.state.clone();
                    let order=state.file_share.request_order();
                    clients.spawn(async move {
                        if let Err(error) = handle_client(stream, state,order).await {
                            warn!("Client connection error: {}", error);
                        }
                    });
                }
                Some(result) = clients.join_next(), if !clients.is_empty() => {
                    if let Err(error) = result {
                        warn!("HTTP client task failed: {}", error);
                    }
                }
            }
        }
    }
}

const MAX_CLIENTS: usize = 64;

const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_BODY_BYTES: usize = 1024 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug)]
struct RequestError {
    status: u16,
    message: &'static str,
}

impl RequestError {
    fn bad_request(message: &'static str) -> Self {
        Self {
            status: 400,
            message,
        }
    }
}

struct HttpRequest {
    text: String,
    body_offset: usize,
}

fn is_token(value: &[u8]) -> bool {
    !value.is_empty()
        && value
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(byte))
}

fn parse_headers(header: &[u8]) -> Result<usize, RequestError> {
    let header = std::str::from_utf8(header)
        .map_err(|_| RequestError::bad_request("Headers must be valid UTF-8"))?;
    let mut lines = header.split("\r\n");
    let mut request_line = lines.next().unwrap_or_default().split(' ');
    let method = request_line.next().unwrap_or_default();
    let target = request_line.next().unwrap_or_default();
    let version = request_line.next().unwrap_or_default();
    if !is_token(method.as_bytes())
        || !target.starts_with('/')
        || target.bytes().any(|byte| byte.is_ascii_control())
        || !matches!(version, "HTTP/1.1" | "HTTP/1.0")
        || request_line.next().is_some()
    {
        return Err(RequestError::bad_request("Malformed HTTP request line"));
    }
    let mut content_length = None;
    let mut transfer_encoding = false;
    for line in lines {
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| RequestError::bad_request("Malformed HTTP header"))?;
        if !is_token(name.as_bytes())
            || value
                .bytes()
                .any(|byte| byte.is_ascii_control() && byte != b'\t')
        {
            return Err(RequestError::bad_request("Malformed HTTP header"));
        }
        let value = value.trim_matches([' ', '\t']);
        if name.eq_ignore_ascii_case("content-length") {
            if content_length.is_some()
                || value.is_empty()
                || !value.bytes().all(|byte| byte.is_ascii_digit())
            {
                return Err(RequestError::bad_request(
                    "Invalid or duplicate Content-Length",
                ));
            }
            content_length = Some(
                value
                    .parse::<usize>()
                    .map_err(|_| RequestError::bad_request("Invalid Content-Length"))?,
            );
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            if transfer_encoding
                || !value
                    .split(',')
                    .all(|coding| is_token(coding.trim().as_bytes()))
            {
                return Err(RequestError::bad_request("Invalid Transfer-Encoding"));
            }
            transfer_encoding = true;
        }
    }
    if transfer_encoding {
        if content_length.is_some() {
            return Err(RequestError::bad_request(
                "Transfer-Encoding and Content-Length cannot be combined",
            ));
        }
        return Err(RequestError {
            status: 501,
            message: "Transfer-Encoding is not supported",
        });
    }
    let length = content_length.unwrap_or(0);
    if length > MAX_BODY_BYTES {
        return Err(RequestError {
            status: 413,
            message: "Request body is too large",
        });
    }
    Ok(length)
}

async fn read_request(stream: &mut UnixStream) -> Result<Option<HttpRequest>, RequestError> {
    let mut bytes = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    let body_offset = loop {
        if let Some(index) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
            break index + 4;
        }
        if bytes.len() == MAX_HEADER_BYTES {
            return Err(RequestError {
                status: 431,
                message: "Request headers are too large",
            });
        }
        let limit = chunk.len().min(MAX_HEADER_BYTES - bytes.len());
        let count = stream
            .read(&mut chunk[..limit])
            .await
            .map_err(|_| RequestError::bad_request("Failed to read HTTP headers"))?;
        if count == 0 {
            return if bytes.is_empty() {
                Ok(None)
            } else {
                Err(RequestError::bad_request("Incomplete HTTP headers"))
            };
        }
        bytes.extend_from_slice(&chunk[..count]);
    };
    let length = parse_headers(&bytes[..body_offset - 4])?;
    let total = body_offset + length;
    bytes.truncate(total);
    if bytes.len() < total {
        let received = bytes.len();
        bytes.resize(total, 0);
        stream
            .read_exact(&mut bytes[received..])
            .await
            .map_err(|_| RequestError::bad_request("Incomplete HTTP body"))?;
    }
    let text = String::from_utf8(bytes)
        .map_err(|_| RequestError::bad_request("Request body must be valid UTF-8"))?;
    Ok(Some(HttpRequest { text, body_offset }))
}

async fn read_request_with_timeout(
    stream: &mut UnixStream,
    deadline: Duration,
) -> Result<Option<HttpRequest>, RequestError> {
    timeout(deadline, read_request(stream))
        .await
        .unwrap_or(Err(RequestError {
            status: 408,
            message: "Request deadline exceeded",
        }))
}

async fn write_response(
    stream: &mut UnixStream,
    status: u16,
    body: &str,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        408 => "Request Timeout",
        409 => "Conflict",
        413 => "Payload Too Large",
        431 => "Request Header Fields Too Large",
        501 => "Not Implemented",
        _ => "Internal Server Error",
    };
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nAccess-Control-Allow-Origin: *\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    timeout(REQUEST_TIMEOUT, stream.write_all(response.as_bytes())).await??;
    Ok(())
}

async fn handle_client(
    mut stream: UnixStream,
    state: AppState,
    order: u64,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let request = match read_request_with_timeout(&mut stream, REQUEST_TIMEOUT).await {
        Ok(Some(request)) => request,
        Ok(None) => return Ok(()),
        Err(error) => {
            let body =
                serde_json::to_string(&ApiResponse::error(i32::from(error.status), error.message))?;
            return write_response(&mut stream, error.status, &body).await;
        }
    };
    let mut parts = request.text.split("\r\n").next().unwrap().split(' ');
    let method = parts.next().unwrap();
    let path_and_query = parts.next().unwrap();
    let path = path_and_query.split('?').next().unwrap_or("/");
    let body = &request.text[request.body_offset..];

    trace!("UDS Request: {} {}", method, path);

    let (status_code, json_response) = match (method, path) {
        ("GET", "/get_remote_device") | ("POST", "/get_remote_device") => {
            let active = state.get_active_device().await;
            if let Some(dev) = active {
                // The official renderer expects `{status:0, data:"<json string>"}` where the
                // inner payload carries lan_ip / local_ip as "ip:port" strings.
                let lan_ip = dev.ip_address.clone().unwrap_or_default();
                let local_ip =
                    crate::net_utils::local_ip_for(dev.ip_address.as_deref()).unwrap_or_default();
                let payload = serde_json::json!({
                    "device_id": dev.device_id,
                    "usb_serial": dev.device_id,
                    "device_name": dev.device_name,
                    "device_model": dev.device_model,
                    "phone_model": dev.device_model,
                    "brand": dev.brand,
                    "device_type": dev.device_type,
                    "os_version": dev.os_version,
                    "battery_level": dev.battery,
                    "battery_charging": dev.is_charging,
                    "connect_type": dev.connect_type,
                    "lan_ip": if lan_ip.is_empty() { String::new() } else { format!("{}:10150", lan_ip) },
                    "local_ip": if local_ip.is_empty() { String::new() } else { format!("{}:0", local_ip) },
                    "device_address": lan_ip,
                    "support_link_change": true,
                });
                let envelope = serde_json::json!({
                    "status": 0,
                    "code": 0,
                    "msg": "success",
                    "data": payload.to_string(),
                });
                (200, envelope.to_string())
            } else {
                let envelope = serde_json::json!({
                    "status": -1,
                    "code": -1,
                    "msg": "No device connected",
                    "data": serde_json::Value::Null,
                });
                (200, envelope.to_string())
            }
        }
        ("GET", "/get_qr_info") | ("POST", "/get_qr_info") => {
            // The renderer builds the pairing QR locally from this payload:
            //   https://pc-assistant-cn.allawnfs.com/h5/index.html?param=<this json>
            // The H5 page only rewrites it into
            //   heycast://synergy/start?param=<same json>
            // and the phone parses that `param` (verified on a ColorOS 17
            // tablet, `[PcUtil] arg2:...`):
            //   * `ConnectionData { lanConnect: LanConnect { .. } }` is what the
            //     pad's QR handler actually deserializes, and
            //   * the flat `addr/ssid/dvd/d_type/name/model/ver/acc` block is the
            //     `QrInfo` the Mac daemon serializes for the same QR.
            // Both are emitted so either consumer accepts the code.
            let dev = state.get_active_device().await;
            let peer_ip = dev.as_ref().and_then(|d| d.ip_address.clone());
            let lan_ip = crate::net_utils::local_ip_for(peer_ip.as_deref()).unwrap_or_default();
            let ssid = crate::net_utils::current_ssid().unwrap_or_default();
            let pc_name = crate::net_utils::hostname();
            let pdid = crate::net_utils::pdid();
            let acc = std::env::var("OPLUS_AD").unwrap_or_else(|_| "456564".to_string());
            const QR_VERSION: i64 = 3;

            let lan_connect = serde_json::json!({
                "address": lan_ip,
                "altAddr": "",
                "deviceId": pdid,
                "deviceType": "6",
                "name": pc_name,
                "modelId": "1",
                "version": QR_VERSION.to_string(),
                "accountHash": acc,
                "ssid": ssid,
                "bm": "",
                "cp": "",
                "pm": "",
                "remoteDvd": "",
            });
            let payload = serde_json::json!({
                "addr": lan_ip,
                "ssid": ssid,
                "dvd": pdid,
                "d_type": 6,
                "name": pc_name,
                "model": "1",
                "ver": QR_VERSION,
                "acc": acc,
                "lanConnect": lan_connect,
            });
            let envelope = serde_json::json!({
                "status": 0,
                "code": 0,
                "msg": "success",
                "data": payload.to_string(),
            });
            debug!("get_qr_info -> {}", payload);
            (200, envelope.to_string())
        }
        ("GET", "/accept_connection") | ("POST", "/accept_connection") => {
            match parse_connection_decision(path_and_query, body).and_then(|req| {
                decision_peer_ip(req.device_address).map(|ip| (ip, req.connection_id))
            }) {
                Ok((peer_ip, connection_id)) => {
                    let accepted = crate::probe::accept_peer(&peer_ip, &connection_id).await;
                    if accepted {
                        (200, serde_json::to_string(&ApiResponse::ok()).unwrap())
                    } else {
                        let response = ApiResponse::error(
                            409,
                            "No pending approval for this device and connection ID",
                        );
                        (409, serde_json::to_string(&response).unwrap())
                    }
                }
                Err(message) => {
                    let response = ApiResponse::error(400, message);
                    (400, serde_json::to_string(&response).unwrap())
                }
            }
        }
        ("GET", "/reject_connection") | ("POST", "/reject_connection") => {
            match parse_connection_decision(path_and_query, body).and_then(|req| {
                decision_peer_ip(req.device_address).map(|ip| (ip, req.connection_id))
            }) {
                Ok((peer_ip, connection_id)) => {
                    let rejected = crate::probe::reject_peer(&peer_ip, &connection_id).await;
                    if rejected {
                        let response = ApiResponse::ok();
                        (200, serde_json::to_string(&response).unwrap())
                    } else {
                        let response = ApiResponse::error(
                            409,
                            "No pending approval for this device and connection ID",
                        );
                        (409, serde_json::to_string(&response).unwrap())
                    }
                }
                Err(message) => {
                    let response = ApiResponse::error(400, message);
                    (400, serde_json::to_string(&response).unwrap())
                }
            }
        }
        ("GET", "/send_file") => match parse_file_send_request(path_and_query) {
            Ok(request) => {
                if state.get_active_device().await.is_none() {
                    let response =
                        ApiResponse::error(409, "No active ADB device for file transfer");
                    (409, serde_json::to_string(&response).unwrap())
                } else {
                    let manager = crate::file_share::FileShareManager::new(state.clone());
                    match manager.send_file_to_device(&request.filepath, None).await {
                        Ok(destination) => {
                            let response = ApiResponse::success(serde_json::json!({
                                "destination": destination,
                            }));
                            (200, serde_json::to_string(&response).unwrap())
                        }
                        Err(error) => {
                            let response = ApiResponse::error(500, error.to_string());
                            (500, serde_json::to_string(&response).unwrap())
                        }
                    }
                }
            }
            Err(message) => {
                let response = ApiResponse::error(400, message);
                (400, serde_json::to_string(&response).unwrap())
            }
        },
        ("POST", "/file/send") => {
            let Some((device_id, paths, staged)) = serde_json::from_str::<FilePathsSendReq>(body)
                .ok()
                .and_then(FilePathsSendReq::into_batch)
            else {
                let response = ApiResponse::error(400, "Malformed file send request");
                return write_response(&mut stream, 400, &serde_json::to_string(&response)?).await;
            };
            match state
                .file_share
                .send_paths(Some(&device_id), &paths, staged)
                .await
            {
                Ok(task_id) => (
                    200,
                    serde_json::to_string(&ApiResponse::success(serde_json::json!({
                        "task_id": task_id,
                    })))
                    .unwrap(),
                ),
                Err(message) => (
                    409,
                    serde_json::to_string(&ApiResponse::error(409, message)).unwrap(),
                ),
            }
        }
        ("POST", "/file/cancel") => {
            let request = match serde_json::from_str::<FileCancelReq>(body) {
                Ok(req) if !req.task_id.trim().is_empty() => req,
                _ => {
                    let response = ApiResponse::error(400, "Malformed file cancel request");
                    return write_response(&mut stream, 400, &serde_json::to_string(&response)?)
                        .await;
                }
            };
            match state.file_share.cancel_transfer(request.task_id.trim()) {
                Ok(()) => (200, serde_json::to_string(&ApiResponse::ok()).unwrap()),
                Err(message) => (
                    409,
                    serde_json::to_string(&ApiResponse::error(409, message)).unwrap(),
                ),
            }
        }
        ("POST", "/file/download_dir") => {
            let request = match serde_json::from_str::<DownloadDirReq>(body) {
                Ok(req) => req,
                Err(_) => {
                    let response = ApiResponse::error(400, "Malformed download directory request");
                    return write_response(&mut stream, 400, &serde_json::to_string(&response)?)
                        .await;
                }
            };
            let requested = request.download_dir.map(std::path::PathBuf::from);
            match state.file_share.apply_download_dir(order, requested) {
                Ok(None) => (
                    409,
                    serde_json::to_string(&ApiResponse::error(
                        409,
                        "Download folder update superseded",
                    ))
                    .unwrap(),
                ),
                Ok(Some(resolved)) => (
                    200,
                    serde_json::to_string(&ApiResponse::success(serde_json::json!({
                        "download_dir": resolved.display().to_string(),
                    })))
                    .unwrap(),
                ),
                Err(message) => (
                    400,
                    serde_json::to_string(&ApiResponse::error(400, message)).unwrap(),
                ),
            }
        }
        ("GET", "/file/transfers") => {
            let payload = serde_json::json!({
                "ready": state.file_share.is_ready(None),
                "ready_device_ids": state.file_share.ready_device_ids(),
                "download_dir": state.file_share.download_dir().display().to_string(),
                "transfers": state.file_share.list_transfers(),
            });
            (
                200,
                serde_json::to_string(&ApiResponse::success(payload)).unwrap(),
            )
        }
        ("POST", "/cast/start") => {
            let request = match serde_json::from_str::<CastStartReq>(body) {
                Ok(request) if !request.device_id.trim().is_empty() => request,
                _ => {
                    let response = ApiResponse::error(400, "Malformed cast start request");
                    return write_response(&mut stream, 400, &serde_json::to_string(&response)?)
                        .await;
                }
            };
            match state
                .cast
                .start(&request.device_id, request.audio_enabled)
                .await
                .map(|info| serde_json::to_value(info).unwrap())
            {
                Ok(info) => (
                    200,
                    serde_json::to_string(&ApiResponse::success(info)).unwrap(),
                ),
                Err(message) => (
                    409,
                    serde_json::to_string(&ApiResponse::error(409, message)).unwrap(),
                ),
            }
        }
        ("POST", "/cast/status" | "/cast/stop") => {
            let request = match serde_json::from_str::<CastDeviceReq>(body) {
                Ok(request) if !request.device_id.trim().is_empty() => request,
                _ => {
                    let response = ApiResponse::error(400, "Malformed cast device request");
                    return write_response(&mut stream, 400, &serde_json::to_string(&response)?)
                        .await;
                }
            };
            let result = match path {
                "/cast/status" => state
                    .cast
                    .status(&request.device_id)
                    .await
                    .map(|info| serde_json::to_value(info).unwrap()),
                _ => state
                    .cast
                    .stop(&request.device_id)
                    .await
                    .map(|()| serde_json::Value::Null),
            };
            match result {
                Ok(info) => (
                    200,
                    serde_json::to_string(&ApiResponse::success(info)).unwrap(),
                ),
                Err(message) => (
                    409,
                    serde_json::to_string(&ApiResponse::error(409, message)).unwrap(),
                ),
            }
        }
        // Private same-user UDS signaling boundary: never exposed on a TCP HTTP listener.
        ("POST", "/cast/send") => {
            let request = match serde_json::from_str::<CastSendReq>(body) {
                Ok(request)
                    if !request.device_id.trim().is_empty() && request.connection_id != 0 =>
                {
                    request
                }
                _ => {
                    let response = ApiResponse::error(400, "Malformed cast signaling request");
                    return write_response(&mut stream, 400, &serde_json::to_string(&response)?)
                        .await;
                }
            };
            match state
                .cast
                .send(&request.device_id, request.connection_id, request.payload)
                .await
            {
                Ok(()) => (200, serde_json::to_string(&ApiResponse::ok()).unwrap()),
                Err(message) => (
                    409,
                    serde_json::to_string(&ApiResponse::error(409, message)).unwrap(),
                ),
            }
        }
        ("POST", "/cast/configure") => {
            let request = match serde_json::from_str::<CastConfigureReq>(body) {
                Ok(request)
                    if !request.device_id.trim().is_empty()
                        && request.connection_id != 0
                        && (1..=4096).contains(&request.width)
                        && (1..=60).contains(&request.fps) =>
                {
                    request
                }
                _ => {
                    let response = ApiResponse::error(400, "Malformed cast video configuration");
                    return write_response(&mut stream, 400, &serde_json::to_string(&response)?)
                        .await;
                }
            };
            match state
                .cast
                .configure_video(
                    &request.device_id,
                    request.connection_id,
                    request.width,
                    request.fps,
                )
                .await
            {
                Ok(()) => (200, serde_json::to_string(&ApiResponse::ok()).unwrap()),
                Err(message) => (
                    409,
                    serde_json::to_string(&ApiResponse::error(409, message)).unwrap(),
                ),
            }
        }
        ("POST", "/cast/receive") => {
            let request = match serde_json::from_str::<CastReceiveReq>(body) {
                Ok(request)
                    if !request.device_id.trim().is_empty() && request.connection_id != 0 =>
                {
                    request
                }
                _ => {
                    let response = ApiResponse::error(400, "Malformed cast receive request");
                    return write_response(&mut stream, 400, &serde_json::to_string(&response)?)
                        .await;
                }
            };
            let max = request.max.unwrap_or(1).clamp(1, 32);
            match state
                .cast
                .receive(&request.device_id, request.connection_id, max)
                .await
            {
                Ok(payloads) => {
                    let first = payloads.first().cloned();
                    let payloads: Vec<serde_json::Value> = payloads
                        .into_iter()
                        .map(|value| serde_json::json!(value))
                        .collect();
                    (200, serde_json::to_string(&ApiResponse::success(serde_json::json!({
                        "device_id":request.device_id.trim().to_ascii_uppercase(),
                        "connection_id":request.connection_id,"payload":first,"payloads":payloads
                    }))).unwrap())
                }
                Err(message) => (
                    409,
                    serde_json::to_string(&ApiResponse::error(409, message)).unwrap(),
                ),
            }
        }
        ("POST", "/expand_cast/start" | "/expand_cast/status" | "/expand_cast/stop") => {
            let (device_id, mode) = if path == "/expand_cast/start" {
                match serde_json::from_str::<ExpandCastStartReq>(body) {
                    Ok(request)
                        if !request.device_id.trim().is_empty()
                            && matches!(request.mode, 1 | 2) =>
                    {
                        (request.device_id, request.mode)
                    }
                    _ => {
                        let response =
                            ApiResponse::error(400, "Malformed expand_cast start request");
                        return write_response(
                            &mut stream,
                            400,
                            &serde_json::to_string(&response)?,
                        )
                        .await;
                    }
                }
            } else {
                match serde_json::from_str::<ExpandCastDeviceReq>(body) {
                    Ok(request) if !request.device_id.trim().is_empty() => (request.device_id, 1),
                    _ => {
                        let response =
                            ApiResponse::error(400, "Malformed expand_cast device request");
                        return write_response(
                            &mut stream,
                            400,
                            &serde_json::to_string(&response)?,
                        )
                        .await;
                    }
                }
            };
            let result = match path {
                "/expand_cast/start" => state
                    .expand_cast
                    .start(&device_id, mode)
                    .await
                    .map(|info| serde_json::to_value(info).unwrap()),
                "/expand_cast/status" => state
                    .expand_cast
                    .status(&device_id)
                    .await
                    .map(|info| serde_json::to_value(info).unwrap()),
                _ => state
                    .expand_cast
                    .stop(&device_id)
                    .await
                    .map(|()| serde_json::Value::Null),
            };
            match result {
                Ok(info) => (
                    200,
                    serde_json::to_string(&ApiResponse::success(info)).unwrap(),
                ),
                Err(message) => (
                    409,
                    serde_json::to_string(&ApiResponse::error(409, message)).unwrap(),
                ),
            }
        }
        ("POST", "/expand_cast/send") => {
            let request = match serde_json::from_str::<ExpandCastSendReq>(body) {
                Ok(request)
                    if !request.device_id.trim().is_empty() && request.connection_id != 0 =>
                {
                    request
                }
                _ => {
                    let response =
                        ApiResponse::error(400, "Malformed expand_cast signaling request");
                    return write_response(&mut stream, 400, &serde_json::to_string(&response)?)
                        .await;
                }
            };
            match state
                .expand_cast
                .send_signal(&request.device_id, request.connection_id, request.payload)
                .await
            {
                Ok(()) => (200, serde_json::to_string(&ApiResponse::ok()).unwrap()),
                Err(message) => (
                    409,
                    serde_json::to_string(&ApiResponse::error(409, message)).unwrap(),
                ),
            }
        }
        ("POST", "/expand_cast/receive") => {
            let request = match serde_json::from_str::<ExpandCastReceiveReq>(body) {
                Ok(request)
                    if !request.device_id.trim().is_empty() && request.connection_id != 0 =>
                {
                    request
                }
                _ => {
                    let response = ApiResponse::error(400, "Malformed expand_cast receive request");
                    return write_response(&mut stream, 400, &serde_json::to_string(&response)?)
                        .await;
                }
            };
            let max = request.max.unwrap_or(16).clamp(1, 64);
            match state
                .expand_cast
                .receive_signal(&request.device_id, request.connection_id, max)
                .await
            {
                Ok(messages) => (
                    200,
                    serde_json::to_string(&ApiResponse::success(serde_json::json!({
                        "device_id": request.device_id.trim().to_ascii_uppercase(),
                        "connection_id": request.connection_id,
                        "messages": messages,
                    })))
                    .unwrap(),
                ),
                Err(message) => (
                    409,
                    serde_json::to_string(&ApiResponse::error(409, message)).unwrap(),
                ),
            }
        }
        ("POST", "/kms/start") => {
            let request = match serde_json::from_str::<KmsStartReq>(body) {
                Ok(request) => request,
                Err(_) => {
                    let response = ApiResponse::error(400, "Malformed KMS start request");
                    return write_response(&mut stream, 400, &serde_json::to_string(&response)?)
                        .await;
                }
            };
            let id = request.device_id.trim().to_ascii_uppercase();
            match state
                .kms
                .start_for_device(&id, request.width, request.height, request.direction)
                .await
            {
                Ok(info) => (
                    200,
                    serde_json::to_string(&ApiResponse::success(info)).unwrap(),
                ),
                Err(message) => (
                    409,
                    serde_json::to_string(&ApiResponse::error(409, message)).unwrap(),
                ),
            }
        }
        ("POST", "/kms/stop") => {
            let request = match serde_json::from_str::<KmsDeviceReq>(body) {
                Ok(request) => request,
                Err(_) => {
                    let response = ApiResponse::error(400, "Malformed KMS stop request");
                    return write_response(&mut stream, 400, &serde_json::to_string(&response)?)
                        .await;
                }
            };
            match state.kms.stop(request.device_id.trim()).await {
                Ok(()) => (200, serde_json::to_string(&ApiResponse::ok()).unwrap()),
                Err(message) => (
                    409,
                    serde_json::to_string(&ApiResponse::error(409, message)).unwrap(),
                ),
            }
        }
        ("POST", "/kms/status") => {
            let request = match serde_json::from_str::<KmsDeviceReq>(body) {
                Ok(request) => request,
                Err(_) => {
                    let response = ApiResponse::error(400, "Malformed KMS status request");
                    return write_response(&mut stream, 400, &serde_json::to_string(&response)?)
                        .await;
                }
            };
            match state.kms.status(request.device_id.trim()).await {
                Ok(status) => (
                    200,
                    serde_json::to_string(&ApiResponse::success(status)).unwrap(),
                ),
                Err(message) => (
                    409,
                    serde_json::to_string(&ApiResponse::error(409, message)).unwrap(),
                ),
            }
        }
        ("POST", "/kms/input") => {
            let request = match serde_json::from_str::<KmsInputReq>(body) {
                Ok(request) => request,
                Err(_) => {
                    let response = ApiResponse::error(400, "Malformed KMS input request");
                    return write_response(&mut stream, 400, &serde_json::to_string(&response)?)
                        .await;
                }
            };
            if request.event.validate().is_err() {
                let response = ApiResponse::error(400, "Invalid KMS input event");
                return write_response(&mut stream, 400, &serde_json::to_string(&response)?).await;
            }
            match state
                .kms
                .send_input(&request.device_id, request.connection_id, request.event)
                .await
            {
                Ok(()) => (200, serde_json::to_string(&ApiResponse::ok()).unwrap()),
                Err(message) => (
                    409,
                    serde_json::to_string(&ApiResponse::error(409, message)).unwrap(),
                ),
            }
        }
        ("POST", "/kms/release") => {
            let request = match serde_json::from_str::<KmsReleaseReq>(body) {
                Ok(request) => request,
                Err(_) => {
                    let response = ApiResponse::error(400, "Malformed KMS release request");
                    return write_response(&mut stream, 400, &serde_json::to_string(&response)?)
                        .await;
                }
            };
            match state
                .kms
                .release_input(&request.device_id, request.connection_id)
                .await
            {
                Ok(()) => (200, serde_json::to_string(&ApiResponse::ok()).unwrap()),
                Err(message) => (
                    409,
                    serde_json::to_string(&ApiResponse::error(409, message)).unwrap(),
                ),
            }
        }
        ("POST", "/kms/receive") => {
            let request = match serde_json::from_str::<KmsReceiveReq>(body) {
                Ok(request)
                    if !request.device_id.trim().is_empty() && request.connection_id != 0 =>
                {
                    request
                }
                _ => {
                    let response = ApiResponse::error(400, "Malformed KMS receive request");
                    return write_response(&mut stream, 400, &serde_json::to_string(&response)?)
                        .await;
                }
            };
            match state
                .kms
                .receive(&request.device_id, request.connection_id)
                .await
            {
                Ok(cross_back) => (
                    200,
                    serde_json::to_string(&ApiResponse::success(serde_json::json!({
                        "device_id": request.device_id.trim().to_ascii_uppercase(),
                        "connection_id": request.connection_id,
                        "cross_back": cross_back,
                    })))
                    .unwrap(),
                ),
                Err(message) => (
                    409,
                    serde_json::to_string(&ApiResponse::error(409, message)).unwrap(),
                ),
            }
        }
        ("GET", "/devices") => {
            let mut devices: Vec<_> = state
                .devices
                .read()
                .await
                .values()
                .filter(|device| device.is_connected)
                .cloned()
                .collect();
            devices.sort_by(|left, right| left.device_id.cmp(&right.device_id));
            let active_device_id = state
                .get_active_device()
                .await
                .map(|device| device.device_id)
                .filter(|device_id| devices.iter().any(|device| &device.device_id == device_id));
            let response = ApiResponse::success(serde_json::json!({
                "devices": devices,
                "active_device_id": active_device_id,
                "daemon_version": env!("CARGO_PKG_VERSION"),
            }));
            (200, serde_json::to_string(&response).unwrap())
        }
        ("GET", "/discovered_devices") => {
            let devices = state.list_discovered_devices();
            let response = ApiResponse::success(serde_json::json!({
                "devices": devices,
            }));
            (200, serde_json::to_string(&response).unwrap())
        }
        ("POST", "/discover") => {
            state.request_discovery();
            (200, serde_json::to_string(&ApiResponse::ok()).unwrap())
        }
        ("GET", "/status") => {
            let dev_count = state.devices.read().await.len();
            let resp = ApiResponse::success(serde_json::json!({
                "daemon_version": env!("CARGO_PKG_VERSION"),
                "running": true,
                "active_devices": dev_count,
            }));
            (200, serde_json::to_string(&resp).unwrap())
        }
        ("POST", "/disconnect_device") => match serde_json::from_str::<DisconnectReq>(body) {
            Ok(request) if !request.device_id.trim().is_empty() => {
                let device_id = request.device_id.trim().to_ascii_uppercase();
                let connected = state
                    .devices
                    .read()
                    .await
                    .get(&device_id)
                    .is_some_and(|device| device.is_connected);
                if connected {
                    state.request_disconnect(&device_id).await;
                    (200, serde_json::to_string(&ApiResponse::ok()).unwrap())
                } else {
                    let response = ApiResponse::error(409, "Device is not connected");
                    (409, serde_json::to_string(&response).unwrap())
                }
            }
            _ => {
                let response = ApiResponse::error(400, "Malformed disconnect request");
                (400, serde_json::to_string(&response).unwrap())
            }
        },
        ("GET", "/notifications") => {
            // Return every stored notification, including blocked packages:
            // the GUI filters locally so unblocking and stream reconnects keep
            // the same restore semantics.
            let notifs = state
                .notifications
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            let response = ApiResponse::success(serde_json::json!({
                "notifications": notifs,
            }));
            (200, serde_json::to_string(&response).unwrap())
        }
        ("POST", "/notifications/delete") => {
            let request = match serde_json::from_str::<NotificationDeleteReq>(body) {
                Ok(req)
                    if !req.key.trim().is_empty()
                        && req.key.len() <= 4096
                        && !req.key.chars().any(char::is_control) =>
                {
                    req
                }
                _ => {
                    let response = ApiResponse::error(400, "Malformed notification delete request");
                    return write_response(&mut stream, 400, &serde_json::to_string(&response)?)
                        .await;
                }
            };
            let removed = {
                let mut notifs = state
                    .notifications
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let before = notifs.len();
                notifs.retain(|item| item.key != request.key);
                before != notifs.len()
            };
            if removed {
                #[cfg(any(unix, windows))]
                crate::panta::close_desktop_notification(&request.key);
            }
            let response = ApiResponse::ok();
            (200, serde_json::to_string(&response).unwrap())
        }
        ("POST", "/notifications/blocklist") => {
            let request = match serde_json::from_str::<NotificationBlocklistReq>(body) {
                Ok(req)
                    if req.packages.len() <= 256
                        && req.packages.iter().all(|pkg| {
                            pkg.trim().len() <= 256 && !pkg.chars().any(char::is_control)
                        }) =>
                {
                    req
                }
                _ => {
                    let response =
                        ApiResponse::error(400, "Malformed notification blocklist request");
                    return write_response(&mut stream, 400, &serde_json::to_string(&response)?)
                        .await;
                }
            };
            let hidden = state.set_notification_blocklist(&request.packages);
            for key in &hidden {
                #[cfg(any(unix, windows))]
                crate::panta::close_desktop_notification(key);
            }
            debug!(
                "notification blocklist updated: {} packages, {} stored notifications hidden",
                state.notification_blocklist().len(),
                hidden.len()
            );
            let response = ApiResponse::success(serde_json::json!({
                "packages": state.notification_blocklist(),
            }));
            (200, serde_json::to_string(&response).unwrap())
        }
        ("POST", "/notifications/clear") => {
            let keys: Vec<String> = {
                let mut notifs = state
                    .notifications
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                notifs.drain(..).map(|item| item.key).collect()
            };
            for key in &keys {
                #[cfg(any(unix, windows))]
                crate::panta::close_desktop_notification(key);
            }
            let response = ApiResponse::ok();
            (200, serde_json::to_string(&response).unwrap())
        }
        ("GET", "/clipboard_history") => {
            let history = state.clipboard_history.read().await.clone();
            let response = ApiResponse::success(serde_json::json!({
                "history": history,
            }));
            (200, serde_json::to_string(&response).unwrap())
        }
        ("POST", "/clipboard/set") => {
            #[derive(serde::Deserialize)]
            struct ClipSetReq {
                content: String,
            }
            match serde_json::from_str::<ClipSetReq>(body) {
                Ok(req) => {
                    let ok = crate::platform::clipboard::write_text_async(std::sync::Arc::new(
                        req.content,
                    ))
                    .await;
                    if ok {
                        let response = ApiResponse::ok();
                        (200, serde_json::to_string(&response).unwrap())
                    } else {
                        let response = ApiResponse::error(500, "Failed to write clipboard");
                        (500, serde_json::to_string(&response).unwrap())
                    }
                }
                Err(_) => {
                    let response = ApiResponse::error(400, "Malformed clipboard set request");
                    (400, serde_json::to_string(&response).unwrap())
                }
            }
        }
        ("POST", "/clipboard/clear") => {
            state.clipboard_history.write().await.clear();
            let response = ApiResponse::ok();
            (200, serde_json::to_string(&response).unwrap())
        }
        ("POST", "/connect_device") | ("GET", "/connect_device") => {
            match connect_device_params(path_and_query, body) {
                (Some(ip), Some(device_id), port) => {
                    let target_port = port
                        .or_else(|| state.discovered_device_port(&device_id))
                        .unwrap_or(crate::reverse::REVERSE_SCP_PORT);
                    tokio::spawn(crate::reverse::connect_with_port(
                        ip,
                        target_port,
                        device_id,
                        state.clone(),
                    ));
                    (200, serde_json::to_string(&ApiResponse::ok()).unwrap())
                }
                _ => {
                    let response =
                        ApiResponse::error(400, "connect_device requires a valid ip and device_id");
                    (400, serde_json::to_string(&response).unwrap())
                }
            }
        }
        ("POST", "/create_agent") | ("POST", "/connect_agent") | ("POST", "/unregister_agent") => {
            let response = ApiResponse::error(
                501,
                "Native agent transport is not implemented; no agent operation succeeded",
            );
            (501, serde_json::to_string(&response).unwrap())
        }
        _ => {
            let resp = ApiResponse::error(404, "Not Found");
            (404, serde_json::to_string(&resp).unwrap())
        }
    };

    write_response(&mut stream, status_code, &json_response).await
}
fn parse_connection_decision(
    path_and_query: &str,
    body: &str,
) -> Result<ConnectionDecisionReq, String> {
    let request: ConnectionDecisionReq = if !body.trim().is_empty() {
        serde_json::from_str(body).map_err(|_| {
            "Malformed connection decision JSON (connection_id is required)".to_string()
        })?
    } else {
        let encoded = query_param(path_and_query, "params")
            .ok_or_else(|| "Missing connection decision params".to_string())?;
        let json = decode_base64(encoded)?;
        serde_json::from_slice(&json).map_err(|_| {
            "Malformed connection decision JSON (connection_id is required)".to_string()
        })?
    };
    if request.connection_id.trim().is_empty() {
        return Err("Missing connection_id".to_string());
    }
    Ok(request)
}

fn decision_peer_ip(address: Option<String>) -> Result<String, String> {
    address
        .ok_or_else(|| "Missing device_address".to_string())?
        .parse::<std::net::IpAddr>()
        .map(|ip| ip.to_string())
        .map_err(|_| "device_address must be an IP address".to_string())
}

fn parse_file_send_request(path_and_query: &str) -> Result<FileSendReq, String> {
    let encoded = query_param(path_and_query, "params")
        .ok_or_else(|| "Missing file-send params".to_string())?;
    let json = decode_base64(encoded)?;
    let mut request: FileSendReq =
        serde_json::from_slice(&json).map_err(|_| "Malformed file-send JSON".to_string())?;
    request.filepath = percent_decode(&request.filepath)?;
    Ok(request)
}

/// Reads `ip`/`device_id`/optional `port`: query values are percent-decoded, the JSON body is verbatim.
fn connect_device_params(
    path_and_query: &str,
    body: &str,
) -> (Option<std::net::IpAddr>, Option<String>, Option<u16>) {
    let json = serde_json::from_str::<serde_json::Value>(body).ok();
    let json_field = |name: &str| {
        json.as_ref()
            .and_then(|value| value.get(name))
            .and_then(|value| value.as_str())
            .map(str::to_string)
    };
    let ip = query_param(path_and_query, "ip")
        .and_then(|value| percent_decode(value).ok())
        .or_else(|| json_field("ip"))
        .and_then(|value| value.parse::<std::net::IpAddr>().ok());
    let device_id = query_param(path_and_query, "device_id")
        .and_then(|value| percent_decode(value).ok())
        .or_else(|| json_field("device_id"))
        .filter(|value| !value.is_empty());
    let port = query_param(path_and_query, "port")
        .and_then(|value| percent_decode(value).ok())
        .and_then(|value| value.parse::<u16>().ok())
        .or_else(|| {
            json.as_ref()
                .and_then(|value| value.get("port"))
                .and_then(|value| {
                    value
                        .as_u64()
                        .and_then(|n| u16::try_from(n).ok())
                        .or_else(|| value.as_str().and_then(|s| s.parse::<u16>().ok()))
                })
        })
        .filter(|&port| port != 0);
    (ip, device_id, port)
}

fn query_param<'a>(path_and_query: &'a str, name: &str) -> Option<&'a str> {
    path_and_query
        .split_once('?')
        .map(|(_, query)| query)
        .and_then(|query| {
            query.split('&').find_map(|pair| {
                let (key, value) = pair.split_once('=')?;
                (key == name).then_some(value)
            })
        })
}

fn percent_decode(value: &str) -> Result<String, String> {
    let input = value.as_bytes();
    let mut decoded = Vec::with_capacity(input.len());
    let mut index = 0;
    while index < input.len() {
        if input[index] == b'%' {
            if index + 2 >= input.len() {
                return Err("Malformed percent-encoded file path".to_string());
            }
            let high = hex_value(input[index + 1])
                .ok_or_else(|| "Malformed percent-encoded file path".to_string())?;
            let low = hex_value(input[index + 2])
                .ok_or_else(|| "Malformed percent-encoded file path".to_string())?;
            decoded.push((high << 4) | low);
            index += 3;
        } else {
            decoded.push(input[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).map_err(|_| "File path is not valid UTF-8".to_string())
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn decode_base64(input: &str) -> Result<Vec<u8>, String> {
    if input.is_empty() || !input.len().is_multiple_of(4) {
        return Err("Invalid base64 connection decision params".to_string());
    }

    let (chunks, _) = input.as_bytes().as_chunks::<4>();
    let mut output = Vec::with_capacity(input.len() / 4 * 3);
    let chunk_count = input.len() / 4;
    for (index, chunk) in chunks.iter().enumerate() {
        let last = index + 1 == chunk_count;
        let padding = match (chunk[2] == b'=', chunk[3] == b'=') {
            (true, true) if last => 2,
            (false, true) if last => 1,
            (false, false) => 0,
            _ => return Err("Invalid base64 connection decision params".to_string()),
        };
        let a = base64_value(chunk[0]).ok_or_else(invalid_base64)?;
        let b = base64_value(chunk[1]).ok_or_else(invalid_base64)?;
        let c = if padding == 2 {
            0
        } else {
            base64_value(chunk[2]).ok_or_else(invalid_base64)?
        };
        let d = if padding > 0 {
            0
        } else {
            base64_value(chunk[3]).ok_or_else(invalid_base64)?
        };
        if (padding == 2 && b & 0x0f != 0) || (padding == 1 && c & 0x03 != 0) {
            return Err("Invalid base64 connection decision params".to_string());
        }

        output.push((((a as u16) << 2) | ((b as u16) >> 4)) as u8);
        if padding < 2 {
            output.push((((b as u16) << 4) | ((c as u16) >> 2)) as u8);
        }
        if padding == 0 {
            output.push((((c as u16) << 6) | d as u16) as u8);
        }
    }
    Ok(output)
}

fn base64_value(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn invalid_base64() -> String {
    "Invalid base64 connection decision params".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;

    #[test]
    fn connect_device_params_decode_peer_encoded_values() {
        let query = "/connect_device?ip=fe80%3A%3A1&device_id=A%26B%20C";
        let (ip, device_id, port) = connect_device_params(query, "");
        assert_eq!(ip, Some("fe80::1".parse().unwrap()));
        assert_eq!(device_id.as_deref(), Some("A&B C"));
        assert_eq!(port, None);

        let query = "/connect_device?ip=192.168.1.5&device_id=C77C702EC021&port=10155";
        let (ip, device_id, port) = connect_device_params(query, "");
        assert_eq!(ip, Some("192.168.1.5".parse().unwrap()));
        assert_eq!(device_id.as_deref(), Some("C77C702EC021"));
        assert_eq!(port, Some(10155));

        let (ip, device_id, port) = connect_device_params(
            "/connect_device",
            r#"{"ip":"10.0.0.2","device_id":"AA","port":10152}"#,
        );
        assert_eq!(ip, Some("10.0.0.2".parse().unwrap()));
        assert_eq!(device_id.as_deref(), Some("AA"));
        assert_eq!(port, Some(10152));

        assert_eq!(
            connect_device_params("/connect_device?ip=10.0.0.2&device_id=AA&port=0", ""),
            (
                Some("10.0.0.2".parse().unwrap()),
                Some("AA".to_string()),
                None
            )
        );
        assert_eq!(
            connect_device_params("/connect_device?ip=nope&device_id=X", ""),
            (None, Some("X".to_string()), None)
        );
        assert_eq!(
            connect_device_params("/connect_device?ip=%zz&device_id=X", ""),
            (None, Some("X".to_string()), None)
        );
        assert_eq!(
            connect_device_params("/connect_device?ip=10.0.0.2&device_id=", ""),
            (Some("10.0.0.2".parse().unwrap()), None, None)
        );
    }

    const OFFICIAL_FILE_PARAMS: &str =
        "eyJmaWxlcGF0aCI6IiUyRm9wcG8tZmlsZS10aGF0LWRvZXMtbm90LWV4aXN0IiwicmVzdW1lIjp0cnVlfQ==";

    struct RpcServer {
        directory: Arc<RuntimeDir>,
        state: AppState,
        task: tokio::task::JoinHandle<Result<(), Box<dyn std::error::Error + Send + Sync>>>,
    }

    impl RpcServer {
        fn start() -> Self {
            let directory = RuntimeDir::temporary().unwrap();
            let state = AppState::new();
            let server = UdsHttpServer::bind(state.clone(), &directory, "dsprc-ipc").unwrap();
            Self {
                directory,
                state,
                task: tokio::spawn(server.run()),
            }
        }

        async fn connect(&self) -> UnixStream {
            UnixStream::connect(self.directory.path().join("dsprc-ipc"))
                .await
                .unwrap()
        }

        async fn request(&self, request: &[u8]) -> String {
            let mut client = self.connect().await;
            client.write_all(request).await.unwrap();
            client.shutdown().await.unwrap();
            receive_response(&mut client).await
        }

        async fn decision(&self, action: &str, peer_ip: &str, connection_id: &str) -> String {
            let body =
                serde_json::json!({ "device_address": peer_ip, "connection_id": connection_id })
                    .to_string();
            self.request(
                format!(
                    "POST /{action}_connection HTTP/1.1\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await
        }
    }

    impl Drop for RpcServer {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    async fn receive_response(client: &mut UnixStream) -> String {
        let mut response = String::new();
        timeout(
            REQUEST_TIMEOUT + Duration::from_secs(2),
            client.read_to_string(&mut response),
        )
        .await
        .unwrap()
        .unwrap();
        response
    }

    fn assert_status(response: &str, status: u16) {
        assert!(
            response.starts_with(&format!("HTTP/1.1 {status} ")),
            "{response}"
        );
    }

    #[tokio::test]
    async fn expand_cast_start_validates_mode() {
        let rpc = RpcServer::start();
        for (body, status) in [
            (r#"{"device_id":"pad"}"#, 409),
            (r#"{"device_id":"pad","mode":1}"#, 409),
            (r#"{"device_id":"pad","mode":2}"#, 409),
            (r#"{"device_id":"pad","mode":0}"#, 400),
            (r#"{"device_id":"pad","mode":3}"#, 400),
            (r#"{"device_id":"pad","mode":null}"#, 400),
            (r#"{"device_id":"pad","mode":"2"}"#, 400),
            (r#"{"device_id":"pad","mode":1.0}"#, 400),
        ] {
            let request = format!(
                "POST /expand_cast/start HTTP/1.1\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            assert_status(&rpc.request(request.as_bytes()).await, status);
        }
    }

    #[tokio::test]
    async fn cast_routes_require_explicit_device_and_live_connection() {
        let rpc = RpcServer::start();
        for (path, body, status) in [
            ("/cast/start", r#"{}"#, 400),
            ("/cast/status", r#"{"device_id":" "}"#, 400),
            ("/cast/stop", r#"{"device_id":"phone"}"#, 409),
            ("/cast/start", r#"{"device_id":"phone"}"#, 409),
            (
                "/cast/start",
                r#"{"device_id":"phone","audio_enabled":false}"#,
                409,
            ),
            (
                "/cast/start",
                r#"{"device_id":"phone","audio_enabled":"no"}"#,
                400,
            ),
            ("/cast/status", r#"{"device_id":"phone"}"#, 409),
            ("/cast/send", r#"{"device_id":"phone","payload":{}}"#, 400),
            (
                "/cast/send",
                r#"{"device_id":"phone","connection_id":0,"payload":{}}"#,
                400,
            ),
            (
                "/cast/send",
                r#"{"device_id":"phone","connection_id":1,"payload":{}}"#,
                409,
            ),
            ("/cast/receive", r#"{"device_id":"phone"}"#, 400),
            (
                "/cast/receive",
                r#"{"device_id":"phone","connection_id":1}"#,
                409,
            ),
        ] {
            let response = rpc
                .request(
                    format!(
                        "POST {path} HTTP/1.1\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await;
            assert_status(&response, status);
        }
    }

    #[test]
    fn parses_official_file_send_path_and_rejects_bad_percent_encoding() {
        let req =
            parse_file_send_request(&format!("/send_file?scope=5&params={OFFICIAL_FILE_PARAMS}"))
                .unwrap();
        assert_eq!(req.filepath, "/oppo-file-that-does-not-exist");
        assert!(percent_decode("%2").is_err());
        assert!(percent_decode("%GG").is_err());
    }

    #[test]
    fn parses_unicode_percent_encoded_file_path() {
        let body = serde_json::json!({
            "filepath": "%2Ftmp%2F%E4%BD%A0%E5%A5%BD.txt",
        })
        .to_string();
        let encoded = base64::engine::general_purpose::STANDARD.encode(body);
        let request = parse_file_send_request(&format!("/send_file?params={encoded}")).unwrap();
        assert_eq!(request.filepath, "/tmp/你好.txt");
    }

    #[test]
    fn approval_query_requires_connection_id_and_valid_peer_address() {
        let body = r#"{"device_address":"192.168.2.111","connection_id":"current-connection"}"#;
        let encoded = base64::engine::general_purpose::STANDARD.encode(body);
        let request =
            parse_connection_decision(&format!("/accept_connection?params={encoded}"), "").unwrap();
        assert_eq!(
            decision_peer_ip(request.device_address).unwrap(),
            "192.168.2.111"
        );
        assert_eq!(request.connection_id, "current-connection");
        for body in [
            r#"{"device_address":"127.0.0.1"}"#,
            r#"{"device_address":"127.0.0.1","connection_id":" "}"#,
        ] {
            assert!(parse_connection_decision("/accept_connection", body).is_err());
        }
        assert!(parse_connection_decision("/accept_connection?params=A===", "").is_err());
        assert!(decision_peer_ip(Some("not-an-ip".to_string())).is_err());
    }

    async fn start_peer_session() -> (
        tokio::net::TcpStream,
        String,
        String,
        tokio::task::JoinHandle<()>,
    ) {
        use crate::scp::codec::{
            CMD_ACTIVE_CONNECTION, SCP_HEADER_LEN, ScpFrame, write_len_delimited,
            write_varint_field,
        };
        use crate::scp::proto::{MSG_HELLO, MSG_SYNC, ScpSyncData, ScpWrapData};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut client = tokio::net::TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (server, peer) = listener.accept().await.unwrap();
        let peer_ip = peer.ip().to_string();
        let state = AppState::new();
        let mut events = state.event_sender.subscribe();
        let worker = tokio::spawn(crate::probe::serve_peer(server, 10152, peer, state));
        let mut hello = Vec::new();
        write_varint_field(&mut hello, 1, 1);
        write_len_delimited(&mut hello, 2, b"active_connection");
        write_len_delimited(&mut hello, 3, b"com.heytap.accessory");
        client
            .write_all(
                &ScpFrame::new(
                    CMD_ACTIVE_CONNECTION,
                    ScpWrapData::new(MSG_HELLO, hello).encode(),
                )
                .encode(),
            )
            .await
            .unwrap();
        let sync = ScpSyncData::new("OnePlus 15T", Vec::new(), 8, "PLZ110");
        client
            .write_all(
                &ScpFrame::new(
                    CMD_ACTIVE_CONNECTION,
                    ScpWrapData::new(MSG_SYNC, sync.encode()).encode(),
                )
                .encode(),
            )
            .await
            .unwrap();
        let connection_id = timeout(Duration::from_secs(1), async {
            loop {
                let event: serde_json::Value =
                    serde_json::from_str(&events.recv().await.unwrap()).unwrap();
                if event["payload"]["event"] == "onConnectRequested" {
                    let data = &event["payload"]["data"];
                    assert_eq!(data["device_name"], "OnePlus 15T");
                    assert_eq!(data["device_type"], "phone");
                    break data["connection_id"].as_str().unwrap().to_owned();
                }
            }
        })
        .await
        .unwrap();
        // Hello and Sync each get a reply before the approval decision.
        for _ in 0..2 {
            let mut header = [0u8; SCP_HEADER_LEN];
            timeout(Duration::from_secs(1), client.read_exact(&mut header))
                .await
                .unwrap()
                .unwrap();
            let mut payload = vec![0; usize::from(u16::from_be_bytes([header[2], header[3]]))];
            timeout(Duration::from_secs(1), client.read_exact(&mut payload))
                .await
                .unwrap()
                .unwrap();
        }
        (client, peer_ip, connection_id, worker)
    }

    #[tokio::test]
    async fn reject_rpc_closes_only_the_addressed_pending_session() {
        let _guard = crate::probe::PEER_TEST_LOCK.lock().await;
        let rpc = RpcServer::start();
        let (mut peer, peer_ip, connection_id, worker) = start_peer_session().await;
        assert_status(
            &rpc.decision("reject", &peer_ip, "stale-connection-id")
                .await,
            409,
        );
        assert_status(&rpc.decision("reject", &peer_ip, &connection_id).await, 200);
        let mut byte = [0];
        assert_eq!(
            timeout(Duration::from_secs(1), peer.read(&mut byte))
                .await
                .unwrap()
                .unwrap(),
            0
        );
        timeout(Duration::from_secs(1), worker)
            .await
            .unwrap()
            .unwrap();
        assert!(!crate::probe::has_peer(&peer_ip).await);
    }

    #[tokio::test]
    async fn approval_rpc_rejects_stale_ids_cross_peer_fallback_and_replay() {
        let _guard = crate::probe::PEER_TEST_LOCK.lock().await;
        let rpc = RpcServer::start();
        let (peer, peer_ip, connection_id, worker) = start_peer_session().await;
        assert_status(
            &rpc.decision("accept", "127.0.0.2", &connection_id).await,
            409,
        );
        assert_status(
            &rpc.decision("accept", &peer_ip, "previous-connection-id")
                .await,
            409,
        );
        assert_status(&rpc.decision("accept", &peer_ip, "").await, 400);
        assert_status(&rpc.decision("accept", &peer_ip, &connection_id).await, 200);
        assert_status(&rpc.decision("accept", &peer_ip, &connection_id).await, 409);
        assert!(crate::probe::has_peer(&peer_ip).await);
        drop(peer);
        timeout(Duration::from_secs(1), worker)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn old_connection_approval_cannot_authorize_reconnected_peer() {
        let _guard = crate::probe::PEER_TEST_LOCK.lock().await;
        let rpc = RpcServer::start();
        let (old_peer, peer_ip, old_id, old_worker) = start_peer_session().await;
        drop(old_peer);
        timeout(Duration::from_secs(1), old_worker)
            .await
            .unwrap()
            .unwrap();
        let (peer, _, connection_id, worker) = start_peer_session().await;
        assert_ne!(old_id, connection_id);
        assert_status(&rpc.decision("accept", &peer_ip, &old_id).await, 409);
        assert_status(&rpc.decision("accept", &peer_ip, &connection_id).await, 200);
        drop(peer);
        timeout(Duration::from_secs(1), worker)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn rc_unix_socket_serves_file_send_and_reports_missing_device() {
        let rpc = RpcServer::start();
        let request = format!(
            "GET /send_file?scope=5&params={OFFICIAL_FILE_PARAMS} HTTP/1.1\r\nHost: localhost\r\n\r\n"
        );
        assert_status(&rpc.request(request.as_bytes()).await, 409);
    }

    #[tokio::test]
    async fn devices_snapshot_keeps_effective_active_after_active_disconnects() {
        let rpc = RpcServer::start();
        let device = |device_id: &str| crate::state::DeviceInfo {
            device_id: device_id.to_owned(),
            device_name: device_id.to_owned(),
            device_model: "model".to_owned(),
            device_type: "phone".into(),
            brand: "OPPO".to_owned(),
            os_version: "ColorOS".to_owned(),
            battery: 100,
            is_charging: false,
            connect_type: "usb".to_owned(),
            ip_address: None,
            is_connected: true,
            last_seen: 1,
        };
        rpc.state.upsert_device(device("device-b")).await;
        rpc.state.upsert_device(device("device-a")).await;

        let response = rpc
            .request(b"GET /devices HTTP/1.1\r\nContent-Length: 0\r\n\r\n")
            .await;
        assert_status(&response, 200);
        let body = response.split("\r\n\r\n").nth(1).unwrap();
        let api: ApiResponse<serde_json::Value> = serde_json::from_str(body).unwrap();
        let ids: Vec<_> = api.data.as_ref().unwrap()["devices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|device| device["device_id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, vec!["device-a", "device-b"]);

        rpc.state.remove_device("device-b").await;
        let response = rpc
            .request(b"GET /devices HTTP/1.1\r\nContent-Length: 0\r\n\r\n")
            .await;
        let body = response.split("\r\n\r\n").nth(1).unwrap();
        let api: ApiResponse<serde_json::Value> = serde_json::from_str(body).unwrap();
        assert_eq!(api.data.unwrap()["active_device_id"], "device-a");
    }

    #[tokio::test]
    async fn fragmented_headers_and_large_body_are_read_completely() {
        let rpc = RpcServer::start();
        let body = "x".repeat(12 * 1024);
        let header = format!(
            "POST /notifications/clear HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        let mut client = rpc.connect().await;
        let mut byte = [0];
        for fragment in [
            &header.as_bytes()[..17],
            &header.as_bytes()[17..header.len() - 1],
            &header.as_bytes()[header.len() - 1..],
            &body.as_bytes()[..8000],
        ] {
            client.write_all(fragment).await.unwrap();
            assert!(
                timeout(Duration::from_millis(10), client.read(&mut byte))
                    .await
                    .is_err(),
                "server replied before the request was complete"
            );
        }
        client.write_all(&body.as_bytes()[8000..]).await.unwrap();
        assert_status(&receive_response(&mut client).await, 200);
    }

    #[tokio::test]
    async fn disconnect_device_requests_session_close() {
        let rpc = RpcServer::start();
        rpc.state
            .upsert_device(crate::state::DeviceInfo {
                device_id: "DEVICE-A".to_owned(),
                device_name: "Phone".to_owned(),
                device_model: "model".to_owned(),
                device_type: "phone".into(),
                brand: "OPPO".to_owned(),
                os_version: "ColorOS".to_owned(),
                battery: 100,
                is_charging: false,
                connect_type: "wlan".to_owned(),
                ip_address: None,
                is_connected: true,
                last_seen: 1,
            })
            .await;
        let first = rpc.state.attach_data_session("DEVICE-A").await;
        let second = rpc.state.attach_data_session("DEVICE-A").await;
        let body = r#"{"device_id":"DEVICE-A"}"#;
        let request = format!(
            "POST /disconnect_device HTTP/1.1\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        assert_status(&rpc.request(request.as_bytes()).await, 200);
        assert!(rpc.state.take_disconnect_request(first).await);
        assert!(rpc.state.take_disconnect_request(second).await);
        let reconnected = rpc.state.attach_data_session("DEVICE-A").await;
        assert!(!rpc.state.take_disconnect_request(reconnected).await);

        let body = r#"{"device_id":"DEVICE-MISSING"}"#;
        let request = format!(
            "POST /disconnect_device HTTP/1.1\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        assert_status(&rpc.request(request.as_bytes()).await, 409);
    }

    #[tokio::test]
    async fn rejects_invalid_framing_and_oversized_requests() {
        let rpc = RpcServer::start();
        for (headers, status) in [
            ("Content-Length: -1\r\n", 400),
            ("Content-Length: 2\r\nContent-Length: 2\r\n", 400),
            ("Content-Length: 2, 3\r\n", 400),
            ("Content-Length: 999999999999999999999999999999\r\n", 400),
            ("Transfer-Encoding:\r\n", 400),
            ("Transfer-Encoding: chunked,\r\n", 400),
            ("Transfer-Encoding: chunked\r\nContent-Length: 2\r\n", 400),
            ("Transfer-Encoding: chunked\r\n", 501),
            ("Transfer-Encoding: gzip\r\n", 501),
            ("Content-Length: 1048577\r\n", 413),
            ("Bad Header: value\r\n", 400),
        ] {
            let request = format!("POST /notifications/clear HTTP/1.1\r\n{headers}\r\n");
            assert_status(&rpc.request(request.as_bytes()).await, status);
        }
        let header = format!(
            "GET /status HTTP/1.1\r\nX-Long: {}",
            "x".repeat(MAX_HEADER_BYTES)
        );
        assert_status(
            &rpc.request(&header.as_bytes()[..MAX_HEADER_BYTES]).await,
            431,
        );
    }

    #[tokio::test]
    async fn incomplete_bodies_and_headers_return_bad_request() {
        let rpc = RpcServer::start();
        for request in [
            b"POST /notifications/clear HTTP/1.1\r\nContent-Length: 20\r\n\r\n{}".as_slice(),
            b"GET /status HTTP/1.1\r\nHost:",
        ] {
            assert_status(&rpc.request(request).await, 400);
        }
    }

    #[tokio::test]
    async fn stalled_body_hits_request_deadline_over_real_socket() {
        let rpc = RpcServer::start();
        let mut client = rpc.connect().await;
        client
            .write_all(b"POST /notifications/clear HTTP/1.1\r\nContent-Length: 20\r\n\r\n{}")
            .await
            .unwrap();
        assert_status(&receive_response(&mut client).await, 408);
    }

    #[tokio::test]
    async fn unimplemented_agent_rpcs_return_not_implemented() {
        let rpc = RpcServer::start();
        for path in ["/create_agent", "/connect_agent", "/unregister_agent"] {
            let request = format!("POST {path} HTTP/1.1\r\nContent-Length: 2\r\n\r\n{{}}");
            assert_status(&rpc.request(request.as_bytes()).await, 501);
        }
    }

    #[tokio::test]
    async fn aborting_http_server_closes_incomplete_clients_and_cleans_socket() {
        let mut rpc = RpcServer::start();
        let mut client = rpc.connect().await;
        client.write_all(b"GET /status HTTP/1.1\r\n").await.unwrap();
        let mut byte = [0];
        assert!(
            timeout(Duration::from_millis(10), client.read(&mut byte))
                .await
                .is_err()
        );
        rpc.task.abort();
        let _ = (&mut rpc.task).await;
        assert_eq!(
            timeout(Duration::from_secs(1), client.read(&mut byte))
                .await
                .unwrap()
                .unwrap(),
            0
        );
        assert!(!rpc.directory.path().join("dsprc-ipc").exists());
    }

    #[tokio::test]
    async fn notifications_and_clipboard_history_endpoints() {
        let rpc = RpcServer::start();
        let notif_evt = serde_json::json!({
            "event": "notification_callback",
            "data": {
                "key": "item_1",
                "label": "Test",
                "title": "T1",
                "content": "C1",
                "icon": null,
                "timestamp": 1234,
            }
        });
        rpc.state.broadcast_event(&notif_evt.to_string());
        let clip_evt = serde_json::json!({
            "event": "clipboard_callback",
            "type": "text",
            "source": "remote",
            "content": "test text",
        });
        rpc.state.broadcast_event(&clip_evt.to_string());
        tokio::time::sleep(Duration::from_millis(50)).await;

        let response = rpc.request(b"GET /notifications HTTP/1.1\r\n\r\n").await;
        assert_status(&response, 200);
        let body = response.split("\r\n\r\n").nth(1).unwrap();
        let api: ApiResponse<serde_json::Value> = serde_json::from_str(body).unwrap();
        assert_eq!(
            api.data.unwrap()["notifications"].as_array().unwrap().len(),
            1
        );

        let response = rpc
            .request(b"GET /clipboard_history HTTP/1.1\r\n\r\n")
            .await;
        assert_status(&response, 200);
        let body = response.split("\r\n\r\n").nth(1).unwrap();
        let api: ApiResponse<serde_json::Value> = serde_json::from_str(body).unwrap();
        assert_eq!(api.data.unwrap()["history"].as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn notification_blocklist_hides_and_delete_clears_stored() {
        let rpc = RpcServer::start();
        // Add then delete without waiting: the daemon must not hold the add in
        // an asynchronous task after returning success for the delete.
        let quick = serde_json::json!({
            "event": "notification_callback",
            "data": {
                "key": "0|com.example.quick|1|null|1",
                "pkg": "com.example.quick",
                "label": "Quick",
                "title": "Gone",
                "content": "",
                "timestamp": 1,
            }
        });
        rpc.state.broadcast_event(&quick.to_string());
        assert!(
            rpc.state
                .notifications
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .iter()
                .any(|item| item.key == "0|com.example.quick|1|null|1"),
            "notification add must be visible synchronously before the delete request"
        );
        let del = r#"{"key":"0|com.example.quick|1|null|1"}"#;
        let req = format!(
            "POST /notifications/delete HTTP/1.1\r\nContent-Length: {}\r\n\r\n{}",
            del.len(),
            del
        );
        assert_status(&rpc.request(req.as_bytes()).await, 200);
        let response = rpc.request(b"GET /notifications HTTP/1.1\r\n\r\n").await;
        let body = response.split("\r\n\r\n").nth(1).unwrap();
        let api: ApiResponse<serde_json::Value> = serde_json::from_str(body).unwrap();
        assert_eq!(
            api.data.unwrap()["notifications"].as_array().unwrap().len(),
            0
        );

        let add = serde_json::json!({
            "event": "notification_callback",
            "data": {
                "key": "0|com.example.chat|1|null|10415",
                "pkg": "com.example.chat",
                "label": "Chat",
                "title": "Hello",
                "content": "World",
                "timestamp": 1234,
            }
        });
        rpc.state.broadcast_event(&add.to_string());
        tokio::time::sleep(Duration::from_millis(50)).await;

        let block = r#"{"packages":["COM.Example.Chat"]}"#;
        let req = format!(
            "POST /notifications/blocklist HTTP/1.1\r\nContent-Length: {}\r\n\r\n{}",
            block.len(),
            block
        );
        let response = rpc.request(req.as_bytes()).await;
        assert_status(&response, 200);
        let body = response.split("\r\n\r\n").nth(1).unwrap();
        let api: ApiResponse<serde_json::Value> = serde_json::from_str(body).unwrap();
        assert_eq!(
            api.data.unwrap()["packages"],
            serde_json::json!(["com.example.chat"])
        );
        assert_eq!(
            rpc.state
                .notifications
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .len(),
            1
        );
        assert!(rpc.state.notification_blocked("com.example.chat"));
        let response = rpc.request(b"GET /notifications HTTP/1.1\r\n\r\n").await;
        let body = response.split("\r\n\r\n").nth(1).unwrap();
        let api: ApiResponse<serde_json::Value> = serde_json::from_str(body).unwrap();
        assert_eq!(
            api.data.unwrap()["notifications"].as_array().unwrap().len(),
            1
        );

        // Notifications arriving while blocked are stored hidden so
        // unblocking can restore them.
        let hidden = serde_json::json!({
            "event": "notification_callback",
            "data": {
                "key": "0|com.example.chat|2|null|10415",
                "pkg": "com.example.chat",
                "label": "Chat",
                "title": "Hidden",
                "content": "While blocked",
                "timestamp": 1235,
            }
        });
        rpc.state.broadcast_event(&hidden.to_string());
        {
            let notifications = rpc
                .state
                .notifications
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            assert_eq!(notifications.len(), 2);
            assert!(
                notifications
                    .iter()
                    .any(|item| item.key == "0|com.example.chat|2|null|10415")
            );
        }

        let malformed = r#"{"packages":"not-an-array"}"#;
        let req = format!(
            "POST /notifications/blocklist HTTP/1.1\r\nContent-Length: {}\r\n\r\n{}",
            malformed.len(),
            malformed
        );
        assert_status(&rpc.request(req.as_bytes()).await, 400);

        let clear = r#"{"packages":[]}"#;
        let req = format!(
            "POST /notifications/blocklist HTTP/1.1\r\nContent-Length: {}\r\n\r\n{}",
            clear.len(),
            clear
        );
        assert_status(&rpc.request(req.as_bytes()).await, 200);
        assert!(!rpc.state.notification_blocked("com.example.chat"));
        let response = rpc.request(b"GET /notifications HTTP/1.1\r\n\r\n").await;
        let body = response.split("\r\n\r\n").nth(1).unwrap();
        let api: ApiResponse<serde_json::Value> = serde_json::from_str(body).unwrap();
        assert_eq!(
            api.data.unwrap()["notifications"].as_array().unwrap().len(),
            2
        );

        let too_many = serde_json::json!({ "packages": vec!["a"; 257] }).to_string();
        let req = format!(
            "POST /notifications/blocklist HTTP/1.1\r\nContent-Length: {}\r\n\r\n{}",
            too_many.len(),
            too_many
        );
        assert_status(&rpc.request(req.as_bytes()).await, 400);

        let control = r#"{"packages":["bad\npkg"]}"#;
        let req = format!(
            "POST /notifications/blocklist HTTP/1.1\r\nContent-Length: {}\r\n\r\n{}",
            control.len(),
            control
        );
        assert_status(&rpc.request(req.as_bytes()).await, 400);

        let bad_delete = r#"{"key":""}"#;
        let req = format!(
            "POST /notifications/delete HTTP/1.1\r\nContent-Length: {}\r\n\r\n{}",
            bad_delete.len(),
            bad_delete
        );
        assert_status(&rpc.request(req.as_bytes()).await, 400);

        let delete = r#"{"key":"0|com.example.chat|1|null|10415"}"#;
        let req = format!(
            "POST /notifications/delete HTTP/1.1\r\nContent-Length: {}\r\n\r\n{}",
            delete.len(),
            delete
        );
        assert_status(&rpc.request(req.as_bytes()).await, 200);
        let response = rpc.request(b"GET /notifications HTTP/1.1\r\n\r\n").await;
        let body = response.split("\r\n\r\n").nth(1).unwrap();
        let api: ApiResponse<serde_json::Value> = serde_json::from_str(body).unwrap();
        assert_eq!(
            api.data.unwrap()["notifications"].as_array().unwrap().len(),
            1
        );
    }

    #[tokio::test]
    async fn file_transfer_ipc_routes_validate_and_report_state() {
        let rpc = RpcServer::start();

        let response = rpc.request(b"GET /file/transfers HTTP/1.1\r\n\r\n").await;
        assert_status(&response, 200);
        let body = response.split("\r\n\r\n").nth(1).unwrap();
        let api: ApiResponse<serde_json::Value> = serde_json::from_str(body).unwrap();
        let data = api.data.unwrap();
        assert!(data["download_dir"].as_str().is_some_and(|s| !s.is_empty()));
        assert!(data["transfers"].as_array().is_some());

        for invalid in [
            r#"{"device_id":"peer","paths":[]}"#,
            r#"{"device_id":" ","paths":["image.png"]}"#,
            r#"{"staged_images":["image.png"]}"#,
            r#"{"device_id":"peer","paths":["note"],"staged_images":["image.png"]}"#,
            r#"{"device_id":"peer","paths":["note"],"cleanup_after_send":true}"#,
        ] {
            let req = format!(
                "POST /file/send HTTP/1.1\r\nContent-Length: {}\r\n\r\n{}",
                invalid.len(),
                invalid
            );
            assert_status(&rpc.request(req.as_bytes()).await, 400);
        }

        for missing_link in [
            r#"{"device_id":"NO-SUCH-DEVICE","paths":["note"],"cleanup_after_send":false}"#,
            r#"{"device_id":"NO-SUCH-DEVICE","staged_images":["image.png"]}"#,
        ] {
            let req = format!(
                "POST /file/send HTTP/1.1\r\nContent-Length: {}\r\n\r\n{}",
                missing_link.len(),
                missing_link
            );
            assert_status(&rpc.request(req.as_bytes()).await, 409);
        }

        let cancel = r#"{"task_id":"does-not-exist"}"#;
        let req = format!(
            "POST /file/cancel HTTP/1.1\r\nContent-Length: {}\r\n\r\n{}",
            cancel.len(),
            cancel
        );
        assert_status(&rpc.request(req.as_bytes()).await, 409);
    }

    #[tokio::test]
    async fn download_dir_ipc_delayed_body_cannot_replace_newer_folder_or_reset() {
        let rpc = RpcServer::start();
        let dir = tempfile::tempdir().unwrap();
        let old = serde_json::json!({"download_dir":dir.path().join("old")}).to_string();
        for selected in [Some(dir.path().join("new")), None] {
            let mut slow = rpc.connect().await;
            slow.write_all(
                format!(
                    "POST /file/download_dir HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
                    old.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
            let latest = serde_json::json!({"download_dir":selected}).to_string();
            let req = format!(
                "POST /file/download_dir HTTP/1.1\r\nContent-Length: {}\r\n\r\n{latest}",
                latest.len()
            );
            assert_status(&rpc.request(req.as_bytes()).await, 200);
            slow.write_all(old.as_bytes()).await.unwrap();
            slow.shutdown().await.unwrap();
            assert_status(&receive_response(&mut slow).await, 409);
            assert_eq!(
                rpc.state.file_share.download_dir(),
                selected.unwrap_or_else(crate::file_share::receive::default_download_dir)
            );
        }
    }

    #[tokio::test]
    async fn download_dir_ipc_route_sets_validates_and_resets() {
        let rpc = RpcServer::start();
        let dir = std::env::temp_dir().join("oplus-connect-test-downloads ");

        for invalid in [
            r#"{"download_dir":"relative/path"}"#,
            r#"{"download_dir":""}"#,
            r#"{"download_dir":"   "}"#,
            r#"{"download_dir":"/tmp/../etc"}"#,
        ] {
            let req = format!(
                "POST /file/download_dir HTTP/1.1\r\nContent-Length: {}\r\n\r\n{}",
                invalid.len(),
                invalid
            );
            assert_status(&rpc.request(req.as_bytes()).await, 400);
        }

        let custom = serde_json::json!({ "download_dir": dir.display().to_string() }).to_string();
        let req = format!(
            "POST /file/download_dir HTTP/1.1\r\nContent-Length: {}\r\n\r\n{}",
            custom.len(),
            custom
        );
        let response = rpc.request(req.as_bytes()).await;
        assert_status(&response, 200);
        let body = response.split("\r\n\r\n").nth(1).unwrap();
        let api: ApiResponse<serde_json::Value> = serde_json::from_str(body).unwrap();
        assert_eq!(api.data.unwrap()["download_dir"], dir.display().to_string());

        let response = rpc.request(b"GET /file/transfers HTTP/1.1\r\n\r\n").await;
        assert_status(&response, 200);
        let body = response.split("\r\n\r\n").nth(1).unwrap();
        let api: ApiResponse<serde_json::Value> = serde_json::from_str(body).unwrap();
        assert_eq!(api.data.unwrap()["download_dir"], dir.display().to_string());

        let reset = r#"{"download_dir":null}"#;
        let req = format!(
            "POST /file/download_dir HTTP/1.1\r\nContent-Length: {}\r\n\r\n{}",
            reset.len(),
            reset
        );
        let response = rpc.request(req.as_bytes()).await;
        assert_status(&response, 200);
        let body = response.split("\r\n\r\n").nth(1).unwrap();
        let api: ApiResponse<serde_json::Value> = serde_json::from_str(body).unwrap();
        assert_eq!(
            api.data.unwrap()["download_dir"],
            crate::file_share::receive::default_download_dir()
                .display()
                .to_string()
        );
    }

    #[tokio::test]
    async fn discovery_ipc_routes_list_and_trigger_scan() {
        let rpc = RpcServer::start();
        rpc.state
            .upsert_discovered_device(crate::state::DiscoveredDevice {
                device_id: "c77c702ec021".into(),
                device_name: "一加 15T".into(),
                device_type: "phone".into(),
                ip_address: "192.168.10.210".into(),
                port: 10152,
                last_seen: 42,
            });

        let response = rpc
            .request(b"GET /discovered_devices HTTP/1.1\r\n\r\n")
            .await;
        assert_status(&response, 200);
        let body = response.split("\r\n\r\n").nth(1).unwrap();
        let api: ApiResponse<serde_json::Value> = serde_json::from_str(body).unwrap();
        let devices = api.data.unwrap()["devices"].as_array().unwrap().clone();
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0]["device_id"], "C77C702EC021");
        assert_eq!(devices[0]["device_name"], "一加 15T");
        assert_eq!(devices[0]["ip_address"], "192.168.10.210");
        assert_eq!(devices[0]["port"], 10152);

        assert!(!rpc.state.take_discovery_request());
        let trigger = rpc.request(b"POST /discover HTTP/1.1\r\n\r\n").await;
        assert_status(&trigger, 200);
        assert!(rpc.state.take_discovery_request());
    }
}
