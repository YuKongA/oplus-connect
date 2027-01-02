//! Cross-platform `str0m` WebRTC receiver for phone screen mirroring and audio.
#[cfg(target_os = "linux")]
use super::linux::{OpusAudioPlayer, VideoCodec, VideoDecoder};
#[cfg(target_os = "macos")]
use super::macos::{OpusAudioPlayer, VideoCodec, VideoDecoder};
use super::{
    CAST_VIDEO_FPS, CAST_VIDEO_WIDTH, CastPeerRole, DESCRIPTION_TIMEOUT, FrameSender,
    MAX_PENDING_ICE, MediaCommand, MediaEvent, MediaInput, PeerFrames, ReceiverConfig,
    ReceiverStatus, SharedStatus, SignalingMessage, flush_pending_ice, normalize_offer, offer_mids,
};
use crate::cast_input::{
    InputFrame, InputPermit, InputRouter, InputWrite, KEYCODE_WAKE_LOCK_SCREEN, LOCK_DISPLAY,
    key_for_display,
};
use crate::webrtc_net::{
    BoundSocket, bind_udp_sockets, parse_remote_candidate, poll_readable_socket,
};
use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    io::ErrorKind,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc as std_mpsc,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use str0m::{
    Candidate, Event, IceConnectionState, Input, Output, Rtc,
    change::{SdpAnswer, SdpOffer, SdpPendingOffer},
    channel::{ChannelData, ChannelId},
    media::{Direction, KeyframeRequestKind, MediaKind, Pt},
    net::{Protocol, Receive},
    rtp::Extension,
};
use tokio::sync::mpsc;

const PLI_MIN_INTERVAL: Duration = Duration::from_millis(500);
const VIDEO_DECODE_QUEUE_CAP: usize = 8;

struct EncodedVideoFrame {
    data: Arc<[u8]>,
    pts_90khz: i64,
}

/// Offloads synchronous video decoding, scaling, and BGRA packing off the
/// `str0m` UDP event loop so STUN/RTCP/NACK handling never stalls on decode.
struct VideoDecodeWorker {
    tx: Option<std_mpsc::SyncSender<EncodedVideoFrame>>,
    shutdown: Arc<AtomicBool>,
    needs_pli: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl VideoDecodeWorker {
    fn spawn(
        codec: VideoCodec,
        stop: Arc<AtomicBool>,
        status: Arc<SharedStatus>,
        frames: PeerFrames,
    ) -> Result<Self> {
        let (tx, rx) = std_mpsc::sync_channel::<EncodedVideoFrame>(VIDEO_DECODE_QUEUE_CAP);
        let (init_tx, init_rx) = std_mpsc::sync_channel::<Result<()>>(1);
        let shutdown = Arc::new(AtomicBool::new(false));
        let worker_shutdown = shutdown.clone();
        let needs_pli = Arc::new(AtomicBool::new(false));
        let worker_pli = needs_pli.clone();

        let thread = thread::Builder::new()
            .name("oplus-video-decoder".into())
            .spawn(move || {
                let mut decoder = match VideoDecoder::new(codec) {
                    Ok(decoder) => {
                        let _ = init_tx.send(Ok(()));
                        decoder
                    }
                    Err(err) => {
                        let _ = init_tx.send(Err(err));
                        return;
                    }
                };
                while let Ok(encoded) = rx.recv() {
                    if stop.load(Ordering::Acquire) || worker_shutdown.load(Ordering::Acquire) {
                        break;
                    }
                    match decoder.decode_annex_b(&encoded.data, encoded.pts_90khz) {
                        Ok(outcome) => {
                            if outcome.needs_keyframe {
                                worker_pli.store(true, Ordering::Release);
                            }
                            if let Some(frame) = outcome.frame {
                                status.width.store(frame.width, Ordering::Relaxed);
                                status.height.store(frame.height, Ordering::Relaxed);
                                status.frames_decoded.fetch_add(1, Ordering::Relaxed);
                                frames.sender.publish(frames.id, frame);
                                status.frames_presented.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                        Err(err) => {
                            tracing::warn!(%err, "video frame decode failed");
                            worker_pli.store(true, Ordering::Release);
                        }
                    }
                }
            })
            .context("spawning video decoder worker")?;

        match init_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                tx: Some(tx),
                shutdown,
                needs_pli,
                thread: Some(thread),
            }),
            Ok(Err(err)) => {
                let _ = thread.join();
                Err(err)
            }
            Err(_) => {
                let _ = thread.join();
                bail!("video decoder worker exited during initialization");
            }
        }
    }

    fn enqueue(&self, data: Arc<[u8]>, pts_90khz: i64) {
        let Some(tx) = &self.tx else {
            return;
        };
        if let Err(std_mpsc::TrySendError::Full(_)) =
            tx.try_send(EncodedVideoFrame { data, pts_90khz })
        {
            tracing::debug!("video decode queue full; dropping frame and requesting keyframe");
            self.request_pli();
        }
    }

    fn request_pli(&self) {
        self.needs_pli.store(true, Ordering::Release);
    }

    fn has_pli_request(&self) -> bool {
        self.needs_pli.load(Ordering::Acquire)
    }

    fn clear_pli_request(&self) {
        self.needs_pli.store(false, Ordering::Release);
    }
}

impl Drop for VideoDecodeWorker {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        self.tx.take();
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

fn try_recv_into_rtc(bound: &BoundSocket, udp_buf: &mut [u8], rtc: &mut Rtc) -> Result<bool> {
    match bound.socket.recv_from(udp_buf) {
        Ok((n, source)) => {
            let recv = Receive {
                proto: Protocol::Udp,
                source,
                destination: bound.local_addr,
                contents: (&udp_buf[..n]).try_into().context("invalid UDP datagram")?,
            };
            rtc.handle_input(Input::Receive(Instant::now(), recv))
                .context("handling str0m UDP receive")?;
            Ok(true)
        }
        Err(err)
            if matches!(
                err.kind(),
                ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
            ) =>
        {
            Ok(false)
        }
        Err(err) => Err(err).context("reading WebRTC UDP socket"),
    }
}

/// One peer connection. A phone's audio-only peer legitimately decodes no video.
pub struct MediaReceiver {
    incoming: mpsc::Sender<SignalingMessage>,
    outgoing: mpsc::Receiver<SignalingMessage>,
    events: mpsc::Receiver<MediaEvent>,
    stop: Arc<AtomicBool>,
    status: Arc<SharedStatus>,
    inputs: mpsc::Sender<MediaInput>,
    thread: Mutex<Option<thread::JoinHandle<()>>>,
}

pub fn probe_config(config: &ReceiverConfig) -> Result<()> {
    let needs_video = matches!(config.role, CastPeerRole::Video | CastPeerRole::Dual);
    let needs_audio =
        config.audio_enabled && matches!(config.role, CastPeerRole::Audio | CastPeerRole::Dual);
    if !needs_video && !needs_audio {
        bail!("cast media peer configured with neither video nor audio");
    }
    if needs_video {
        VideoDecoder::probe(config.h265_enabled).context("probing video decoder")?;
    }
    if needs_audio {
        OpusAudioPlayer::probe().context("probing Opus audio playout")?;
    }
    Ok(())
}

pub fn spawn_receiver(
    config: ReceiverConfig,
    peer: u64,
    frames: FrameSender,
) -> Result<MediaReceiver> {
    probe_config(&config)?;
    if [
        config.incoming_capacity,
        config.outgoing_capacity,
        config.event_capacity,
    ]
    .contains(&0)
    {
        bail!("cast media channel capacities must be non-zero");
    }
    let (incoming, incoming_rx) = mpsc::channel(config.incoming_capacity);
    let (outgoing_tx, outgoing) = mpsc::channel(config.outgoing_capacity);
    let (event_tx, events) = mpsc::channel(config.event_capacity);
    let (input_tx, input_rx) = mpsc::channel(config.incoming_capacity.max(16));
    let stop = Arc::new(AtomicBool::new(false));
    let status = Arc::new(SharedStatus::default());
    let worker_stop = stop.clone();
    let worker_status = status.clone();
    let thread = thread::Builder::new()
        .name("oplus-media-receiver".into())
        .spawn(move || {
            let result = run_pipeline(
                incoming_rx,
                input_rx,
                outgoing_tx,
                &worker_stop,
                &worker_status,
                &config,
                PeerFrames {
                    id: peer,
                    sender: frames,
                },
            );
            if let Err(error) = result
                && !worker_stop.load(Ordering::Acquire)
            {
                let detail = format!("{error:#}");
                worker_status.fail(&detail);
                let _ = event_tx.try_send(MediaEvent::Error(detail));
            }
            worker_status.input_ready.store(false, Ordering::Release);
            worker_status.running.store(false, Ordering::Release);
            let _ = event_tx.try_send(MediaEvent::Ended);
        })
        .context("spawning media receiver")?;
    Ok(MediaReceiver {
        incoming,
        outgoing,
        events,
        stop,
        status,
        inputs: input_tx,
        thread: Mutex::new(Some(thread)),
    })
}

impl MediaReceiver {
    pub fn send(&self, message: SignalingMessage) -> Result<()> {
        self.incoming
            .try_send(message)
            .map_err(|error| anyhow!("cast signaling input queue is full or closed: {error}"))
    }

    pub fn try_outgoing(&mut self) -> Option<SignalingMessage> {
        self.outgoing.try_recv().ok()
    }

    pub fn try_event(&mut self) -> Option<MediaEvent> {
        self.events.try_recv().ok()
    }

    pub fn status(&self) -> ReceiverStatus {
        self.status.snapshot()
    }

    /// Queue reverse-control bytes for the pipeline worker.
    pub(crate) fn send_input(&self, input: MediaInput) -> Result<()> {
        if !input.permit.is_current() {
            return Ok(());
        }
        if !self.status.input_ready.load(Ordering::Acquire) {
            bail!("cast data channel is not open");
        }
        input.enqueue(&self.inputs)
    }

    /// Join from a background thread, never from a GUI event handler.
    pub fn stop(&self) -> Result<()> {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take() {
            worker
                .join()
                .map_err(|_| anyhow!("media receiver worker panicked"))?;
        }
        Ok(())
    }
}

impl Drop for MediaReceiver {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

#[derive(Default, Debug, PartialEq, Eq)]
struct RemoteMedia {
    video: bool,
    audio: bool,
    data: bool,
}

fn remote_media_from_sdp(sdp: &str) -> RemoteMedia {
    fn is_direction(line: &str) -> bool {
        matches!(
            line,
            "a=inactive" | "a=recvonly" | "a=sendonly" | "a=sendrecv"
        )
    }

    let mut session_direction = "a=sendrecv";
    let mut lines = sdp.lines().map(|l| l.trim_end_matches('\r')).peekable();
    while let Some(&line) = lines.peek() {
        if line.starts_with("m=") {
            break;
        }
        if is_direction(line) {
            session_direction = line;
        }
        lines.next();
    }

    let mut remote = RemoteMedia::default();
    while let Some(header) = lines.next() {
        let Some(rest) = header.strip_prefix("m=") else {
            continue;
        };
        let mut parts = rest.split_whitespace();
        let kind = parts.next().unwrap_or_default();
        let port = parts
            .next()
            .and_then(|p| p.parse::<u16>().ok())
            .unwrap_or(0);

        let mut direction = session_direction;
        while let Some(&line) = lines.peek() {
            if line.starts_with("m=") {
                break;
            }
            if is_direction(line) {
                direction = line;
            }
            lines.next();
        }
        if port == 0 {
            continue;
        }
        if kind == "application" {
            remote.data = true;
            continue;
        }
        if matches!(direction, "a=sendonly" | "a=sendrecv") {
            match kind {
                "video" => remote.video = true,
                "audio" => remote.audio = true,
                _ => {}
            }
        }
    }
    remote
}

fn build_rtc(config: &ReceiverConfig, start: Instant) -> Result<Rtc> {
    let wants_video = matches!(config.role, CastPeerRole::Video | CastPeerRole::Dual);
    let wants_audio =
        config.audio_enabled && matches!(config.role, CastPeerRole::Audio | CastPeerRole::Dual);

    // Align RTP header extension IDs with `normalize_offer`'s audio extmap table (1..=6)
    // so video and audio m-sections never conflict under RFC 8843 BUNDLE validation.
    let mut builder = Rtc::builder()
        .clear_codecs()
        .clear_extension_map()
        .set_extension(1, Extension::AudioLevel)
        .set_extension(2, Extension::AbsoluteSendTime)
        .set_extension(3, Extension::AbsoluteCaptureTime)
        .set_extension(5, Extension::TransportSequenceNumber)
        .set_extension(6, Extension::RtpMid)
        .set_extension(13, Extension::VideoOrientation);
    {
        let codecs = builder.codec_config();
        if wants_video {
            if config.h265_enabled {
                codecs.add_h265(Pt::new_with_value(35), None, 1, 0, 120);
            } else {
                codecs.add_h264(Pt::new_with_value(100), None, true, 0x42e01f);
            }
        }
        if wants_audio {
            codecs.enable_opus(true, false);
        }
    }
    Ok(builder.build(start))
}

fn normalize_str0m_offer(sdp: &str) -> String {
    let normalized = normalize_offer(sdp);
    let mut lines = Vec::new();
    for line in normalized.lines().map(|l| l.trim_end_matches('\r')) {
        if line.starts_with("a=fmtp:35 ") && !line.contains("tx-mode=") {
            lines.push(format!("{line};tx-mode=SRST"));
        } else {
            lines.push(line.to_string());
        }
    }
    let mut text = lines.join("\r\n");
    text.push_str("\r\n");
    text
}

fn input_timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn write_input(rtc: &mut Rtc, cid: ChannelId, frame: InputFrame, millis: u64) -> Result<()> {
    let mut channel = rtc.channel(cid).context("cast data channel closed")?;
    if !channel.write(true, frame.timestamped(millis).as_ref())? {
        bail!("cast data channel send buffer full");
    }
    Ok(())
}

fn is_sink_interaction(data: &ChannelData) -> bool {
    !data.binary
        && serde_json::from_slice::<Value>(&data.data)
            .is_ok_and(|message| message["COMMAND"] == "interaction")
}

fn write_sink_parameters(rtc: &mut Rtc, local_channel: ChannelId) -> Result<bool> {
    let Some(mut channel) = rtc.channel(local_channel) else {
        return Ok(false);
    };
    // The DataChannel consult needs a concrete portrait size; the TCP
    // height=0 request is a separate negotiation.
    let message = json!({
        "COMMAND":"SET_PARAMETER",
        "width":CAST_VIDEO_WIDTH,
        "height":2376,
        "fps":CAST_VIDEO_FPS,
        "foldRotatesWithContent":false,
        "rotatesWithContent":true,
    });
    if !channel.write(false, message.to_string().as_bytes())? {
        bail!("cast media consult data channel send buffer full");
    }
    Ok(true)
}

#[derive(Debug, PartialEq, Eq)]
enum DrainStep {
    Finished,
    Written,
    WaitUntil(Instant),
}

/// Track gestures at the actual write boundary, not when the UI queues them.
/// A revoked epoch owes releases only for downs accepted by this peer.
#[derive(Default)]
struct PendingDcWrites {
    router: InputRouter,
    last_submitted: Option<InputPermit>,
    next: Option<MediaInput>,
    wake_up: Option<u64>,
    buffered: bool,
}

impl PendingDcWrites {
    fn release_one(&mut self, write: impl FnOnce(InputFrame, u64) -> Result<()>) -> Result<bool> {
        let (frame, millis) = if let Some(millis) = self.wake_up.take() {
            // Only a successfully written wake down arms this mandatory up.
            (
                key_for_display(KEYCODE_WAKE_LOCK_SCREEN, 0, false, LOCK_DISPLAY),
                millis,
            )
        } else if let Some(frame) = self.router.release_one() {
            (frame, input_timestamp())
        } else {
            return Ok(false);
        };
        let permit = self
            .last_submitted
            .as_ref()
            .expect("release without a down");
        if permit
            .submit(InputWrite::Release, || write(frame, millis))?
            .is_none()
        {
            return Ok(false);
        }
        self.buffered = true;
        Ok(true)
    }

    /// Called only after polling all output from the preceding mutation.
    /// Bypass both the queue and the prefetched command, even if they are full.
    fn drain_one(
        &mut self,
        now: Instant,
        write: impl FnOnce(InputFrame, u64) -> Result<()>,
    ) -> Result<DrainStep> {
        let Some(deadline) = self
            .last_submitted
            .as_ref()
            .and_then(InputPermit::drain_deadline)
        else {
            return Ok(DrainStep::Finished);
        };
        if now >= deadline {
            return Ok(DrainStep::Finished);
        }
        if self.release_one(write)? {
            return Ok(DrainStep::Written);
        }
        Ok(if self.buffered {
            DrainStep::WaitUntil(deadline)
        } else {
            DrainStep::Finished
        })
    }

    /// Process at most one command per str0m drain cycle. The worker also
    /// calls this when idle so a pause doesn't need space in an input queue.
    fn write_one(
        &mut self,
        inputs: &mut mpsc::Receiver<MediaInput>,
        write: impl FnOnce(InputFrame, u64) -> Result<()>,
    ) -> Result<bool> {
        if self.wake_up.is_some() {
            return self.release_one(write);
        }

        // Take the next command *before* checking for revocation: a rapid
        // pause/resume must release the old epoch before a new down can run.
        if self.next.is_none() {
            self.next = inputs.try_recv().ok();
        }
        if self.router.has_held_input()
            && self
                .last_submitted
                .as_ref()
                .is_some_and(|p| !p.is_current())
        {
            return self.release_one(write);
        }
        let Some(MediaInput { permit, command }) = self.next.take() else {
            return Ok(false);
        };
        let accepted = permit.submit(InputWrite::Command, || -> Result<bool> {
            match command {
                MediaCommand::Frame { frame, locked } => {
                    let Some(routed) = self.router.route(frame, locked) else {
                        return Ok(false);
                    };
                    write(routed, input_timestamp())?;
                }
                MediaCommand::WakeLockScreen => {
                    let millis = input_timestamp();
                    write(
                        key_for_display(KEYCODE_WAKE_LOCK_SCREEN, 0, true, LOCK_DISPLAY),
                        millis,
                    )?;
                    self.wake_up = Some(millis);
                }
            }
            Ok(true)
        })?;
        if accepted == Some(true) {
            self.last_submitted = Some(permit);
            self.buffered = true;
        }
        Ok(true)
    }
}

fn run_pipeline(
    mut incoming: mpsc::Receiver<SignalingMessage>,
    mut inputs: mpsc::Receiver<MediaInput>,
    outgoing: mpsc::Sender<SignalingMessage>,
    stop: &Arc<AtomicBool>,
    status: &Arc<SharedStatus>,
    config: &ReceiverConfig,
    frames: PeerFrames,
) -> Result<()> {
    let sockets = bind_udp_sockets()?;

    let start = Instant::now();
    let mut rtc = build_rtc(config, start)?;
    let mut local_candidates = Vec::new();
    for bound in &sockets {
        if let Ok(candidate) = Candidate::host(bound.local_addr, Protocol::Udp) {
            let sdp_cand = candidate.to_sdp_string();
            rtc.add_local_candidate(candidate);
            local_candidates.push(sdp_cand);
        }
    }

    let wants_video = matches!(config.role, CastPeerRole::Video | CastPeerRole::Dual);
    let wants_audio =
        config.audio_enabled && matches!(config.role, CastPeerRole::Audio | CastPeerRole::Dual);
    if !wants_video && !wants_audio {
        bail!("cast media peer configured with neither video nor audio");
    }

    let (offer, pending_offer, video_mid, audio_mid, local_channel) = {
        let mut sdp = rtc.sdp_api();
        let video_mid = wants_video
            .then(|| sdp.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None));
        let audio_mid = wants_audio
            .then(|| sdp.add_media(MediaKind::Audio, Direction::RecvOnly, None, None, None));
        let local_channel = wants_video.then(|| sdp.add_channel("OdmfDataChannel".into()));
        let (offer, pending) = sdp
            .apply()
            .ok_or_else(|| anyhow!("str0m failed to produce initial SDP offer"))?;
        (offer, pending, video_mid, audio_mid, local_channel)
    };

    let offer_sdp = normalize_str0m_offer(&offer.to_sdp_string());
    tracing::debug!(
        "cast media local offer SDP ({} bytes):\n{offer_sdp}",
        offer_sdp.len()
    );
    let mids = offer_mids(&offer_sdp);
    let first_mid = mids.first().cloned();
    outgoing
        .try_send(SignalingMessage::Sdp {
            type_: "offer".into(),
            sdp: offer_sdp,
        })
        .map_err(|error| anyhow!("outgoing signaling queue full or closed: {error}"))?;

    let ice_pending = Arc::new(Mutex::new(VecDeque::with_capacity(MAX_PENDING_ICE)));
    {
        let mut queue = ice_pending.lock().unwrap_or_else(|e| e.into_inner());
        for candidate in local_candidates {
            if queue.len() < MAX_PENDING_ICE {
                queue.push_back(SignalingMessage::Ice {
                    candidate,
                    sdp_mline_index: 0,
                    mid: first_mid.clone(),
                });
            }
        }
    }
    flush_pending_ice(&outgoing, &ice_pending)?;

    status.running.store(true, Ordering::Release);

    let mut pending_offer: Option<SdpPendingOffer> = Some(pending_offer);
    let mut remote_ice_pending: VecDeque<String> = VecDeque::with_capacity(MAX_PENDING_ICE);
    let mut pending_dc_writes = PendingDcWrites::default();
    let mut data_channel: Option<ChannelId> = None;
    let mut sink_consult_pending = false;
    let video_decoder = if wants_video {
        Some(VideoDecodeWorker::spawn(
            if config.h265_enabled {
                VideoCodec::H265
            } else {
                VideoCodec::H264
            },
            Arc::clone(stop),
            Arc::clone(status),
            frames,
        )?)
    } else {
        None
    };
    let mut audio_player: Option<OpusAudioPlayer> = None;
    let mut last_pli: Option<Instant> = None;
    let mut udp_buf = vec![0u8; 65_536];
    let mut active_socket: usize = 0;
    let description_deadline = Instant::now() + DESCRIPTION_TIMEOUT;

    while rtc.is_alive() {
        // 1. Drain str0m outputs until Timeout (required single-mutation invariant).
        let timeout = loop {
            match rtc.poll_output().context("polling str0m output")? {
                Output::Timeout(when) => break when,
                Output::Transmit(tx) => {
                    let target = sockets
                        .iter()
                        .find(|s| s.local_addr == tx.source)
                        .unwrap_or(&sockets[0]);
                    if let Err(err) = target.socket.send_to(&tx.contents, tx.destination)
                        && !matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted)
                    {
                        tracing::debug!(%err, src = %target.local_addr, dest = %tx.destination, "UDP transmit failed");
                    }
                }
                Output::Event(event) => match event {
                    Event::Connected => {
                        tracing::info!(role = ?config.role, "cast media WebRTC peer connected");
                    }
                    Event::IceConnectionStateChange(state) => {
                        tracing::debug!(?state, "cast media ICE state changed");
                        if state == IceConnectionState::Disconnected {
                            return Ok(());
                        }
                    }
                    Event::ChannelOpen(cid, label) => {
                        tracing::info!(?cid, %label, "cast media DataChannel opened");
                        data_channel = Some(cid);
                        status.input_ready.store(true, Ordering::Release);
                    }
                    Event::ChannelClose(cid) if data_channel == Some(cid) => {
                        status.input_ready.store(false, Ordering::Release);
                        if pending_dc_writes.last_submitted.is_some() {
                            // Never replay old gestures on a replacement channel.
                            return Ok(());
                        }
                        data_channel = None;
                    }
                    Event::ChannelBufferedAmountLow(cid) if data_channel == Some(cid) => {
                        // The default SCTP low threshold is zero. This includes
                        // releases written by a pause just before a local stop.
                        pending_dc_writes.buffered = false;
                    }
                    Event::ChannelData(data) if wants_video && is_sink_interaction(&data) => {
                        tracing::info!(channel = ?data.id, "cast media received interaction request");
                        sink_consult_pending = true;
                    }
                    Event::MediaData(media) if !stop.load(Ordering::Acquire) => {
                        if let (Some(vmid), Some(decoder)) = (video_mid, video_decoder.as_ref())
                            && media.mid == vmid
                        {
                            if status.frames_received.fetch_add(1, Ordering::Relaxed) == 0 {
                                tracing::info!("cast media received first video frame");
                            }
                            status.video_pad_seen.store(true, Ordering::Release);
                            if !media.contiguous {
                                decoder.request_pli();
                            }
                            decoder.enqueue(media.data, media.time.numer() as i64);
                        } else if Some(media.mid) == audio_mid && wants_audio {
                            if audio_player.is_none() {
                                match OpusAudioPlayer::new() {
                                    Ok(player) => audio_player = Some(player),
                                    Err(err) => {
                                        tracing::warn!(%err, "cannot start Opus audio player");
                                    }
                                }
                            }
                            if let Some(player) = &mut audio_player
                                && let Err(err) = player.push_packet(&media.data)
                            {
                                tracing::debug!(%err, "Opus audio enqueue failed");
                            }
                        }
                    }
                    _ => {}
                },
            }
        };

        // A stop never waits for a channel to open. While an existing one
        // drains, only service SCTP and its timers, not queued input/signaling.
        if stop.load(Ordering::Acquire) {
            let Some(cid) = data_channel else { break };
            match pending_dc_writes.drain_one(Instant::now(), |frame, millis| {
                write_input(&mut rtc, cid, frame, millis)
            })? {
                DrainStep::Finished => break,
                DrainStep::Written => continue,
                DrainStep::WaitUntil(deadline) => {
                    service_network(
                        &mut rtc,
                        &sockets,
                        &mut active_socket,
                        &mut udp_buf,
                        timeout.min(deadline),
                    )?;
                    continue;
                }
            }
        }

        flush_pending_ice(&outgoing, &ice_pending)?;

        if !status.remote_description_set.load(Ordering::Acquire)
            && Instant::now() >= description_deadline
        {
            bail!("timed out waiting for remote SDP description");
        }

        // 2. Apply at most ONE signaling mutation per drain cycle.
        let mut mutated = false;
        match incoming.try_recv() {
            Ok(SignalingMessage::Sdp { type_, sdp }) => {
                let remote = remote_media_from_sdp(&sdp);
                status
                    .remote_sends_video
                    .store(remote.video, Ordering::Release);
                if type_.eq_ignore_ascii_case("answer") {
                    let pending = pending_offer.take().ok_or_else(|| {
                        anyhow!("unexpected remote SDP answer without pending offer")
                    })?;
                    let answer =
                        SdpAnswer::from_sdp_string(&sdp).context("parsing remote SDP answer")?;
                    rtc.sdp_api()
                        .accept_answer(pending, answer)
                        .context("applying remote SDP answer")?;
                } else if type_.eq_ignore_ascii_case("offer") {
                    let offer =
                        SdpOffer::from_sdp_string(&sdp).context("parsing remote SDP offer")?;
                    let answer = rtc
                        .sdp_api()
                        .accept_offer(offer)
                        .context("creating SDP answer")?;
                    outgoing
                        .try_send(SignalingMessage::Sdp {
                            type_: "answer".into(),
                            sdp: answer.to_sdp_string(),
                        })
                        .map_err(|e| anyhow!("outgoing signaling queue full or closed: {e}"))?;
                } else {
                    bail!("unsupported SDP type: {type_}");
                }
                status.remote_description_set.store(true, Ordering::Release);
                mutated = true;
            }
            Ok(SignalingMessage::Ice { candidate, .. }) => {
                if status.remote_description_set.load(Ordering::Acquire) {
                    if let Some(cand) = parse_remote_candidate(&candidate) {
                        rtc.add_remote_candidate(cand);
                        mutated = true;
                    }
                } else {
                    if remote_ice_pending.len() >= MAX_PENDING_ICE {
                        bail!(
                            "too many ICE candidates before remote SDP (limit {MAX_PENDING_ICE})"
                        );
                    }
                    remote_ice_pending.push_back(candidate);
                }
            }
            Err(mpsc::error::TryRecvError::Empty) => {}
            Err(mpsc::error::TryRecvError::Disconnected) => break,
        }
        if mutated {
            continue;
        }

        // 3. Flush one queued remote ICE candidate after remote SDP is set.
        if status.remote_description_set.load(Ordering::Acquire)
            && let Some(candidate) = remote_ice_pending.pop_front()
            && let Some(cand) = parse_remote_candidate(&candidate)
        {
            rtc.add_remote_candidate(cand);
            continue;
        }

        // Reply on our own channel, even if the request arrived before it opened.
        if sink_consult_pending
            && let Some(cid) = local_channel
            && write_sink_parameters(&mut rtc, cid)?
        {
            tracing::info!(channel = ?cid, "cast media sent SET_PARAMETER on DataChannel");
            sink_consult_pending = false;
            continue;
        }

        // 4. Return to poll_output after each channel mutation, even between
        // the two halves of a wake or multiple releases owed on pause.
        if let Some(cid) = data_channel
            && pending_dc_writes.write_one(&mut inputs, |frame, millis| {
                write_input(&mut rtc, cid, frame, millis)
            })?
        {
            continue;
        }

        // 4b. Forward any keyframe request raised on discontinuity or decode error.
        if let (Some(vmid), Some(decoder)) = (video_mid, video_decoder.as_ref())
            && decoder.has_pli_request()
            && last_pli.is_none_or(|t| t.elapsed() >= PLI_MIN_INTERVAL)
            && let Some(mut writer) = rtc.writer(vmid)
            && writer.is_request_keyframe_possible(KeyframeRequestKind::Pli)
        {
            decoder.clear_pli_request();
            let _ = writer.request_keyframe(None, KeyframeRequestKind::Pli);
            last_pli = Some(Instant::now());
            continue;
        }

        service_network(
            &mut rtc,
            &sockets,
            &mut active_socket,
            &mut udp_buf,
            timeout,
        )?;
    }

    rtc.disconnect();
    Ok(())
}

/// Feed exactly one datagram or timer tick before returning to poll_output.
fn service_network(
    rtc: &mut Rtc,
    sockets: &[BoundSocket],
    active_socket: &mut usize,
    udp_buf: &mut [u8],
    timeout: Instant,
) -> Result<()> {
    // Never starve str0m RTCP/STUN timers during continuous UDP bursts.
    let wait = timeout
        .saturating_duration_since(Instant::now())
        .min(Duration::from_millis(10));
    if !wait.is_zero() {
        // Drain bursts without a poll() syscall per packet.
        for offset in 0..sockets.len() {
            let idx = (*active_socket + offset) % sockets.len();
            if try_recv_into_rtc(&sockets[idx], udp_buf, rtc)? {
                *active_socket = idx;
                return Ok(());
            }
        }
        if let Some(index) = poll_readable_socket(sockets, wait)? {
            *active_socket = index;
            if try_recv_into_rtc(&sockets[index], udp_buf, rtc)? {
                return Ok(());
            }
        }
    }
    rtc.handle_input(Input::Timeout(Instant::now()))
        .context("handling str0m timeout")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cast_input::{
        ACTION_DOWN, ACTION_MOVE, ACTION_UP, ControlPermission, key, scroll, touch,
    };

    fn write_step(
        pending: &mut PendingDcWrites,
        inputs: &mut mpsc::Receiver<MediaInput>,
        written: &mut Vec<InputFrame>,
    ) -> bool {
        pending
            .write_one(inputs, |frame, _| {
                written.push(frame);
                Ok(())
            })
            .unwrap()
    }

    #[test]
    fn revocation_discards_backlog_but_releases_only_forwarded_gestures() {
        for disable in [false, true] {
            let permission = ControlPermission::new(true);
            let (tx, mut inputs) = mpsc::channel(16);
            let enqueue = |command| {
                tx.try_send(MediaInput {
                    permit: permission.permit().unwrap(),
                    command,
                })
                .unwrap();
            };
            let frame = |frame, locked| enqueue(MediaCommand::Frame { frame, locked });
            let mut pending = PendingDcWrites::default();
            let mut written = Vec::new();
            frame(key(29, 0, true), true);
            frame(key(29, 0, true), false); // repeat keeps the locked display
            frame(touch(ACTION_DOWN, 1, 2, 100, 200), false);
            frame(touch(ACTION_MOVE, 3, 4, 100, 200), true);
            for _ in 0..4 {
                assert!(write_step(&mut pending, &mut inputs, &mut written));
            }
            assert_eq!(
                written,
                [
                    key_for_display(29, 0, true, LOCK_DISPLAY),
                    key_for_display(29, 0, true, LOCK_DISPLAY),
                    touch(ACTION_DOWN, 1, 2, 100, 200),
                    touch(ACTION_MOVE, 3, 4, 100, 200),
                ]
            );
            written.clear();
            frame(touch(ACTION_MOVE, 5, 6, 100, 200), false);
            frame(touch(ACTION_UP, 5, 6, 100, 200), false);
            frame(key(29, 0, false), false);
            frame(key(3, 0, true), false);
            frame(key(3, 0, false), false);
            frame(scroll(0, 1, 5, 6, 100, 200), false);
            enqueue(MediaCommand::WakeLockScreen);
            if disable {
                permission.set_preference(false);
                permission.set_preference(true);
            } else {
                permission.toggle_pause();
                permission.toggle_pause();
            }
            frame(key(29, 0, true), false);
            frame(key(29, 0, false), true);
            while write_step(&mut pending, &mut inputs, &mut written) {}
            assert_eq!(
                written,
                [
                    touch(ACTION_UP, 3, 4, 100, 200),
                    key_for_display(29, 0, false, LOCK_DISPLAY),
                    key(29, 0, true),
                    key(29, 0, false),
                ]
            );
        }
    }

    #[test]
    fn idle_pause_balances_wake_and_key_down_without_waiting_for_new_input() {
        let permission = ControlPermission::new(true);
        let (tx, mut inputs) = mpsc::channel(2);
        let mut pending = PendingDcWrites::default();
        let mut written = Vec::new();
        for command in [
            MediaCommand::Frame {
                frame: key(8, 0, true),
                locked: false,
            },
            MediaCommand::WakeLockScreen,
        ] {
            tx.try_send(MediaInput {
                permit: permission.permit().unwrap(),
                command,
            })
            .unwrap();
            assert!(write_step(&mut pending, &mut inputs, &mut written));
        }
        permission.toggle_pause();
        assert!(write_step(&mut pending, &mut inputs, &mut written));
        assert!(write_step(&mut pending, &mut inputs, &mut written));
        assert!(!write_step(&mut pending, &mut inputs, &mut written));
        assert_eq!(
            written,
            [
                key(8, 0, true),
                key_for_display(KEYCODE_WAKE_LOCK_SCREEN, 0, true, LOCK_DISPLAY),
                key_for_display(KEYCODE_WAKE_LOCK_SCREEN, 0, false, LOCK_DISPLAY),
                key(8, 0, false),
            ]
        );
    }

    #[test]
    fn local_stop_balances_only_submitted_downs_even_mid_pause_or_wake() {
        for pause_steps in 0..=2 {
            let permission = ControlPermission::new(true);
            let (tx, mut inputs) = mpsc::channel(8);
            let enqueue = |command| {
                MediaInput {
                    permit: permission.permit().unwrap(),
                    command,
                }
                .enqueue(&tx)
                .unwrap();
            };
            let frame = |frame, locked| enqueue(MediaCommand::Frame { frame, locked });
            let mut pending = PendingDcWrites::default();
            let mut written = Vec::new();
            frame(key(8, 0, true), true);
            frame(key(8, 0, true), false);
            frame(touch(ACTION_DOWN, 2, 3, 100, 200), false);
            frame(touch(ACTION_MOVE, 4, 5, 100, 200), true);
            enqueue(MediaCommand::WakeLockScreen);
            for _ in 0..5 {
                assert!(write_step(&mut pending, &mut inputs, &mut written));
            }
            written.clear();
            frame(touch(ACTION_UP, 6, 7, 100, 200), true);
            frame(key(8, 0, false), false);
            enqueue(MediaCommand::WakeLockScreen);
            if pause_steps > 0 {
                permission.toggle_pause();
                permission.toggle_pause();
                // A new epoch can be queued or even prefetched, not submitted.
                frame(key(29, 0, true), false);
                for _ in 0..pause_steps {
                    assert!(write_step(&mut pending, &mut inputs, &mut written));
                }
            }
            let now = Instant::now();
            permission.stop();
            for _ in pause_steps..3 {
                assert_eq!(
                    pending
                        .drain_one(now, |frame, _| {
                            written.push(frame);
                            Ok(())
                        })
                        .unwrap(),
                    DrainStep::Written
                );
            }
            assert_eq!(
                written,
                [
                    key_for_display(KEYCODE_WAKE_LOCK_SCREEN, 0, false, LOCK_DISPLAY),
                    touch(ACTION_UP, 4, 5, 100, 200),
                    key_for_display(8, 0, false, LOCK_DISPLAY),
                ]
            );
            let unexpected = |_, _| -> Result<()> { panic!("replayed a release or a stale frame") };
            let DrainStep::WaitUntil(deadline) = pending.drain_one(now, unexpected).unwrap() else {
                panic!("closed before flushing the final release");
            };
            assert!(deadline.duration_since(now) < Duration::from_secs(1));
            assert_eq!(
                pending.drain_one(deadline, unexpected).unwrap(),
                DrainStep::Finished
            );
            pending.buffered = false;
            assert_eq!(
                pending.drain_one(now, unexpected).unwrap(),
                DrainStep::Finished
            );
        }
    }

    #[test]
    fn full_media_queue_can_drain_but_inactive_or_disconnected_peers_do_not_wait() {
        let permission = ControlPermission::new(true);
        let (tx, mut inputs) = mpsc::channel(1);
        let enqueue = |pressed| {
            MediaInput {
                permit: permission.permit().unwrap(),
                command: MediaCommand::Frame {
                    frame: key(8, 0, pressed),
                    locked: false,
                },
            }
            .enqueue(&tx)
        };
        let mut pending = PendingDcWrites::default();
        let mut written = Vec::new();
        let unexpected = |_, _| -> Result<()> { panic!("cannot release without an active peer") };
        let now = Instant::now();
        enqueue(true).unwrap();
        assert_eq!(
            pending.drain_one(now, unexpected).unwrap(),
            DrainStep::Finished
        );
        assert!(write_step(&mut pending, &mut inputs, &mut written));
        enqueue(true).unwrap();
        assert!(enqueue(false).is_err());
        assert!(!inputs.try_recv().unwrap().permit.is_current());
        assert_eq!(
            pending
                .drain_one(now, |frame, _| {
                    written.push(frame);
                    Ok(())
                })
                .unwrap(),
            DrainStep::Written
        );
        assert_eq!(written, [key(8, 0, true), key(8, 0, false)]);
        permission.abort();
        assert_eq!(
            pending.drain_one(now, unexpected).unwrap(),
            DrainStep::Finished
        );
    }

    #[test]
    fn transport_failure_revokes_backlog_and_abandons_the_drain() {
        let permission = ControlPermission::new(true);
        let (tx, mut inputs) = mpsc::channel(2);
        let mut pending = PendingDcWrites::default();
        for code in [8, 29] {
            MediaInput {
                permit: permission.permit().unwrap(),
                command: MediaCommand::Frame {
                    frame: key(code, 0, true),
                    locked: false,
                },
            }
            .enqueue(&tx)
            .unwrap();
        }
        let mut written = Vec::new();
        assert!(write_step(&mut pending, &mut inputs, &mut written));
        assert!(
            pending
                .write_one(&mut inputs, |_, _| bail!("channel closed"))
                .is_err()
        );
        assert!(!permission.enabled());
        permission.stop();
        assert_eq!(
            pending
                .drain_one(Instant::now(), |_, _| panic!("channel closed"))
                .unwrap(),
            DrainStep::Finished
        );
        assert_eq!(written, [key(8, 0, true)]);
    }

    #[test]
    fn parses_remote_media_roles_from_sdp() {
        let audio_only = "v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=sendonly\r\nm=video 9 UDP/TLS/RTP/SAVPF 100\r\na=inactive\r\n";
        assert_eq!(
            remote_media_from_sdp(audio_only),
            RemoteMedia {
                video: false,
                audio: true,
                data: false
            }
        );

        let video_and_dc = "v=0\r\nm=video 9 UDP/TLS/RTP/SAVPF 100\r\na=sendonly\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n";
        assert_eq!(
            remote_media_from_sdp(video_and_dc),
            RemoteMedia {
                video: true,
                audio: false,
                data: true
            }
        );

        let rejected = "v=0\r\nm=video 0 UDP/TLS/RTP/SAVPF 100\r\na=sendonly\r\n";
        assert!(!remote_media_from_sdp(rejected).video);
    }

    #[test]
    fn str0m_generates_normalized_h264_and_h265_offers() {
        for (h265, expected_rtpmap) in [
            (false, "a=rtpmap:100 H264/90000"),
            (true, "a=rtpmap:35 H265/90000"),
        ] {
            let config = ReceiverConfig {
                audio_enabled: true,
                h265_enabled: h265,
                ..Default::default()
            };
            let mut rtc = build_rtc(&config, Instant::now()).unwrap();
            rtc.add_local_candidate(
                Candidate::host("192.168.10.152:50000".parse().unwrap(), Protocol::Udp).unwrap(),
            );
            let mut sdp = rtc.sdp_api();
            let _v = sdp.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None);
            let _a = sdp.add_media(MediaKind::Audio, Direction::RecvOnly, None, None, None);
            let _dc = sdp.add_channel("OdmfDataChannel".into());
            let (offer, _) = sdp.apply().unwrap();
            let normalized = normalize_str0m_offer(&offer.to_sdp_string());
            assert!(normalized.contains(expected_rtpmap), "{normalized}");
            if h265 {
                assert!(normalized.contains("tx-mode=SRST"), "{normalized}");
            }
            assert!(
                normalized.contains("a=rtpmap:111 opus/48000/2"),
                "{normalized}"
            );
            assert!(
                normalized.contains("a=fmtp:111 minptime=10;sr=48000;stereo=1;useinbandfec=0"),
                "{normalized}"
            );
            assert!(normalized.contains("webrtc-datachannel"), "{normalized}");
            assert_eq!(offer_mids(&normalized).len(), 3);

            // Verify no RFC 8843 BUNDLE extmap ID or URI conflicts across m-sections.
            let mut id_to_uri = std::collections::HashMap::new();
            let mut uri_to_id = std::collections::HashMap::new();
            for line in normalized.lines().map(|l| l.trim_end_matches('\r')) {
                if let Some(rest) = line.strip_prefix("a=extmap:") {
                    let mut parts = rest.split_whitespace();
                    let id = parts.next().unwrap();
                    let uri = parts.next().unwrap();
                    if let Some(prev) = id_to_uri.insert(id, uri) {
                        assert_eq!(prev, uri, "conflicting extmap id {id} in:\n{normalized}");
                    }
                    if let Some(prev) = uri_to_id.insert(uri, id) {
                        assert_eq!(prev, id, "conflicting extmap uri {uri} in:\n{normalized}");
                    }
                }
            }
        }
    }

    #[test]
    fn str0m_loopback_replies_to_interaction_on_the_pc_channel() {
        use std::net::SocketAddr;

        let now = Instant::now();
        let client_addr: SocketAddr = "127.0.0.1:41001".parse().unwrap();
        let phone_addr: SocketAddr = "127.0.0.1:41002".parse().unwrap();

        let config = ReceiverConfig {
            audio_enabled: true,
            h265_enabled: false,
            ..Default::default()
        };
        let mut client = build_rtc(&config, now).unwrap();
        let mut phone = build_rtc(&config, now).unwrap();

        client.add_local_candidate(Candidate::host(client_addr, Protocol::Udp).unwrap());
        phone.add_local_candidate(Candidate::host(phone_addr, Protocol::Udp).unwrap());

        let (offer, pending, client_dc) = {
            let mut sdp = client.sdp_api();
            let _v = sdp.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None);
            let _a = sdp.add_media(MediaKind::Audio, Direction::RecvOnly, None, None, None);
            let dc = sdp.add_channel("data".into());
            let (offer, pending) = sdp.apply().unwrap();
            (offer, pending, dc)
        };
        let normalized_offer = normalize_offer(&offer.to_sdp_string());
        let remote_offer = SdpOffer::from_sdp_string(&normalized_offer).unwrap();
        let answer = phone.sdp_api().accept_offer(remote_offer).unwrap();
        client.sdp_api().accept_answer(pending, answer).unwrap();
        let phone_dc = phone
            .direct_api()
            .create_data_channel(str0m::channel::ChannelConfig {
                label: "phone".into(),
                ..Default::default()
            });
        assert!(!write_sink_parameters(&mut client, client_dc).unwrap());

        fn drain(
            rtc: &mut Rtc,
            out: &mut VecDeque<str0m::net::Transmit>,
            received: &mut Vec<ChannelData>,
        ) {
            loop {
                match rtc.poll_output().unwrap() {
                    Output::Timeout(_) => break,
                    Output::Transmit(tx) => out.push_back(tx),
                    Output::Event(Event::ChannelData(data)) => received.push(data),
                    Output::Event(_) => {}
                }
            }
        }

        let mut t = now;
        let mut client_received = Vec::new();
        let mut phone_received = Vec::new();
        let mut request_sent = false;
        let mut consult_pending = false;
        let mut replied = false;
        let payload = b"oplus-cast-input-frame";
        let mut to_phone = VecDeque::new();
        let mut to_client = VecDeque::new();

        for _ in 0..200 {
            drain(&mut client, &mut to_phone, &mut client_received);
            drain(&mut phone, &mut to_client, &mut phone_received);

            if !request_sent && let Some(mut ch) = phone.channel(phone_dc) {
                assert!(ch.write(false, br#"{"COMMAND":"interaction"}"#).unwrap());
                request_sent = true;
                drain(&mut phone, &mut to_client, &mut phone_received);
            }
            consult_pending |= client_received
                .drain(..)
                .any(|data| is_sink_interaction(&data));
            if consult_pending && write_sink_parameters(&mut client, client_dc).unwrap() {
                consult_pending = false;
                replied = true;
                drain(&mut client, &mut to_phone, &mut client_received);
                assert!(
                    client
                        .channel(client_dc)
                        .unwrap()
                        .write(true, payload)
                        .unwrap()
                );
                drain(&mut client, &mut to_phone, &mut client_received);
            }

            while let Some(tx) = to_phone.pop_front() {
                let recv = Receive {
                    proto: Protocol::Udp,
                    source: tx.source,
                    destination: tx.destination,
                    contents: (&*tx.contents).try_into().unwrap(),
                };
                phone.handle_input(Input::Receive(t, recv)).unwrap();
                drain(&mut phone, &mut to_client, &mut phone_received);
            }

            while let Some(tx) = to_client.pop_front() {
                let recv = Receive {
                    proto: Protocol::Udp,
                    source: tx.source,
                    destination: tx.destination,
                    contents: (&*tx.contents).try_into().unwrap(),
                };
                client.handle_input(Input::Receive(t, recv)).unwrap();
                drain(&mut client, &mut to_phone, &mut client_received);
            }

            if phone_received.len() >= 2 {
                break;
            }
            t += Duration::from_millis(10);
            client.handle_input(Input::Timeout(t)).unwrap();
            phone.handle_input(Input::Timeout(t)).unwrap();
        }

        assert!(replied, "PC did not answer the interaction");
        let [consult, input] = phone_received.as_slice() else {
            panic!("expected a text consult and a binary input frame");
        };
        assert_ne!(consult.id, phone_dc);
        assert!(!consult.binary);
        assert_eq!(
            serde_json::from_slice::<Value>(&consult.data).unwrap(),
            json!({
                "COMMAND":"SET_PARAMETER", "width":1080, "height":2376, "fps":60,
                "foldRotatesWithContent":false, "rotatesWithContent":true,
            })
        );
        assert_eq!(input.id, consult.id);
        assert!(input.binary);
        assert_eq!(input.data.as_slice(), payload);
    }

    #[test]
    fn sink_consult_ignores_binary_and_unrelated_messages() {
        let mut rtc = build_rtc(&ReceiverConfig::default(), Instant::now()).unwrap();
        let id = rtc.sdp_api().add_channel("test".into());
        for (binary, payload) in [
            (true, r#"{"COMMAND":"interaction"}"#),
            (
                false,
                r#"{"COMMAND":"SET_PARAMETER","value":"interaction"}"#,
            ),
            (false, r#""interaction""#),
            (false, "not JSON"),
        ] {
            assert!(!is_sink_interaction(&ChannelData {
                id,
                binary,
                data: payload.as_bytes().to_vec(),
            }));
        }
    }

    #[test]
    fn audio_and_video_roles_generate_separate_offers() {
        let (frames, _rx) = crate::cast_media::frame_channel();

        let audio_cfg = ReceiverConfig {
            audio_enabled: true,
            h265_enabled: true,
            role: CastPeerRole::Audio,
            ..Default::default()
        };
        let mut audio_peer = spawn_receiver(audio_cfg, 1, frames.clone()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let audio_sdp = loop {
            if let Some(SignalingMessage::Sdp { type_, sdp }) = audio_peer.try_outgoing() {
                assert_eq!(type_, "offer");
                break sdp;
            }
            assert!(Instant::now() < deadline, "audio peer offer timed out");
            std::thread::sleep(Duration::from_millis(10));
        };
        audio_peer.stop().unwrap();
        assert!(audio_sdp.contains("m=audio 9 "), "{audio_sdp}");
        assert!(
            audio_sdp.contains("a=rtpmap:111 opus/48000/2"),
            "{audio_sdp}"
        );
        assert!(
            audio_sdp.contains("a=fmtp:111 minptime=10;sr=48000;stereo=1;useinbandfec=0"),
            "{audio_sdp}"
        );
        assert!(!audio_sdp.contains("m=video "), "{audio_sdp}");
        assert!(!audio_sdp.contains("m=application "), "{audio_sdp}");

        let video_cfg = ReceiverConfig {
            audio_enabled: true,
            h265_enabled: true,
            role: CastPeerRole::Video,
            ..Default::default()
        };
        let mut video_peer = spawn_receiver(video_cfg, 2, frames).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let video_sdp = loop {
            if let Some(SignalingMessage::Sdp { type_, sdp }) = video_peer.try_outgoing() {
                assert_eq!(type_, "offer");
                break sdp;
            }
            assert!(Instant::now() < deadline, "video peer offer timed out");
            std::thread::sleep(Duration::from_millis(10));
        };
        video_peer.stop().unwrap();
        assert!(video_sdp.contains("m=video 9 "), "{video_sdp}");
        assert!(video_sdp.contains("m=application 9 "), "{video_sdp}");
        assert!(!video_sdp.contains("m=audio "), "{video_sdp}");

        let disabled_audio = ReceiverConfig {
            audio_enabled: false,
            h265_enabled: true,
            role: CastPeerRole::Audio,
            ..Default::default()
        };
        assert!(probe_config(&disabled_audio).is_err());
    }
}
