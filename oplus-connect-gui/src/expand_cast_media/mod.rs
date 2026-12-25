//! WebRTC desktop streaming sender for tablet secondary display.
use crate::persisted::{BITRATE_MAX, BITRATE_MIN};
use anyhow::{Context, Result, anyhow};
#[cfg(target_os = "linux")]
use std::os::fd::OwnedFd;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;
use tokio::sync::{mpsc, watch};

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod engine;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use engine::spawn_sender;

pub(crate) const REPORT_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TouchAction {
    Down,
    Move,
    Up,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TouchEvent {
    pub action: TouchAction,
    pub x: u32,
    pub y: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MediaGeometry {
    pub out_width: u32,
    pub out_height: u32,
    pub render_width: u32,
    pub render_height: u32,
    pub pad_x: u32,
    pub pad_y: u32,
}

pub(crate) fn parse_touch_frame(frame: &[u8]) -> Option<TouchEvent> {
    // The SCTP decoder prepends an 8-byte per-message header to the 30-byte
    // ODMF event; header contents are not part of the touch payload.
    let frame = if frame.len() == 38 {
        &frame[8..]
    } else {
        frame
    };
    if frame.len() != 30
        || frame[..10] != [0x81, 0x03, 0x01, 0x1f, 0x00, 0x18, 0x10, 0, 0, 0]
        || frame[11] != 1
        || frame[12..16] != [0, 0, 0, 0]
        || frame[28..30] != [1, 0]
    {
        return None;
    }
    let action = match frame[10] {
        0 => TouchAction::Down,
        1 => TouchAction::Up,
        2 => TouchAction::Move,
        _ => return None,
    };
    Some(TouchEvent {
        action,
        x: u32::from_be_bytes(frame[20..24].try_into().ok()?),
        y: u32::from_be_bytes(frame[24..28].try_into().ok()?),
    })
}

pub(crate) struct TouchDispatch {
    pub(crate) tx: mpsc::Sender<TouchEvent>,
    pub(crate) error: Mutex<Option<String>>,
    pub(crate) stop: Arc<AtomicBool>,
    pub(crate) used: AtomicBool,
}

impl TouchDispatch {
    pub(crate) fn fail(&self, reason: String) {
        let mut error = self.error.lock().unwrap_or_else(|e| e.into_inner());
        if !self.stop.load(Ordering::Acquire) {
            *error = Some(reason);
            self.stop.store(true, Ordering::Release);
        }
    }

    pub(crate) fn channel_closed(&self, used: bool) {
        if used {
            self.fail("ExpandCast touch DataChannel closed".into());
        }
    }

    pub(crate) fn send(&self, event: TouchEvent) {
        let mut error = self.error.lock().unwrap_or_else(|e| e.into_inner());
        if self.stop.load(Ordering::Acquire) {
            return;
        }
        if let Err(cause) = self.tx.try_send(event) {
            *error = Some(format!("ExpandCast touch delivery failed: {cause}"));
            self.stop.store(true, Ordering::Release);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignalingMessage {
    Sdp {
        type_: String,
        sdp: String,
    },
    Ice {
        candidate: String,
        sdp_mline_index: u32,
        mid: Option<String>,
    },
}

#[derive(Debug, Clone)]
pub struct SenderConfig {
    /// Encoder output size, i.e. the tablet panel the peer renders into.
    pub width: u32,
    pub height: u32,
    /// Aspect-preserving content box inside `width`x`height`; the remainder is
    /// filled with black so a 16:9 desktop is not stretched onto a 3:2 panel.
    pub render_width: u32,
    pub render_height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub adaptive_bitrate: bool,
    /// Size to request from a compositor-created virtual output, so the desktop
    /// itself has the tablet's aspect ratio instead of being letterboxed.
    pub capture_width: Option<u32>,
    pub capture_height: Option<u32>,
    #[cfg(target_os = "linux")]
    pub pipewire_fd: Option<Arc<OwnedFd>>,
    #[cfg(target_os = "linux")]
    pub pipewire_node: Option<u32>,
}

impl Default for SenderConfig {
    fn default() -> Self {
        Self {
            width: 2016,
            height: 1344,
            render_width: 2016,
            render_height: 1344,
            fps: 30,
            bitrate_kbps: 6000,
            adaptive_bitrate: true,
            capture_width: None,
            capture_height: None,
            #[cfg(target_os = "linux")]
            pipewire_fd: None,
            #[cfg(target_os = "linux")]
            pipewire_node: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BitrateMode {
    pub(crate) initial: u32,
    pub(crate) adaptive: bool,
}

pub(crate) fn bitrate_mode(
    config: &SenderConfig,
    override_value: Option<&str>,
) -> Result<BitrateMode> {
    let fixed = override_value
        .map(|value| {
            value
                .parse::<u32>()
                .context("invalid OPLUS_EXPAND_CAST_BITRATE")
        })
        .transpose()?;
    let initial = fixed.unwrap_or(config.bitrate_kbps);
    if !(BITRATE_MIN..=BITRATE_MAX).contains(&initial) {
        return Err(anyhow!(
            "ExpandCast bitrate must be between {BITRATE_MIN} and {BITRATE_MAX} kbps"
        ));
    }
    Ok(BitrateMode {
        initial,
        adaptive: fixed.is_none() && config.adaptive_bitrate,
    })
}

pub(crate) fn adjusted_bitrate(current: u32, loss: f64, initial: u32) -> u32 {
    let next = if loss > 0.03 {
        (f64::from(current) * 0.8) as u32
    } else if loss < 0.01 {
        (f64::from(current) * 1.1) as u32
    } else {
        current
    };
    next.clamp(1_200.min(initial), 6_500.max(initial))
}

pub struct MediaSender {
    pub incoming: mpsc::Sender<SignalingMessage>,
    pub outgoing: mpsc::Receiver<SignalingMessage>,
    pub touch: mpsc::Receiver<TouchEvent>,
    pub geometry: watch::Receiver<Option<MediaGeometry>>,
    pub finished: tokio::sync::oneshot::Receiver<Result<()>>,
    pub stop: Arc<AtomicBool>,
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOUCH_FRAME: [u8; 30] = [
        0x81, 0x03, 0x01, 0x1f, 0, 0x18, 0x10, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0x09, 0xd8, 0x06, 0x90,
        0, 0, 0x09, 0x90, 0, 0, 0x06, 0x39, 1, 0,
    ];

    #[test]
    fn parses_captured_touch_actions_and_big_endian_coordinates() {
        for (code, action) in [
            (0, TouchAction::Down),
            (1, TouchAction::Up),
            (2, TouchAction::Move),
        ] {
            let mut frame = TOUCH_FRAME;
            frame[10] = code;
            assert_eq!(
                parse_touch_frame(&frame),
                Some(TouchEvent {
                    action,
                    x: 2448,
                    y: 1593
                })
            );
        }
        let mut frame = TOUCH_FRAME;
        frame[20..28].copy_from_slice(&[0xff, 0xff, 0xff, 0xff, 0x80, 0, 0, 0]);
        let event = parse_touch_frame(&frame).unwrap();
        assert_eq!((event.x, event.y), (u32::MAX, 0x8000_0000));
    }

    #[test]
    fn rejects_malformed_or_unsupported_touch_frames() {
        assert_eq!(parse_touch_frame(&TOUCH_FRAME[..29]), None);
        let mut longer = TOUCH_FRAME.to_vec();
        longer.push(0);
        assert_eq!(parse_touch_frame(&longer), None);
        for index in [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 11, 12, 13, 14, 15, 28, 29] {
            let mut frame = TOUCH_FRAME;
            frame[index] ^= 0xff;
            assert_eq!(
                parse_touch_frame(&frame),
                None,
                "accepted invalid byte {index}"
            );
        }
        let mut frame = TOUCH_FRAME;
        frame[10] = 3;
        assert_eq!(parse_touch_frame(&frame), None);
    }

    #[test]
    fn full_touch_queue_stops_session_instead_of_losing_release() {
        let (tx, mut rx) = mpsc::channel(1);
        let stop = Arc::new(AtomicBool::new(false));
        let dispatch = TouchDispatch {
            tx,
            error: Mutex::new(None),
            stop: stop.clone(),
            used: AtomicBool::new(false),
        };
        let down = TouchEvent {
            action: TouchAction::Down,
            x: 1,
            y: 2,
        };
        dispatch.send(down);
        dispatch.send(TouchEvent {
            action: TouchAction::Up,
            ..down
        });
        assert!(stop.load(Ordering::Acquire));
        assert!(dispatch.error.lock().unwrap().is_some());
        assert_eq!(rx.try_recv().unwrap(), down);
        dispatch.send(down);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn closed_touch_consumer_stops_session() {
        let (tx, rx) = mpsc::channel(1);
        drop(rx);
        let stop = Arc::new(AtomicBool::new(false));
        let dispatch = TouchDispatch {
            tx,
            error: Mutex::new(None),
            stop: stop.clone(),
            used: AtomicBool::new(false),
        };
        dispatch.send(TouchEvent {
            action: TouchAction::Down,
            x: 0,
            y: 0,
        });
        assert!(stop.load(Ordering::Acquire));
        assert!(dispatch.error.lock().unwrap().is_some());
    }

    #[test]
    fn only_used_channel_closure_stops_session() {
        let (tx, _rx) = mpsc::channel(1);
        let stop = Arc::new(AtomicBool::new(false));
        let dispatch = TouchDispatch {
            tx,
            error: Mutex::new(None),
            stop: stop.clone(),
            used: AtomicBool::new(false),
        };
        dispatch.channel_closed(false);
        assert!(!stop.load(Ordering::Acquire));
        dispatch.channel_closed(true);
        assert!(stop.load(Ordering::Acquire));
        assert!(dispatch.error.lock().unwrap().is_some());
    }

    #[test]
    fn bitrate_modes_respect_settings_and_override() {
        let mut config = SenderConfig::default();
        assert_eq!(
            bitrate_mode(&config, None).unwrap(),
            BitrateMode {
                initial: 6000,
                adaptive: true
            }
        );
        config.bitrate_kbps = 12_000;
        assert_eq!(
            bitrate_mode(&config, None).unwrap(),
            BitrateMode {
                initial: 12_000,
                adaptive: true
            }
        );
        assert_eq!(adjusted_bitrate(12_000, 0.02, 12_000), 12_000);
        assert_eq!(adjusted_bitrate(12_000, 0.1, 12_000), 9_600);
        assert_eq!(adjusted_bitrate(6000, 0.0, 6000), 6500);
        assert_eq!(adjusted_bitrate(1200, 0.1, 6000), 1200);
        assert_eq!(adjusted_bitrate(500, 0.02, 500), 500);
        config.adaptive_bitrate = false;
        assert_eq!(
            bitrate_mode(&config, None).unwrap(),
            BitrateMode {
                initial: 12_000,
                adaptive: false
            }
        );
        config.adaptive_bitrate = true;
        assert_eq!(
            bitrate_mode(&config, Some("7000")).unwrap(),
            BitrateMode {
                initial: 7000,
                adaptive: false
            }
        );
        assert!(bitrate_mode(&config, Some("50001")).is_err());
        assert!(bitrate_mode(&config, Some("invalid")).is_err());
    }
}
