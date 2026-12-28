use crate::diagnostic::{self, LocalizedContext};
use crate::i18n::Locale;
use crate::state::{
    CastIncoming, CastStatus, DaemonStatus, DeviceInfo, DiscoveredDevice, ExpandCastStatus,
    FileTransfersSnapshot, RemoteDevicePayload,
};
use anyhow::{Context, Result};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug)]
pub(crate) enum FileSendError {
    NotSubmitted(anyhow::Error),
    Rejected(anyhow::Error),
    Unconfirmed(anyhow::Error),
}

impl FileSendError {
    fn into_error(self) -> anyhow::Error {
        match self {
            Self::NotSubmitted(error) | Self::Rejected(error) | Self::Unconfirmed(error) => error,
        }
    }
}

#[derive(Debug)]
pub struct CastRequestRejected(pub Option<String>);

impl CastRequestRejected {
    pub(crate) fn text(&self, locale: Locale) -> &str {
        self.0
            .as_deref()
            .unwrap_or_else(|| locale.text("diagnostics.client.request_rejected"))
    }
}

impl std::fmt::Display for CastRequestRejected {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.text(Locale::English))
    }
}

impl std::error::Error for CastRequestRejected {}

#[derive(Debug, serde::Deserialize)]
pub struct KmsStatus {
    pub connection_id: Option<u64>,
    pub status: Option<String>,
}

/// Resolves on every call: the runtime directory may not exist while the daemon starts.
#[derive(Clone, Copy, Default)]
pub struct DaemonClient;

impl DaemonClient {
    pub fn new() -> Self {
        Self
    }

    /// The daemon's IPC directory, or `None` when it is absent or not owner-only.
    pub(crate) fn runtime_dir() -> Option<PathBuf> {
        let dir = oplus_connect_daemon::ipc::runtime::default_runtime_dir()?;
        validate_runtime_dir(&dir).then_some(dir)
    }

    pub fn rpc_socket_path() -> Option<PathBuf> {
        Some(Self::runtime_dir()?.join("dsprc-ipc"))
    }

    pub fn event_socket_paths() -> Vec<PathBuf> {
        let Some(dir) = Self::runtime_dir() else {
            return Vec::new();
        };
        vec![dir.join("dsp-ipc-event"), dir.join("dsprc-ipc-event")]
    }

    pub fn event_socket_path() -> Option<PathBuf> {
        Self::event_socket_paths().into_iter().next()
    }

    fn socket(&self) -> Result<PathBuf> {
        Self::rpc_socket_path().localized("diagnostics.client.runtime_dir_unavailable")
    }

    /// Asks the daemon to dial a device on the LAN (saved or actively discovered).
    pub async fn connect_device(
        &self,
        address: &str,
        device_id: &str,
        port: Option<u16>,
    ) -> Result<()> {
        let mut path = format!(
            "/connect_device?ip={}&device_id={}",
            encode_query_value(address),
            encode_query_value(device_id)
        );
        if let Some(port) = port.filter(|&p| p != 0) {
            path.push_str(&format!("&port={port}"));
        }
        let body = self.request("POST", &path, None).await?;
        ensure_ok(&body)
    }

    pub async fn get_discovered_devices(&self) -> Result<Vec<DiscoveredDevice>> {
        let body = self.request("GET", "/discovered_devices", None).await?;
        let resp: serde_json::Value = serde_json::from_str(&body)?;
        let data = resp
            .get("data")
            .localized("diagnostics.client.devices_data_missing")?;
        let devices: Vec<DiscoveredDevice> = serde_json::from_value(
            data.get("devices")
                .cloned()
                .unwrap_or(serde_json::Value::Array(vec![])),
        )?;
        Ok(devices)
    }

    pub async fn trigger_discovery(&self) -> Result<()> {
        let body = self.request("POST", "/discover", None).await?;
        ensure_ok(&body)
    }

    pub async fn disconnect_device(&self, device_id: &str) -> Result<()> {
        let req = serde_json::json!({ "device_id": device_id });
        let body = self
            .request("POST", "/disconnect_device", Some(&req.to_string()))
            .await?;
        ensure_ok(&body)
    }

    pub async fn request(&self, method: &str, path: &str, body: Option<&str>) -> Result<String> {
        let socket_path = self.socket()?;
        let method = method.to_string();
        let path = path.to_string();
        let body_str = body.unwrap_or("").to_string();

        crate::TOKIO_RT.spawn_blocking(move || {
            let mut stream = UnixStream::connect(&socket_path)
                .with_context(|| format!("{socket_path:?}"))
                .localized("diagnostics.client.socket_connect_failed")?;

            stream.set_read_timeout(Some(Duration::from_secs(4)))?;
            stream.set_write_timeout(Some(Duration::from_secs(4)))?;

            let req = format!(
                "{} {} HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                method,
                path,
                body_str.len(),
                body_str
            );

            stream.write_all(req.as_bytes())?;
            stream.flush()?;

            let mut response_bytes = Vec::new();
            stream.read_to_end(&mut response_bytes)?;
            let response = String::from_utf8(response_bytes)?;

            if let Some(pos) = response.find("\r\n\r\n") {
                let body = &response[pos + 4..];
                Ok(body.to_string())
            } else {
                Ok(response)
            }
        })
        .await?
    }

    pub async fn get_status(&self) -> Result<DaemonStatus> {
        let body = self.request("GET", "/status", None).await?;
        let resp: serde_json::Value = serde_json::from_str(&body)?;
        let data = resp
            .get("data")
            .localized("diagnostics.client.status_data_missing")?;
        let status: DaemonStatus = serde_json::from_value(data.clone())?;
        Ok(status)
    }

    pub async fn get_devices(&self) -> Result<Vec<DeviceInfo>> {
        let body = self.request("GET", "/devices", None).await?;
        let resp: serde_json::Value = serde_json::from_str(&body)?;
        let data = resp
            .get("data")
            .localized("diagnostics.client.devices_data_missing")?;
        let devices: Vec<DeviceInfo> = serde_json::from_value(
            data.get("devices")
                .cloned()
                .unwrap_or(serde_json::Value::Array(vec![])),
        )?;
        Ok(devices)
    }

    pub async fn get_notifications(&self) -> Result<Vec<serde_json::Value>> {
        let body = self.request("GET", "/notifications", None).await?;
        let resp: serde_json::Value = serde_json::from_str(&body)?;
        Ok(resp
            .get("data")
            .and_then(|data| data.get("notifications"))
            .and_then(|notifications| notifications.as_array())
            .cloned()
            .unwrap_or_default())
    }

    pub async fn get_remote_device(&self) -> Result<Option<RemoteDevicePayload>> {
        let body = self.request("GET", "/get_remote_device", None).await?;
        let resp: serde_json::Value = serde_json::from_str(&body)?;
        if resp.get("code").and_then(|c| c.as_i64()) == Some(0)
            && let Some(data_str) = resp.get("data").and_then(|d| d.as_str())
        {
            let dev: RemoteDevicePayload = serde_json::from_str(data_str)?;
            return Ok(Some(dev));
        }
        Ok(None)
    }

    pub async fn get_qr_info(&self) -> Result<String> {
        let body = self.request("GET", "/get_qr_info", None).await?;
        let resp: serde_json::Value = serde_json::from_str(&body)?;
        if let Some(data_str) = resp.get("data").and_then(|d| d.as_str()) {
            Ok(data_str.to_string())
        } else {
            Ok(body)
        }
    }

    pub async fn accept_connection(
        &self,
        device_address: &str,
        connection_id: &str,
    ) -> Result<bool> {
        let req = serde_json::json!({
            "device_address": device_address,
            "connection_id": connection_id,
        });
        let body = self
            .request("POST", "/accept_connection", Some(&req.to_string()))
            .await?;
        let resp: serde_json::Value = serde_json::from_str(&body)?;
        Ok(resp.get("code").and_then(|c| c.as_i64()) == Some(0))
    }

    pub async fn reject_connection(
        &self,
        device_address: &str,
        connection_id: &str,
    ) -> Result<bool> {
        let req = serde_json::json!({
            "device_address": device_address,
            "connection_id": connection_id,
        });
        let body = self
            .request("POST", "/reject_connection", Some(&req.to_string()))
            .await?;
        let resp: serde_json::Value = serde_json::from_str(&body)?;
        Ok(resp.get("code").and_then(|c| c.as_i64()) == Some(0))
    }

    /// Start the authenticated cast bus. A successful response only means that
    /// the daemon is listening; callers must wait for connection_ids and media
    /// engine events before reporting a picture.
    pub async fn cast_start(&self, device_id: &str, audio_enabled: bool) -> Result<CastStatus> {
        let body = self
            .control_request(
                "POST",
                "/cast/start",
                Some(
                    &serde_json::json!({
                        "device_id": device_id,
                        "audio_enabled": audio_enabled,
                    })
                    .to_string(),
                ),
            )
            .await?;
        parse_cast_status(&body)
    }

    pub async fn cast_status(&self, device_id: &str) -> Result<CastStatus> {
        let body = self
            .control_request(
                "POST",
                "/cast/status",
                Some(&serde_json::json!({"device_id": device_id}).to_string()),
            )
            .await?;
        parse_cast_status(&body)
    }

    pub async fn cast_stop(&self, device_id: &str) -> Result<()> {
        let body = self
            .control_request(
                "POST",
                "/cast/stop",
                Some(&serde_json::json!({"device_id": device_id}).to_string()),
            )
            .await?;
        ensure_ok(&body)
    }

    pub async fn cast_send(
        &self,
        device_id: &str,
        connection_id: u64,
        payload: &serde_json::Value,
    ) -> Result<()> {
        let body = self
            .control_request(
                "POST",
                "/cast/send",
                Some(
                    &serde_json::json!({
                        "device_id": device_id,
                        "connection_id": connection_id,
                        "payload": payload,
                    })
                    .to_string(),
                ),
            )
            .await?;
        ensure_ok(&body)
    }

    /// Polls one bounded item from a cast connection. A null payload is a
    /// normal no-message result and is not an error.
    pub async fn cast_receive(
        &self,
        device_id: &str,
        connection_id: u64,
    ) -> Result<Option<CastIncoming>> {
        Ok(self
            .cast_receive_batch(device_id, connection_id, 1)
            .await?
            .into_iter()
            .next())
    }

    /// Fetch up to `max` queued messages in one IPC round trip. A peer sends its
    /// SDP answer beside dozens of ICE candidates, so one-per-call polling put
    /// the answer seconds behind them.
    pub async fn cast_receive_batch(
        &self,
        device_id: &str,
        connection_id: u64,
        max: usize,
    ) -> Result<Vec<CastIncoming>> {
        let body = self
            .control_request(
                "POST",
                "/cast/receive",
                Some(
                    &serde_json::json!({
                        "device_id": device_id,
                        "connection_id": connection_id,
                        "max": max,
                    })
                    .to_string(),
                ),
            )
            .await?;
        let response: serde_json::Value =
            serde_json::from_str(&body).localized("diagnostics.client.cast_receive_invalid")?;
        if response.get("code").and_then(|v| v.as_i64()) != Some(0) {
            return Err(diagnostic::remote_error(
                response
                    .get("msg")
                    .and_then(|v| v.as_str())
                    .map(str::to_owned),
                "diagnostics.client.cast_receive_failed",
            ));
        }
        let payloads = response
            .get("data")
            .and_then(|data| data.get("payloads"))
            .and_then(|value| value.as_array())
            .cloned()
            .unwrap_or_default();
        payloads
            .into_iter()
            .map(|payload| serde_json::from_value(payload).map_err(Into::into))
            .collect()
    }

    pub async fn cast_configure(
        &self,
        device_id: &str,
        connection_id: u64,
        width: u32,
        fps: u32,
    ) -> Result<()> {
        let body = self
            .control_request(
                "POST",
                "/cast/configure",
                Some(
                    &serde_json::json!({
                        "device_id": device_id,
                        "connection_id": connection_id,
                        "width": width,
                        "fps": fps,
                    })
                    .to_string(),
                ),
            )
            .await?;
        ensure_ok(&body)
    }
    pub async fn expand_cast_start(
        &self,
        device_id: &str,
        mode: Option<u8>,
    ) -> Result<ExpandCastStatus> {
        let mut request = serde_json::json!({"device_id": device_id});
        if let Some(mode) = mode {
            request["mode"] = mode.into();
        }
        let body = self
            .control_request("POST", "/expand_cast/start", Some(&request.to_string()))
            .await?;
        parse_expand_cast_status(&body)
    }

    pub async fn expand_cast_status(&self, device_id: &str) -> Result<ExpandCastStatus> {
        let body = self
            .control_request(
                "POST",
                "/expand_cast/status",
                Some(&serde_json::json!({"device_id": device_id}).to_string()),
            )
            .await?;
        parse_expand_cast_status(&body)
    }

    pub async fn expand_cast_stop(&self, device_id: &str) -> Result<()> {
        let body = self
            .control_request(
                "POST",
                "/expand_cast/stop",
                Some(&serde_json::json!({"device_id": device_id}).to_string()),
            )
            .await?;
        ensure_ok(&body)
    }

    pub async fn expand_cast_send(
        &self,
        device_id: &str,
        connection_id: u64,
        payload: &serde_json::Value,
    ) -> Result<()> {
        let body = self
            .control_request(
                "POST",
                "/expand_cast/send",
                Some(
                    &serde_json::json!({
                        "device_id": device_id,
                        "connection_id": connection_id,
                        "payload": payload,
                    })
                    .to_string(),
                ),
            )
            .await?;
        ensure_ok(&body)
    }

    pub async fn expand_cast_receive(
        &self,
        device_id: &str,
        connection_id: u64,
        max: usize,
    ) -> Result<Vec<serde_json::Value>> {
        let body = self
            .control_request(
                "POST",
                "/expand_cast/receive",
                Some(
                    &serde_json::json!({
                        "device_id": device_id,
                        "connection_id": connection_id,
                        "max": max,
                    })
                    .to_string(),
                ),
            )
            .await?;
        let response: serde_json::Value =
            serde_json::from_str(&body).localized("diagnostics.client.expand_receive_invalid")?;
        if response.get("code").and_then(|v| v.as_i64()) != Some(0) {
            let message = response
                .get("message")
                .and_then(|v| v.as_str())
                .map(str::to_owned);
            return Err(diagnostic::remote_error(
                message,
                "diagnostics.client.expand_receive_rejected",
            ));
        }
        let messages = response
            .get("data")
            .and_then(|d| d.get("messages"))
            .and_then(|m| m.as_array())
            .cloned()
            .unwrap_or_default();
        Ok(messages)
    }
    pub async fn kms_start(
        &self,
        device_id: &str,
        width: u32,
        height: u32,
        direction: u8,
    ) -> Result<()> {
        self.control_request("POST", "/kms/start", Some(&serde_json::json!({
            "device_id": device_id, "width": width, "height": height, "direction": direction,
        }).to_string())).await?;
        Ok(())
    }

    pub async fn kms_status(&self, device_id: &str) -> Result<KmsStatus> {
        let body = self
            .control_request(
                "POST",
                "/kms/status",
                Some(&serde_json::json!({"device_id": device_id}).to_string()),
            )
            .await?;
        let response: serde_json::Value = serde_json::from_str(&body)?;
        serde_json::from_value(
            response
                .get("data")
                .localized("diagnostics.client.kms_status_data_missing")?
                .clone(),
        )
        .localized("diagnostics.client.kms_status_invalid")
    }

    pub async fn kms_receive(
        &self,
        device_id: &str,
        connection_id: u64,
    ) -> Result<Option<(f64, f64)>> {
        #[derive(serde::Deserialize)]
        struct CrossBack {
            pct_x: f64,
            pct_y: f64,
        }
        #[derive(serde::Deserialize)]
        struct Data {
            cross_back: Option<CrossBack>,
        }
        let body = self
            .control_request(
                "POST",
                "/kms/receive",
                Some(
                    &serde_json::json!({
                        "device_id": device_id, "connection_id": connection_id,
                    })
                    .to_string(),
                ),
            )
            .await?;
        let response: serde_json::Value = serde_json::from_str(&body)?;
        let data: Data = serde_json::from_value(
            response
                .get("data")
                .localized("diagnostics.client.kms_receive_data_missing")?
                .clone(),
        )?;
        match data.cross_back {
            Some(position) if position.pct_x.is_finite() && position.pct_y.is_finite() => {
                Ok(Some((position.pct_x, position.pct_y)))
            }
            Some(_) => Err(diagnostic::error("diagnostics.client.kms_return_invalid")),
            None => Ok(None),
        }
    }

    pub async fn kms_input(
        &self,
        device_id: &str,
        connection_id: u64,
        event: &oplus_connect_daemon::kms::input::InputEvent,
    ) -> Result<()> {
        self.control_request(
            "POST",
            "/kms/input",
            Some(
                &serde_json::json!({
                    "device_id": device_id, "connection_id": connection_id, "event": event,
                })
                .to_string(),
            ),
        )
        .await?;
        Ok(())
    }

    pub async fn kms_release(&self, device_id: &str, connection_id: u64) -> Result<()> {
        self.control_request(
            "POST",
            "/kms/release",
            Some(
                &serde_json::json!({"device_id": device_id, "connection_id": connection_id})
                    .to_string(),
            ),
        )
        .await?;
        Ok(())
    }

    pub async fn kms_stop(&self, device_id: &str) -> Result<()> {
        self.control_request(
            "POST",
            "/kms/stop",
            Some(&serde_json::json!({"device_id": device_id}).to_string()),
        )
        .await?;
        Ok(())
    }

    /// Runs on TOKIO_RT. The caller owns any staged images until this returns;
    /// a daemon accepting `staged_images` acquires its own links before queuing.
    pub(crate) async fn send_files(
        &self,
        device_id: &str,
        paths: &[PathBuf],
        staged_images: bool,
    ) -> Result<String, FileSendError> {
        let socket = self.socket().map_err(FileSendError::NotSubmitted)?;
        let body =
            file_send_body(device_id, paths, staged_images).map_err(FileSendError::NotSubmitted)?;
        let value = file_rpc(&socket, "POST", "/file/send", &body).await?;
        file_task_id(&value)
    }

    pub async fn cancel_file_transfer(&self, task_id: &str) -> Result<()> {
        let req = serde_json::json!({ "task_id": task_id });
        self.file_request("POST", "/file/cancel", Some(req.to_string()))
            .await?;
        Ok(())
    }

    pub async fn delete_notification(&self, key: &str) -> Result<()> {
        let body = serde_json::json!({ "key": key }).to_string();
        self.control_request("POST", "/notifications/delete", Some(&body))
            .await?;
        Ok(())
    }

    pub async fn clear_notifications(&self) -> Result<()> {
        self.control_request("POST", "/notifications/clear", None)
            .await?;
        Ok(())
    }

    pub async fn set_notification_blocklist(&self, packages: &[String]) -> Result<()> {
        let body = serde_json::json!({ "packages": packages }).to_string();
        self.control_request("POST", "/notifications/blocklist", Some(&body))
            .await?;
        Ok(())
    }

    pub async fn set_download_dir(&self, download_dir: Option<&str>) -> Result<String> {
        let req = serde_json::json!({ "download_dir": download_dir });
        let value = self
            .file_request("POST", "/file/download_dir", Some(req.to_string()))
            .await?;
        value
            .get("data")
            .and_then(|d| d.get("download_dir"))
            .and_then(|dir| dir.as_str())
            .map(str::to_string)
            .ok_or_else(|| anyhow::anyhow!("Missing download_dir in /file/download_dir response"))
    }

    pub async fn get_file_transfers(&self) -> Result<FileTransfersSnapshot> {
        let mut value = self.file_request("GET", "/file/transfers", None).await?;
        let data = value
            .get_mut("data")
            .map(serde_json::Value::take)
            .ok_or_else(|| anyhow::anyhow!("Missing data in /file/transfers response"))?;
        serde_json::from_value(data).context("Malformed /file/transfers response")
    }

    async fn file_request(
        &self,
        method: &str,
        path: &str,
        body: Option<String>,
    ) -> Result<serde_json::Value> {
        let socket_path = self.socket()?;
        let method = method.to_string();
        let path = path.to_string();
        let body = body.unwrap_or_default();
        crate::TOKIO_RT
            .spawn(async move {
                file_rpc(&socket_path, &method, &path, &body)
                    .await
                    .map_err(FileSendError::into_error)
            })
            .await?
    }

    // Cast and KMS workers run on TOKIO_RT. Unlike the legacy UI RPC adapter this
    // socket is dropped on cancellation, and its deadline covers the daemon's
    // 15-second command deadline without occupying a blocking worker.
    async fn control_request(
        &self,
        method: &str,
        path: &str,
        body: Option<&str>,
    ) -> Result<String> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        tokio::time::timeout(Duration::from_secs(17), async {
            let mut stream = tokio::net::UnixStream::connect(self.socket()?)
                .await
                .localized("diagnostics.client.socket_connect_failed")?;
            let body = body.unwrap_or("");
            let request = format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            stream.write_all(request.as_bytes()).await?;
            let mut response = Vec::new();
            stream.take(8 * 1024 * 1024 + 1).read_to_end(&mut response).await?;
            if response.len() > 8 * 1024 * 1024 { return Err(diagnostic::error("diagnostics.client.response_too_large")); }
            let response = String::from_utf8(response).localized("diagnostics.client.response_invalid")?;
            let (_, body) = response.split_once("\r\n\r\n").localized("diagnostics.client.response_invalid")?;
            // Cast endpoints must return a structured success, never treat a
            // truncated or non-JSON response as a successful send or stop.
            let value: serde_json::Value = serde_json::from_str(body).localized("diagnostics.client.response_invalid")?;
            let code = value["code"].as_i64().localized("diagnostics.client.result_code_missing")?;
            if code != 0 {
                return Err(CastRequestRejected(value["msg"].as_str().map(str::to_owned)).into());
            }
            Ok(body.to_owned())
        }).await.localized("diagnostics.client.request_timeout")?
    }
}

fn file_send_body(device_id: &str, paths: &[PathBuf], staged: bool) -> Result<String> {
    // Never serialize clipboard paths as ordinary `paths`. Even a legacy
    // daemon ignoring unknown keys cannot accept them without adopting them.
    #[derive(serde::Serialize)]
    struct Request<'a> {
        device_id: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        paths: Option<&'a [PathBuf]>,
        #[serde(skip_serializing_if = "Option::is_none")]
        staged_images: Option<&'a [PathBuf]>,
    }
    Ok(serde_json::to_string(&Request {
        device_id,
        paths: (!staged).then_some(paths),
        staged_images: staged.then_some(paths),
    })?)
}

fn file_task_id(value: &serde_json::Value) -> Result<String, FileSendError> {
    value["data"]["task_id"]
        .as_str()
        .filter(|id| !id.trim().is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            FileSendError::Unconfirmed(anyhow::anyhow!("Missing task_id in /file/send response"))
        })
}

async fn file_rpc(
    socket: &Path,
    method: &str,
    path: &str,
    body: &str,
) -> Result<serde_json::Value, FileSendError> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut submitted = false;
    let result = tokio::time::timeout(Duration::from_secs(15), async {
        let mut stream = tokio::net::UnixStream::connect(socket)
            .await
            .with_context(|| format!("{socket:?}"))
            .localized("diagnostics.client.socket_connect_failed")?;
        let req = format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(req.as_bytes()).await?;
        // The server requires the full Content-Length. From here on, a lost
        // response is not a rejection and must never trigger an automatic retry.
        submitted = true;
        let mut response = Vec::new();
        stream.take(4 * 1024 * 1024 + 1).read_to_end(&mut response).await?;
        if response.len() > 4 * 1024 * 1024 {
            anyhow::bail!("File transfer IPC response is too large");
        }
        let response = std::str::from_utf8(&response)?;
        let (_, body) = response.split_once("\r\n\r\n").context("Incomplete file transfer response")?;
        let value: serde_json::Value = serde_json::from_str(body).context("Daemon returned an invalid response")?;
        let code = value["code"].as_i64().context("Missing file transfer result code")?;
        Ok((code, value))
    })
    .await
    .context("File transfer IPC request timed out")
    .and_then(|result| result);
    let (code, value) = result.map_err(|error| {
        if submitted {
            FileSendError::Unconfirmed(error)
        } else {
            FileSendError::NotSubmitted(error)
        }
    })?;
    if code != 0 {
        let msg = value["msg"]
            .as_str()
            .unwrap_or("File transfer request rejected");
        return Err(FileSendError::Rejected(anyhow::anyhow!("{msg}")));
    }
    Ok(value)
}

fn parse_cast_status(body: &str) -> Result<CastStatus> {
    let response: serde_json::Value =
        serde_json::from_str(body).localized("diagnostics.client.cast_status_invalid")?;
    if response.get("code").and_then(|v| v.as_i64()) != Some(0) {
        return Err(diagnostic::remote_error(
            response
                .get("msg")
                .and_then(|v| v.as_str())
                .map(str::to_owned),
            "diagnostics.client.cast_request_failed",
        ));
    }
    Ok(serde_json::from_value(
        response.get("data").cloned().unwrap_or_default(),
    )?)
}
fn parse_expand_cast_status(body: &str) -> Result<ExpandCastStatus> {
    let response: serde_json::Value =
        serde_json::from_str(body).localized("diagnostics.client.expand_status_invalid")?;
    if response.get("code").and_then(|v| v.as_i64()) != Some(0) {
        let message = response
            .get("message")
            .or_else(|| response.get("msg"))
            .and_then(|v| v.as_str())
            .map(str::to_owned);
        return Err(diagnostic::remote_error(
            message,
            "diagnostics.client.expand_request_rejected",
        ));
    }
    let data = response
        .get("data")
        .cloned()
        .localized("diagnostics.client.expand_status_data_missing")?;
    serde_json::from_value(data).localized("diagnostics.client.expand_status_payload_invalid")
}

/// IPC routes answer with `{"code":0,"msg":"success"}`; older ones used
/// `status`. A successful request must not surface as a connection failure.
fn ensure_ok(body: &str) -> Result<()> {
    let value: serde_json::Value =
        serde_json::from_str(body).localized("diagnostics.client.ack_invalid")?;
    let code = value
        .get("code")
        .or_else(|| value.get("status"))
        .and_then(|code| code.as_i64());
    if code == Some(0) {
        return Ok(());
    }
    Err(diagnostic::remote_error(
        value
            .get("msg")
            .and_then(|msg| msg.as_str())
            .map(str::to_owned),
        "diagnostics.client.connection_rejected",
    ))
}

fn validate_runtime_dir(dir: &Path) -> bool {
    use std::path::Component;
    if !dir.is_absolute()
        || dir
            .components()
            .any(|part| matches!(part, Component::ParentDir))
    {
        return false;
    }
    let mut prefix = PathBuf::new();
    for component in dir.components() {
        prefix.push(component);
        match std::fs::symlink_metadata(&prefix) {
            Ok(metadata) if metadata.file_type().is_dir() => {}
            _ => return false,
        }
    }
    use std::os::unix::fs::MetadataExt;
    match std::fs::symlink_metadata(dir) {
        Ok(metadata) => metadata.mode() & 0o077 == 0 && metadata.uid() == current_uid(),
        Err(_) => false,
    }
}

fn current_uid() -> u32 {
    // SAFETY: geteuid takes no pointers and has no preconditions.
    unsafe { libc::geteuid() }
}

/// Percent-encodes a peer-supplied value so it cannot add query parameters.
fn encode_query_value(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                encoded.push(char::from(byte))
            }
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::{
        FileSendError, encode_query_value, ensure_ok, file_rpc, file_send_body, file_task_id,
        validate_runtime_dir,
    };
    use std::path::{Path, PathBuf};

    #[test]
    fn legacy_path_only_daemons_cannot_accept_staged_images() {
        // Deliberately more permissive than the previous daemon, which also
        // had deny_unknown_fields. The required paths key must still be absent.
        #[derive(serde::Deserialize)]
        struct LegacyRequest {
            device_id: Option<String>,
            paths: Vec<String>,
            #[serde(default)]
            cleanup_after_send: bool,
        }
        let paths = [PathBuf::from("/private/screenshot.png")];
        let image = file_send_body("peer", &paths, true).unwrap();
        assert!(serde_json::from_str::<LegacyRequest>(&image).is_err());
        let ordinary = file_send_body("peer", &paths, false).unwrap();
        let request: LegacyRequest = serde_json::from_str(&ordinary).unwrap();
        assert_eq!(request.device_id.as_deref(), Some("peer"));
        assert_eq!(request.paths, ["/private/screenshot.png"]);
        assert!(!request.cleanup_after_send);
    }

    #[tokio::test]
    async fn send_distinguishes_no_submission_rejection_and_lost_reply() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("rpc");
        let send = || async {
            file_rpc(&socket, "POST", "/file/send", "{}")
                .await
                .and_then(|value| file_task_id(&value))
        };
        assert!(matches!(send().await, Err(FileSendError::NotSubmitted(_))));
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        for reply in [
            "",
            "{",
            "{}",
            r#"{"code":0}"#,
            r#"{"code":409,"msg":"offline"}"#,
            r#"{"code":0,"data":{"task_id":"17"}}"#,
        ] {
            let server = async {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n{}") {
                    let mut buf = [0; 128];
                    let count = stream.read(&mut buf).await.unwrap();
                    assert_ne!(count, 0);
                    request.extend_from_slice(&buf[..count]);
                }
                if !reply.is_empty() {
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{reply}",
                        reply.len()
                    );
                    stream.write_all(response.as_bytes()).await.unwrap();
                }
            };
            let (result, ()) = tokio::join!(send(), server);
            if reply.contains("offline") {
                assert!(matches!(result, Err(FileSendError::Rejected(_))));
            } else if reply.contains("task_id") {
                assert_eq!(result.unwrap(), "17");
            } else {
                assert!(matches!(result, Err(FileSendError::Unconfirmed(_))));
            }
        }
    }

    #[test]
    fn success_response_is_not_an_error() {
        assert!(ensure_ok(r#"{"code":0,"msg":"success"}"#).is_ok());
        assert!(ensure_ok(r#"{"status":0}"#).is_ok());
    }

    #[test]
    fn malformed_or_missing_acknowledgements_are_not_success() {
        for body in ["", "not json", "{}", r#"{"msg":"success"}"#] {
            assert!(ensure_ok(body).is_err(), "accepted {body:?}");
        }
    }

    #[test]
    fn error_response_carries_the_message() {
        let error = ensure_ok(r#"{"code":400,"msg":"invalid ip"}"#).unwrap_err();
        assert!(error.to_string().contains("invalid ip"));
    }

    #[test]
    fn peer_supplied_query_values_cannot_add_parameters() {
        assert_eq!(encode_query_value("AA:BB&ip=evil"), "AA%3ABB%26ip%3Devil");
        assert_eq!(encode_query_value("C7 7C"), "C7%207C");
        assert_eq!(encode_query_value("plain-id_1.2~3"), "plain-id_1.2~3");
    }

    #[test]
    fn only_owner_only_real_directories_are_accepted() {
        use std::fs;
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

        let base = fs::canonicalize(std::env::temp_dir()).unwrap();
        let temporary = tempfile::Builder::new()
            .prefix("oplus-ipc-")
            .tempdir_in(base)
            .unwrap();
        let root = temporary.path();
        let private = root.join("private");
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&private)
            .unwrap();
        assert!(validate_runtime_dir(&private));

        fs::set_permissions(&private, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!validate_runtime_dir(&private));
        fs::set_permissions(&private, fs::Permissions::from_mode(0o700)).unwrap();

        let link = root.join("link");
        std::os::unix::fs::symlink(&private, &link).unwrap();
        assert!(!validate_runtime_dir(&link));
        let through_link = link.join("nested");
        assert!(!validate_runtime_dir(&through_link));

        assert!(!validate_runtime_dir(Path::new("relative/dir")));
        assert!(!validate_runtime_dir(Path::new("/tmp/../tmp")));
        assert!(!validate_runtime_dir(Path::new("/tmp")));
    }
}
