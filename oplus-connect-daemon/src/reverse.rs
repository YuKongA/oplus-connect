//! PC-initiated LAN connection.
//!
//! The device listens for SCP on `10152`; the desktop becomes the SCP client for
//! this direction. After `interact hello` the device opens its data channel back
//! to the port advertised in our `Sync.custom_data`, so the existing panta
//! server and device lifecycle handle the rest.

use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tracing::{debug, info, warn};

use crate::scp::codec::{CMD_ACTIVE_CONNECTION, ScpFrame, write_len_delimited, write_varint_field};
use crate::scp::oobkey::{ETS_STEP_MS, SessionStore, ets_decrypt, ets_encrypt, ets_nonce};
use crate::scp::proto::{
    MSG_HELLO, MSG_OOBKEY_BUILD, MSG_OOBKEY_FINISHED, MSG_OOBKEY_PROCESS, MSG_SYNC,
    MSG_SYNC_SECURE, MSG_UKEY2_FINISHED, MSG_UKEY2_INIT, ScpHelloData, ScpSyncData,
    ScpSyncSecureData, ScpWrapData,
};
use crate::state::{AppState, DeviceInfo};

/// Android listens for reverse SCP connections on this port.
pub const REVERSE_SCP_PORT: u16 = 10152;
const APPROVAL_TIMEOUT: Duration = Duration::from_secs(120);
const STEP_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_FRAME_LEN: usize = 1 << 20;

#[derive(Debug)]
enum ReverseFailure {
    Local {
        code: &'static str,
        message: &'static str,
        detail: Option<String>,
    },
    Raw(String),
}

impl ReverseFailure {
    fn is_ets_auth_failure(&self) -> bool {
        matches!(
            self,
            Self::Local {
                code: "oobkey_ets_invalid",
                detail: Some(detail),
                ..
            } if detail.contains("ets authentication failed")
        )
    }

    const fn local(code: &'static str, message: &'static str) -> Self {
        Self::Local {
            code,
            message,
            detail: None,
        }
    }

    fn with_detail(
        code: &'static str,
        message: &'static str,
        detail: impl std::fmt::Display,
    ) -> Self {
        Self::Local {
            code,
            message,
            detail: Some(detail.to_string()),
        }
    }
}

const APPROVAL_TIMED_OUT: ReverseFailure = ReverseFailure::local(
    "approval_timeout",
    "Timed out waiting for device confirmation",
);
const CONNECTION_REJECTED: ReverseFailure =
    ReverseFailure::local("connection_rejected", "The device rejected the connection");

static CONNECTING: AtomicBool = AtomicBool::new(false);

struct ConnectGuard;

impl Drop for ConnectGuard {
    fn drop(&mut self) {
        CONNECTING.store(false, Ordering::SeqCst);
    }
}

/// Starts one PC-initiated LAN connection on the default reverse SCP port.
pub async fn connect(ip: IpAddr, device_id: String, state: AppState) -> Result<(), String> {
    connect_with_port(ip, REVERSE_SCP_PORT, device_id, state).await
}

/// Starts one PC-initiated LAN connection on a specific peer SCP port.
pub async fn connect_with_port(
    ip: IpAddr,
    port: u16,
    device_id: String,
    state: AppState,
) -> Result<(), String> {
    let port = if port == 0 { REVERSE_SCP_PORT } else { port };
    connect_at_mode(SocketAddr::new(ip, port), device_id, state, false).await
}

/// Zero-click LAN reconnect: requires a cached Oobkey session key (no Ukey2
/// fallback, because Ukey2 makes the phone show a confirmation dialog).
pub async fn connect_oobkey(
    ip: IpAddr,
    port: u16,
    device_id: String,
    state: AppState,
) -> Result<(), String> {
    let port = if port == 0 { REVERSE_SCP_PORT } else { port };
    connect_at_mode(SocketAddr::new(ip, port), device_id, state, true).await
}

#[cfg(test)]
async fn connect_at(addr: SocketAddr, device_id: String, state: AppState) -> Result<(), String> {
    connect_at_mode(addr, device_id, state, false).await
}

async fn connect_at_mode(
    addr: SocketAddr,
    device_id: String,
    state: AppState,
    require_oobkey: bool,
) -> Result<(), String> {
    let mut attempt = connect_inner(addr, &device_id, &state, require_oobkey, false).await;
    if require_oobkey && matches!(&attempt, Err(error) if error.is_ets_auth_failure()) {
        warn!(
            %addr,
            %device_id,
            "Oobkey session key rejected by phone; retrying with official ndsf.db key"
        );
        attempt = connect_inner(addr, &device_id, &state, require_oobkey, true).await;
    }
    let (mut sock, device_name) = match attempt {
        Ok(connected) => connected,
        Err(error) => {
            let (reason, mut data) = match error {
                ReverseFailure::Local {
                    code,
                    message,
                    detail: Some(detail),
                } => (
                    format!("{message}: {detail}"),
                    serde_json::json!({ "reason_code": code, "reason_detail": detail }),
                ),
                ReverseFailure::Local {
                    code,
                    message,
                    detail: None,
                } => (
                    message.to_owned(),
                    serde_json::json!({ "reason_code": code }),
                ),
                ReverseFailure::Raw(reason) => (reason, serde_json::json!({})),
            };
            warn!(%addr, %device_id, %reason, "reverse connect failed");
            data["reason"] = serde_json::json!(reason);
            data["device_id"] = serde_json::json!(device_id);
            broadcast(&state, "connect_failed", data);
            return Err(reason);
        }
    };
    broadcast(
        &state,
        "connect_connected",
        serde_json::json!({ "device_id": device_id, "device_name": device_name }),
    );

    // The panta data channel owns the connection lifetime. Drain the SCP
    // handshake socket in the background so more attempts can start.
    tokio::spawn(async move {
        while read_frame(&mut sock).await.is_ok() {}
        state
            .schedule_device_removal(&device_id, Duration::from_secs(5))
            .await;
    });
    Ok(())
}

async fn load_oobkey_store(force_official: bool) -> std::io::Result<SessionStore> {
    tokio::task::spawn_blocking(move || {
        if force_official {
            SessionStore::import_from_official()
        } else {
            SessionStore::load_or_import()
        }
    })
    .await
    .map_err(std::io::Error::other)?
}

async fn connect_inner(
    addr: SocketAddr,
    device_id: &str,
    state: &AppState,
    require_oobkey: bool,
    force_official_session: bool,
) -> Result<(TcpStream, String), ReverseFailure> {
    if CONNECTING
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err(ReverseFailure::local(
            "busy",
            "Another connection request is in progress",
        ));
    }
    let _guard = ConnectGuard;

    if state
        .devices
        .read()
        .await
        .contains_key(&device_id.to_ascii_uppercase())
    {
        return Err(ReverseFailure::local(
            "already_connected",
            "The device is already connected",
        ));
    }
    let oobkey_store = if require_oobkey {
        Some(
            load_oobkey_store(force_official_session)
                .await
                .map_err(|error| {
                    ReverseFailure::with_detail(
                        "oobkey_session_unavailable",
                        "No cached Oobkey session key",
                        error,
                    )
                })?,
        )
    } else {
        None
    };
    let oobkey = oobkey_store.is_some();

    info!("reverse connect: dialling {}", addr);
    let mut sock = tokio::time::timeout(STEP_TIMEOUT, TcpStream::connect(addr))
        .await
        .map_err(|_| ReverseFailure::local("dial_timeout", "Timed out connecting to the device"))?
        .map_err(|error| {
            ReverseFailure::with_detail("dial_failed", "Could not connect to the device", error)
        })?;

    // Hello
    let hello = ScpHelloData {
        sequence_no: sequence(),
        service_name: "active_connection".into(),
        namespace: "com.heytap.accessory".into(),
        channel: String::new(),
    };
    send(
        &mut sock,
        ScpFrame::new(
            CMD_ACTIVE_CONNECTION,
            ScpWrapData::new(MSG_HELLO, encode_hello(&hello)).encode(),
        ),
    )
    .await?;
    let reply = read(&mut sock, STEP_TIMEOUT).await?;
    expect_wrap(&reply, MSG_HELLO)?;

    // Sync: advertise the port for the peer's data channel.
    let data_port = std::env::var("OPLUS_DATA_PORT")
        .ok()
        .and_then(|value| value.parse::<u16>().ok())
        .unwrap_or(48999);
    let mut custom_data = Vec::new();
    write_varint_field(&mut custom_data, 1, data_port as u64);
    let mut sync = ScpSyncData::new(
        crate::net_utils::hostname(),
        custom_data,
        if oobkey { 11 } else { 6 },
        if oobkey { "93CA67" } else { "000001" },
    );
    sync.key_type = if oobkey { 2 } else { 3 };
    sync.active_trigger_mode = 1;
    send(
        &mut sock,
        ScpFrame::new(
            CMD_ACTIVE_CONNECTION,
            ScpWrapData::new(MSG_SYNC, sync.encode()).encode(),
        ),
    )
    .await?;
    let reply = read(&mut sock, STEP_TIMEOUT).await?;
    let peer = parse_peer_sync(&reply)?;

    let mut oobkey_rotation: Option<(SessionStore, String, String)> = None;
    let (channel, oobkey_mode) = if let Some(mut store) = oobkey_store {
        let (channel, client_salt, server_salt) =
            oobkey_client_handshake(&mut sock, &mut store).await?;
        oobkey_rotation = Some((store, client_salt, server_salt));
        (channel, true)
    } else {
        // UKEY2 as initiator. The peer shows its connection confirmation before
        // replying with ServerInit.
        let (mut handshake, client_init) =
            crate::scp::ukey2::ClientHandshake::start().map_err(err)?;
        send(
            &mut sock,
            ScpFrame::new(
                CMD_ACTIVE_CONNECTION,
                ScpWrapData::new(MSG_UKEY2_INIT, client_init.clone()).encode(),
            ),
        )
        .await?;
        info!("reverse connect: waiting for device confirmation");
        let reply = tokio::time::timeout(APPROVAL_TIMEOUT, read_frame(&mut sock))
            .await
            .map_err(|_| APPROVAL_TIMED_OUT)??;
        let server_wrap = decode_wrap(&reply).ok_or(ReverseFailure::local(
            "ukey2_response_invalid",
            "The device returned an invalid UKEY2 response",
        ))?;
        if server_wrap.msg_type != MSG_UKEY2_INIT {
            return Err(error_reason(&server_wrap)
                .map(ReverseFailure::Raw)
                .unwrap_or_else(|| CONNECTION_REJECTED));
        }
        let client_finished = handshake
            .handle_server_init(&server_wrap.data)
            .map_err(|error| {
                ReverseFailure::with_detail(
                    "ukey2_negotiation_failed",
                    "UKEY2 negotiation failed",
                    error,
                )
            })?;
        send(
            &mut sock,
            ScpFrame::new(
                CMD_ACTIVE_CONNECTION,
                ScpWrapData::new(MSG_UKEY2_FINISHED, client_finished).encode(),
            ),
        )
        .await?;
        let ack = read(&mut sock, STEP_TIMEOUT).await?;
        expect_wrap(&ack, MSG_UKEY2_FINISHED)?;

        let channel = crate::scp::ukey2::SecureChannel::derive(
            handshake.shared_secret().ok_or(ReverseFailure::local(
                "ukey2_secret_missing",
                "UKEY2 did not produce a shared secret",
            ))?,
            &client_init,
            &server_wrap.data,
            &[0x42; 16],
        )
        .map_err(err)?;
        (channel, false)
    };

    // SyncSecure carries the desktop identity and KSC.
    let ksc = crate::probe::KSC.as_ref().map_err(|error| {
        ReverseFailure::with_detail("ksc_unavailable", "Could not read the KSC", error)
    })?;
    let secure = ScpSyncSecureData {
        device_id: crate::net_utils::pdid(),
        ksc_alias: ksc.alias.clone(),
        ksc: ksc.key.clone(),
    };
    let body = ScpWrapData::new(MSG_SYNC_SECURE, secure.encode()).encode();
    let mut frame = ScpFrame::new(CMD_ACTIVE_CONNECTION, channel.encrypt(&body).map_err(err)?);
    if oobkey_mode {
        // Official Oobkey client leaves the encrypted bit clear (phone decides
        // from the completed handshake stage).
        frame.flags = 0;
    } else {
        frame.is_encrypted = true;
    }
    send(&mut sock, frame).await?;
    let reply = read(&mut sock, STEP_TIMEOUT).await?;
    if reply.get(1).map(|byte| byte & 0x08) != Some(0x08) {
        return Err(ReverseFailure::local(
            "secure_sync_unencrypted",
            "The device did not return an encrypted SyncSecure message",
        ));
    }
    let decrypted = channel.decrypt(&reply[12..]).map_err(err)?;
    let wrap = ScpWrapData::decode(&decrypted).ok_or(ReverseFailure::local(
        "secure_sync_invalid",
        "The SyncSecure response could not be decoded",
    ))?;
    if wrap.msg_type != MSG_SYNC_SECURE {
        return Err(error_reason(&wrap)
            .map(ReverseFailure::Raw)
            .unwrap_or_else(|| {
                ReverseFailure::local(
                    "secure_sync_rejected",
                    "The device rejected secure synchronization",
                )
            }));
    }
    // The peer echoes our SyncSecure; the target device id comes from the
    // last paired device stored by the GUI, because Sync does not carry it.
    let peer_secure = ScpSyncSecureData::decode(&wrap.data);
    let channel_ksc = peer_secure
        .as_ref()
        .map(|secure| secure.ksc.clone())
        .filter(|key| key.len() == 16)
        .unwrap_or_else(|| ksc.key.clone());
    // panta authenticates the peer's data channel through this registry.
    crate::probe::remember_session_ksc(device_id, &channel_ksc).await;

    // Business interaction: the peer may still require user confirmation.
    let mut interaction = ScpFrame::new(
        CMD_ACTIVE_CONNECTION,
        channel.encrypt(b"interact hello").map_err(err)?,
    );
    if oobkey_mode {
        interaction.flags = 0;
    } else {
        interaction.is_encrypted = true;
    }
    interaction.is_business = true;
    send(&mut sock, interaction).await?;

    let accepted = tokio::time::timeout(
        STEP_TIMEOUT,
        read_until_business_accept(&mut sock, &channel),
    )
    .await
    .unwrap_or(Err(APPROVAL_TIMED_OUT));
    if let Err(error) = accepted {
        state.remove_device(device_id).await;
        return Err(error);
    }
    info!("reverse connect: device accepted the connection");

    // Persist the rotated Oobkey key only after the phone accepted the full
    // connection. Rotating earlier desynchronizes both sides when a later step
    // (SyncSecure / interact hello) fails or the app exits mid-handshake.
    if let Some((mut store, client_salt, server_salt)) = oobkey_rotation {
        match tokio::task::spawn_blocking(move || store.rotate_and_save(&client_salt, &server_salt))
            .await
        {
            Ok(Ok(())) => debug!("reverse connect: Oobkey session key rotated"),
            Ok(Err(error)) => warn!(
                "reverse connect: could not persist rotated Oobkey session key: {}",
                error
            ),
            Err(error) => warn!("reverse connect: Oobkey rotation task failed: {}", error),
        }
    }

    // Report "connected" only after the user approved the interaction;
    // SyncSecure alone can complete before the confirmation dialog is answered.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let device = DeviceInfo {
        device_id: device_id.to_owned(),
        device_name: peer.device_name.clone(),
        device_model: peer.model_id,
        device_type: crate::state::device_type_name(peer.device_type).into(),
        brand: String::new(),
        os_version: String::new(),
        battery: 100,
        is_charging: false,
        connect_type: "wifi".into(),
        ip_address: Some(addr.ip().to_string()),
        is_connected: true,
        last_seen: now,
    };
    state.upsert_device(device).await;
    Ok((sock, peer.device_name))
}

/// Runs the cached-session-key Oobkey handshake after SCP Sync and returns the
/// resulting SCP AES-GCM channel plus the salts needed to rotate the key later.
async fn oobkey_client_handshake(
    sock: &mut TcpStream,
    store: &SessionStore,
) -> Result<(crate::scp::ukey2::SecureChannel, String, String), ReverseFailure> {
    let key = store.key_bytes().map_err(|error| {
        ReverseFailure::with_detail(
            "oobkey_session_invalid",
            "Invalid cached Oobkey session key",
            error,
        )
    })?;
    let wrap_for = |frame: &[u8]| -> Result<ScpWrapData, ReverseFailure> {
        decode_wrap(frame).ok_or(ReverseFailure::local(
            "oobkey_response_invalid",
            "The device returned an invalid Oobkey response",
        ))
    };
    let is_reject = |wrap: &ScpWrapData| -> Option<ReverseFailure> {
        if wrap.msg_type == 0xFFFF {
            Some(
                error_reason(wrap)
                    .map(ReverseFailure::Raw)
                    .unwrap_or_else(|| {
                        ReverseFailure::local(
                            "oobkey_rejected",
                            "The device rejected Oobkey authentication",
                        )
                    }),
            )
        } else {
            None
        }
    };

    // ClientVersion -> ServerVersion
    send(
        sock,
        ScpFrame::new(
            CMD_ACTIVE_CONNECTION,
            ScpWrapData::new(MSG_OOBKEY_BUILD, br#"{"op":0,"ver":[512]}"#.to_vec()).encode(),
        ),
    )
    .await?;
    let reply = read(sock, STEP_TIMEOUT).await?;
    let wrap = wrap_for(&reply)?;
    if let Some(reject) = is_reject(&wrap) {
        return Err(reject);
    }
    if wrap.msg_type != MSG_OOBKEY_PROCESS {
        return Err(ReverseFailure::with_detail(
            "oobkey_unexpected_message",
            "Unexpected Oobkey version response",
            wrap.msg_type,
        ));
    }
    let version: serde_json::Value = serde_json::from_slice(&wrap.data).map_err(|error| {
        ReverseFailure::with_detail("oobkey_json_invalid", "Invalid Oobkey version JSON", error)
    })?;
    if version["op"].as_i64() != Some(1) {
        return Err(ReverseFailure::local(
            "oobkey_version_failed",
            "The device did not accept Oobkey protocol version 512",
        ));
    }

    // ClientHello (op 200)
    let (client_salt, client_id) =
        crate::scp::oobkey::new_client_salt_and_id(&store.sso_id).map_err(err)?;
    let ts = crate::scp::oobkey::now_ms();
    let local_key_id = format!("0_{}", crate::net_utils::pdid().to_uppercase());
    let client_hello = serde_json::json!({
        "op": 200,
        "type": 0,
        "id": client_id,
        "keyId": local_key_id,
        "keyListVer": 2,
        "region": "CN",
        "salt": client_salt,
        "ts": ts,
    });
    info!(
        "reverse connect: oobkey client hello key_id={} ts={}",
        local_key_id, ts
    );
    send(
        sock,
        ScpFrame::new(
            CMD_ACTIVE_CONNECTION,
            ScpWrapData::new(MSG_OOBKEY_PROCESS, client_hello.to_string().into_bytes()).encode(),
        ),
    )
    .await?;
    let reply = read(sock, STEP_TIMEOUT).await?;
    let wrap = wrap_for(&reply)?;
    if let Some(reject) = is_reject(&wrap) {
        return Err(reject);
    }
    if wrap.msg_type != MSG_OOBKEY_PROCESS {
        return Err(ReverseFailure::with_detail(
            "oobkey_unexpected_message",
            "Unexpected Oobkey ServerHello message type",
            wrap.msg_type,
        ));
    }
    let server_hello: serde_json::Value = serde_json::from_slice(&wrap.data).map_err(|error| {
        ReverseFailure::with_detail("oobkey_json_invalid", "Invalid ServerHello JSON", error)
    })?;
    if server_hello["op"].as_i64() != Some(201) {
        return Err(ReverseFailure::with_detail(
            "oobkey_unexpected_op",
            "Expected Oobkey ServerHello (op 201)",
            server_hello["op"].to_string(),
        ));
    }
    let peer_key_id = server_hello["keyId"].as_str().unwrap_or_default();
    if peer_key_id != store.peer_key_id {
        return Err(ReverseFailure::with_detail(
            "oobkey_peer_key_mismatch",
            "The device presented a different account key id",
            peer_key_id,
        ));
    }
    let server_salt = server_hello["salt"].as_str().ok_or_else(|| {
        ReverseFailure::local("oobkey_server_hello_invalid", "ServerHello is missing salt")
    })?;
    let server_ets = server_hello["ets"].as_str().ok_or_else(|| {
        ReverseFailure::local("oobkey_server_hello_invalid", "ServerHello is missing ets")
    })?;
    let ets_nonce = ets_nonce(&client_salt, server_salt);
    let server_ts = ets_decrypt(&key, &ets_nonce, server_ets).map_err(|error| {
        ReverseFailure::with_detail(
            "oobkey_ets_invalid",
            "Could not verify the device handshake timestamp",
            error,
        )
    })?;
    if server_ts != ts.wrapping_add(ETS_STEP_MS) {
        return Err(ReverseFailure::with_detail(
            "oobkey_timestamp_mismatch",
            "Device timestamp verification failed",
            server_ts,
        ));
    }
    info!("reverse connect: oobkey ets verified");

    // ClientHandshakeFinished (op 204)
    let finished_ets =
        ets_encrypt(&key, &ets_nonce, ts.wrapping_add(2 * ETS_STEP_MS)).map_err(err)?;
    let finished = serde_json::json!({ "op": 204, "ets": finished_ets });
    send(
        sock,
        ScpFrame::new(
            CMD_ACTIVE_CONNECTION,
            ScpWrapData::new(MSG_OOBKEY_PROCESS, finished.to_string().into_bytes()).encode(),
        ),
    )
    .await?;

    // Server sends the 12-byte SCP channel nonce as msg_type 7.
    let reply = read(sock, STEP_TIMEOUT).await?;
    let wrap = wrap_for(&reply)?;
    if let Some(reject) = is_reject(&wrap) {
        return Err(reject);
    }
    if wrap.msg_type != MSG_OOBKEY_FINISHED || wrap.data.len() != 12 {
        return Err(ReverseFailure::with_detail(
            "oobkey_finished_invalid",
            "Device did not send the 12-byte SCP nonce",
            wrap.data.len(),
        ));
    }
    let mut nonce = [0u8; 12];
    nonce.copy_from_slice(&wrap.data);
    let channel = crate::scp::ukey2::SecureChannel::from_raw(key, nonce);
    info!("reverse connect: oobkey finished");
    Ok((channel, client_salt, server_salt.to_string()))
}

fn parse_peer_sync(frame: &[u8]) -> Result<ScpSyncData, ReverseFailure> {
    let wrap = decode_wrap(frame).ok_or(ReverseFailure::local(
        "sync_response_invalid",
        "The device Sync response could not be decoded",
    ))?;
    if wrap.msg_type != MSG_SYNC {
        return Err(error_reason(&wrap)
            .map(ReverseFailure::Raw)
            .unwrap_or_else(|| {
                ReverseFailure::local(
                    "sync_not_returned",
                    "The device did not return a Sync message",
                )
            }));
    }
    ScpSyncData::decode(&wrap.data).ok_or_else(|| {
        ReverseFailure::local(
            "sync_data_invalid",
            "The device Sync fields could not be decoded",
        )
    })
}

fn encode_hello(hello: &ScpHelloData) -> Vec<u8> {
    let mut out = Vec::new();
    write_varint_field(&mut out, 1, hello.sequence_no as u64);
    write_len_delimited(&mut out, 2, hello.service_name.as_bytes());
    write_len_delimited(&mut out, 3, hello.namespace.as_bytes());
    if !hello.channel.is_empty() {
        write_len_delimited(&mut out, 4, hello.channel.as_bytes());
    }
    out
}

fn decode_wrap(frame: &[u8]) -> Option<ScpWrapData> {
    frame.get(12..).and_then(ScpWrapData::decode)
}

fn expect_wrap(frame: &[u8], expected: i32) -> Result<(), ReverseFailure> {
    let wrap = decode_wrap(frame).ok_or(ReverseFailure::local(
        "scp_response_invalid",
        "The SCP response could not be decoded",
    ))?;
    if wrap.msg_type == expected {
        Ok(())
    } else {
        Err(error_reason(&wrap)
            .map(ReverseFailure::Raw)
            .unwrap_or_else(|| {
                ReverseFailure::with_detail(
                    "scp_message_unexpected",
                    "Unexpected SCP message type",
                    wrap.msg_type,
                )
            }))
    }
}

fn error_reason(wrap: &ScpWrapData) -> Option<String> {
    if wrap.msg_type != 0xFFFF {
        return None;
    }
    let mut bytes = wrap.data.as_slice();
    let mut text = None;
    while let Some(key) = crate::scp::codec::read_varint(&mut bytes) {
        match (key >> 3, key & 7) {
            (3, 2) => {
                let len = crate::scp::codec::read_varint(&mut bytes)? as usize;
                if bytes.len() < len {
                    return None;
                }
                text = Some(String::from_utf8_lossy(&bytes[..len]).to_string());
                bytes = &bytes[len..];
            }
            (_, 0) => {
                crate::scp::codec::read_varint(&mut bytes)?;
            }
            (_, 2) => {
                let len = crate::scp::codec::read_varint(&mut bytes)? as usize;
                if bytes.len() < len {
                    return None;
                }
                bytes = &bytes[len..];
            }
            _ => return None,
        }
    }
    text
}

async fn read_until_business_accept(
    sock: &mut TcpStream,
    channel: &crate::scp::ukey2::SecureChannel,
) -> Result<(), ReverseFailure> {
    loop {
        let frame = read_frame(sock).await?;
        if frame.get(1).map(|byte| byte & 0x08) != Some(0x08) {
            continue;
        }
        let Ok(plain) = channel.decrypt(&frame[12..]) else {
            continue;
        };
        if frame[1] & 0x01 != 0 {
            if plain == b"accept" {
                return Ok(());
            }
            if plain == b"reject" {
                return Err(CONNECTION_REJECTED);
            }
        }
    }
}

async fn send(sock: &mut TcpStream, frame: ScpFrame) -> Result<(), ReverseFailure> {
    sock.write_all(&frame.encode()).await.map_err(|error| {
        ReverseFailure::with_detail("send_failed", "Could not send data to the device", error)
    })
}

async fn read(sock: &mut TcpStream, timeout: Duration) -> Result<Vec<u8>, ReverseFailure> {
    tokio::time::timeout(timeout, read_frame(sock))
        .await
        .map_err(|_| {
            ReverseFailure::local(
                "response_timeout",
                "Timed out waiting for the device response",
            )
        })?
}

async fn read_frame(sock: &mut TcpStream) -> Result<Vec<u8>, ReverseFailure> {
    let mut head = [0u8; 12];
    sock.read_exact(&mut head).await.map_err(|error| {
        ReverseFailure::with_detail("read_failed", "Could not read data from the device", error)
    })?;
    let len = u16::from_be_bytes([head[2], head[3]]) as usize;
    if len > MAX_FRAME_LEN {
        return Err(ReverseFailure::local(
            "frame_too_long",
            "The device returned an oversized SCP frame",
        ));
    }
    let mut payload = vec![0u8; len];
    sock.read_exact(&mut payload).await.map_err(|error| {
        ReverseFailure::with_detail("read_failed", "Could not read data from the device", error)
    })?;
    let mut frame = head.to_vec();
    frame.extend_from_slice(&payload);
    Ok(frame)
}

fn broadcast(state: &AppState, event: &str, data: serde_json::Value) {
    let payload = serde_json::json!({ "event": event, "data": data });
    state.broadcast_event(&payload.to_string());
}

fn sequence() -> i32 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .subsec_nanos();
    nanos as i32
}

fn err(error: impl std::fmt::Display) -> ReverseFailure {
    ReverseFailure::Raw(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sync_identity_from_the_phone() {
        let frame = hex(
            "40340020000000007b08ad120801121c0a0ae4b880e58aa02031355410032008280132063242313438383801",
        );
        let peer = parse_peer_sync(&frame).unwrap();
        assert_eq!(peer.device_name, "一加 15T");
        assert_eq!(peer.model_id, "2B1488");
        assert_eq!(crate::state::device_type_name(peer.device_type), "phone");
    }

    #[test]
    fn extracts_phone_error_reason() {
        let wrap = ScpWrapData {
            msg_type: 0xFFFF,
            data: hex(
                "08faacd191011085141a3373796e6320736563757265206d657373616765206661696c65642e205b43616e63656c6c6174696f6e457863657074696f6e5d",
            ),
        };
        assert_eq!(
            error_reason(&wrap).as_deref(),
            Some("sync secure message failed. [CancellationException]")
        );
    }

    #[tokio::test]
    async fn reports_scoped_outcomes_for_reverse_connect_attempts() {
        use serde_json::json;
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        const TARGET: &str = "C77C702EC021";
        const OTHER_TARGET: &str = "B77C702EC021";
        const ONLINE_DEVICE: &str = "D77C702EC021";

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let state = AppState::new();
        state
            .upsert_device(DeviceInfo {
                device_id: ONLINE_DEVICE.into(),
                device_name: "Already online".into(),
                device_model: String::new(),
                device_type: "phone".into(),
                brand: String::new(),
                os_version: String::new(),
                battery: 100,
                is_charging: false,
                connect_type: "wifi".into(),
                ip_address: None,
                is_connected: true,
                last_seen: 0,
            })
            .await;
        let mut events = state.event_sender.subscribe();
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel::<()>();
        let (allow_tx, allow_rx) = tokio::sync::oneshot::channel::<()>();

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();

            // Hello
            let hello = read_test_frame(&mut sock).await;
            assert_eq!(decode_wrap(&hello).unwrap().msg_type, MSG_HELLO);
            let reply = ScpHelloData {
                sequence_no: 1,
                service_name: "active_connection".into(),
                namespace: "com.heytap.accessory".into(),
                channel: String::new(),
            };
            sock.write_all(
                &ScpFrame::new(
                    CMD_ACTIVE_CONNECTION,
                    ScpWrapData::new(MSG_HELLO, encode_hello(&reply)).encode(),
                )
                .encode(),
            )
            .await
            .unwrap();

            // Sync
            let sync = read_test_frame(&mut sock).await;
            assert_eq!(decode_wrap(&sync).unwrap().msg_type, MSG_SYNC);
            let tablet_sync = ScpSyncData::new("OPPO Pad Mini", Vec::new(), 10, "OPD2413");
            sock.write_all(
                &ScpFrame::new(
                    CMD_ACTIVE_CONNECTION,
                    ScpWrapData::new(MSG_SYNC, tablet_sync.encode()).encode(),
                )
                .encode(),
            )
            .await
            .unwrap();

            // UKEY2
            let mut server = crate::scp::ukey2::ServerHandshake::new();
            let init = read_test_frame(&mut sock).await;
            let init_wrap = decode_wrap(&init).unwrap();
            assert_eq!(init_wrap.msg_type, MSG_UKEY2_INIT);
            let server_init = server.handle_client_init(&init_wrap.data).unwrap();
            sock.write_all(
                &ScpFrame::new(
                    CMD_ACTIVE_CONNECTION,
                    ScpWrapData::new(MSG_UKEY2_INIT, server_init).encode(),
                )
                .encode(),
            )
            .await
            .unwrap();
            let finished = read_test_frame(&mut sock).await;
            let finished_wrap = decode_wrap(&finished).unwrap();
            assert_eq!(finished_wrap.msg_type, MSG_UKEY2_FINISHED);
            server.handle_client_finished(&finished_wrap.data).unwrap();
            sock.write_all(
                &ScpFrame::new(
                    CMD_ACTIVE_CONNECTION,
                    ScpWrapData::new(MSG_UKEY2_FINISHED, Vec::new()).encode(),
                )
                .encode(),
            )
            .await
            .unwrap();
            let channel = server.secure_channel().unwrap();

            // SyncSecure: echo the payload back.
            let secure_frame = read_test_frame(&mut sock).await;
            assert!(secure_frame[1] & 0x08 != 0);
            let secure_plain = channel.decrypt(&secure_frame[12..]).unwrap();
            let secure_wrap = ScpWrapData::decode(&secure_plain).unwrap();
            assert_eq!(secure_wrap.msg_type, MSG_SYNC_SECURE);
            let mut reply = ScpFrame::new(
                CMD_ACTIVE_CONNECTION,
                channel.encrypt(&secure_wrap.encode()).unwrap(),
            );
            reply.is_response = true;
            reply.is_encrypted = true;
            sock.write_all(&reply.encode()).await.unwrap();

            // Wait for the client to request business acceptance.
            let interaction = read_test_frame(&mut sock).await;
            assert_eq!(
                channel.decrypt(&interaction[12..]).unwrap(),
                b"interact hello"
            );
            ready_tx.send(()).unwrap();
            allow_rx.await.unwrap();

            let mut accept =
                ScpFrame::new(CMD_ACTIVE_CONNECTION, channel.encrypt(b"accept").unwrap());
            accept.is_encrypted = true;
            accept.is_business = true;
            sock.write_all(&accept.encode()).await.unwrap();
            (listener, sock)
        });

        let client = tokio::spawn(connect_at(addr, TARGET.into(), state.clone()));

        tokio::time::timeout(Duration::from_secs(5), ready_rx)
            .await
            .expect("client requests business acceptance")
            .unwrap();
        let busy = tokio::time::timeout(
            Duration::from_secs(5),
            connect_at(addr, OTHER_TARGET.into(), state.clone()),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert_eq!(busy, "Another connection request is in progress");
        assert_eq!(
            next_event(&mut events),
            json!({ "event": "connect_failed", "data": { "device_id": OTHER_TARGET, "reason": busy, "reason_code": "busy" } }),
        );
        assert!(!client.is_finished());
        {
            let devices = state.devices.read().await;
            assert_eq!(devices.len(), 1);
            assert!(devices.contains_key(ONLINE_DEVICE));
        }
        assert!(matches!(
            events.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
        ));

        allow_tx.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), client)
            .await
            .expect("reverse connect completes")
            .unwrap()
            .unwrap();
        assert_eq!(state.devices.read().await[TARGET].device_type, "tablet");
        assert_eq!(
            next_event(&mut events),
            json!({ "event": "connect_connected", "data": { "device_id": TARGET, "device_name": "OPPO Pad Mini" } }),
        );

        let (listener, _peer) = server.await.unwrap();
        let redial = "c77c702ec021";
        let already_connected = tokio::select! {
            result = connect_at(addr, redial.into(), state) => result.unwrap_err(),
            _ = listener.accept() => panic!("already connected request dialled the peer"),
        };
        assert_eq!(already_connected, "The device is already connected");
        assert_eq!(
            next_event(&mut events),
            json!({ "event": "connect_failed", "data": { "device_id": redial, "reason": already_connected, "reason_code": "already_connected" } }),
        );
    }

    fn next_event(events: &mut tokio::sync::broadcast::Receiver<String>) -> serde_json::Value {
        serde_json::from_str(&events.try_recv().unwrap()).unwrap()
    }

    async fn read_test_frame(sock: &mut tokio::net::TcpStream) -> Vec<u8> {
        use tokio::io::AsyncReadExt;
        let mut head = [0u8; 12];
        sock.read_exact(&mut head).await.unwrap();
        let len = u16::from_be_bytes([head[2], head[3]]) as usize;
        let mut payload = vec![0u8; len];
        sock.read_exact(&mut payload).await.unwrap();
        let mut frame = head.to_vec();
        frame.extend_from_slice(&payload);
        frame
    }

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|index| u8::from_str_radix(&text[index..index + 2], 16).unwrap())
            .collect()
    }
}
