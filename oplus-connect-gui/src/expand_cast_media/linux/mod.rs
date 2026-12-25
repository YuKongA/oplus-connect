//! Linux ExpandCast backend for `expand_cast_media::engine` (PipeWire portal capture + FFmpeg VA-API/SW H.264).
mod capture;
mod encoder;

use super::engine::EncodedFrame;
use super::{MediaGeometry, SenderConfig};
use crate::diagnostic;
use anyhow::{Context, Result};
use capture::PipeWireCaptureSession;
use encoder::FfmpegH264Encoder;
use std::time::Duration;

pub(crate) fn pin_attempts(config: &SenderConfig) -> &'static [bool] {
    let pin_supported = config.capture_width.is_some() && config.capture_height.is_some();
    let pin_requested =
        pin_supported && std::env::var("OPLUS_EXPAND_CAST_PIN_CAPTURE").as_deref() != Ok("0");
    if pin_requested {
        &[true, false]
    } else {
        &[false]
    }
}

pub(crate) struct MediaPipeline {
    capture: PipeWireCaptureSession,
    encoder: FfmpegH264Encoder,
    pending: Option<EncodedFrame>,
    has_frame: bool,
}

impl MediaPipeline {
    pub(crate) fn start(
        config: &SenderConfig,
        bitrate_kbps: u32,
        pin_capture: bool,
    ) -> Result<(Self, MediaGeometry)> {
        let (Some(fd), Some(node)) = (config.pipewire_fd.as_ref(), config.pipewire_node) else {
            return Err(diagnostic::error(
                "diagnostics.expand.capture_permission_missing",
            ));
        };

        let pin = if pin_capture {
            config.capture_width.zip(config.capture_height)
        } else {
            None
        };
        let capture = PipeWireCaptureSession::start(fd, node, pin)
            .context("starting PipeWire portal capture")?;
        let (cap_w, cap_h) = capture
            .wait_negotiated(Duration::from_secs(3))
            .context("negotiating PipeWire capture video format")?;

        let (out_width, out_height, render_width, render_height, pad_x, pad_y) = if pin_capture {
            let w = (cap_w & !1).max(2);
            let h = (cap_h & !1).max(2);
            (w, h, w, h, 0, 0)
        } else {
            let out_w = (config.width & !1).max(2);
            let out_h = (config.height & !1).max(2);
            let render_w = (config.render_width & !1).clamp(2, out_w);
            let render_h = (config.render_height & !1).clamp(2, out_h);
            let px = (out_w.saturating_sub(render_w) / 2) & !1;
            let py = (out_h.saturating_sub(render_h) / 2) & !1;
            (out_w, out_h, render_w, render_h, px, py)
        };

        let fps = config.fps.max(1);
        let encoder = FfmpegH264Encoder::new(
            out_width,
            out_height,
            render_width,
            render_height,
            pad_x,
            pad_y,
            fps,
            bitrate_kbps,
            true,
        )
        .context("creating FFmpeg H.264 encoder")?;

        let geometry = MediaGeometry {
            out_width,
            out_height,
            render_width,
            render_height,
            pad_x,
            pad_y,
        };
        Ok((
            Self {
                capture,
                encoder,
                pending: None,
                has_frame: false,
            },
            geometry,
        ))
    }

    pub(crate) fn take_error(&self) -> Option<String> {
        self.capture.take_error()
    }

    pub(crate) fn encode_step(
        &mut self,
        pts_90khz: i64,
        force_keyframe: bool,
        idle_repeat: bool,
    ) -> Result<bool> {
        let view = if let Some(fresh) = self.capture.take_latest() {
            self.has_frame = true;
            Some(fresh)
        } else if self.has_frame && (force_keyframe || idle_repeat) {
            self.capture.current_view()
        } else {
            None
        };

        let Some(view) = view else {
            return Ok(false);
        };
        if let Some(encoded) = self.encoder.encode_view(&view, pts_90khz, force_keyframe)? {
            self.pending = Some(encoded);
        }
        Ok(true)
    }

    pub(crate) fn try_recv_encoded(&mut self) -> Option<EncodedFrame> {
        self.pending.take()
    }

    pub(crate) fn set_bitrate_kbps(&mut self, kbps: u32) -> Result<()> {
        self.encoder.set_bitrate_kbps(kbps)
    }
}
