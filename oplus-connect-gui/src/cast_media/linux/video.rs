//! Linux H.264 / H.265 decoding and BGRA scaling via FFmpeg (VA-API with software fallback).
use crate::cast_media::VideoFrame;
use anyhow::{Result, bail};
use core::ffi::{CStr, c_char, c_int};
use std::ptr::{self, NonNull};

#[repr(C)]
struct OplusVideoDecoder {
    _private: [u8; 0],
}

unsafe extern "C" {
    fn oplus_vdec_probe(
        is_h265: c_int,
        out_hw: *mut c_int,
        err: *mut c_char,
        err_len: usize,
    ) -> c_int;
    fn oplus_vdec_create(
        is_h265: c_int,
        prefer_hw: c_int,
        out_hw: *mut c_int,
        err: *mut c_char,
        err_len: usize,
    ) -> *mut OplusVideoDecoder;
    fn oplus_vdec_decode(
        dec: *mut OplusVideoDecoder,
        data: *const u8,
        len: usize,
        pts: i64,
        out_w: *mut u32,
        out_h: *mut u32,
        out_bgra: *mut *const u8,
        out_bgra_len: *mut usize,
        out_needs_keyframe: *mut c_int,
        err: *mut c_char,
        err_len: usize,
    ) -> c_int;
    fn oplus_vdec_destroy(dec: *mut OplusVideoDecoder);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VideoCodec {
    H264,
    H265,
}

#[derive(Default)]
pub(crate) struct DecodeOutcome {
    pub(crate) frame: Option<VideoFrame>,
    pub(crate) needs_keyframe: bool,
}

pub(crate) struct VideoDecoder {
    raw: NonNull<OplusVideoDecoder>,
    #[cfg(test)]
    hw_accelerated: bool,
}

// SAFETY: `OplusVideoDecoder` is exclusively owned by one thread at a time (moved to the
// receiver worker thread and mutated only via `&mut self`).
unsafe impl Send for VideoDecoder {}

fn c_err_string(buf: &[c_char]) -> String {
    // SAFETY: `oplus_*` C functions always NUL-terminate `err` via `snprintf`.
    unsafe { CStr::from_ptr(buf.as_ptr()) }
        .to_string_lossy()
        .into_owned()
}

impl VideoDecoder {
    pub(crate) fn probe(is_h265: bool) -> Result<()> {
        let mut hw: c_int = 0;
        let mut err = [0 as c_char; 256];
        let rc =
            unsafe { oplus_vdec_probe(c_int::from(is_h265), &mut hw, err.as_mut_ptr(), err.len()) };
        if rc != 0 {
            bail!("{}", c_err_string(&err));
        }
        Ok(())
    }

    pub(crate) fn new(codec: VideoCodec) -> Result<Self> {
        Self::new_with_hw_preference(codec, true)
    }

    pub(crate) fn new_with_hw_preference(codec: VideoCodec, prefer_hw: bool) -> Result<Self> {
        let is_h265 = matches!(codec, VideoCodec::H265);
        let mut hw: c_int = 0;
        let mut err = [0 as c_char; 256];
        let raw = unsafe {
            oplus_vdec_create(
                c_int::from(is_h265),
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
            ?codec,
            hw_accelerated,
            "Linux FFmpeg video decoder initialized"
        );
        Ok(Self {
            raw,
            #[cfg(test)]
            hw_accelerated,
        })
    }

    #[cfg(test)]
    pub(crate) fn is_hw_accelerated(&self) -> bool {
        self.hw_accelerated
    }

    pub(crate) fn decode_annex_b(&mut self, data: &[u8], pts_90khz: i64) -> Result<DecodeOutcome> {
        if data.is_empty() {
            return Ok(DecodeOutcome::default());
        }
        let mut out_w: u32 = 0;
        let mut out_h: u32 = 0;
        let mut out_bgra: *const u8 = ptr::null();
        let mut out_bgra_len: usize = 0;
        let mut needs_keyframe: c_int = 0;
        let mut err = [0 as c_char; 256];

        let rc = unsafe {
            oplus_vdec_decode(
                self.raw.as_ptr(),
                data.as_ptr(),
                data.len(),
                pts_90khz,
                &mut out_w,
                &mut out_h,
                &mut out_bgra,
                &mut out_bgra_len,
                &mut needs_keyframe,
                err.as_mut_ptr(),
                err.len(),
            )
        };

        if rc < 0 {
            bail!("{}", c_err_string(&err));
        }
        if rc == 0 || out_bgra.is_null() || out_bgra_len == 0 {
            return Ok(DecodeOutcome {
                frame: None,
                needs_keyframe: needs_keyframe != 0,
            });
        }

        // SAFETY: `out_bgra` points to `out_bgra_len` valid bytes owned by `self.raw` until
        // the next decode or destroy call; copying into `Vec<u8>` makes it owned.
        let pixels = unsafe { std::slice::from_raw_parts(out_bgra, out_bgra_len) }.to_vec();
        Ok(DecodeOutcome {
            frame: Some(VideoFrame {
                width: out_w,
                height: out_h,
                data: pixels,
            }),
            needs_keyframe: needs_keyframe != 0,
        })
    }
}

impl Drop for VideoDecoder {
    fn drop(&mut self) {
        // SAFETY: `self.raw` was allocated by `oplus_vdec_create` and is freed exactly once.
        unsafe { oplus_vdec_destroy(self.raw.as_ptr()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probes_h264_and_h265_decoders() {
        VideoDecoder::probe(false).expect("H.264 decoder probe should succeed");
        VideoDecoder::probe(true).expect("H.265 decoder probe should succeed");
    }
}
