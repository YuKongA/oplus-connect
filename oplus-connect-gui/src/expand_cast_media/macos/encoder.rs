//! Hardware real-time H.264 encoder backed by Apple VideoToolbox (`VTCompressionSession`).
use anyhow::{Context, Result, anyhow, bail};
use core::ffi::{c_char, c_int, c_void};
use core::ptr::{self, NonNull};
use objc2_core_foundation::{
    CFArray, CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType, kCFBooleanFalse,
    kCFBooleanTrue, kCFTypeDictionaryKeyCallBacks, kCFTypeDictionaryValueCallBacks,
};
#[cfg(test)]
use objc2_core_media::kCMTimeInvalid;
use objc2_core_media::{
    CMSampleBuffer, CMTime, CMTimeFlags, CMVideoFormatDescriptionGetH264ParameterSetAtIndex,
    kCMSampleAttachmentKey_NotSync, kCMVideoCodecType_H264,
};
use objc2_core_video::CVImageBuffer;
use objc2_video_toolbox::{
    VTCompressionSession, VTEncodeInfoFlags, VTSession, VTSessionSetProperty,
    kVTCompressionPropertyKey_AllowFrameReordering, kVTCompressionPropertyKey_AverageBitRate,
    kVTCompressionPropertyKey_ExpectedFrameRate, kVTCompressionPropertyKey_MaxKeyFrameInterval,
    kVTCompressionPropertyKey_ProfileLevel, kVTCompressionPropertyKey_RealTime,
    kVTEncodeFrameOptionKey_ForceKeyFrame, kVTProfileLevel_H264_Baseline_AutoLevel,
};
use std::sync::mpsc as std_mpsc;

const ANNEX_B_START_CODE: [u8; 4] = [0x00, 0x00, 0x00, 0x01];

#[derive(Debug)]
pub(crate) struct EncodedFrame {
    pub(crate) annex_b: Vec<u8>,
    pub(crate) pts_90khz: i64,
    #[cfg(test)]
    pub(crate) is_keyframe: bool,
}

struct CallbackContext {
    tx: std_mpsc::SyncSender<EncodedFrame>,
}

/// Convert length-prefixed AVCC NAL units into an Annex-B byte stream.
pub(crate) fn avcc_to_annex_b(
    avcc: &[u8],
    nal_length_size: usize,
    sps_pps: &[&[u8]],
) -> Result<Vec<u8>> {
    if !matches!(nal_length_size, 1 | 2 | 4) {
        bail!("unsupported AVCC NAL length size {nal_length_size}");
    }
    let prefix_bytes: usize = sps_pps.iter().map(|p| 4 + p.len()).sum();
    let mut out = Vec::with_capacity(prefix_bytes + avcc.len() + 16);
    for ps in sps_pps {
        if !ps.is_empty() {
            out.extend_from_slice(&ANNEX_B_START_CODE);
            out.extend_from_slice(ps);
        }
    }

    let mut offset = 0usize;
    while offset + nal_length_size <= avcc.len() {
        let len = match nal_length_size {
            1 => usize::from(avcc[offset]),
            2 => usize::from(u16::from_be_bytes([avcc[offset], avcc[offset + 1]])),
            4 => u32::from_be_bytes([
                avcc[offset],
                avcc[offset + 1],
                avcc[offset + 2],
                avcc[offset + 3],
            ]) as usize,
            _ => unreachable!(),
        };
        offset += nal_length_size;
        if len == 0 {
            continue;
        }
        let end = offset
            .checked_add(len)
            .context("AVCC NAL unit length overflow")?;
        if end > avcc.len() {
            bail!("truncated AVCC NAL unit ({len} bytes at offset {offset})");
        }
        out.extend_from_slice(&ANNEX_B_START_CODE);
        out.extend_from_slice(&avcc[offset..end]);
        offset = end;
    }
    Ok(out)
}

unsafe fn is_sync_sample(sample_buffer: &CMSampleBuffer) -> bool {
    // SAFETY: `sample_attachments_array(false)` returns a borrowed array if present.
    let Some(attachments) = (unsafe { sample_buffer.sample_attachments_array(false) }) else {
        return true;
    };
    if attachments.count() == 0 {
        return true;
    }
    // SAFETY: element 0 of the attachments array is a `CFDictionaryRef`.
    let dict_ptr = unsafe { attachments.value_at_index(0) } as *const CFDictionary;
    let Some(dict) = (unsafe { dict_ptr.as_ref() }) else {
        return true;
    };
    let key: *const c_void = ptr::from_ref(unsafe { kCMSampleAttachmentKey_NotSync }).cast();
    // SAFETY: `dict` is a valid CFDictionary and `key` is a valid CFStringRef.
    let val = unsafe { dict.value(key) };
    if val.is_null() {
        return true;
    }
    let true_ptr: *const c_void = unsafe { kCFBooleanTrue }
        .map(|b| ptr::from_ref(b).cast())
        .unwrap_or(ptr::null());
    val != true_ptr
}

unsafe fn extract_h264_annex_b(sample_buffer: &CMSampleBuffer) -> Result<(Vec<u8>, bool)> {
    let is_keyframe = unsafe { is_sync_sample(sample_buffer) };
    let mut param_sets: Vec<&[u8]> = Vec::new();
    let mut nal_length_size = 4usize;

    let format_desc = unsafe { sample_buffer.format_description() };
    if let Some(ref desc) = format_desc {
        let mut count = 0usize;
        let mut nal_len: c_int = 4;
        // SAFETY: querying count and NAL unit header length.
        let status = unsafe {
            CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                desc,
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut count,
                &mut nal_len,
            )
        };
        if status == 0 && nal_len > 0 {
            nal_length_size = nal_len as usize;
        }
        if is_keyframe && status == 0 {
            for index in 0..count {
                let mut ptr_out: *const u8 = ptr::null();
                let mut size_out = 0usize;
                let st = unsafe {
                    CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                        desc,
                        index,
                        &mut ptr_out,
                        &mut size_out,
                        ptr::null_mut(),
                        ptr::null_mut(),
                    )
                };
                if st == 0 && !ptr_out.is_null() && size_out > 0 {
                    // SAFETY: pointer stays valid while `desc` is retained in this function.
                    param_sets.push(unsafe { std::slice::from_raw_parts(ptr_out, size_out) });
                }
            }
        }
    }

    let block = unsafe { sample_buffer.data_buffer() }
        .ok_or_else(|| anyhow!("encoded CMSampleBuffer has no CMBlockBuffer"))?;
    let mut length_at_offset = 0usize;
    let mut total_length = 0usize;
    let mut data_ptr: *mut c_char = ptr::null_mut();
    // SAFETY: queries contiguous block pointer and total length.
    let status =
        unsafe { block.data_pointer(0, &mut length_at_offset, &mut total_length, &mut data_ptr) };
    if status != 0 || total_length == 0 {
        bail!("CMBlockBufferGetDataPointer failed (OSStatus {status})");
    }

    let owned_copy;
    let avcc: &[u8] = if length_at_offset >= total_length && !data_ptr.is_null() {
        // SAFETY: contiguous buffer of `total_length` valid bytes.
        unsafe { std::slice::from_raw_parts(data_ptr.cast::<u8>(), total_length) }
    } else {
        let mut buf = vec![0u8; total_length];
        // SAFETY: copies `total_length` bytes across non-contiguous block chunks.
        let copy_status = unsafe {
            block.copy_data_bytes(
                0,
                total_length,
                NonNull::new_unchecked(buf.as_mut_ptr().cast()),
            )
        };
        if copy_status != 0 {
            bail!("CMBlockBufferCopyDataBytes failed (OSStatus {copy_status})");
        }
        owned_copy = buf;
        &owned_copy
    };

    let annex_b = avcc_to_annex_b(avcc, nal_length_size, &param_sets)?;
    Ok((annex_b, is_keyframe))
}

unsafe extern "C-unwind" fn compression_output_callback(
    output_callback_ref_con: *mut c_void,
    source_frame_ref_con: *mut c_void,
    status: i32,
    info_flags: VTEncodeInfoFlags,
    sample_buffer: *mut CMSampleBuffer,
) {
    if output_callback_ref_con.is_null()
        || status != 0
        || info_flags.contains(VTEncodeInfoFlags::FrameDropped)
        || sample_buffer.is_null()
    {
        return;
    }
    // SAFETY: `output_callback_ref_con` points to the boxed `CallbackContext` owned by
    // `VideoToolboxH264Encoder`, kept alive until after `VTCompressionSessionInvalidate`.
    let ctx = unsafe { &*(output_callback_ref_con as *const CallbackContext) };
    let sample = unsafe { &*sample_buffer };
    let pts_90khz = source_frame_ref_con as usize as i64;
    match unsafe { extract_h264_annex_b(sample) } {
        Ok((annex_b, is_keyframe)) if !annex_b.is_empty() => {
            #[cfg(not(test))]
            let _ = is_keyframe;
            let _ = ctx.tx.try_send(EncodedFrame {
                annex_b,
                pts_90khz,
                #[cfg(test)]
                is_keyframe,
            });
        }
        Ok(_) => {}
        Err(err) => {
            tracing::debug!(%err, "failed to extract Annex-B H.264 from VideoToolbox sample");
        }
    }
}

fn set_session_property(
    session: &VTCompressionSession,
    key: &CFString,
    val: &CFType,
) -> Result<()> {
    // SAFETY: `VTCompressionSession` is a valid `VTSession` CFType subtype.
    let vt_session: &VTSession = unsafe { &*(ptr::from_ref(session).cast::<VTSession>()) };
    let status = unsafe { VTSessionSetProperty(vt_session, key, Some(val)) };
    if status != 0 {
        bail!("VTSessionSetProperty failed (OSStatus {status})");
    }
    Ok(())
}

fn set_session_bool(session: &VTCompressionSession, key: &CFString, value: bool) -> Result<()> {
    let b: &CFBoolean = unsafe {
        if value {
            kCFBooleanTrue
        } else {
            kCFBooleanFalse
        }
    }
    .ok_or_else(|| anyhow!("CFBoolean constant unavailable"))?;
    let val: &CFType = unsafe { &*(ptr::from_ref(b).cast::<CFType>()) };
    set_session_property(session, key, val)
}

fn set_session_i32(session: &VTCompressionSession, key: &CFString, value: i32) -> Result<()> {
    let num = CFNumber::new_i32(value);
    let val: &CFType = unsafe { &*(ptr::from_ref(&*num).cast::<CFType>()) };
    set_session_property(session, key, val)
}

pub(crate) struct VideoToolboxH264Encoder {
    session: CFRetained<VTCompressionSession>,
    callback_ctx: *mut CallbackContext,
    encoded_rx: std_mpsc::Receiver<EncodedFrame>,
    fps: u32,
}

// SAFETY: Driven exclusively from the single ExpandCast sender worker thread; the
// `VTCompressionSession` callback only writes to the thread-safe `SyncSender`.
unsafe impl Send for VideoToolboxH264Encoder {}

impl VideoToolboxH264Encoder {
    pub(crate) fn new(width: u32, height: u32, fps: u32, bitrate_kbps: u32) -> Result<Self> {
        let (tx, rx) = std_mpsc::sync_channel(4);
        let callback_ctx = Box::into_raw(Box::new(CallbackContext { tx }));

        let mut raw_session: *mut VTCompressionSession = ptr::null_mut();
        // SAFETY: `callback_ctx` stays valid until dropped after `invalidate()` in `Drop`.
        let status = unsafe {
            VTCompressionSession::create(
                None,
                width as i32,
                height as i32,
                kCMVideoCodecType_H264,
                None,
                None,
                None,
                Some(compression_output_callback),
                callback_ctx.cast(),
                NonNull::from(&mut raw_session),
            )
        };
        if status != 0 || raw_session.is_null() {
            unsafe { drop(Box::from_raw(callback_ctx)) };
            bail!("VTCompressionSessionCreate({width}x{height} H.264) failed (OSStatus {status})");
        }
        // SAFETY: returns +1 retained CF object.
        let session = unsafe { CFRetained::from_raw(NonNull::new_unchecked(raw_session)) };

        let setup = (|| -> Result<()> {
            set_session_bool(
                &session,
                unsafe { kVTCompressionPropertyKey_RealTime },
                true,
            )?;
            set_session_bool(
                &session,
                unsafe { kVTCompressionPropertyKey_AllowFrameReordering },
                false,
            )?;
            let profile: &CFType = unsafe {
                &*(ptr::from_ref(kVTProfileLevel_H264_Baseline_AutoLevel).cast::<CFType>())
            };
            set_session_property(
                &session,
                unsafe { kVTCompressionPropertyKey_ProfileLevel },
                profile,
            )?;
            set_session_i32(
                &session,
                unsafe { kVTCompressionPropertyKey_MaxKeyFrameInterval },
                fps.max(1) as i32,
            )?;
            set_session_i32(
                &session,
                unsafe { kVTCompressionPropertyKey_ExpectedFrameRate },
                fps.max(1) as i32,
            )?;
            set_session_i32(
                &session,
                unsafe { kVTCompressionPropertyKey_AverageBitRate },
                bitrate_kbps.saturating_mul(1000) as i32,
            )?;
            let prep = unsafe { session.prepare_to_encode_frames() };
            if prep != 0 {
                bail!("VTCompressionSessionPrepareToEncodeFrames failed (OSStatus {prep})");
            }
            Ok(())
        })();

        if let Err(err) = setup {
            unsafe {
                session.invalidate();
                drop(Box::from_raw(callback_ctx));
            }
            return Err(err);
        }

        Ok(Self {
            session,
            callback_ctx,
            encoded_rx: rx,
            fps: fps.max(1),
        })
    }

    pub(crate) fn set_bitrate_kbps(&mut self, bitrate_kbps: u32) -> Result<()> {
        set_session_i32(
            &self.session,
            unsafe { kVTCompressionPropertyKey_AverageBitRate },
            bitrate_kbps.saturating_mul(1000) as i32,
        )
    }

    pub(crate) fn encode(
        &mut self,
        image: &CVImageBuffer,
        pts_90khz: i64,
        force_keyframe: bool,
    ) -> Result<()> {
        let frame_props = if force_keyframe {
            let key: *const c_void =
                ptr::from_ref(unsafe { kVTEncodeFrameOptionKey_ForceKeyFrame }).cast();
            let val: *const c_void = unsafe { kCFBooleanTrue }
                .map(|b| ptr::from_ref(b).cast())
                .ok_or_else(|| anyhow!("kCFBooleanTrue unavailable"))?;
            let mut keys = [key];
            let mut vals = [val];
            unsafe {
                CFDictionary::new(
                    None,
                    keys.as_mut_ptr(),
                    vals.as_mut_ptr(),
                    1,
                    &kCFTypeDictionaryKeyCallBacks,
                    &kCFTypeDictionaryValueCallBacks,
                )
            }
        } else {
            None
        };

        let pts = CMTime {
            value: pts_90khz,
            timescale: 90_000,
            flags: CMTimeFlags::Valid,
            epoch: 0,
        };
        let duration = CMTime {
            value: (90_000 / self.fps) as i64,
            timescale: 90_000,
            flags: CMTimeFlags::Valid,
            epoch: 0,
        };
        let mut info_flags = VTEncodeInfoFlags::empty();
        // SAFETY: `image` is retained by VideoToolbox for the duration of encoding;
        // `pts_90khz` is passed by value inside the refcon pointer slot.
        let status = unsafe {
            self.session.encode_frame(
                image,
                pts,
                duration,
                frame_props.as_deref(),
                pts_90khz as usize as *mut c_void,
                &mut info_flags,
            )
        };
        if status != 0 {
            bail!("VTCompressionSessionEncodeFrame failed (OSStatus {status})");
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn complete_frames(&mut self) {
        // SAFETY: flushes all in-flight asynchronous encode jobs synchronously.
        unsafe {
            let _ = self.session.complete_frames(kCMTimeInvalid);
        }
    }

    pub(crate) fn try_recv(&self) -> Option<EncodedFrame> {
        self.encoded_rx.try_recv().ok()
    }
}

impl Drop for VideoToolboxH264Encoder {
    fn drop(&mut self) {
        // SAFETY: `invalidate` waits for any running callbacks before returning,
        // so reclaiming `callback_ctx` immediately after is sound.
        unsafe {
            self.session.invalidate();
            drop(Box::from_raw(self.callback_ctx));
        }
    }
}

// Keep `CFArray` import cleanly checked.
const _: fn(&CFArray) = |_| {};

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_core_video::{
        CVPixelBuffer, CVPixelBufferCreate, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
        kCVReturnSuccess,
    };

    #[test]
    fn converts_avcc_nalus_with_parameter_sets_to_annex_b() {
        let sps = [0x67, 0x42, 0xE0, 0x1F];
        let pps = [0x68, 0xCE, 0x3C, 0x80];
        let avcc = [0, 0, 0, 3, 0x65, 0x88, 0x84, 0, 0, 0, 2, 0x41, 0x9A];
        let annex_b = avcc_to_annex_b(&avcc, 4, &[&sps, &pps]).unwrap();
        assert_eq!(
            annex_b,
            [
                0, 0, 0, 1, 0x67, 0x42, 0xE0, 0x1F, // SPS
                0, 0, 0, 1, 0x68, 0xCE, 0x3C, 0x80, // PPS
                0, 0, 0, 1, 0x65, 0x88, 0x84, // IDR
                0, 0, 0, 1, 0x41, 0x9A, // slice
            ]
        );
    }

    #[test]
    fn videotoolbox_encodes_real_nv12_frame_to_annex_b_h264() {
        let mut encoder = VideoToolboxH264Encoder::new(128, 128, 30, 1500).unwrap();
        let mut raw_pb: *mut CVPixelBuffer = ptr::null_mut();
        let status = unsafe {
            CVPixelBufferCreate(
                None,
                128,
                128,
                kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
                None,
                NonNull::from(&mut raw_pb),
            )
        };
        assert_eq!(status, kCVReturnSuccess);
        let pb = unsafe { CFRetained::from_raw(NonNull::new(raw_pb).unwrap()) };

        encoder.encode(&pb, 3000, true).unwrap();
        encoder.complete_frames();

        let encoded = encoder.try_recv().expect("expected encoded H.264 keyframe");
        assert!(encoded.is_keyframe);
        assert_eq!(encoded.pts_90khz, 3000);
        assert!(encoded.annex_b.starts_with(&[0, 0, 0, 1]));
        // Verify SPS (NAL type 7), PPS (8), and IDR (5) are present in the output.
        let mut has_sps = false;
        let mut has_pps = false;
        let mut has_idr = false;
        for window in encoded.annex_b.windows(5) {
            if window[..4] == [0, 0, 0, 1] {
                match window[4] & 0x1F {
                    7 => has_sps = true,
                    8 => has_pps = true,
                    5 => has_idr = true,
                    _ => {}
                }
            }
        }
        assert!(
            has_sps && has_pps && has_idr,
            "missing SPS/PPS/IDR in encoded frame"
        );
        // Verify dynamic bitrate adjustment succeeds.
        encoder.set_bitrate_kbps(2400).unwrap();
    }
}
