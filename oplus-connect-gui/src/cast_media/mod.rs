//! GUI-owned WebRTC video/audio receiver with bounded signaling.
//!
//! The daemon adapter owns signaling transport; no frames cross that boundary.
//! Both Linux and macOS use `str0m` for WebRTC; Linux decodes via FFmpeg VA-API/SW + PipeWire/Opus,
//! and macOS uses VideoToolbox + AudioToolbox.
use crate::cast_input::{InputFrame, InputPermit};
#[cfg(any(target_os = "macos", test))]
use anyhow::Context;
use anyhow::{Result, bail};
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::sync::mpsc;

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod engine;
#[cfg(target_os = "linux")]
pub(crate) mod linux;
#[cfg(target_os = "macos")]
mod macos;

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use engine::{MediaReceiver, probe_config, spawn_receiver};

pub(crate) const MAX_PENDING_ICE: usize = 64;
pub(crate) const DESCRIPTION_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignalingMessage {
    Sdp {
        type_: String,
        sdp: String,
    },
    Ice {
        candidate: String,
        sdp_mline_index: u32,
        /// Actual `a=mid:` of that m-section. The phone requires `id` and uses
        /// it as the SDP mid, so the index alone is not enough.
        mid: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CastPeerRole {
    /// Fallback when the daemon does not report a transport bus role.
    #[default]
    Dual,
    Video,
    Audio,
}

#[derive(Debug, Clone)]
pub struct ReceiverConfig {
    pub incoming_capacity: usize,
    pub outgoing_capacity: usize,
    pub event_capacity: usize,
    pub audio_enabled: bool,
    pub h265_enabled: bool,
    pub role: CastPeerRole,
}

pub(crate) const CAST_VIDEO_WIDTH: u32 = 1080;
pub(crate) const CAST_VIDEO_FPS: u32 = 60;

impl Default for ReceiverConfig {
    fn default() -> Self {
        Self {
            incoming_capacity: 64,
            outgoing_capacity: 64,
            event_capacity: 32,
            audio_enabled: crate::cast_settings::audio(),
            h265_enabled: crate::cast_settings::h265(),
            role: CastPeerRole::Dual,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaEvent {
    Error(String),
    Ended,
}

/// Frame counters are incremented on streaming threads without allocating.
/// Dimensions change on decoded CAPS events, not on each frame.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReceiverStatus {
    pub running: bool,
    pub remote_description_set: bool,
    pub input_ready: bool,
    pub remote_sends_video: bool,
    pub frames_received: u64,
    pub frames_decoded: u64,
    pub frames_presented: u64,
    pub video_pad_seen: bool,
    pub width: u32,
    pub height: u32,
    pub last_error: Option<String>,
}

/// Square-pixel display size, bounded on both portrait and landscape long sides.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn display_size(width: u32, height: u32, par: (i32, i32)) -> (u32, u32) {
    const MAX_SIDE: f64 = 1560.0;
    let ratio = if par.0 > 0 && par.1 > 0 {
        par.0 as f64 / par.1 as f64
    } else {
        1.0
    };
    let width = width.max(2) as f64 * ratio;
    let height = height.max(2) as f64;
    let scale = (MAX_SIDE / width.max(height)).min(1.0);
    (
        ((width * scale) as u32 & !1).max(2),
        ((height * scale) as u32 & !1).max(2),
    )
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn packed_bgra(plane: &[u8], stride: i32, width: u32, height: u32) -> Result<Vec<u8>> {
    let row_bytes = (width as usize)
        .checked_mul(4)
        .context("BGRA row size overflow")?;
    let stride = usize::try_from(stride).context("negative BGRA stride")?;
    let height = height as usize;
    if row_bytes == 0 || height == 0 || stride < row_bytes {
        bail!("invalid BGRA dimensions or stride");
    }
    let required = (height - 1)
        .checked_mul(stride)
        .and_then(|offset| offset.checked_add(row_bytes))
        .context("BGRA plane size overflow")?;
    if plane.len() < required {
        bail!("BGRA plane is smaller than its negotiated layout");
    }
    if stride == row_bytes {
        return Ok(plane[..required].to_vec());
    }
    let mut data = Vec::with_capacity(
        row_bytes
            .checked_mul(height)
            .context("BGRA size overflow")?,
    );
    for row in 0..height {
        let offset = row * stride;
        data.extend_from_slice(&plane[offset..offset + row_bytes]);
    }
    Ok(data)
}

/// Latest tightly packed BGRA frame; slow repaints replace rather than queue it.
pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

// All video peers in one session share one UI mailbox. The first peer to
// publish owns it until that peer is stopped and joined by the session.
#[derive(Default)]
struct FrameSlot {
    peer: Option<u64>,
    pending: Option<VideoFrame>,
}

#[derive(Clone)]
pub struct FrameSender {
    slot: Arc<Mutex<FrameSlot>>,
    wake: mpsc::Sender<()>,
}

#[derive(Clone)]
pub(crate) struct PeerFrames {
    pub(crate) id: u64,
    pub(crate) sender: FrameSender,
}

pub struct FrameReceiver {
    slot: Arc<Mutex<FrameSlot>>,
    wake: mpsc::Receiver<()>,
}

pub fn frame_channel() -> (FrameSender, FrameReceiver) {
    let slot = Arc::new(Mutex::new(FrameSlot::default()));
    let (tx, rx) = mpsc::channel(1);
    (
        FrameSender {
            slot: slot.clone(),
            wake: tx,
        },
        FrameReceiver { slot, wake: rx },
    )
}

impl FrameSender {
    pub(crate) fn publish(&self, peer: u64, frame: VideoFrame) {
        let mut slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        if *slot.peer.get_or_insert(peer) == peer && slot.pending.replace(frame).is_none() {
            // A full channel already has the required wake (e.g. on peer switch).
            let _ = self.wake.try_send(());
        }
    }

    pub fn video_peer(&self) -> Option<u64> {
        self.slot.lock().unwrap_or_else(|e| e.into_inner()).peer
    }

    pub fn remove_peer(&self, peer: u64) {
        let mut slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        if slot.peer == Some(peer) {
            *slot = FrameSlot::default();
        }
    }
}

impl FrameReceiver {
    pub async fn recv(&mut self) -> Option<VideoFrame> {
        while self.wake.recv().await.is_some() {
            if let Some(frame) = self
                .slot
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .pending
                .take()
            {
                return Some(frame);
            }
        }
        None
    }
}

#[derive(Default)]
pub(crate) struct SharedStatus {
    pub(crate) running: AtomicBool,
    pub(crate) remote_description_set: AtomicBool,
    pub(crate) frames_received: AtomicU64,
    pub(crate) frames_decoded: AtomicU64,
    pub(crate) frames_presented: AtomicU64,
    pub(crate) input_ready: AtomicBool,
    pub(crate) remote_sends_video: AtomicBool,
    pub(crate) video_pad_seen: AtomicBool,
    pub(crate) width: AtomicU32,
    pub(crate) height: AtomicU32,
    pub(crate) last_error: Mutex<Option<String>>,
}

impl SharedStatus {
    pub(crate) fn error(&self) -> Option<String> {
        self.last_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub(crate) fn fail(&self, error: impl ToString) {
        let mut slot = self.last_error.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_none() {
            *slot = Some(error.to_string());
        }
    }

    pub(crate) fn snapshot(&self) -> ReceiverStatus {
        ReceiverStatus {
            running: self.running.load(Ordering::Acquire),
            remote_description_set: self.remote_description_set.load(Ordering::Acquire),
            input_ready: self.input_ready.load(Ordering::Acquire),
            remote_sends_video: self.remote_sends_video.load(Ordering::Acquire),
            frames_received: self.frames_received.load(Ordering::Relaxed),
            frames_decoded: self.frames_decoded.load(Ordering::Relaxed),
            frames_presented: self.frames_presented.load(Ordering::Relaxed),
            video_pad_seen: self.video_pad_seen.load(Ordering::Acquire),
            width: self.width.load(Ordering::Relaxed),
            height: self.height.load(Ordering::Relaxed),
            last_error: self.error(),
        }
    }
}

pub(crate) struct MediaInput {
    pub permit: InputPermit,
    pub command: MediaCommand,
}

impl MediaInput {
    /// Overflow at either hop can lose an up. Revoke before returning the
    /// error so the media thread can only finish already submitted gestures.
    pub(crate) fn enqueue(self, sender: &mpsc::Sender<Self>) -> Result<()> {
        match sender.try_send(self) {
            Ok(()) => Ok(()),
            Err(mpsc::error::TrySendError::Full(input)) => {
                input.permit.stop();
                bail!("cast input queue is full")
            }
            Err(mpsc::error::TrySendError::Closed(_)) => bail!("cast input queue is closed"),
        }
    }
}

pub(crate) enum MediaCommand {
    Frame { frame: InputFrame, locked: bool },
    WakeLockScreen,
}

/// Check prerequisites without creating a window or starting a peer connection.
pub fn probe() -> Result<()> {
    probe_config(&ReceiverConfig::default())
}

/// Queue the buffered candidates only after the offer occupies the head of the
/// channel, preserving the offer-then-candidate order the peer requires.
pub(crate) fn flush_pending_ice(
    outgoing: &mpsc::Sender<SignalingMessage>,
    pending: &Arc<Mutex<VecDeque<SignalingMessage>>>,
) -> Result<()> {
    let mut pending = pending.lock().unwrap_or_else(|error| error.into_inner());
    while !pending.is_empty() {
        match outgoing.try_reserve() {
            Ok(permit) => {
                permit.send(pending.pop_front().expect("pending ICE exists"));
            }
            Err(mpsc::error::TrySendError::Full(_)) => break,
            Err(mpsc::error::TrySendError::Closed(_)) => bail!("outgoing ICE queue is closed"),
        }
    }
    Ok(())
}

/// Match the captured official offer wire details that the phone depends on:
/// port 9 instead of RFC 8843 bundle-only placeholders, and no `rtcp-mux-only`.
/// The mids stay exactly as generated; transceivers are matched by mid when the
/// local description is applied, and candidates carry that mid as `id`.
pub(crate) fn normalize_offer(sdp: &str) -> String {
    let mut lines = Vec::new();
    let mut source = sdp.lines().map(|line| line.trim_end_matches('\r'));
    while let Some(line) = source.next() {
        if line == "a=bundle-only" || line == "a=rtcp-mux-only" {
            continue;
        }
        if line == "a=ice-options:trickle" {
            // Captured official offer advertises renomination as well.
            lines.push("a=ice-options:trickle renomination".to_string());
            continue;
        }
        if let Some(rest) = line.strip_prefix("m=") {
            let mut parts = rest.split_whitespace();
            let bundled = source
                .clone()
                .take_while(|line| !line.starts_with("m="))
                .any(|line| line == "a=bundle-only");
            if let (Some(kind), Some("0"), true) = (parts.next(), parts.next(), bundled) {
                let mut rewritten = format!("m={kind} 9");
                for part in parts {
                    rewritten.push(' ');
                    rewritten.push_str(part);
                }
                lines.push(rewritten);
                continue;
            }
        }
        lines.push(line.to_string());
    }
    patch_audio_section(&mut lines);
    let mut text = lines.join("\r\n");
    text.push_str("\r\n");
    text
}

/// Match the jointly tested Opus parameters and extension set of the official offer.
fn patch_audio_section(lines: &mut Vec<String>) {
    const EXTMAPS: [&str; 6] = [
        "a=extmap:1 urn:ietf:params:rtp-hdrext:ssrc-audio-level",
        "a=extmap:2 http://www.webrtc.org/experiments/rtp-hdrext/abs-send-time",
        "a=extmap:3 http://www.webrtc.org/experiments/rtp-hdrext/abs-capture-time",
        "a=extmap:4 http://www.webrtc.org/experiments/rtp-hdrext/odmf-audio-timing",
        "a=extmap:5 http://www.ietf.org/id/draft-holmer-rmcat-transport-wide-cc-extensions-01",
        "a=extmap:6 urn:ietf:params:rtp-hdrext:sdes:mid",
    ];
    const FMTP: &str = "a=fmtp:111 minptime=10;sr=48000;stereo=1;useinbandfec=0";

    let mut start = 0;
    while start < lines.len() {
        let mut end = start + 1;
        while end < lines.len() && !lines[end].starts_with("m=") {
            end += 1;
        }
        if lines[start].starts_with("m=audio ")
            && lines[start..end]
                .iter()
                .any(|line| line.starts_with("a=mid:"))
            && lines[start..end]
                .iter()
                .any(|line| line.starts_with("a=rtpmap:111 "))
        {
            for index in (start..end).rev() {
                if lines[index].starts_with("a=extmap:") || lines[index].starts_with("a=fmtp:111 ")
                {
                    lines.remove(index);
                    end -= 1;
                }
            }
            let rtpmap = start
                + lines[start..end]
                    .iter()
                    .position(|line| line.starts_with("a=rtpmap:111 "))
                    .unwrap();
            lines[rtpmap] = "a=rtpmap:111 opus/48000/2".to_string();
            lines.insert(rtpmap + 1, FMTP.to_string());
            end += 1;
            let mid = start
                + lines[start..end]
                    .iter()
                    .position(|line| line.starts_with("a=mid:"))
                    .unwrap();
            lines.splice(
                mid + 1..mid + 1,
                EXTMAPS.iter().map(|line| (*line).to_string()),
            );
            end += EXTMAPS.len();
        }
        start = end;
    }
}

/// Ordered `a=mid:` values of the local offer, used to answer ICE candidates
/// with the mid the phone expects in `id`.
pub(crate) fn offer_mids(sdp: &str) -> Vec<String> {
    sdp.lines()
        .filter_map(|line| line.trim_end_matches('\r').strip_prefix("a=mid:"))
        .map(|mid| mid.trim().to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{
        SignalingMessage, display_size, flush_pending_ice, normalize_offer, offer_mids, packed_bgra,
    };
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};
    use tokio::sync::mpsc;

    #[test]
    fn display_size_limits_both_orientations_and_applies_par() {
        let square = (1, 1);
        assert_eq!(display_size(1080, 2344, square), (718, 1560));
        assert_eq!(display_size(2344, 1080, square), (1560, 718));
        assert_eq!(display_size(720, 576, (16, 15)), (768, 576));
        assert_eq!(display_size(1, 1, square), (2, 2));
    }

    #[test]
    fn contiguous_bgra_copies_only_the_negotiated_pixels() {
        let plane = [1, 2, 3, 4, 5, 6, 7, 8, 99];
        assert_eq!(packed_bgra(&plane, 4, 1, 2).unwrap(), plane[..8]);
        assert!(packed_bgra(&plane[..7], 4, 1, 2).is_err());
        assert!(packed_bgra(&plane, 4, 0, 2).is_err());
    }

    fn frame(value: u8) -> super::VideoFrame {
        super::VideoFrame {
            width: 1,
            height: 1,
            data: vec![value; 4],
        }
    }

    #[tokio::test]
    async fn stalled_consumer_receives_latest_allocation_and_one_wake_per_burst() {
        let (tx, mut rx) = super::frame_channel();
        for value in 0..64 {
            tx.publish(7, frame(value));
        }
        let latest = frame(64);
        let pixels = latest.data.as_ptr();
        tx.publish(7, latest);
        assert_eq!(rx.wake.len(), 1);
        let received = rx.recv().await.unwrap();
        assert_eq!(received.data.as_ptr(), pixels);
        assert_eq!(received.data, [64; 4]);
        assert!(rx.wake.is_empty());
        tx.publish(7, frame(65));
        drop(tx);
        assert_eq!(rx.recv().await.unwrap().data, [65; 4]);
        assert!(rx.recv().await.is_none());
    }

    #[tokio::test]
    async fn only_selected_peer_publishes_and_pending_wake_survives_switch() {
        let (tx, mut rx) = super::frame_channel();
        tx.publish(1, frame(1));
        tx.publish(2, frame(2));
        tx.remove_peer(2);
        assert_eq!(tx.video_peer(), Some(1));
        assert_eq!(rx.recv().await.unwrap().data, [1; 4]);
        tx.publish(1, frame(3));
        tx.remove_peer(1);
        assert_eq!(tx.video_peer(), None);
        tx.publish(2, frame(4));
        assert_eq!(rx.recv().await.unwrap().data, [4; 4]);
        tx.publish(2, frame(5));
        tx.remove_peer(2);
        drop(tx);
        assert!(rx.recv().await.is_none());
    }

    #[test]
    fn bgra_copy_removes_padding_and_rejects_invalid_planes() {
        let plane = [1, 2, 3, 4, 99, 99, 99, 99, 5, 6, 7, 8];
        assert_eq!(
            packed_bgra(&plane, 8, 1, 2).unwrap(),
            [1, 2, 3, 4, 5, 6, 7, 8]
        );
        assert!(packed_bgra(&plane[..11], 8, 1, 2).is_err());
        assert!(packed_bgra(&plane, 3, 1, 2).is_err());
        assert!(packed_bgra(&plane, -8, 1, 2).is_err());
        assert!(packed_bgra(&plane, 8, 1, 0).is_err());
    }

    #[test]
    fn audio_patching_stays_in_each_section_and_is_idempotent() {
        for attributes in [
            "a=mid:audio0\r\na=rtpmap:111 opus/48000/2\r\n",
            "a=rtpmap:111 opus/48000/2\r\na=mid:audio0\r\n",
        ] {
            let input = format!(
                "v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\n{attributes}a=fmtp:111 old=1\r\na=extmap:1 old\r\nm=video 9 UDP/TLS/RTP/SAVPF 100\r\na=mid:video1\r\n"
            );
            let output = normalize_offer(&input);
            let (audio, video) = output.split_once("m=video").unwrap();
            assert_eq!(audio.matches("a=fmtp:111 ").count(), 1);
            assert_eq!(audio.matches("a=extmap:").count(), 6);
            assert!(!video.contains("a=fmtp:111"));
            assert_eq!(normalize_offer(&output), output);
        }
        let two = "v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:a\r\na=rtpmap:111 opus/48000/2\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:b\r\na=rtpmap:111 opus/48000/2\r\n";
        assert_eq!(normalize_offer(two).matches("a=fmtp:111 ").count(), 2);
    }

    #[test]
    fn normalization_preserves_rejected_sections_and_missing_opus() {
        let input = "v=0\r\nm=audio 0 UDP/TLS/RTP/SAVPF 0\r\na=mid:audio0\r\n";
        assert_eq!(normalize_offer(input), input);
    }

    #[tokio::test]
    async fn full_ice_queue_preserves_order_until_capacity_returns() {
        let (tx, mut rx) = mpsc::channel(1);
        tx.try_send(SignalingMessage::Sdp {
            type_: "offer".into(),
            sdp: "v=0".into(),
        })
        .unwrap();
        let first = SignalingMessage::Ice {
            candidate: "first".into(),
            sdp_mline_index: 0,
            mid: Some("video0".into()),
        };
        let second = SignalingMessage::Ice {
            candidate: "second".into(),
            sdp_mline_index: 0,
            mid: Some("video0".into()),
        };
        let pending = Arc::new(Mutex::new(VecDeque::from([first.clone(), second.clone()])));
        flush_pending_ice(&tx, &pending).unwrap();
        assert_eq!(pending.lock().unwrap().len(), 2);
        rx.try_recv().unwrap();
        flush_pending_ice(&tx, &pending).unwrap();
        assert_eq!(rx.try_recv().unwrap(), first);
        flush_pending_ice(&tx, &pending).unwrap();
        assert_eq!(rx.try_recv().unwrap(), second);
        pending.lock().unwrap().push_back(first);
        drop(rx);
        assert!(flush_pending_ice(&tx, &pending).is_err());
    }

    #[tokio::test]
    async fn buffered_candidates_follow_the_offer_on_the_queue() {
        let (tx, mut rx) = mpsc::channel(8);
        let pending = Arc::new(Mutex::new(VecDeque::from([SignalingMessage::Ice {
            candidate: "candidate:1 1 udp 1 127.0.0.1 1 typ host".into(),
            sdp_mline_index: 1,
            mid: Some("video1".into()),
        }])));
        tx.try_send(SignalingMessage::Sdp {
            type_: "offer".into(),
            sdp: "v=0".into(),
        })
        .unwrap();
        flush_pending_ice(&tx, &pending).unwrap();
        assert!(matches!(
            rx.try_recv().unwrap(),
            SignalingMessage::Sdp { .. }
        ));
        assert!(matches!(
            rx.try_recv().unwrap(),
            SignalingMessage::Ice { .. }
        ));
        assert!(pending.lock().unwrap().is_empty());
    }

    const OFFER: &str = "v=0\r\n\
a=ice-options:trickle\r\n\
a=group:BUNDLE audio0 video1 application2\r\n\
m=audio 9 UDP/TLS/RTP/SAVPF 111\r\n\
a=mid:audio0\r\n\
a=rtcp-mux-only\r\n\
m=video 0 UDP/TLS/RTP/SAVPF 102\r\n\
a=bundle-only\r\n\
a=mid:video1\r\n\
m=application 0 UDP/DTLS/SCTP webrtc-datachannel\r\n\
a=bundle-only\r\n\
a=mid:application2\r\n";

    #[test]
    fn offer_normalization_matches_the_captured_wire_details() {
        let output = normalize_offer(OFFER);
        assert!(
            output.contains("m=video 9 UDP/TLS/RTP/SAVPF 102"),
            "{output}"
        );
        assert!(
            output.contains("m=application 9 UDP/DTLS/SCTP webrtc-datachannel"),
            "{output}"
        );
        assert!(!output.contains("bundle-only"), "{output}");
        assert!(!output.contains("rtcp-mux-only"), "{output}");
        assert!(
            output.contains("a=group:BUNDLE audio0 video1 application2"),
            "{output}"
        );
        assert_eq!(offer_mids(&output), ["audio0", "video1", "application2"]);
    }
}
