//! Cross-platform `str0m` WebRTC ExpandCast sender for tablet secondary display.
#[cfg(target_os = "linux")]
use super::linux as backend;
#[cfg(target_os = "macos")]
use super::macos as backend;
use super::{
    MediaGeometry, MediaSender, REPORT_INTERVAL, SenderConfig, SignalingMessage, TouchDispatch,
    adjusted_bitrate, bitrate_mode, parse_touch_frame,
};
use crate::persisted::ExpandCastSettings;
use crate::webrtc_net::{bind_udp_sockets, parse_remote_candidate, poll_readable_socket};
use anyhow::{Context, Result, anyhow};
use std::{
    collections::VecDeque,
    io::ErrorKind,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use str0m::{
    Candidate, Event, IceConnectionState, Input, Output, Rtc,
    change::{SdpAnswer, SdpPendingOffer},
    media::{Direction, Frequency, MediaKind, MediaTime, Mid, Pt},
    net::{Protocol, Receive},
};
use tokio::sync::{mpsc, watch};

const H264_PT: u8 = 100;
const IDLE_REPEAT_INTERVAL: Duration = Duration::from_millis(250);

#[derive(Debug)]
pub(crate) struct EncodedFrame {
    pub(crate) annex_b: Vec<u8>,
    pub(crate) pts_90khz: i64,
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) is_keyframe: bool,
}

pub fn spawn_sender(config: SenderConfig) -> Result<MediaSender> {
    let settings = ExpandCastSettings {
        fps: config.fps,
        bitrate_kbps: config.bitrate_kbps,
        adaptive_bitrate: config.adaptive_bitrate,
    };
    if !settings.is_valid() {
        return Err(anyhow!("invalid ExpandCast sender settings"));
    }
    let override_value = std::env::var("OPLUS_EXPAND_CAST_BITRATE").ok();
    let mode = bitrate_mode(&config, override_value.as_deref())?;

    let (incoming_tx, incoming_rx) = mpsc::channel(64);
    let (outgoing_tx, outgoing_rx) = mpsc::channel(64);
    let (finished_tx, finished) = tokio::sync::oneshot::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_thread = stop.clone();
    let (touch_tx, touch_rx) = mpsc::channel(256);
    let (geometry_tx, geometry_rx) = watch::channel(None);
    let touch_dispatch = Arc::new(TouchDispatch {
        tx: touch_tx,
        error: Mutex::new(None),
        stop: stop.clone(),
        used: AtomicBool::new(false),
    });

    std::thread::Builder::new()
        .name("oplus-expand-cast-sender".into())
        .spawn(move || {
            let result = (|| -> Result<()> {
                let mut incoming_rx = incoming_rx;
                let mut last_error = None;
                let attempts = backend::pin_attempts(&config);
                for &pin_capture in attempts {
                    let outcome = run_pipeline(
                        &mut incoming_rx,
                        outgoing_tx.clone(),
                        touch_dispatch.clone(),
                        &geometry_tx,
                        &stop_thread,
                        &config,
                        mode,
                        pin_capture,
                    );
                    if let Some(error) = touch_dispatch
                        .error
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .take()
                    {
                        return Err(anyhow!(error));
                    }
                    match outcome {
                        Ok(()) => return Ok(()),
                        Err(error) => last_error = Some(error),
                    }
                    if stop_thread.load(Ordering::Acquire) {
                        return Ok(());
                    }
                    if pin_capture {
                        tracing::warn!(
                            "compositor does not resize virtual outputs to the requested stream size ({:#}); \
                             falling back to the compositor size and letterboxing",
                            last_error.as_ref().expect("error recorded")
                        );
                    }
                }
                Err(last_error.unwrap_or_else(|| anyhow!("ExpandCast sender stopped")))
            })();
            let _ = finished_tx.send(result);
        })
        .context("spawning ExpandCast sender thread")?;

    Ok(MediaSender {
        incoming: incoming_tx,
        outgoing: outgoing_rx,
        touch: touch_rx,
        geometry: geometry_rx,
        finished,
        stop,
    })
}

/// Extract ordered `a=mid:` values from a `str0m` offer SDP.
fn extract_mids(sdp: &str) -> Vec<String> {
    sdp.lines()
        .filter_map(|line| line.trim_end_matches('\r').strip_prefix("a=mid:"))
        .map(|m| m.trim().to_owned())
        .collect()
}

/// Normalize `str0m`'s offer SDP to the wire format the tablet's ODMF WebRTC client expects:
/// `a=group:BUNDLE 0 1`, `a=mid:0` (video), `a=mid:1` (application), port 9 on `m=application`,
/// no `a=bundle-only` or `a=rtcp-mux-only`, and standard H.264 PT 100 `fmtp`.
fn format_wire_offer(sdp: &str, video_mid: &str, app_mid: &str) -> String {
    let video_mid_line = format!("a=mid:{video_mid}");
    let app_mid_line = format!("a=mid:{app_mid}");
    let mut lines = Vec::new();
    for line in sdp.lines().map(|l| l.trim_end_matches('\r')) {
        if line == "a=rtcp-mux-only" || line == "a=bundle-only" {
            continue;
        }
        if line.starts_with("a=group:BUNDLE") {
            lines.push("a=group:BUNDLE 0 1".to_string());
        } else if line == video_mid_line {
            lines.push("a=mid:0".to_string());
        } else if line == app_mid_line {
            lines.push("a=mid:1".to_string());
        } else if line.starts_with("m=application 0") {
            lines.push("m=application 9 UDP/DTLS/SCTP webrtc-datachannel".to_string());
        } else if line.starts_with("a=fmtp:100 ") {
            lines.push(
                "a=fmtp:100 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f"
                    .to_string(),
            );
        } else {
            lines.push(line.to_string());
        }
    }
    let mut text = lines.join("\r\n");
    text.push_str("\r\n");
    text
}

/// Map the tablet's SDP answer mids (`0`, `1`) back to `str0m`'s internal mids.
fn parse_wire_answer(sdp: &str, video_mid: &str, app_mid: &str) -> String {
    let mut lines = Vec::new();
    for line in sdp.lines().map(|l| l.trim_end_matches('\r')) {
        if line.starts_with("a=group:BUNDLE") {
            lines.push(format!("a=group:BUNDLE {video_mid} {app_mid}"));
        } else if line == "a=mid:0" {
            lines.push(format!("a=mid:{video_mid}"));
        } else if line == "a=mid:1" {
            lines.push(format!("a=mid:{app_mid}"));
        } else {
            lines.push(line.to_string());
        }
    }
    let mut text = lines.join("\r\n");
    text.push_str("\r\n");
    text
}

fn build_sender_rtc(start: Instant) -> Rtc {
    let mut builder = Rtc::builder()
        .clear_codecs()
        .set_stats_interval(Some(Duration::from_secs(2)));
    {
        let codecs = builder.codec_config();
        codecs.add_h264(Pt::new_with_value(H264_PT), None, true, 0x42e01f);
    }
    builder.build(start)
}

#[allow(clippy::too_many_arguments)]
fn run_pipeline(
    incoming_rx: &mut mpsc::Receiver<SignalingMessage>,
    outgoing_tx: mpsc::Sender<SignalingMessage>,
    touch_dispatch: Arc<TouchDispatch>,
    geometry_tx: &watch::Sender<Option<MediaGeometry>>,
    stop: &AtomicBool,
    config: &SenderConfig,
    mode: super::BitrateMode,
    pin_capture: bool,
) -> Result<()> {
    let fps = config.fps.max(1);
    let mut current_bitrate = mode.initial;
    let (mut media, geometry) =
        backend::MediaPipeline::start(config, current_bitrate, pin_capture)?;
    geometry_tx.send_replace(Some(geometry));

    let sockets = bind_udp_sockets()?;
    let start = Instant::now();
    let mut rtc = build_sender_rtc(start);
    let mut local_candidates = Vec::new();
    for bound in &sockets {
        if let Ok(candidate) = Candidate::host(bound.local_addr, Protocol::Udp) {
            let sdp_cand = candidate.to_sdp_string();
            rtc.add_local_candidate(candidate);
            local_candidates.push(sdp_cand);
        }
    }

    let (offer, pending_offer, video_mid): (_, SdpPendingOffer, Mid) = {
        let mut sdp = rtc.sdp_api();
        let video_mid = sdp.add_media(MediaKind::Video, Direction::SendRecv, None, None, None);
        let _dc = sdp.add_channel("OdmfDataChannel".into());
        let (offer, pending) = sdp
            .apply()
            .ok_or_else(|| anyhow!("str0m failed to produce ExpandCast offer"))?;
        (offer, pending, video_mid)
    };

    let raw_offer = offer.to_sdp_string();
    let mids = extract_mids(&raw_offer);
    let video_mid_str = mids
        .first()
        .cloned()
        .unwrap_or_else(|| video_mid.to_string());
    let app_mid_str = mids.get(1).cloned().unwrap_or_else(|| "1".to_string());
    let wire_offer = format_wire_offer(&raw_offer, &video_mid_str, &app_mid_str);

    tracing::info!(
        "Sending ExpandCast offer SDP ({} bytes, {}x{} @ {} fps, {} kbps)",
        wire_offer.len(),
        geometry.out_width,
        geometry.out_height,
        fps,
        current_bitrate
    );
    outgoing_tx
        .try_send(SignalingMessage::Sdp {
            type_: "offer".to_string(),
            sdp: wire_offer,
        })
        .map_err(|_| anyhow!("ExpandCast outgoing signaling queue full or closed"))?;

    for cand in local_candidates {
        let _ = outgoing_tx.try_send(SignalingMessage::Ice {
            candidate: cand,
            sdp_mline_index: 0,
            mid: Some("0".to_string()),
        });
    }

    let mut pending_offer = Some(pending_offer);
    let mut remote_description_set = false;
    let mut remote_ice_pending: VecDeque<String> = VecDeque::with_capacity(64);
    let mut connected = false;
    let mut force_keyframe = true;
    let frame_interval = Duration::from_secs_f64(1.0 / f64::from(fps));
    let mut next_capture_at = Instant::now();
    let mut last_encoded_at = Instant::now() - IDLE_REPEAT_INTERVAL;
    let mut report_at = Instant::now() + REPORT_INTERVAL;
    let mut frames_encoded = 0u64;
    let mut frames_sent = 0u64;
    let mut last_loss: Option<f32> = None;
    let log_stats = std::env::var("OPLUS_EXPAND_CAST_STATS").is_ok();
    let mut udp_buf = vec![0u8; 65_536];

    while !stop.load(Ordering::Acquire) && rtc.is_alive() {
        if let Some(err) = media.take_error() {
            return Err(anyhow!("capture stopped: {err}"));
        }

        // 1. Drain str0m outputs until Timeout.
        let timeout = loop {
            match rtc.poll_output().context("polling ExpandCast str0m")? {
                Output::Timeout(when) => break when,
                Output::Transmit(tx) => {
                    let target = sockets
                        .iter()
                        .find(|s| s.local_addr == tx.source)
                        .unwrap_or(&sockets[0]);
                    if let Err(err) = target.socket.send_to(&tx.contents, tx.destination)
                        && !matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted)
                    {
                        tracing::debug!(%err, dest = %tx.destination, "ExpandCast UDP send failed");
                    }
                }
                Output::Event(event) => match event {
                    Event::Connected => {
                        tracing::info!("ExpandCast WebRTC peer connected");
                        connected = true;
                        force_keyframe = true;
                    }
                    Event::IceConnectionStateChange(state) => {
                        tracing::debug!(?state, "ExpandCast ICE state changed");
                        if state == IceConnectionState::Disconnected {
                            touch_dispatch
                                .channel_closed(touch_dispatch.used.load(Ordering::Acquire));
                            return Ok(());
                        }
                    }
                    Event::ChannelOpen(cid, label) => {
                        tracing::info!(?cid, %label, "ExpandCast DataChannel opened");
                    }
                    Event::ChannelClose(_) => {
                        touch_dispatch.channel_closed(touch_dispatch.used.load(Ordering::Acquire));
                    }
                    Event::ChannelData(data) => {
                        if let Some(event) = parse_touch_frame(&data.data) {
                            touch_dispatch.used.store(true, Ordering::Release);
                            touch_dispatch.send(event);
                        }
                    }
                    Event::KeyframeRequest(_) => {
                        force_keyframe = true;
                    }
                    Event::MediaEgressStats(stats) => {
                        last_loss = stats.loss;
                        if mode.adaptive
                            && let Some(loss) = stats.loss
                        {
                            let next =
                                adjusted_bitrate(current_bitrate, f64::from(loss), mode.initial);
                            if next != current_bitrate && media.set_bitrate_kbps(next).is_ok() {
                                tracing::debug!(
                                    old = current_bitrate,
                                    new = next,
                                    loss,
                                    "adjusted ExpandCast H.264 bitrate"
                                );
                                current_bitrate = next;
                            }
                        }
                    }
                    _ => {}
                },
            }
        };

        // 2. Apply at most ONE incoming signaling message per drain cycle.
        let mut mutated = false;
        match incoming_rx.try_recv() {
            Ok(SignalingMessage::Sdp { type_, sdp }) if type_.eq_ignore_ascii_case("answer") => {
                if let Some(pending) = pending_offer.take() {
                    let local_sdp = parse_wire_answer(&sdp, &video_mid_str, &app_mid_str);
                    let answer = SdpAnswer::from_sdp_string(&local_sdp)
                        .context("parsing ExpandCast remote SDP answer")?;
                    rtc.sdp_api()
                        .accept_answer(pending, answer)
                        .context("applying ExpandCast remote SDP answer")?;
                    remote_description_set = true;
                    mutated = true;
                }
            }
            Ok(SignalingMessage::Ice { candidate, .. }) => {
                if remote_description_set {
                    if let Some(cand) = parse_remote_candidate(&candidate) {
                        rtc.add_remote_candidate(cand);
                        mutated = true;
                    }
                } else {
                    remote_ice_pending.push_back(candidate);
                }
            }
            Ok(_) => {}
            Err(mpsc::error::TryRecvError::Empty) => {}
            Err(mpsc::error::TryRecvError::Disconnected) => break,
        }
        if mutated {
            continue;
        }

        // 3. Flush one queued remote ICE candidate once remote SDP is set.
        if remote_description_set
            && let Some(candidate) = remote_ice_pending.pop_front()
            && let Some(cand) = parse_remote_candidate(&candidate)
        {
            rtc.add_remote_candidate(cand);
            continue;
        }

        // 4. Feed latest captured desktop frame into the H.264 encoder on cadence.
        let now = Instant::now();
        if connected && now >= next_capture_at {
            let pts = (now.duration_since(start).as_secs_f64() * 90_000.0) as i64;
            let key = force_keyframe;
            let idle_repeat = now.duration_since(last_encoded_at) >= IDLE_REPEAT_INTERVAL;
            match media.encode_step(pts, key, idle_repeat) {
                Ok(true) => {
                    if key {
                        force_keyframe = false;
                    }
                    last_encoded_at = now;
                    frames_encoded += 1;
                }
                Ok(false) => {}
                Err(err) => {
                    tracing::warn!(%err, "ExpandCast H.264 encode failed");
                }
            }
            next_capture_at = now + frame_interval;
        }

        // 5. Write at most ONE encoded Annex-B H.264 frame to str0m per drain cycle.
        if connected
            && let Some(encoded) = media.try_recv_encoded()
            && let Some(writer) = rtc.writer(video_mid)
        {
            let media_time = MediaTime::new(encoded.pts_90khz.max(0) as u64, Frequency::NINETY_KHZ);
            if let Err(err) = writer.write(
                Pt::new_with_value(H264_PT),
                Instant::now(),
                media_time,
                encoded.annex_b,
            ) {
                tracing::debug!(%err, "ExpandCast str0m frame write failed");
            } else {
                frames_sent += 1;
            }
            continue;
        }

        if log_stats && now >= report_at {
            tracing::info!(
                frames_encoded,
                frames_sent,
                bitrate_kbps = current_bitrate,
                loss = ?last_loss,
                "ExpandCast str0m stats"
            );
            report_at = now + REPORT_INTERVAL;
        }

        // 6. Wait for incoming UDP packet or next timeout slice (capped at 5ms for low latency).
        let now = Instant::now();
        let wait = timeout
            .saturating_duration_since(now)
            .min(Duration::from_millis(5));
        if wait.is_zero() {
            rtc.handle_input(Input::Timeout(now))
                .context("handling ExpandCast str0m timeout")?;
            continue;
        }
        if let Some(index) = poll_readable_socket(&sockets, wait)? {
            let bound = &sockets[index];
            match bound.socket.recv_from(&mut udp_buf) {
                Ok((n, source)) => {
                    let recv = Receive {
                        proto: Protocol::Udp,
                        source,
                        destination: bound.local_addr,
                        contents: (&udp_buf[..n])
                            .try_into()
                            .context("invalid ExpandCast UDP datagram")?,
                    };
                    rtc.handle_input(Input::Receive(Instant::now(), recv))
                        .context("handling ExpandCast str0m UDP receive")?;
                }
                Err(err)
                    if matches!(
                        err.kind(),
                        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                    ) =>
                {
                    rtc.handle_input(Input::Timeout(Instant::now()))
                        .context("handling ExpandCast str0m timeout")?;
                }
                Err(err) => return Err(err).context("reading ExpandCast UDP socket"),
            }
        } else {
            rtc.handle_input(Input::Timeout(Instant::now()))
                .context("handling ExpandCast str0m timeout")?;
        }
    }

    rtc.disconnect();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_expand_cast_offer_and_answer_mids_for_tablet_wire_format() {
        let mut rtc = build_sender_rtc(Instant::now());
        let (offer, _) = {
            let mut sdp = rtc.sdp_api();
            let _v = sdp.add_media(MediaKind::Video, Direction::SendRecv, None, None, None);
            let _dc = sdp.add_channel("OdmfDataChannel".into());
            sdp.apply().unwrap()
        };
        let raw = offer.to_sdp_string();
        let mids = extract_mids(&raw);
        assert_eq!(mids.len(), 2);

        let wire = format_wire_offer(&raw, &mids[0], &mids[1]);
        assert!(wire.contains("a=group:BUNDLE 0 1"), "{wire}");
        assert!(wire.contains("a=mid:0"), "{wire}");
        assert!(wire.contains("a=mid:1"), "{wire}");
        assert!(
            wire.contains(
                "a=fmtp:100 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f"
            ),
            "{wire}"
        );
        assert!(!wire.contains("a=bundle-only"), "{wire}");
        assert!(!wire.contains("a=rtcp-mux-only"), "{wire}");

        let answer_wire = "v=0\r\na=group:BUNDLE 0 1\r\nm=video 9 UDP/TLS/RTP/SAVPF 100\r\na=mid:0\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\na=mid:1\r\n";
        let restored = parse_wire_answer(answer_wire, &mids[0], &mids[1]);
        assert!(restored.contains(&format!("a=group:BUNDLE {} {}", mids[0], mids[1])));
        assert!(restored.contains(&format!("a=mid:{}", mids[0])));
        assert!(restored.contains(&format!("a=mid:{}", mids[1])));
    }
}
