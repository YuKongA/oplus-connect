//! Native macOS ExpandCast sender: `ScreenCaptureKit` + `VideoToolbox` H.264 + `str0m` WebRTC.
mod capture;
mod encoder;

use super::{
    MediaGeometry, MediaSender, REPORT_INTERVAL, SenderConfig, SignalingMessage, TouchDispatch,
    adjusted_bitrate, bitrate_mode, parse_touch_frame,
};
use crate::persisted::ExpandCastSettings;
use anyhow::{Context, Result, anyhow};
use capture::ScreenCaptureSession;
use encoder::VideoToolboxH264Encoder;
use objc2_core_foundation::CFRetained;
use objc2_core_video::CVImageBuffer;
use std::{
    collections::VecDeque,
    io::ErrorKind,
    net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket},
    os::fd::AsRawFd,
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
            let result = run_pipeline(
                incoming_rx,
                outgoing_tx,
                touch_dispatch.clone(),
                &geometry_tx,
                &stop_thread,
                &config,
                mode,
            );
            let final_result = if let Some(err) = touch_dispatch
                .error
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
            {
                Err(anyhow!(err))
            } else {
                result
            };
            let _ = finished_tx.send(final_result);
        })
        .context("spawning macOS ExpandCast sender thread")?;

    Ok(MediaSender {
        incoming: incoming_tx,
        outgoing: outgoing_rx,
        touch: touch_rx,
        geometry: geometry_rx,
        finished,
        stop,
    })
}

struct BoundSocket {
    socket: UdpSocket,
    local_addr: SocketAddr,
}

fn bind_udp_sockets() -> Result<Vec<BoundSocket>> {
    let mut ips = oplus_connect_daemon::net_utils::private_interface_ips();
    if ips.is_empty() {
        ips.push(Ipv4Addr::LOCALHOST);
    }
    let mut bound = Vec::new();
    for ip in ips {
        if let Ok(socket) = UdpSocket::bind(SocketAddr::new(IpAddr::V4(ip), 0))
            && socket.set_nonblocking(true).is_ok()
            && let Ok(local_addr) = socket.local_addr()
        {
            bound.push(BoundSocket { socket, local_addr });
        }
    }
    if bound.is_empty() {
        let socket = UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))
            .context("binding fallback loopback ExpandCast UDP socket")?;
        socket.set_nonblocking(true)?;
        let local_addr = socket.local_addr()?;
        bound.push(BoundSocket { socket, local_addr });
    }
    Ok(bound)
}

fn poll_readable_socket(sockets: &[BoundSocket], wait: Duration) -> Result<Option<usize>> {
    let mut fds: Vec<libc::pollfd> = sockets
        .iter()
        .map(|s| libc::pollfd {
            fd: s.socket.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        })
        .collect();
    let timeout_ms = wait.as_millis().clamp(1, i32::MAX as u128) as libc::c_int;
    let rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout_ms) };
    if rc < 0 {
        let err = std::io::Error::last_os_error();
        if err.kind() == ErrorKind::Interrupted {
            return Ok(None);
        }
        return Err(err).context("polling ExpandCast UDP sockets");
    }
    if rc == 0 {
        return Ok(None);
    }
    Ok(fds
        .iter()
        .position(|pfd| (pfd.revents & (libc::POLLIN | libc::POLLERR | libc::POLLHUP)) != 0))
}

fn parse_remote_candidate(raw: &str) -> Option<Candidate> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let stripped = trimmed.strip_prefix("a=").unwrap_or(trimmed);
    Candidate::from_sdp_string(stripped).ok()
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
        .set_stats_interval(Some(REPORT_INTERVAL));
    builder
        .codec_config()
        .add_h264(Pt::new_with_value(H264_PT), None, true, 0x42e01f);
    builder.build(start)
}

fn run_pipeline(
    mut incoming_rx: mpsc::Receiver<SignalingMessage>,
    outgoing_tx: mpsc::Sender<SignalingMessage>,
    touch_dispatch: Arc<TouchDispatch>,
    geometry_tx: &watch::Sender<Option<MediaGeometry>>,
    stop: &AtomicBool,
    config: &SenderConfig,
    mode: super::BitrateMode,
) -> Result<()> {
    let out_width = (config.width & !1).max(2);
    let out_height = (config.height & !1).max(2);
    let render_width = (config.render_width & !1).max(2).min(out_width);
    let render_height = (config.render_height & !1).max(2).min(out_height);
    let pad_x = out_width.saturating_sub(render_width) / 2;
    let pad_y = out_height.saturating_sub(render_height) / 2;

    let mut encoder =
        VideoToolboxH264Encoder::new(out_width, out_height, config.fps, mode.initial)?;
    let capture = ScreenCaptureSession::start(out_width, out_height, config.fps)?;

    geometry_tx.send_replace(Some(MediaGeometry {
        out_width,
        out_height,
        render_width,
        render_height,
        pad_x,
        pad_y,
    }));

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

    let (offer, pending_offer, video_mid) = {
        let mut sdp = rtc.sdp_api();
        let video_mid: Mid = sdp.add_media(MediaKind::Video, Direction::SendRecv, None, None, None);
        let _dc = sdp.add_channel("OdmfDataChannel".into());
        let (offer, pending) = sdp
            .apply()
            .ok_or_else(|| anyhow!("str0m failed to produce ExpandCast SDP offer"))?;
        (offer, pending, video_mid)
    };

    let raw_offer = offer.to_sdp_string();
    let mids = extract_mids(&raw_offer);
    let video_mid_str = mids
        .first()
        .cloned()
        .unwrap_or_else(|| video_mid.to_string());
    let app_mid_str = mids.get(1).cloned().unwrap_or_else(|| "1".to_owned());

    let wire_offer = format_wire_offer(&raw_offer, &video_mid_str, &app_mid_str);
    outgoing_tx
        .try_send(SignalingMessage::Sdp {
            type_: "offer".into(),
            sdp: wire_offer,
        })
        .map_err(|err| anyhow!("outgoing ExpandCast signaling queue full or closed: {err}"))?;

    for candidate in local_candidates {
        let _ = outgoing_tx.try_send(SignalingMessage::Ice {
            candidate,
            sdp_mline_index: 0,
            mid: Some("0".into()),
        });
    }

    let mut pending_offer: Option<SdpPendingOffer> = Some(pending_offer);
    let mut remote_description_set = false;
    let mut remote_ice_pending: VecDeque<String> = VecDeque::new();
    let mut connected = false;
    let mut force_keyframe = true;
    let mut current_bitrate = mode.initial;
    let mut last_frame: Option<CFRetained<CVImageBuffer>> = None;
    let mut last_encoded_at = Instant::now();
    let frame_interval = Duration::from_secs_f64(1.0 / f64::from(config.fps.max(1)));
    let mut next_capture_at = Instant::now();
    let mut udp_buf = vec![0u8; 65_536];

    while !stop.load(Ordering::Acquire) && rtc.is_alive() {
        if let Some(err) = capture.error() {
            return Err(anyhow!("ScreenCaptureKit stream stopped: {err}"));
        }

        // 1. Drain str0m outputs until Timeout.
        let timeout = loop {
            match rtc
                .poll_output()
                .context("polling ExpandCast str0m output")?
            {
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
                        tracing::info!("macOS ExpandCast WebRTC peer connected");
                        connected = true;
                        force_keyframe = true;
                    }
                    Event::IceConnectionStateChange(state) => {
                        tracing::debug!(?state, "macOS ExpandCast ICE state changed");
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
                        if mode.adaptive
                            && let Some(loss) = stats.loss
                        {
                            let next =
                                adjusted_bitrate(current_bitrate, f64::from(loss), mode.initial);
                            if next != current_bitrate && encoder.set_bitrate_kbps(next).is_ok() {
                                tracing::debug!(
                                    old = current_bitrate,
                                    new = next,
                                    loss,
                                    "adjusted macOS ExpandCast H.264 bitrate"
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

        // 4. Feed latest captured desktop frame into VideoToolbox encoder on cadence.
        let now = Instant::now();
        if connected && now >= next_capture_at {
            if let Some(fresh) = capture.take_latest_frame() {
                last_frame = Some(fresh);
                let pts = (now.duration_since(start).as_secs_f64() * 90_000.0) as i64;
                let key = std::mem::take(&mut force_keyframe);
                if let Err(err) = encoder.encode(last_frame.as_ref().unwrap(), pts, key) {
                    tracing::warn!(%err, "VideoToolbox H.264 encode failed");
                } else {
                    last_encoded_at = now;
                }
            } else if let Some(ref held) = last_frame
                && (force_keyframe || now.duration_since(last_encoded_at) >= IDLE_REPEAT_INTERVAL)
            {
                let pts = (now.duration_since(start).as_secs_f64() * 90_000.0) as i64;
                let key = std::mem::take(&mut force_keyframe);
                if let Err(err) = encoder.encode(held, pts, key) {
                    tracing::warn!(%err, "VideoToolbox H.264 repeat encode failed");
                } else {
                    last_encoded_at = now;
                }
            }
            next_capture_at = now + frame_interval;
        }

        // 5. Write at most ONE encoded Annex-B H.264 frame to str0m per drain cycle.
        if connected
            && let Some(encoded) = encoder.try_recv()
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
            }
            continue;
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
