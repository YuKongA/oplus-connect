//! GUI-owned cast lifecycle. Only signaling crosses IPC; decoded frames are
//! handed to the GPUI cast window, which sizes itself from the phone's own
//! resolution.
use crate::cast_input::{ControlPermission, InputFrame, InputPermit};
use crate::cast_media::{
    CAST_VIDEO_FPS, CAST_VIDEO_WIDTH, CastPeerRole, FrameSender, MediaCommand, MediaEvent,
    MediaInput, MediaReceiver, ReceiverConfig, SignalingMessage, probe_config, spawn_receiver,
};
use crate::client::{CastRequestRejected, DaemonClient};
use crate::diagnostic::{self, LocalizedContext};
use crate::state::{CastEvent, CastIncoming, CastPhase};
use anyhow::{Result, anyhow};
use oplus_connect_daemon::cast::control::CastLockStatus;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};
use tokio::sync::{mpsc, watch};

#[derive(Clone)]
struct SessionControl {
    permission: ControlPermission,
    cancel: watch::Sender<bool>,
}

impl SessionControl {
    fn stop(&self) {
        self.permission.stop();
        let _ = self.cancel.send(true);
    }

    fn abort(&self) {
        self.permission.abort();
        let _ = self.cancel.send(true);
    }
}

type ShutdownSignal = (SessionControl, watch::Receiver<bool>);
static ACTIVE_SESSION: std::sync::Mutex<Option<ShutdownSignal>> = std::sync::Mutex::new(None);

pub async fn shutdown() {
    let active = ACTIVE_SESSION
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take();
    if let Some((control, mut done)) = active {
        control.stop();
        loop {
            if *done.borrow() {
                break;
            }
            if done.changed().await.is_err() {
                break;
            }
        }
    }
}

pub struct CastSessionHandle {
    control: SessionControl,
    done: watch::Receiver<bool>,
}

impl CastSessionHandle {
    pub fn stop(&self) {
        self.control.stop();
    }

    /// The device is gone: do not wait for SCTP acknowledgements.
    pub(crate) fn abort(&self) {
        self.control.abort();
    }
    pub fn completion(&self) -> watch::Receiver<bool> {
        self.done.clone()
    }
}

const INPUT_CAPACITY: usize = 128;

type QueuedFrame = (InputPermit, InputFrame);

struct SessionInputs {
    receiver: mpsc::Receiver<QueuedFrame>,
    permission: ControlPermission,
}

/// Bounded UI input transport. Overflow stops the session instead of silently
/// losing a release and leaving a key or touch held on the phone.
#[derive(Clone)]
pub struct InputSender {
    control: SessionControl,
    sender: mpsc::Sender<QueuedFrame>,
}

impl InputSender {
    pub(crate) fn channel(
        enabled: bool,
        cancel: watch::Sender<bool>,
    ) -> (Self, mpsc::Receiver<QueuedFrame>) {
        let (sender, receiver) = mpsc::channel(INPUT_CAPACITY);
        let control = SessionControl {
            cancel,
            permission: ControlPermission::new(enabled),
        };
        (Self { control, sender }, receiver)
    }

    pub(crate) fn stop(&self) {
        self.control.stop();
    }

    pub(crate) fn enabled(&self) -> bool {
        self.control.permission.enabled()
    }
    pub(crate) fn allowed(&self) -> bool {
        self.control.permission.allowed()
    }
    pub(crate) fn set_preference(&self, enabled: bool) {
        self.control.permission.set_preference(enabled);
    }
    pub(crate) fn toggle_pause(&self) {
        self.control.permission.toggle_pause();
    }

    pub fn send(
        &self,
        frame: InputFrame,
    ) -> std::result::Result<(), mpsc::error::TrySendError<InputFrame>> {
        use mpsc::error::TrySendError;
        let Some(permit) = self.control.permission.permit() else {
            return Err(TrySendError::Closed(frame));
        };
        if self.is_closed() {
            return Err(TrySendError::Closed(frame));
        }
        self.sender.try_send((permit, frame)).map_err(|error| {
            self.stop();
            match error {
                TrySendError::Full((_, frame)) => TrySendError::Full(frame),
                TrySendError::Closed((_, frame)) => TrySendError::Closed(frame),
            }
        })
    }

    pub fn is_closed(&self) -> bool {
        self.sender.is_closed() || *self.control.cancel.borrow()
    }
}

impl Drop for CastSessionHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn start(
    device_id: String,
    events: mpsc::Sender<CastEvent>,
    frames: FrameSender,
    input_enabled: bool,
) -> (CastSessionHandle, InputSender) {
    let (cancel, cancel_rx) = watch::channel(false);
    let (done_tx, done) = watch::channel(false);
    let (input, receiver) = InputSender::channel(input_enabled, cancel);
    let control = input.control.clone();
    let inputs = SessionInputs {
        receiver,
        permission: control.permission.clone(),
    };
    let config = ReceiverConfig::default();
    *ACTIVE_SESSION
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = Some((control.clone(), done.clone()));
    crate::TOKIO_RT.spawn(async move {
        let result = run_session(&device_id, &events, &frames, inputs, config, cancel_rx).await;
        let event = match result {
            Ok(()) => CastEvent::Closed,
            Err(error) => {
                tracing::warn!("cast session for {device_id} failed: {error:#}");
                CastEvent::Error(diagnostic::message(diagnostic::context(
                    "diagnostics.cast.stopped",
                    error,
                )))
            }
        };
        let _ = done_tx.send(true);
        let _ = events.send(event).await;
    });
    (CastSessionHandle { control, done }, input)
}

async fn cancelled(cancel: &mut watch::Receiver<bool>) {
    if *cancel.borrow() {
        return;
    }
    while cancel.changed().await.is_ok() {
        if *cancel.borrow() {
            return;
        }
    }
}

async fn run_session(
    device_id: &str,
    events: &mpsc::Sender<CastEvent>,
    frames: &FrameSender,
    inputs: SessionInputs,
    config: ReceiverConfig,
    mut cancel: watch::Receiver<bool>,
) -> Result<()> {
    events.send(CastEvent::Phase(CastPhase::Probing)).await.ok();
    let probe_settings = config.clone();
    tokio::task::spawn_blocking(move || probe_config(&probe_settings))
        .await
        .localized("diagnostics.cast.probe_thread_failed")??;
    if *cancel.borrow() {
        return Ok(());
    }
    events
        .send(CastEvent::Phase(CastPhase::Starting))
        .await
        .ok();
    let client = DaemonClient::new();
    // Do not cancel a start that may already have reached the daemon. An
    // explicit HTTP rejection proves this worker does not own the session;
    // transport/timeouts remain ambiguous and receive best-effort stop.
    let start_result = client.cast_start(device_id, config.audio_enabled).await;
    let result = match start_result {
        Ok(_) if !*cancel.borrow() => {
            pump_session(
                device_id,
                events,
                frames,
                inputs,
                config,
                &client,
                &mut cancel,
            )
            .await
        }
        Ok(_) => Ok(()),
        Err(error) if error.downcast_ref::<CastRequestRejected>().is_some() => {
            return Err(diagnostic::context(
                "diagnostics.cast.start_rejected",
                error,
            ));
        }
        Err(error) => Err(diagnostic::context(
            "diagnostics.cast.listener_start_failed",
            error,
        )),
    };
    let stop_result = client.cast_stop(device_id).await;
    match (result, stop_result) {
        (Err(error), _) => Err(error),
        (Ok(()), Err(error)) => Err(diagnostic::context(
            "diagnostics.cast.stop_request_failed",
            error,
        )),
        (Ok(()), Ok(())) => Ok(()),
    }
}

struct Peer {
    role: CastPeerRole,
    cancel: watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
    dimensions: Option<(u32, u32)>,
    input_status: PeerInputStatus,
    // Losing a used channel can strand a release, even before the first picture.
    input_used: bool,
    inputs: mpsc::Sender<MediaInput>,
}

fn should_isolate_audio_peer_exit(
    role: CastPeerRole,
    total_peers: usize,
    has_video_peer: bool,
) -> bool {
    role == CastPeerRole::Audio && (total_peers > 1 || has_video_peer)
}

impl Peer {
    fn queue_input(&mut self, input: MediaInput) -> Result<()> {
        if !input.permit.is_current() {
            return Ok(());
        }
        input
            .enqueue(&self.inputs)
            .localized("diagnostics.cast.input_queue_unavailable")?;
        self.input_used = true;
        Ok(())
    }

    fn update_input_status(&mut self, status: PeerInputStatus) -> Result<()> {
        self.input_status = status;
        if self.input_used && !status.ready {
            return Err(diagnostic::error("diagnostics.cast.input_channel_closed"));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct PeerInputStatus {
    ready: bool,
    sends_video: bool,
}

enum PeerEvent {
    Displaying(u64, u32, u32),
    InputStatus(u64, PeerInputStatus),
    Ended(u64, Result<()>),
}

/// The daemon repeats a wake request until unlock. Never grant a fresh permit
/// to an old request, even if the video channel only opens after resume.
#[derive(Default)]
struct WakeRequest {
    id: Option<u64>,
    pending: Option<InputPermit>,
}

impl WakeRequest {
    fn observe(&mut self, id: Option<u64>, permit: Option<InputPermit>) {
        if self.id != id {
            self.id = id;
            self.pending = id.and(permit);
        }
    }

    fn queue(&mut self, displayed: Option<u64>, peers: &mut HashMap<u64, Peer>) -> Result<()> {
        let Some(permit) = self.pending.take() else {
            return Ok(());
        };
        let ready_video = |peer: &Peer| peer.input_status.ready && peer.input_status.sends_video;
        // When there is no picture yet, use SDP to exclude audio peers. Once
        // a peer owns the picture, keep wake and ordinary input on that peer.
        let target = match displayed {
            Some(id) => peers.get_mut(&id).filter(|peer| peer.input_status.ready),
            None => peers
                .iter_mut()
                .filter(|(_, peer)| ready_video(peer))
                .min_by_key(|(id, _)| *id)
                .map(|(_, peer)| peer),
        };
        let Some(target) = target else {
            self.pending = Some(permit);
            return Ok(());
        };
        target.queue_input(MediaInput {
            permit,
            command: MediaCommand::WakeLockScreen,
        })
    }
}

async fn stop_peer(peer: Peer) {
    let _ = peer.cancel.send(true);
    let _ = peer.task.await;
}

async fn pump_session(
    device_id: &str,
    events: &mpsc::Sender<CastEvent>,
    frames: &FrameSender,
    mut inputs: SessionInputs,
    config: ReceiverConfig,
    client: &DaemonClient,
    cancel: &mut watch::Receiver<bool>,
) -> Result<()> {
    let (peer_tx, mut peer_rx) = mpsc::channel(16);
    let mut peers: HashMap<u64, Peer> = HashMap::new();
    let mut retired_audio_peers: HashSet<u64> = HashSet::new();
    let startup_deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    let mut has_frame = false;
    let mut poll = tokio::time::interval(Duration::from_millis(250));
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_progress = None;
    let mut lock = CastLockStatus::default();
    let mut wake = WakeRequest::default();
    let result = loop {
        tokio::select! {
            _ = cancelled(cancel) => break Ok(()),
            _ = tokio::time::sleep_until(startup_deadline), if !has_frame => {
                if frames.video_peer().is_some() { has_frame = true; continue; }
                break Err(diagnostic::error("diagnostics.cast.connection_timeout"));
            },
            input = inputs.receiver.recv() => {
                let Some((permit, frame)) = input else {
                    inputs.permission.stop();
                    break Ok(());
                };
                if let Some(peer) = frames.video_peer().and_then(|id| peers.get_mut(&id))
                    && peer.input_status.ready
                    && let Err(error) = peer.queue_input(MediaInput {
                        permit,
                        command: MediaCommand::Frame { frame, locked: lock.locked },
                    })
                {
                    break Err(error);
                }
            }
            event = peer_rx.recv() => {
                match event {
                    Some(PeerEvent::Displaying(id, width, height)) => {
                        if let Some(peer) = peers.get_mut(&id) { peer.dimensions = Some((width, height)); }
                    }
                    Some(PeerEvent::InputStatus(id, status)) => {
                        if let Some(peer) = peers.get_mut(&id)
                            && let Err(error) = peer.update_input_status(status) {
                            break Err(error);
                        }
                    }
                    Some(PeerEvent::Ended(id, result)) if peers.contains_key(&id) => {
                        if should_isolate_audio_peer_exit(
                            peers[&id].role,
                            peers.len(),
                            frames.video_peer().is_some(),
                        ) {
                            match &result {
                                Ok(()) => tracing::info!(connection_id = id, "cast audio peer closed"),
                                Err(err) => tracing::warn!(connection_id = id, "cast audio peer ended: {err:#}"),
                            }
                            if let Some(peer) = peers.remove(&id) { stop_peer(peer).await; }
                            frames.remove_peer(id);
                            retired_audio_peers.insert(id);
                            continue;
                        }
                        // A token can disappear between status and receive. In
                        // that case discard its worker, never replay on a new ID.
                        if result.is_err() {
                            let status = tokio::select! {
                                _ = cancelled(cancel) => break Ok(()),
                                status = client.cast_status(device_id) => status,
                            };
                            if let Ok(status) = status
                                && status.status.as_ref().is_some_and(|s| !s.connection_ids.contains(&id)) {
                                    if peers[&id].input_used { break result; }
                                    if let Some(peer) = peers.remove(&id) { stop_peer(peer).await; }
                                    frames.remove_peer(id);
                                    continue;
                                }
                        }
                        break result;
                    }
                    _ => {}
                }
            }
            _ = poll.tick() => {
                // Revoking input during the RPC must also revoke its wake.
                let permit = inputs.permission.permit();
                let status = tokio::select! {
                    _ = cancelled(cancel) => break Ok(()),
                    status = client.cast_status(device_id) => status,
                };
                let status = match status { Ok(status) => status, Err(error) => break Err(error) };
                lock = status.lock;
                wake.observe(lock.wake_request, permit);
                let Some(status) = status.status else { break Err(diagnostic::error("diagnostics.cast.listener_closed")); };
                if status.state == "closed" {
                    break Err(diagnostic::remote_error(status.last_error, "diagnostics.cast.connection_closed"));
                }
                let stale: Vec<_> = peers.keys().copied().filter(|id| !status.connection_ids.contains(id)).collect();
                if stale.iter().any(|id| peers[id].input_used) {
                    break Err(diagnostic::error("diagnostics.cast.input_connection_closed"));
                }
                retired_audio_peers.retain(|id| status.connection_ids.contains(id));
                for id in stale {
                    if let Some(peer) = peers.remove(&id) { stop_peer(peer).await; }
                    frames.remove_peer(id);
                }
                for id in status.connection_ids {
                    if id == 0 || peers.contains_key(&id) || retired_audio_peers.contains(&id) {
                        continue;
                    }
                    let role = match status.peer_roles.get(&id).map(String::as_str) {
                        Some("video") => CastPeerRole::Video,
                        Some("audio") => CastPeerRole::Audio,
                        _ => CastPeerRole::Dual,
                    };
                    tracing::info!(
                        connection_id = id,
                        role = ?role,
                        audio_enabled = config.audio_enabled,
                        "cast session spawning peer"
                    );
                    let (peer_cancel, peer_cancel_rx) = watch::channel(false);
                    let peer_events = peer_tx.clone();
                    let device_id = device_id.to_owned();
                    let (peer_input_tx, peer_inputs) = mpsc::channel(INPUT_CAPACITY);
                    let mut peer_config = config.clone();
                    peer_config.role = role;
                    let peer_frames = frames.clone();
                    let task = tokio::spawn(async move {
                        let mut terminal_cancel = peer_cancel_rx.clone();
                        let result = if role == CastPeerRole::Audio && !peer_config.audio_enabled {
                            run_idle_audio_peer(&device_id, id, peer_cancel_rx).await
                        } else {
                            run_peer(&device_id, id, &peer_events, peer_inputs, peer_config, peer_frames, peer_cancel_rx)
                                .await
                        };
                        tokio::select! {
                            _ = cancelled(&mut terminal_cancel) => {},
                            _ = peer_events.send(PeerEvent::Ended(id, result)) => {},
                        }
                    });
                    peers.insert(id, Peer { role, cancel: peer_cancel, task, dimensions: None,
                        input_status: PeerInputStatus::default(), input_used: false, inputs: peer_input_tx });
                }
            }
        }
        let video_peer = frames.video_peer();
        if let Err(error) = wake.queue(video_peer, &mut peers) {
            break Err(error);
        }
        has_frame |= video_peer.is_some();
        let dimensions = video_peer
            .and_then(|id| peers.get(&id))
            .and_then(|peer| peer.dimensions);
        let progress = (dimensions, peers.is_empty());
        if last_progress != Some(progress) {
            last_progress = Some(progress);
            let event = match progress {
                (Some((width, height)), _) => CastEvent::Displaying { width, height },
                (None, true) => CastEvent::Phase(CastPhase::Waiting),
                (None, false) => CastEvent::Phase(CastPhase::Negotiating),
            };
            tokio::select! {
                _ = cancelled(cancel) => break Ok(()),
                sent = events.send(event) => if sent.is_err() {
                    inputs.permission.stop();
                    break Ok(());
                },
            }
        }
    };
    inputs.permission.abort_if_running();
    // Signal every peer first, then join. Each media thread drains within the
    // same budget before disconnecting, and all joins precede the stop RPC.
    for peer in peers.values() {
        let _ = peer.cancel.send(true);
    }
    for (_, peer) in peers {
        stop_peer(peer).await;
    }
    result
}

/// Drains control frames on an audio bus opened while PC audio is turned off,
/// without offering WebRTC or sending video control messages.
async fn run_idle_audio_peer(
    device_id: &str,
    id: u64,
    mut cancel: watch::Receiver<bool>,
) -> Result<()> {
    let client = DaemonClient::new();
    loop {
        tokio::select! {
            biased;
            _ = cancelled(&mut cancel) => return Ok(()),
            received = client.cast_receive_batch(device_id, id, 16) => {
                let items = received?;
                for item in items {
                    if let CastIncoming::Control(payload) = item
                        && is_remote_disconnect(&payload)
                    {
                        return Ok(());
                    }
                }
            }
        }
        tokio::select! {
            biased;
            _ = cancelled(&mut cancel) => return Ok(()),
            _ = tokio::time::sleep(Duration::from_millis(50)) => {}
        }
    }
}

async fn run_peer(
    device_id: &str,
    id: u64,
    events: &mpsc::Sender<PeerEvent>,
    inputs: mpsc::Receiver<MediaInput>,
    config: ReceiverConfig,
    frames: FrameSender,
    mut cancel: watch::Receiver<bool>,
) -> Result<()> {
    let h265 = config.h265_enabled;
    let role = config.role;
    let mut receiver =
        tokio::task::spawn_blocking(move || spawn_receiver(config, id, frames)).await??;
    let result = tokio::select! {
        biased;
        _ = cancelled(&mut cancel) => Ok(()),
        result = pump_peer(&mut receiver, device_id, id, events, inputs, h265, role) => result,
    };
    let stopped = tokio::task::spawn_blocking(move || receiver.stop()).await?;
    result.and(stopped)
}

async fn pump_peer(
    receiver: &mut MediaReceiver,
    device_id: &str,
    id: u64,
    events: &mpsc::Sender<PeerEvent>,
    mut inputs: mpsc::Receiver<MediaInput>,
    h265: bool,
    role: CastPeerRole,
) -> Result<()> {
    let client = DaemonClient::new();
    if matches!(role, CastPeerRole::Video | CastPeerRole::Dual) {
        let codec = if h265 { "H265" } else { "H264" };
        client
            .cast_send(
                device_id,
                id,
                &json!({"cmd":"send","codec":codec,"type":"pc_codec"}),
            )
            .await?;
        client
            .cast_configure(device_id, id, CAST_VIDEO_WIDTH, CAST_VIDEO_FPS)
            .await?;
    }
    let mut last_dimensions = None;
    let mut last_input_status = PeerInputStatus::default();
    let mut last_stats = std::time::Instant::now();
    let mut last_received = 0u64;
    let mut last_decoded = 0u64;
    let mut last_presented = 0u64;
    loop {
        if let Some(event) = receiver.try_event() {
            match event {
                MediaEvent::Error(error) => return Err(anyhow!(error)),
                MediaEvent::Ended => return Ok(()),
            }
        }
        let status = receiver.status();
        let input_status = PeerInputStatus {
            ready: status.input_ready,
            sends_video: status.remote_sends_video,
        };
        if input_status != last_input_status {
            events
                .send(PeerEvent::InputStatus(id, input_status))
                .await?;
            last_input_status = input_status;
        }
        if let Some(error) = status.last_error {
            return Err(anyhow!(error));
        }
        if last_stats.elapsed() >= std::time::Duration::from_secs(2) {
            let elapsed = last_stats.elapsed().as_secs_f64();
            tracing::debug!(
                connection_id = id,
                width = status.width,
                height = status.height,
                received = status.frames_received,
                decoded = status.frames_decoded,
                presented = status.frames_presented,
                in_fps = (status.frames_received - last_received) as f64 / elapsed,
                out_fps = (status.frames_decoded - last_decoded) as f64 / elapsed,
                show_fps = (status.frames_presented - last_presented) as f64 / elapsed,
                "cast media frame rate"
            );
            last_stats = std::time::Instant::now();
            last_received = status.frames_received;
            last_decoded = status.frames_decoded;
            last_presented = status.frames_presented;
        }
        if status.frames_decoded > 0 && status.width > 0 && status.height > 0 {
            let dimensions = (status.width, status.height);
            if last_dimensions != Some(dimensions) {
                events
                    .send(PeerEvent::Displaying(id, status.width, status.height))
                    .await?;
                last_dimensions = Some(dimensions);
            }
        }
        // At most one send and one receive in flight per peer; no unbounded
        // spawn loop or serial multi-peer polling on the UI thread.
        // Inbound first: the peer's SDP answer shares the queue with dozens of
        // ICE candidates, and awaiting a burst of outbound writes before reading
        // kept the answer unapplied for seconds.
        for _ in 0..INPUT_CAPACITY {
            let Ok(input) = inputs.try_recv() else { break };
            // The media worker releases already-sent input on revocation.
            receiver
                .send_input(input)
                .localized("diagnostics.cast.input_send_failed")?;
        }
        let received = client.cast_receive_batch(device_id, id, 16).await?;
        let empty = received.is_empty();
        for item in received {
            match item {
                CastIncoming::Signaling(payload) => {
                    if let Some(message) = signaling_from_json(&payload)? {
                        receiver.send(message)?;
                    }
                }
                CastIncoming::Control(payload) => {
                    if is_remote_disconnect(&payload) {
                        return Ok(());
                    }
                    tracing::debug!(
                        connection_id = id,
                        command = ?payload.get("cmd"),
                        "observed cast control (no synthesized response)"
                    );
                }
            }
        }
        let mut outgoing = Vec::new();
        for _ in 0..8 {
            let Some(message) = receiver.try_outgoing() else {
                break;
            };
            if let SignalingMessage::Sdp { type_, sdp } = &message {
                tracing::info!(
                    connection_id = id,
                    "cast session sending {type_} ({} bytes)",
                    sdp.len()
                );
            }
            outgoing.push(signaling_to_json(message));
        }
        for payload in outgoing {
            if let Err(error) = client.cast_send(device_id, id, &payload).await {
                tracing::warn!(connection_id = id, "cast signal send failed: {error:#}");
                return Err(error);
            }
        }
        if empty {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

fn signaling_to_json(message: SignalingMessage) -> Value {
    match message {
        SignalingMessage::Sdp { type_, sdp } => json!({"type":type_,"sdp":sdp}),
        // The phone's OdmfSignalingClient throws "No value for id" without this
        // field. `id` is the SDP mid and `label` the m-line index, matching the
        // captured official candidate; the mid falls back to the index only when
        // the local offer has not been parsed yet.
        SignalingMessage::Ice {
            candidate,
            sdp_mline_index,
            mid,
        } => json!({"type":"candidate","candidate":candidate,
            "id":mid.unwrap_or_else(|| sdp_mline_index.to_string()),
            "label":sdp_mline_index}),
    }
}

fn signaling_from_json(payload: &Value) -> Result<Option<SignalingMessage>> {
    match payload.get("type").and_then(Value::as_str) {
        Some(type_ @ ("offer" | "answer")) => Ok(Some(SignalingMessage::Sdp {
            type_: type_.to_owned(),
            sdp: payload["sdp"]
                .as_str()
                .localized("diagnostics.cast.sdp_missing")?
                .to_owned(),
        })),
        Some("candidate") => {
            let label = payload
                .get("label")
                .or_else(|| payload.get("sdpMLineIndex"))
                .localized("diagnostics.cast.ice_mline_missing")?;
            let index = label
                .as_u64()
                .or_else(|| label.as_str().and_then(|s| s.parse().ok()))
                .localized("diagnostics.cast.ice_mline_invalid")?;
            Ok(Some(SignalingMessage::Ice {
                candidate: payload["candidate"]
                    .as_str()
                    .localized("diagnostics.cast.ice_candidate_missing")?
                    .to_owned(),
                sdp_mline_index: u32::try_from(index)?,
                mid: payload.get("id").and_then(Value::as_str).map(str::to_owned),
            }))
        }
        _ => {
            tracing::debug!(message_type = ?payload.get("type"), "observed non-SDP cast signaling");
            Ok(None)
        }
    }
}

fn is_remote_disconnect(payload: &Value) -> bool {
    if payload["COMMAND"].as_str() == Some("REMOTE_DISCONNECT") {
        return true;
    }
    if let Some(msg) = payload.get("msg") {
        if let Some(encoded) = msg.as_str() {
            if let Ok(decoded) = serde_json::from_str::<Value>(encoded) {
                return is_remote_disconnect(&decoded);
            }
        } else if msg["COMMAND"].as_str() == Some("REMOTE_DISCONNECT") {
            return true;
        }
    }
    payload.get("data").is_some_and(is_remote_disconnect)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cast_input::key;

    #[test]
    fn paused_or_disabled_controls_cannot_send_navigation_or_wake() {
        let (cancel, _) = watch::channel(false);
        let (input, mut rx) = InputSender::channel(true, cancel);
        let permission = input.control.permission.clone();
        input.send(key(3, 0, true)).unwrap();
        input.toggle_pause();
        assert!(!permission.enabled());
        assert!(input.send(key(3, 0, true)).is_err());
        input.set_preference(false);
        input.toggle_pause();
        assert!(!permission.enabled());
        assert!(input.send(key(4, 0, true)).is_err());
        input.set_preference(true);
        input.send(key(3, 0, true)).unwrap();
        assert!(!rx.try_recv().unwrap().0.is_current());
        let (permit, frame) = rx.try_recv().unwrap();
        assert!(permit.is_current());
        assert_eq!(frame, key(3, 0, true));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn input_overflow_stops_instead_of_losing_a_release() {
        let (sender, mut receiver) = tokio::sync::mpsc::channel(1);
        let (cancel, cancelled) = tokio::sync::watch::channel(false);
        let input = InputSender {
            sender,
            control: SessionControl {
                cancel,
                permission: ControlPermission::new(true),
            },
        };
        input.send(key(8, 0, true)).unwrap();
        assert!(input.send(key(8, 0, false)).is_err());
        assert!(*cancelled.borrow());
        assert!(input.is_closed());
        let (permit, frame) = receiver.try_recv().unwrap();
        assert_eq!(frame, key(8, 0, true));
        assert!(!permit.is_current());
        assert!(permit.drain_deadline().is_some());
    }

    #[test]
    fn local_stop_revokes_queued_input_before_cancellation_and_cannot_be_undone() {
        let (cancel, cancelled) = watch::channel(false);
        let (input, mut receiver) = InputSender::channel(true, cancel);
        let (_, done) = watch::channel(false);
        let handle = CastSessionHandle {
            control: input.control.clone(),
            done,
        };
        input.send(key(8, 0, true)).unwrap();
        handle.stop();
        let (permit, _) = receiver.try_recv().unwrap();
        assert!(*cancelled.borrow());
        assert!(!permit.is_current());
        let deadline = permit.drain_deadline().unwrap();
        input.set_preference(true);
        input.toggle_pause();
        assert!(!input.enabled());
        assert!(input.send(key(29, 0, true)).is_err());
        input.stop();
        assert_eq!(permit.drain_deadline(), Some(deadline));
        handle.abort();
        drop(handle);
        assert_eq!(permit.drain_deadline(), None);
        assert!(!permit.is_current());
    }

    #[tokio::test]
    async fn wake_waits_for_video_channel_but_does_not_wait_for_a_picture() {
        fn peer(ready: bool, sends_video: bool) -> (Peer, mpsc::Receiver<MediaInput>) {
            let (cancel, _) = watch::channel(false);
            let (inputs, rx) = mpsc::channel(2);
            (
                Peer {
                    role: if sends_video {
                        CastPeerRole::Video
                    } else {
                        CastPeerRole::Audio
                    },
                    cancel,
                    task: tokio::spawn(async {}),
                    dimensions: None,
                    input_status: PeerInputStatus { ready, sends_video },
                    input_used: false,
                    inputs,
                },
                rx,
            )
        }

        let (audio, mut audio_inputs) = peer(true, false);
        let (video, mut video_inputs) = peer(false, true);
        let mut peers = HashMap::from([(1, audio), (2, video)]);
        let permission = ControlPermission::new(true);
        let mut wake = WakeRequest::default();
        wake.observe(Some(1), permission.permit());
        wake.queue(None, &mut peers).unwrap();
        assert!(video_inputs.try_recv().is_err());
        assert!(audio_inputs.try_recv().is_err());

        // Neither a waiting wake nor a wake observed while disabled should
        // reach a peer when the user enables input again.
        permission.toggle_pause();
        permission.toggle_pause();
        peers.get_mut(&2).unwrap().input_status.ready = true;
        wake.observe(Some(1), permission.permit());
        wake.queue(None, &mut peers).unwrap();
        permission.set_preference(false);
        wake.observe(Some(2), permission.permit());
        permission.set_preference(true);
        wake.observe(Some(2), permission.permit());
        wake.queue(None, &mut peers).unwrap();
        assert!(video_inputs.try_recv().is_err());
        assert!(!peers[&2].input_used);

        wake.observe(Some(3), permission.permit());
        wake.queue(None, &mut peers).unwrap();
        let input = video_inputs.try_recv().unwrap();
        assert!(matches!(input.command, MediaCommand::WakeLockScreen));
        assert!(audio_inputs.try_recv().is_err());
        permission.toggle_pause();
        permission.toggle_pause();
        assert!(!input.permit.is_current());
        wake.observe(Some(3), permission.permit());
        wake.queue(Some(2), &mut peers).unwrap();
        assert!(video_inputs.try_recv().is_err());

        // A disappearing audio channel is harmless. Losing the wake channel
        // before any keyboard or mouse input must terminate the session.
        let closed = PeerInputStatus::default();
        peers
            .get_mut(&1)
            .unwrap()
            .update_input_status(closed)
            .unwrap();
        assert!(
            peers
                .get_mut(&2)
                .unwrap()
                .update_input_status(closed)
                .is_err()
        );
    }

    #[test]
    fn candidate_signaling_carries_the_mid_the_phone_requires_as_id() {
        let value = signaling_to_json(SignalingMessage::Ice {
            candidate: "candidate:1 1 udp 1 127.0.0.1 1 typ host".into(),
            sdp_mline_index: 1,
            mid: Some("video1".into()),
        });
        assert_eq!(
            value,
            json!({"type":"candidate","candidate":"candidate:1 1 udp 1 127.0.0.1 1 typ host",
                "id":"video1","label":1})
        );
    }

    #[test]
    fn candidate_signaling_falls_back_to_the_index_without_a_mid() {
        let value = signaling_to_json(SignalingMessage::Ice {
            candidate: "candidate:2 1 udp 1 127.0.0.1 2 typ host".into(),
            sdp_mline_index: 0,
            mid: None,
        });
        assert_eq!(value["id"], "0");
        assert_eq!(value["label"], 0);
    }

    #[test]
    fn offer_signaling_uses_the_captured_inner_shape() {
        let value = signaling_to_json(SignalingMessage::Sdp {
            type_: "offer".into(),
            sdp: "v=0".into(),
        });
        assert_eq!(value, json!({"type":"offer","sdp":"v=0"}));
    }

    #[test]
    fn audio_peer_exit_is_isolated_while_video_peer_remains() {
        assert!(should_isolate_audio_peer_exit(CastPeerRole::Audio, 2, true));
        assert!(should_isolate_audio_peer_exit(
            CastPeerRole::Audio,
            2,
            false
        ));
        assert!(should_isolate_audio_peer_exit(CastPeerRole::Audio, 1, true));
        assert!(!should_isolate_audio_peer_exit(
            CastPeerRole::Audio,
            1,
            false
        ));
        assert!(!should_isolate_audio_peer_exit(
            CastPeerRole::Video,
            2,
            true
        ));
        assert!(!should_isolate_audio_peer_exit(CastPeerRole::Dual, 2, true));
    }
}
