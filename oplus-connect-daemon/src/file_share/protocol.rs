//! O+ Connect OPPO Share control-message codec and minimal RFC 6455 WebSocket
//! framing for the TLS file-transfer channel.
//!
//! Control frames are WebSocket text messages shaped as:
//! `<kind>:<id>:<taskName>?<json>`
//! where `kind` is `action` or `ack`, `id` is an integer, and `taskName` is one
//! of `sendRequest`, `downloadRequest`, `cancel`, `status`, `versionNegotiation`.

use base64::Engine as _;
use getrandom::SysRng;
use rand_core::{Rng, UnwrapErr};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha1_smol::Sha1;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const COLON: char = ':';
pub const MASK: char = '?';
const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const MAX_WS_MESSAGE: usize = 16 << 20;
const MAX_HTTP_HEAD: usize = 16_384;

pub mod version {
    pub const LOCAL: i32 = 4;
    pub const DEFAULT_DEVICE: i32 = 2;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum Status {
    Success = 1,
    Failure = 2,
    Cancel = 3,
    Timeout = 4,
    FileCancel = 100,
    FileSuccess = 101,
}

impl Status {
    pub fn code(self) -> i32 {
        self as i32
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskName {
    SendRequest,
    DownloadRequest,
    Cancel,
    Status,
    VersionNegotiation,
}

impl TaskName {
    pub fn as_str(self) -> &'static str {
        match self {
            TaskName::SendRequest => "sendRequest",
            TaskName::DownloadRequest => "downloadRequest",
            TaskName::Cancel => "cancel",
            TaskName::Status => "status",
            TaskName::VersionNegotiation => "versionNegotiation",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "sendRequest" => TaskName::SendRequest,
            "downloadRequest" => TaskName::DownloadRequest,
            "cancel" => TaskName::Cancel,
            "status" => TaskName::Status,
            "versionNegotiation" => TaskName::VersionNegotiation,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnvelopeKind {
    Action,
    Ack,
}

impl EnvelopeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            EnvelopeKind::Action => "action",
            EnvelopeKind::Ack => "ack",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "action" => Some(EnvelopeKind::Action),
            "ack" => Some(EnvelopeKind::Ack),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Envelope {
    pub kind: EnvelopeKind,
    pub id: i32,
    pub task: TaskName,
    pub body: Value,
}

impl Envelope {
    pub fn new(kind: EnvelopeKind, id: i32, task: TaskName, body: Value) -> Self {
        Self {
            kind,
            id,
            task,
            body,
        }
    }

    pub fn encode(&self) -> String {
        format!(
            "{}{COLON}{}{COLON}{}{MASK}{}",
            self.kind.as_str(),
            self.id,
            self.task.as_str(),
            self.body
        )
    }

    pub fn parse(frame: &str) -> Result<Self, String> {
        let (head, json) = frame
            .split_once(MASK)
            .ok_or_else(|| "control frame missing '?' mask".to_string())?;
        let mut parts = head.splitn(3, COLON);
        let kind = parts
            .next()
            .and_then(EnvelopeKind::parse)
            .ok_or_else(|| "unknown envelope kind".to_string())?;
        let id = parts
            .next()
            .and_then(|s| s.parse::<i32>().ok())
            .ok_or_else(|| "invalid envelope id".to_string())?;
        let task = parts
            .next()
            .and_then(TaskName::parse)
            .ok_or_else(|| "unknown task name".to_string())?;
        let body = if json.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(json).map_err(|e| format!("invalid JSON body: {e}"))?
        };
        Ok(Self {
            kind,
            id,
            task,
            body,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TransferFile {
    #[serde(rename = "fileId", default)]
    pub file_id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub size: i64,
    #[serde(rename = "mimeType", default)]
    pub mime_type: String,
    #[serde(rename = "filePath", default)]
    pub file_path: String,
    #[serde(rename = "isFolder", alias = "isfolder", default)]
    pub is_folder: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DownloadFileInfo {
    #[serde(rename = "taskId")]
    pub task_id: String,
    #[serde(rename = "senderId", default)]
    pub sender_id: String,
    #[serde(rename = "senderName", default)]
    pub sender_name: String,
    #[serde(rename = "fileName", default)]
    pub file_name: String,
    #[serde(rename = "mimeType", default)]
    pub mime_type: String,
    #[serde(rename = "fileCount", default)]
    pub file_count: i32,
    #[serde(rename = "totalSize", default)]
    pub total_size: i64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub thumbnail: String,
    #[serde(rename = "thumbnail_height", default)]
    pub thumbnail_height: i32,
    #[serde(rename = "thumbnail_width", default)]
    pub thumbnail_width: i32,
    #[serde(rename = "file", default)]
    pub files: Vec<TransferFile>,
}

/// Computes `Sec-WebSocket-Accept` from `Sec-WebSocket-Key` per RFC 6455.
pub fn websocket_accept_key(client_key: &str) -> String {
    let mut hasher = Sha1::new();
    hasher.update(client_key.trim().as_bytes());
    hasher.update(WS_GUID.as_bytes());
    base64::engine::general_purpose::STANDARD.encode(hasher.digest().bytes())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsMessage {
    Text(String),
    Binary(Vec<u8>),
    Ping(Vec<u8>),
    Pong(Vec<u8>),
    Close,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WsRole {
    Client,
    Server,
}

/// Minimal async RFC 6455 WebSocket stream over any `AsyncRead + AsyncWrite`.
pub struct WsStream<S> {
    io: S,
    role: WsRole,
    frag_opcode: Option<u8>,
    frag_buf: Vec<u8>,
}

impl<S: AsyncRead + AsyncWrite + Unpin> WsStream<S> {
    pub fn from_upgraded(io: S, role: WsRole) -> Self {
        Self {
            io,
            role,
            frag_opcode: None,
            frag_buf: Vec::new(),
        }
    }

    /// Performs an HTTP/1.1 WebSocket client upgrade on `io`.
    pub async fn connect_client(mut io: S, host_header: &str, path: &str) -> std::io::Result<Self> {
        let mut nonce = [0u8; 16];
        UnwrapErr(SysRng).fill_bytes(&mut nonce);
        let key = base64::engine::general_purpose::STANDARD.encode(nonce);
        let expected_accept = websocket_accept_key(&key);

        let req = format!(
            "GET {path} HTTP/1.1\r\n\
             Host: {host_header}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: {key}\r\n\
             Sec-WebSocket-Version: 13\r\n\r\n"
        );
        io.write_all(req.as_bytes()).await?;
        io.flush().await?;

        let head = read_http_head(&mut io).await?;
        let head_str = String::from_utf8_lossy(&head);
        let status_line = head_str.lines().next().unwrap_or("");
        if !status_line.contains(" 101 ") && !status_line.ends_with(" 101") {
            return Err(std::io::Error::other(format!(
                "WebSocket upgrade rejected: {status_line}"
            )));
        }
        let accept = head_str.lines().find_map(|line| {
            let (k, v) = line.split_once(':')?;
            k.trim()
                .eq_ignore_ascii_case("sec-websocket-accept")
                .then(|| v.trim().to_string())
        });
        if accept.as_deref() != Some(expected_accept.as_str()) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "invalid Sec-WebSocket-Accept header",
            ));
        }
        Ok(Self::from_upgraded(io, WsRole::Client))
    }

    /// Writes the HTTP/1.1 `101 Switching Protocols` server upgrade response.
    pub async fn accept_server(mut io: S, client_key: &str) -> std::io::Result<Self> {
        let accept = websocket_accept_key(client_key);
        let resp = format!(
            "HTTP/1.1 101 Switching Protocols\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Accept: {accept}\r\n\r\n"
        );
        io.write_all(resp.as_bytes()).await?;
        io.flush().await?;
        Ok(Self::from_upgraded(io, WsRole::Server))
    }

    pub async fn send_text(&mut self, text: &str) -> std::io::Result<()> {
        self.write_frame(0x1, text.as_bytes()).await
    }

    pub async fn send_pong(&mut self, payload: &[u8]) -> std::io::Result<()> {
        self.write_frame(0xA, payload).await
    }

    pub async fn send_close(&mut self) -> std::io::Result<()> {
        self.write_frame(0x8, &[]).await
    }

    async fn write_frame(&mut self, opcode: u8, payload: &[u8]) -> std::io::Result<()> {
        let mask_bit: u8 = if self.role == WsRole::Client { 0x80 } else { 0 };
        let mut header = Vec::with_capacity(14);
        header.push(0x80 | (opcode & 0x0f));
        let len = payload.len();
        if len < 126 {
            header.push(mask_bit | (len as u8));
        } else if len <= u16::MAX as usize {
            header.push(mask_bit | 126);
            header.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            header.push(mask_bit | 127);
            header.extend_from_slice(&(len as u64).to_be_bytes());
        }

        if self.role == WsRole::Client {
            let mut mask = [0u8; 4];
            UnwrapErr(SysRng).fill_bytes(&mut mask);
            header.extend_from_slice(&mask);
            self.io.write_all(&header).await?;
            let mut masked = payload.to_vec();
            for (idx, byte) in masked.iter_mut().enumerate() {
                *byte ^= mask[idx & 3];
            }
            self.io.write_all(&masked).await?;
        } else {
            self.io.write_all(&header).await?;
            self.io.write_all(payload).await?;
        }
        self.io.flush().await
    }

    /// Reads the next complete WebSocket message (reassembling fragmented text/binary).
    pub async fn recv(&mut self) -> std::io::Result<Option<WsMessage>> {
        loop {
            let mut head = [0u8; 2];
            match self.io.read_exact(&mut head).await {
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
                Err(error) => return Err(error),
            }
            let fin = head[0] & 0x80 != 0;
            let opcode = head[0] & 0x0f;
            let masked = head[1] & 0x80 != 0;
            let len7 = head[1] & 0x7f;

            let payload_len: usize = match len7 {
                0..=125 => len7 as usize,
                126 => {
                    let mut ext = [0u8; 2];
                    self.io.read_exact(&mut ext).await?;
                    u16::from_be_bytes(ext) as usize
                }
                127 => {
                    let mut ext = [0u8; 8];
                    self.io.read_exact(&mut ext).await?;
                    let raw = u64::from_be_bytes(ext);
                    usize::try_from(raw).map_err(|_| {
                        std::io::Error::new(std::io::ErrorKind::InvalidData, "frame too large")
                    })?
                }
                _ => unreachable!(),
            };
            if payload_len > MAX_WS_MESSAGE
                || self.frag_buf.len().saturating_add(payload_len) > MAX_WS_MESSAGE
            {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "WebSocket message exceeds size limit",
                ));
            }
            let mask = if masked {
                let mut m = [0u8; 4];
                self.io.read_exact(&mut m).await?;
                Some(m)
            } else {
                None
            };
            let mut payload = vec![0u8; payload_len];
            if payload_len > 0 {
                self.io.read_exact(&mut payload).await?;
            }
            if let Some(m) = mask {
                for (idx, byte) in payload.iter_mut().enumerate() {
                    *byte ^= m[idx & 3];
                }
            }

            match opcode {
                // Control frames may be interleaved with fragmented data frames.
                0x8 => return Ok(Some(WsMessage::Close)),
                0x9 => return Ok(Some(WsMessage::Ping(payload))),
                0xA => return Ok(Some(WsMessage::Pong(payload))),
                0x1 | 0x2 => {
                    if self.frag_opcode.is_some() {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            "unexpected new data frame while fragmented message is in progress",
                        ));
                    }
                    if fin {
                        return Ok(Some(if opcode == 0x1 {
                            WsMessage::Text(String::from_utf8_lossy(&payload).into_owned())
                        } else {
                            WsMessage::Binary(payload)
                        }));
                    }
                    self.frag_opcode = Some(opcode);
                    self.frag_buf = payload;
                }
                0x0 => {
                    let Some(initial) = self.frag_opcode else {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            "unexpected WebSocket continuation frame",
                        ));
                    };
                    self.frag_buf.extend_from_slice(&payload);
                    if fin {
                        self.frag_opcode = None;
                        let data = std::mem::take(&mut self.frag_buf);
                        return Ok(Some(if initial == 0x1 {
                            WsMessage::Text(String::from_utf8_lossy(&data).into_owned())
                        } else {
                            WsMessage::Binary(data)
                        }));
                    }
                }
                other => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("unsupported WebSocket opcode {other:#x}"),
                    ));
                }
            }
        }
    }
}

/// Reads an HTTP/1.1 header block terminated by `\r\n\r\n`, capped at 16 KiB.
pub async fn read_http_head<R: AsyncRead + Unpin>(reader: &mut R) -> std::io::Result<Vec<u8>> {
    let mut head = Vec::with_capacity(512);
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        let n = reader.read(&mut byte).await?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "EOF before end of HTTP headers",
            ));
        }
        head.push(byte[0]);
        if head.len() > MAX_HTTP_HEAD {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "HTTP header block too large",
            ));
        }
    }
    Ok(head)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envelope_round_trip_and_captured_offer() {
        let raw = r#"action:0:downloadRequest?{"taskId":"0d668e0d-de55-40ef-b4f9-58a4b0694652","senderId":"A1B2C3D4E5F6i1Tx","senderName":"OnePlus 15","fileName":"IMG.jpg","mimeType":"image/jpeg","fileCount":1,"totalSize":1234,"file":[{"name":"IMG.jpg","size":1234,"mimeType":"image/jpeg","fileId":"68944f59","isFolder":false}]}"#;
        let env = Envelope::parse(raw).unwrap();
        assert_eq!(env.kind, EnvelopeKind::Action);
        assert_eq!(env.id, 0);
        assert_eq!(env.task, TaskName::DownloadRequest);
        let offer: DownloadFileInfo = serde_json::from_value(env.body.clone()).unwrap();
        assert_eq!(offer.task_id, "0d668e0d-de55-40ef-b4f9-58a4b0694652");
        assert_eq!(offer.files.len(), 1);
        assert_eq!(offer.files[0].file_id, "68944f59");
        assert!(!offer.files[0].is_folder);

        let ack = Envelope::new(
            EnvelopeKind::Ack,
            0,
            TaskName::DownloadRequest,
            serde_json::json!({"taskId": offer.task_id}),
        );
        let parsed = Envelope::parse(&ack.encode()).unwrap();
        assert_eq!(parsed.kind, EnvelopeKind::Ack);
        assert_eq!(parsed.body["taskId"], offer.task_id);
    }

    #[test]
    fn websocket_accept_matches_rfc6455_vector() {
        assert_eq!(
            websocket_accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[tokio::test]
    async fn websocket_client_server_round_trip_small_medium_and_ping() {
        let (client_io, mut server_io) = tokio::io::duplex(256 * 1024);
        let server_task = tokio::spawn(async move {
            let head = read_http_head(&mut server_io).await.unwrap();
            let head_str = String::from_utf8_lossy(&head);
            let key = head_str
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.trim()
                        .eq_ignore_ascii_case("sec-websocket-key")
                        .then(|| v.trim().to_string())
                })
                .unwrap();
            let mut ws = WsStream::accept_server(server_io, &key).await.unwrap();
            let msg1 = ws.recv().await.unwrap().unwrap();
            assert_eq!(msg1, WsMessage::Text("hello".into()));
            let big = "X".repeat(70_000);
            ws.send_text(&big).await.unwrap();
            let msg2 = ws.recv().await.unwrap().unwrap();
            assert_eq!(msg2, WsMessage::Close);
        });

        let mut client = WsStream::connect_client(client_io, "127.0.0.1:46890", "/websocket")
            .await
            .unwrap();
        client.send_text("hello").await.unwrap();
        let reply = client.recv().await.unwrap().unwrap();
        assert_eq!(reply, WsMessage::Text("X".repeat(70_000)));
        client.send_close().await.unwrap();
        server_task.await.unwrap();
    }

    #[tokio::test]
    async fn websocket_preserves_fragmented_message_across_interleaved_ping() {
        let (mut writer_io, reader_io) = tokio::io::duplex(4096);
        let mut ws = WsStream::from_upgraded(reader_io, WsRole::Client);

        // Fragment 1 (FIN=0, opcode=Text): "hel"
        writer_io
            .write_all(&[0x01, 3, b'h', b'e', b'l'])
            .await
            .unwrap();
        // Interleaved Ping (FIN=1, opcode=Ping): "p"
        writer_io.write_all(&[0x89, 1, b'p']).await.unwrap();
        // Fragment 2 (FIN=1, opcode=Continuation): "lo"
        writer_io.write_all(&[0x80, 2, b'l', b'o']).await.unwrap();
        writer_io.flush().await.unwrap();

        assert_eq!(
            ws.recv().await.unwrap(),
            Some(WsMessage::Ping(b"p".to_vec()))
        );
        assert_eq!(
            ws.recv().await.unwrap(),
            Some(WsMessage::Text("hello".into()))
        );
    }
}
