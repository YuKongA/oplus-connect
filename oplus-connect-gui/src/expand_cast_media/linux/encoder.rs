//! Linux real-time H.264 encoder via FFmpeg (`h264_vaapi` with `libx264`/`libopenh264` fallback).
use super::capture::CapturedView;
use crate::expand_cast_media::engine::EncodedFrame;
use anyhow::{Result, bail};
use core::ffi::{CStr, c_char, c_int};
use std::ptr::{self, NonNull};

#[repr(C)]
struct OplusVideoEncoder {
    _private: [u8; 0],
}

unsafe extern "C" {
    fn oplus_venc_create(
        out_w: u32,
        out_h: u32,
        render_w: u32,
        render_h: u32,
        pad_x: u32,
        pad_y: u32,
        fps: u32,
        bitrate_kbps: u32,
        prefer_hw: c_int,
        out_hw: *mut c_int,
        err: *mut c_char,
        err_len: usize,
    ) -> *mut OplusVideoEncoder;
    fn oplus_venc_set_bitrate(enc: *mut OplusVideoEncoder, bitrate_kbps: u32) -> c_int;
    fn oplus_venc_encode(
        enc: *mut OplusVideoEncoder,
        src_fmt_code: c_int,
        src_w: u32,
        src_h: u32,
        plane0: *const u8,
        stride0: u32,
        plane1: *const u8,
        stride1: u32,
        plane2: *const u8,
        stride2: u32,
        pts_90k: i64,
        force_keyframe: c_int,
        out_data: *mut *const u8,
        out_len: *mut usize,
        out_is_keyframe: *mut c_int,
        err: *mut c_char,
        err_len: usize,
    ) -> c_int;
    fn oplus_venc_destroy(enc: *mut OplusVideoEncoder);
}

fn c_err_string(buf: &[c_char]) -> String {
    // SAFETY: `oplus_venc_*` always NUL-terminates `err`.
    unsafe { CStr::from_ptr(buf.as_ptr()) }
        .to_string_lossy()
        .into_owned()
}

pub(crate) struct FfmpegH264Encoder {
    raw: NonNull<OplusVideoEncoder>,
    #[cfg(test)]
    hw_accelerated: bool,
}

// SAFETY: `OplusVideoEncoder` is owned and used exclusively by the sender worker thread.
unsafe impl Send for FfmpegH264Encoder {}

impl FfmpegH264Encoder {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        out_w: u32,
        out_h: u32,
        render_w: u32,
        render_h: u32,
        pad_x: u32,
        pad_y: u32,
        fps: u32,
        bitrate_kbps: u32,
        prefer_hw: bool,
    ) -> Result<Self> {
        let mut hw: c_int = 0;
        let mut err = [0 as c_char; 256];
        let raw = unsafe {
            oplus_venc_create(
                out_w,
                out_h,
                render_w,
                render_h,
                pad_x,
                pad_y,
                fps.max(1),
                bitrate_kbps,
                c_int::from(prefer_hw),
                &mut hw,
                err.as_mut_ptr(),
                err.len(),
            )
        };
        let Some(raw) = NonNull::new(raw) else {
            bail!("{}", c_err_string(&err));
        };
        let hw_accelerated = hw != 0;
        tracing::info!(
            out_w,
            out_h,
            render_w,
            render_h,
            pad_x,
            pad_y,
            fps,
            bitrate_kbps,
            hw_accelerated,
            "Linux FFmpeg H.264 encoder initialized"
        );
        Ok(Self {
            raw,
            #[cfg(test)]
            hw_accelerated,
        })
    }

    pub(crate) fn encode_view(
        &mut self,
        view: &CapturedView<'_>,
        pts_90khz: i64,
        force_keyframe: bool,
    ) -> Result<Option<EncodedFrame>> {
        let raw = view.raw();
        let mut out_data: *const u8 = ptr::null();
        let mut out_len: usize = 0;
        let mut is_key: c_int = 0;
        let mut err = [0 as c_char; 256];

        let rc = unsafe {
            oplus_venc_encode(
                self.raw.as_ptr(),
                raw.fmt,
                raw.width,
                raw.height,
                raw.plane0,
                raw.stride0,
                raw.plane1,
                raw.stride1,
                raw.plane2,
                raw.stride2,
                pts_90khz,
                c_int::from(force_keyframe),
                &mut out_data,
                &mut out_len,
                &mut is_key,
                err.as_mut_ptr(),
                err.len(),
            )
        };
        if rc < 0 {
            bail!("{}", c_err_string(&err));
        }
        if rc == 0 || out_data.is_null() || out_len == 0 {
            return Ok(None);
        }

        // SAFETY: `out_data` points to `out_len` valid bytes owned by `self.raw` until the next encode/destroy.
        let annex_b = unsafe { std::slice::from_raw_parts(out_data, out_len) }.to_vec();
        let _ = is_key;
        Ok(Some(EncodedFrame {
            annex_b,
            pts_90khz,
            #[cfg(test)]
            is_keyframe: is_key != 0,
        }))
    }

    pub(crate) fn set_bitrate_kbps(&mut self, bitrate_kbps: u32) -> Result<()> {
        let rc = unsafe { oplus_venc_set_bitrate(self.raw.as_ptr(), bitrate_kbps) };
        if rc != 0 {
            bail!("failed to set FFmpeg H.264 bitrate to {bitrate_kbps} kbps");
        }
        Ok(())
    }
}

impl Drop for FfmpegH264Encoder {
    fn drop(&mut self) {
        // SAFETY: `self.raw` was allocated by `oplus_venc_create` and is freed once.
        unsafe { oplus_venc_destroy(self.raw.as_ptr()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cast_media::linux::video::{VideoCodec, VideoDecoder};

    fn make_bgra_gradient(width: u32, height: u32, frame_idx: u32) -> Vec<u8> {
        let mut buf = vec![0u8; (width * height * 4) as usize];
        for y in 0..height {
            for x in 0..width {
                let off = ((y * width + x) * 4) as usize;
                buf[off] = ((x + frame_idx * 17) & 0xff) as u8; // B
                buf[off + 1] = ((y + frame_idx * 9) & 0xff) as u8; // G
                buf[off + 2] = (((x ^ y) + frame_idx * 5) & 0xff) as u8; // R
                buf[off + 3] = 0xff; // A
            }
        }
        buf
    }

    fn contains_start_code(annex_b: &[u8]) -> bool {
        annex_b.windows(4).any(|w| w == [0, 0, 0, 1]) || annex_b.windows(3).any(|w| w == [0, 0, 1])
    }

    fn has_nal_type(annex_b: &[u8], expected_type: u8) -> bool {
        let mut i = 0;
        while i + 4 < annex_b.len() {
            let sc = if annex_b[i..i + 4] == [0, 0, 0, 1] {
                4
            } else if annex_b[i..i + 3] == [0, 0, 1] {
                3
            } else {
                0
            };
            if sc > 0 {
                let nal = annex_b[i + sc] & 0x1f;
                if nal == expected_type {
                    return true;
                }
                i += sc;
            } else {
                i += 1;
            }
        }
        false
    }

    #[test]
    fn h264_encode_decode_roundtrip_hw_and_sw_with_letterbox() {
        for prefer_hw in [true, false] {
            let mut encoder =
                FfmpegH264Encoder::new(640, 360, 480, 320, 80, 20, 30, 4_000, prefer_hw)
                    .expect("encoder should initialize");
            let mut decoder = VideoDecoder::new_with_hw_preference(VideoCodec::H264, prefer_hw)
                .expect("decoder should initialize");

            let mut decoded_frames = 0usize;
            let mut saw_sps = false;
            let mut saw_pps = false;
            let mut saw_idr = false;

            for i in 0..8u32 {
                if i == 4 {
                    encoder
                        .set_bitrate_kbps(6_000)
                        .expect("runtime bitrate update should succeed");
                }
                let bgra = make_bgra_gradient(480, 320, i);
                let view = CapturedView::from_bgra_slice(&bgra, 480, 320);
                let force_key = i == 0 || i == 5;
                if let Some(encoded) = encoder
                    .encode_view(&view, i64::from(i) * 3000, force_key)
                    .expect("encode should succeed")
                {
                    assert!(
                        contains_start_code(&encoded.annex_b),
                        "expected Annex-B start code (prefer_hw={prefer_hw})"
                    );
                    if force_key {
                        assert!(encoded.is_keyframe, "forced keyframe must be marked key");
                    }
                    saw_sps |= has_nal_type(&encoded.annex_b, 7);
                    saw_pps |= has_nal_type(&encoded.annex_b, 8);
                    saw_idr |= has_nal_type(&encoded.annex_b, 5);

                    let outcome = decoder
                        .decode_annex_b(&encoded.annex_b, encoded.pts_90khz)
                        .expect("decode should succeed");
                    if let Some(frame) = outcome.frame {
                        assert_eq!(frame.width, 640);
                        assert_eq!(frame.height, 360);
                        assert_eq!(frame.data.len(), 640 * 360 * 4);
                        decoded_frames += 1;
                    }
                }
            }

            assert!(saw_sps, "missing H.264 SPS NAL (prefer_hw={prefer_hw})");
            assert!(saw_pps, "missing H.264 PPS NAL (prefer_hw={prefer_hw})");
            assert!(saw_idr, "missing H.264 IDR NAL (prefer_hw={prefer_hw})");
            assert!(
                decoded_frames >= 4,
                "expected at least 4 decoded frames, got {decoded_frames} (prefer_hw={prefer_hw})"
            );
            eprintln!(
                "H.264 roundtrip OK: prefer_hw={prefer_hw}, enc_hw={}, dec_hw={}, decoded={decoded_frames}",
                encoder.hw_accelerated,
                decoder.is_hw_accelerated()
            );
        }
    }
}
