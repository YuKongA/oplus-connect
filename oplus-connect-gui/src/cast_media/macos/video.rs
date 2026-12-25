//! Hardware H.264 / H.265 decoding and BGRA scaling via Apple VideoToolbox.
use crate::cast_media::{VideoFrame, display_size, packed_bgra};
use anyhow::{Context, Result, anyhow, bail};
use core::ffi::{c_int, c_void};
use core::ptr::{self, NonNull};
use objc2_core_foundation::{
    CFDictionary, CFNumber, CFRetained, CFType, kCFAllocatorNull, kCFTypeDictionaryKeyCallBacks,
    kCFTypeDictionaryValueCallBacks,
};
use objc2_core_media::{
    CMBlockBuffer, CMFormatDescription, CMSampleBuffer, CMSampleTimingInfo, CMTime, CMTimeFlags,
    CMVideoFormatDescriptionCreateFromH264ParameterSets,
    CMVideoFormatDescriptionCreateFromHEVCParameterSets, kCMTimeInvalid,
};
use objc2_core_video::{
    CVImageBuffer, CVPixelBuffer, CVPixelBufferCreate, CVPixelBufferGetBaseAddress,
    CVPixelBufferGetBytesPerRow, CVPixelBufferGetHeight, CVPixelBufferGetPixelFormatType,
    CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
    CVPixelBufferUnlockBaseAddress, kCVPixelBufferPixelFormatTypeKey, kCVPixelFormatType_32BGRA,
    kCVReturnSuccess,
};
use objc2_video_toolbox::{
    VTDecodeFrameFlags, VTDecodeInfoFlags, VTDecompressionOutputCallbackRecord,
    VTDecompressionSession, VTPixelTransferSession,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VideoCodec {
    H264,
    H265,
}

/// Split an Annex-B byte stream (3-byte or 4-byte start codes) into raw NAL units.
pub(crate) fn split_annex_b(data: &[u8]) -> Vec<&[u8]> {
    let mut nalus = Vec::new();
    let mut i = 0;
    let mut nalu_start: Option<usize> = None;

    while i < data.len() {
        let start_code_len = if i + 4 <= data.len() && data[i..i + 4] == [0, 0, 0, 1] {
            4
        } else if i + 3 <= data.len() && data[i..i + 3] == [0, 0, 1] {
            3
        } else {
            0
        };

        if start_code_len > 0 {
            if let Some(start) = nalu_start
                && i > start
            {
                nalus.push(&data[start..i]);
            }
            i += start_code_len;
            nalu_start = Some(i);
        } else {
            i += 1;
        }
    }

    if let Some(start) = nalu_start
        && data.len() > start
    {
        nalus.push(&data[start..]);
    }
    nalus
}

/// Convert raw NAL units into a 4-byte big-endian length-prefixed AVCC/HVCC sample buffer.
pub(crate) fn pack_length_prefixed(nalus: &[&[u8]]) -> Result<Vec<u8>> {
    let total: usize = nalus
        .iter()
        .try_fold(0usize, |acc, nalu| {
            acc.checked_add(4)?.checked_add(nalu.len())
        })
        .context("AVCC/HVCC sample buffer size overflow")?;
    let mut out = Vec::with_capacity(total);
    for nalu in nalus {
        let len = u32::try_from(nalu.len()).context("NAL unit exceeds u32 length")?;
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(nalu);
    }
    Ok(out)
}

#[derive(Default)]
pub(crate) struct DecodeOutcome {
    pub(crate) frame: Option<VideoFrame>,
    pub(crate) needs_keyframe: bool,
}

struct SyncCallbackResult {
    pixel_buffer: Option<CFRetained<CVPixelBuffer>>,
    status: i32,
}

unsafe extern "C-unwind" fn decode_output_callback(
    _decompression_output_ref_con: *mut c_void,
    source_frame_ref_con: *mut c_void,
    status: i32,
    info_flags: VTDecodeInfoFlags,
    image_buffer: *mut CVImageBuffer,
    _pts: CMTime,
    _duration: CMTime,
) {
    if source_frame_ref_con.is_null() {
        return;
    }
    // SAFETY: `source_frame_ref_con` points to the stack-local `SyncCallbackResult`
    // alive for the entire synchronous `decode_frame` call.
    let result = unsafe { &mut *(source_frame_ref_con as *mut SyncCallbackResult) };
    result.status = status;
    if status != 0 || info_flags.contains(VTDecodeInfoFlags::FrameDropped) || image_buffer.is_null()
    {
        return;
    }
    // SAFETY: VideoToolbox owns the reference for the callback duration; retain it
    // so it stays valid after the callback returns.
    if let Some(nn) = NonNull::new(image_buffer) {
        result.pixel_buffer = Some(unsafe { CFRetained::retain(nn) });
    }
}

struct PixelScaler {
    session: CFRetained<VTPixelTransferSession>,
    cached: Option<(u32, u32, CFRetained<CVPixelBuffer>)>,
}

impl PixelScaler {
    fn new() -> Result<Self> {
        let mut raw: *mut VTPixelTransferSession = ptr::null_mut();
        // SAFETY: `raw` is a valid out-pointer.
        let status = unsafe { VTPixelTransferSession::create(None, NonNull::from(&mut raw)) };
        if status != 0 || raw.is_null() {
            bail!("VTPixelTransferSessionCreate failed (OSStatus {status})");
        }
        // SAFETY: `VTPixelTransferSessionCreate` returns a +1 retained CF object.
        let session = unsafe { CFRetained::from_raw(NonNull::new_unchecked(raw)) };
        Ok(Self {
            session,
            cached: None,
        })
    }

    fn scale_to_bgra(
        &mut self,
        source: &CVPixelBuffer,
        width: u32,
        height: u32,
    ) -> Result<CFRetained<CVPixelBuffer>> {
        let reuse = self
            .cached
            .as_ref()
            .is_some_and(|(w, h, _)| *w == width && *h == height);
        if !reuse {
            let mut raw: *mut CVPixelBuffer = ptr::null_mut();
            // SAFETY: creates a new +1 retained BGRA `CVPixelBuffer`.
            let status = unsafe {
                CVPixelBufferCreate(
                    None,
                    width as usize,
                    height as usize,
                    kCVPixelFormatType_32BGRA,
                    None,
                    NonNull::from(&mut raw),
                )
            };
            if status != kCVReturnSuccess || raw.is_null() {
                bail!("CVPixelBufferCreate({width}x{height} BGRA) failed (CVReturn {status})");
            }
            // SAFETY: `CVPixelBufferCreate` returns a +1 retained CF object.
            let buffer = unsafe { CFRetained::from_raw(NonNull::new_unchecked(raw)) };
            self.cached = Some((width, height, buffer));
        }
        let dst = self
            .cached
            .as_ref()
            .expect("cached buffer initialized")
            .2
            .clone();
        // SAFETY: both `source` and `dst` are valid pixel buffers.
        let status = unsafe { self.session.transfer_image(source, &dst) };
        if status != 0 {
            bail!("VTPixelTransferSessionTransferImage failed (OSStatus {status})");
        }
        Ok(dst)
    }
}

impl Drop for PixelScaler {
    fn drop(&mut self) {
        // SAFETY: invalidates the session before `CFRetained` releases it.
        unsafe { self.session.invalidate() };
    }
}

/// Hardware video decoder backed by Apple VideoToolbox.
pub(crate) struct VideoToolboxDecoder {
    codec: VideoCodec,
    vps: Option<Vec<u8>>,
    sps: Option<Vec<u8>>,
    pps: Option<Vec<u8>>,
    format_desc: Option<CFRetained<CMFormatDescription>>,
    session: Option<CFRetained<VTDecompressionSession>>,
    scaler: Option<PixelScaler>,
}

impl VideoToolboxDecoder {
    pub(crate) fn new(codec: VideoCodec) -> Self {
        Self {
            codec,
            vps: None,
            sps: None,
            pps: None,
            format_desc: None,
            session: None,
            scaler: None,
        }
    }

    pub(crate) fn probe() -> Result<()> {
        let _ = PixelScaler::new()?;
        Ok(())
    }

    fn invalidate_session(&mut self) {
        if let Some(session) = self.session.take() {
            // SAFETY: invalidating an owned session is always valid on teardown.
            unsafe { session.invalidate() };
        }
        self.format_desc = None;
    }

    fn ensure_session(&mut self) -> Result<bool> {
        if self.session.is_some() && self.format_desc.is_some() {
            return Ok(true);
        }
        let format_desc = match self.codec {
            VideoCodec::H264 => {
                let (Some(sps), Some(pps)) = (self.sps.as_deref(), self.pps.as_deref()) else {
                    return Ok(false);
                };
                create_h264_format_description(sps, pps)?
            }
            VideoCodec::H265 => {
                let (Some(vps), Some(sps), Some(pps)) = (
                    self.vps.as_deref(),
                    self.sps.as_deref(),
                    self.pps.as_deref(),
                ) else {
                    return Ok(false);
                };
                create_hevc_format_description(vps, sps, pps)?
            }
        };

        let bgra_num = CFNumber::new_i32(kCVPixelFormatType_32BGRA as i32);
        let key: *const c_void = ptr::from_ref(unsafe { kCVPixelBufferPixelFormatTypeKey }).cast();
        let val: *const c_void = ptr::from_ref(&*bgra_num).cast();
        let mut keys = [key];
        let mut vals = [val];
        // SAFETY: `keys` and `vals` hold 1 valid CFType pointer each with standard CF callbacks.
        let attrs = unsafe {
            CFDictionary::new(
                None,
                keys.as_mut_ptr(),
                vals.as_mut_ptr(),
                1,
                &kCFTypeDictionaryKeyCallBacks,
                &kCFTypeDictionaryValueCallBacks,
            )
        }
        .ok_or_else(|| {
            anyhow!("failed to build VideoToolbox destination pixel buffer attributes")
        })?;

        let callback = VTDecompressionOutputCallbackRecord {
            decompressionOutputCallback: Some(decode_output_callback),
            decompressionOutputRefCon: ptr::null_mut(),
        };
        let mut raw_session: *mut VTDecompressionSession = ptr::null_mut();
        // SAFETY: `format_desc`, `attrs`, `callback`, and `raw_session` are all valid.
        let status = unsafe {
            VTDecompressionSession::create(
                None,
                &format_desc,
                None,
                Some(&attrs),
                &callback,
                NonNull::from(&mut raw_session),
            )
        };
        if status != 0 || raw_session.is_null() {
            bail!("VTDecompressionSessionCreate failed (OSStatus {status})");
        }
        // SAFETY: `VTDecompressionSessionCreate` returns a +1 retained CF object.
        let session = unsafe { CFRetained::from_raw(NonNull::new_unchecked(raw_session)) };
        self.format_desc = Some(format_desc);
        self.session = Some(session);
        Ok(true)
    }

    pub(crate) fn decode_annex_b(
        &mut self,
        access_unit: &[u8],
        pts_90khz: i64,
    ) -> Result<DecodeOutcome> {
        let nalus = split_annex_b(access_unit);
        if nalus.is_empty() {
            return Ok(DecodeOutcome::default());
        }

        let mut params_changed = false;
        let mut vcl_nalus: Vec<&[u8]> = Vec::with_capacity(nalus.len());

        match self.codec {
            VideoCodec::H264 => {
                for nalu in nalus {
                    if nalu.is_empty() {
                        continue;
                    }
                    match nalu[0] & 0x1F {
                        7 => {
                            if self.sps.as_deref() != Some(nalu) {
                                self.sps = Some(nalu.to_vec());
                                params_changed = true;
                            }
                        }
                        8 => {
                            if self.pps.as_deref() != Some(nalu) {
                                self.pps = Some(nalu.to_vec());
                                params_changed = true;
                            }
                        }
                        9 | 12 => {} // AUD / filler
                        1..=5 => vcl_nalus.push(nalu),
                        _ => {}
                    }
                }
            }
            VideoCodec::H265 => {
                for nalu in nalus {
                    if nalu.len() < 2 {
                        continue;
                    }
                    match (nalu[0] >> 1) & 0x3F {
                        32 => {
                            if self.vps.as_deref() != Some(nalu) {
                                self.vps = Some(nalu.to_vec());
                                params_changed = true;
                            }
                        }
                        33 => {
                            if self.sps.as_deref() != Some(nalu) {
                                self.sps = Some(nalu.to_vec());
                                params_changed = true;
                            }
                        }
                        34 => {
                            if self.pps.as_deref() != Some(nalu) {
                                self.pps = Some(nalu.to_vec());
                                params_changed = true;
                            }
                        }
                        35 | 38 => {} // AUD / filler
                        0..=31 => vcl_nalus.push(nalu),
                        _ => {}
                    }
                }
            }
        }

        if params_changed {
            self.invalidate_session();
        }
        if vcl_nalus.is_empty() {
            return Ok(DecodeOutcome::default());
        }
        if !self.ensure_session()? {
            return Ok(DecodeOutcome {
                frame: None,
                needs_keyframe: true,
            });
        }

        let mut payload = pack_length_prefixed(&vcl_nalus)?;
        let payload_len = payload.len();

        let mut raw_block: *mut CMBlockBuffer = ptr::null_mut();
        // SAFETY: `payload` stays alive and unmodified until `decode_frame` completes synchronously.
        // Passing `kCFAllocatorNull` as `block_allocator` prevents CoreMedia from freeing `payload`.
        let status = unsafe {
            CMBlockBuffer::create_with_memory_block(
                None,
                payload.as_mut_ptr().cast(),
                payload_len,
                kCFAllocatorNull,
                ptr::null(),
                0,
                payload_len,
                0,
                NonNull::from(&mut raw_block),
            )
        };
        if status != 0 || raw_block.is_null() {
            bail!("CMBlockBufferCreateWithMemoryBlock failed (OSStatus {status})");
        }
        // SAFETY: returns +1 retained CF object.
        let block_buffer = unsafe { CFRetained::from_raw(NonNull::new_unchecked(raw_block)) };

        let format_desc = self.format_desc.as_ref().expect("format_desc initialized");
        let pts = CMTime {
            value: pts_90khz,
            timescale: 90_000,
            flags: CMTimeFlags::Valid,
            epoch: 0,
        };
        let timing = CMSampleTimingInfo {
            duration: unsafe { kCMTimeInvalid },
            presentationTimeStamp: pts,
            decodeTimeStamp: unsafe { kCMTimeInvalid },
        };
        let sample_sizes = [payload_len];
        let mut raw_sample: *mut CMSampleBuffer = ptr::null_mut();
        // SAFETY: all pointers remain valid for the call; `block_buffer` is retained by `CMSampleBuffer`.
        let status = unsafe {
            CMSampleBuffer::create_ready(
                None,
                Some(&block_buffer),
                Some(format_desc),
                1,
                1,
                &timing,
                1,
                sample_sizes.as_ptr(),
                NonNull::from(&mut raw_sample),
            )
        };
        if status != 0 || raw_sample.is_null() {
            bail!("CMSampleBufferCreateReady failed (OSStatus {status})");
        }
        // SAFETY: returns +1 retained CF object.
        let sample_buffer = unsafe { CFRetained::from_raw(NonNull::new_unchecked(raw_sample)) };

        let mut cb_result = SyncCallbackResult {
            pixel_buffer: None,
            status: 0,
        };
        let mut info_flags = VTDecodeInfoFlags::empty();
        let session = self.session.as_ref().expect("session initialized");
        // SAFETY: synchronous decode (no `EnableAsynchronousDecompression` flag) guarantees
        // `decode_output_callback` completes before `decode_frame` returns, so `&mut cb_result`
        // and `payload` remain valid throughout.
        let status = unsafe {
            session.decode_frame(
                &sample_buffer,
                VTDecodeFrameFlags::empty(),
                ptr::from_mut(&mut cb_result).cast(),
                &mut info_flags,
            )
        };
        drop(sample_buffer);
        drop(block_buffer);
        drop(payload);

        if status != 0 || cb_result.status != 0 {
            tracing::debug!(
                decode_status = status,
                callback_status = cb_result.status,
                "VideoToolbox decode error; requesting keyframe"
            );
            return Ok(DecodeOutcome {
                frame: None,
                needs_keyframe: true,
            });
        }
        let Some(pixel_buffer) = cb_result.pixel_buffer else {
            return Ok(DecodeOutcome::default());
        };

        let frame = self.pixel_buffer_to_frame(&pixel_buffer)?;
        Ok(DecodeOutcome {
            frame: Some(frame),
            needs_keyframe: false,
        })
    }

    fn pixel_buffer_to_frame(&mut self, pixel_buffer: &CVPixelBuffer) -> Result<VideoFrame> {
        let width = CVPixelBufferGetWidth(pixel_buffer) as u32;
        let height = CVPixelBufferGetHeight(pixel_buffer) as u32;
        let pixel_format = CVPixelBufferGetPixelFormatType(pixel_buffer);
        let (target_w, target_h) = display_size(width, height, (1, 1));

        let owned_scaled;
        let bgra_buf: &CVPixelBuffer =
            if width == target_w && height == target_h && pixel_format == kCVPixelFormatType_32BGRA
            {
                pixel_buffer
            } else {
                let scaler = match &mut self.scaler {
                    Some(scaler) => scaler,
                    None => self.scaler.insert(PixelScaler::new()?),
                };
                owned_scaled = scaler.scale_to_bgra(pixel_buffer, target_w, target_h)?;
                &owned_scaled
            };

        // SAFETY: read-only lock balanced by `CVPixelBufferUnlockBaseAddress` before return.
        let lock_status =
            unsafe { CVPixelBufferLockBaseAddress(bgra_buf, CVPixelBufferLockFlags::ReadOnly) };
        if lock_status != kCVReturnSuccess {
            bail!("CVPixelBufferLockBaseAddress failed (CVReturn {lock_status})");
        }

        let copy_result = (|| -> Result<VideoFrame> {
            let base = CVPixelBufferGetBaseAddress(bgra_buf);
            if base.is_null() {
                bail!("BGRA CVPixelBuffer has null base address");
            }
            let out_w = CVPixelBufferGetWidth(bgra_buf) as u32;
            let out_h = CVPixelBufferGetHeight(bgra_buf) as u32;
            let stride = CVPixelBufferGetBytesPerRow(bgra_buf);
            let total_bytes = stride
                .checked_mul(out_h as usize)
                .context("BGRA buffer size overflow")?;
            // SAFETY: buffer is locked read-only and has `stride * out_h` valid bytes.
            let plane = unsafe { std::slice::from_raw_parts(base.cast::<u8>(), total_bytes) };
            let stride_i32 = i32::try_from(stride).context("BGRA stride exceeds i32")?;
            Ok(VideoFrame {
                width: out_w,
                height: out_h,
                data: packed_bgra(plane, stride_i32, out_w, out_h)?,
            })
        })();

        // SAFETY: matches the read-only lock acquired above.
        let _ =
            unsafe { CVPixelBufferUnlockBaseAddress(bgra_buf, CVPixelBufferLockFlags::ReadOnly) };
        copy_result
    }
}

impl Drop for VideoToolboxDecoder {
    fn drop(&mut self) {
        self.invalidate_session();
    }
}

fn create_h264_format_description(
    sps: &[u8],
    pps: &[u8],
) -> Result<CFRetained<CMFormatDescription>> {
    let ptrs = [
        NonNull::new(sps.as_ptr().cast_mut()).context("empty H.264 SPS")?,
        NonNull::new(pps.as_ptr().cast_mut()).context("empty H.264 PPS")?,
    ];
    let sizes = [sps.len(), pps.len()];
    let mut raw: *const CMFormatDescription = ptr::null();
    // SAFETY: `ptrs` and `sizes` each have 2 valid elements pointing to `sps` and `pps`.
    let status = unsafe {
        CMVideoFormatDescriptionCreateFromH264ParameterSets(
            None,
            2,
            NonNull::new_unchecked(ptrs.as_ptr().cast_mut()),
            NonNull::new_unchecked(sizes.as_ptr().cast_mut()),
            4 as c_int,
            NonNull::from(&mut raw),
        )
    };
    if status != 0 || raw.is_null() {
        bail!("CMVideoFormatDescriptionCreateFromH264ParameterSets failed (OSStatus {status})");
    }
    // SAFETY: returns +1 retained `CMFormatDescription`.
    Ok(unsafe { CFRetained::from_raw(NonNull::new_unchecked(raw.cast_mut())) })
}

fn create_hevc_format_description(
    vps: &[u8],
    sps: &[u8],
    pps: &[u8],
) -> Result<CFRetained<CMFormatDescription>> {
    let ptrs = [
        NonNull::new(vps.as_ptr().cast_mut()).context("empty HEVC VPS")?,
        NonNull::new(sps.as_ptr().cast_mut()).context("empty HEVC SPS")?,
        NonNull::new(pps.as_ptr().cast_mut()).context("empty HEVC PPS")?,
    ];
    let sizes = [vps.len(), sps.len(), pps.len()];
    let mut raw: *const CMFormatDescription = ptr::null();
    // SAFETY: `ptrs` and `sizes` each have 3 valid elements pointing to `vps`, `sps`, `pps`.
    let status = unsafe {
        CMVideoFormatDescriptionCreateFromHEVCParameterSets(
            None,
            3,
            NonNull::new_unchecked(ptrs.as_ptr().cast_mut()),
            NonNull::new_unchecked(sizes.as_ptr().cast_mut()),
            4 as c_int,
            None,
            NonNull::from(&mut raw),
        )
    };
    if status != 0 || raw.is_null() {
        bail!("CMVideoFormatDescriptionCreateFromHEVCParameterSets failed (OSStatus {status})");
    }
    // SAFETY: returns +1 retained `CMFormatDescription`.
    Ok(unsafe { CFRetained::from_raw(NonNull::new_unchecked(raw.cast_mut())) })
}

// Compile-time check that `CFType` is imported cleanly for potential extensions.
const _: fn(&CFType) = |_| {};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_three_and_four_byte_annex_b_start_codes() {
        let stream = [
            0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xE0, 0x1F, // 4-byte SPS
            0x00, 0x00, 0x01, 0x68, 0xCE, 0x3C, 0x80, // 3-byte PPS
            0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, // 4-byte IDR
        ];
        let nalus = split_annex_b(&stream);
        assert_eq!(nalus.len(), 3);
        assert_eq!(nalus[0], &[0x67, 0x42, 0xE0, 0x1F]);
        assert_eq!(nalus[1], &[0x68, 0xCE, 0x3C, 0x80]);
        assert_eq!(nalus[2], &[0x65, 0x88, 0x84]);
        assert!(split_annex_b(&[]).is_empty());
    }

    #[test]
    fn packs_nalus_with_big_endian_four_byte_length_prefixes() {
        let packed = pack_length_prefixed(&[&[0x65, 0x88], &[0x41]]).unwrap();
        assert_eq!(packed, [0, 0, 0, 2, 0x65, 0x88, 0, 0, 0, 1, 0x41]);
    }

    #[test]
    fn requests_keyframe_when_vcl_arrives_before_parameter_sets() {
        let mut decoder = VideoToolboxDecoder::new(VideoCodec::H264);
        let idr_only = [0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84];
        let outcome = decoder.decode_annex_b(&idr_only, 0).unwrap();
        assert!(outcome.frame.is_none());
        assert!(outcome.needs_keyframe);
    }

    #[test]
    fn videotoolbox_pixel_scaler_converts_real_bgra_buffers() {
        let mut scaler = PixelScaler::new().unwrap();
        let mut raw_src: *mut CVPixelBuffer = ptr::null_mut();
        let status = unsafe {
            CVPixelBufferCreate(
                None,
                8,
                4,
                kCVPixelFormatType_32BGRA,
                None,
                NonNull::from(&mut raw_src),
            )
        };
        assert_eq!(status, kCVReturnSuccess);
        let src = unsafe { CFRetained::from_raw(NonNull::new(raw_src).unwrap()) };

        unsafe {
            assert_eq!(
                CVPixelBufferLockBaseAddress(&src, CVPixelBufferLockFlags::empty()),
                kCVReturnSuccess
            );
            let base = CVPixelBufferGetBaseAddress(&src).cast::<u8>();
            let stride = CVPixelBufferGetBytesPerRow(&src);
            for y in 0..4 {
                for x in 0..8 {
                    let px = base.add(y * stride + x * 4);
                    *px.add(0) = 0x10;
                    *px.add(1) = 0x20;
                    *px.add(2) = 0xF0;
                    *px.add(3) = 0xFF;
                }
            }
            CVPixelBufferUnlockBaseAddress(&src, CVPixelBufferLockFlags::empty());
        }

        let dst = scaler.scale_to_bgra(&src, 4, 2).unwrap();
        assert_eq!(CVPixelBufferGetWidth(&dst), 4);
        assert_eq!(CVPixelBufferGetHeight(&dst), 2);
        assert_eq!(
            CVPixelBufferGetPixelFormatType(&dst),
            kCVPixelFormatType_32BGRA
        );
    }
}
