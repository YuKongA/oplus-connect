//! macOS ExpandCast backend for `expand_cast_media::engine` (ScreenCaptureKit + VideoToolbox).
mod capture;
mod encoder;

use super::engine::EncodedFrame;
use super::{MediaGeometry, SenderConfig};
use anyhow::{Context, Result};
use capture::ScreenCaptureSession;
use encoder::VideoToolboxH264Encoder;
use objc2_core_foundation::CFRetained;
use objc2_core_video::CVImageBuffer;

pub(crate) fn pin_attempts(_config: &SenderConfig) -> &'static [bool] {
    &[false]
}

pub(crate) struct MediaPipeline {
    capture: ScreenCaptureSession,
    encoder: VideoToolboxH264Encoder,
    last_frame: Option<CFRetained<CVImageBuffer>>,
}

impl MediaPipeline {
    pub(crate) fn start(
        config: &SenderConfig,
        bitrate_kbps: u32,
        _pin_capture: bool,
    ) -> Result<(Self, MediaGeometry)> {
        let out_width = (config.width & !1).max(2);
        let out_height = (config.height & !1).max(2);
        let render_width = (config.render_width & !1).clamp(2, out_width);
        let render_height = (config.render_height & !1).clamp(2, out_height);
        let pad_x = out_width.saturating_sub(render_width) / 2;
        let pad_y = out_height.saturating_sub(render_height) / 2;
        let fps = config.fps.max(1);

        let capture = ScreenCaptureSession::start(out_width, out_height, fps)
            .context("starting ScreenCaptureKit desktop capture")?;
        let encoder = VideoToolboxH264Encoder::new(out_width, out_height, fps, bitrate_kbps)
            .context("creating VideoToolbox H.264 encoder")?;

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
                last_frame: None,
            },
            geometry,
        ))
    }

    pub(crate) fn take_error(&self) -> Option<String> {
        self.capture.error()
    }

    pub(crate) fn encode_step(
        &mut self,
        pts_90khz: i64,
        force_keyframe: bool,
        idle_repeat: bool,
    ) -> Result<bool> {
        if let Some(fresh) = self.capture.take_latest_frame() {
            self.last_frame = Some(fresh);
            self.encoder
                .encode(self.last_frame.as_ref().unwrap(), pts_90khz, force_keyframe)?;
            return Ok(true);
        }
        if let Some(held) = &self.last_frame
            && (force_keyframe || idle_repeat)
        {
            self.encoder.encode(held, pts_90khz, force_keyframe)?;
            return Ok(true);
        }
        Ok(false)
    }

    pub(crate) fn try_recv_encoded(&mut self) -> Option<EncodedFrame> {
        self.encoder.try_recv().map(|f| EncodedFrame {
            annex_b: f.annex_b,
            pts_90khz: f.pts_90khz,
            #[cfg(test)]
            is_keyframe: f.is_keyframe,
        })
    }

    pub(crate) fn set_bitrate_kbps(&mut self, kbps: u32) -> Result<()> {
        self.encoder.set_bitrate_kbps(kbps)
    }
}
