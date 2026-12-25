//! Native Opus decoding and audio playout via Apple AudioToolbox (`AudioQueue`).
use anyhow::{Result, bail};
use block2::RcBlock;
use core::ptr::{self, NonNull};
use dispatch2::{DispatchQueue, DispatchQueueAttr};
use objc2_audio_toolbox::{
    AudioQueueAllocateBufferWithPacketDescriptions, AudioQueueBufferRef, AudioQueueDispose,
    AudioQueueEnqueueBuffer, AudioQueueNewOutputWithDispatchQueue, AudioQueueRef, AudioQueueStart,
    AudioQueueStop,
};
use objc2_core_audio_types::{
    AudioStreamBasicDescription, AudioStreamPacketDescription, kAudioFormatOpus,
};
use std::sync::{Arc, Mutex};

const OPUS_SAMPLE_RATE: f64 = 48_000.0;
const OPUS_CHANNELS: u32 = 2;
const BUFFER_COUNT: usize = 8;
const BUFFER_CAPACITY_BYTES: u32 = 4096;

/// Compute the number of 48 kHz PCM frames encoded in a single Opus packet per RFC 6716 §3.1.
pub(crate) fn opus_packet_frame_count(packet: &[u8]) -> Option<u32> {
    let toc = *packet.first()?;
    let config = toc >> 3;
    let frame_samples: u32 = match config {
        // SILK-only NB/MB/WB: 10, 20, 40, 60 ms
        0 | 4 | 8 => 480,
        1 | 5 | 9 => 960,
        2 | 6 | 10 => 1920,
        3 | 7 | 11 => 2880,
        // Hybrid SWB/FB: 10, 20 ms
        12 | 14 => 480,
        13 | 15 => 960,
        // CELT-only NB/WB/SWB/FB: 2.5, 5, 10, 20 ms
        16 | 20 | 24 | 28 => 120,
        17 | 21 | 25 | 29 => 240,
        18 | 22 | 26 | 30 => 480,
        19 | 23 | 27 | 31 => 960,
        _ => unreachable!(),
    };

    let frames: u32 = match toc & 0x03 {
        0 => 1,
        1 | 2 => 2,
        3 => {
            let count_byte = *packet.get(1)?;
            let count = u32::from(count_byte & 0x3F);
            if count == 0 {
                return None;
            }
            count
        }
        _ => unreachable!(),
    };
    frame_samples.checked_mul(frames)
}

fn opus_asbd() -> AudioStreamBasicDescription {
    AudioStreamBasicDescription {
        mSampleRate: OPUS_SAMPLE_RATE,
        mFormatID: kAudioFormatOpus,
        mFormatFlags: 0,
        mBytesPerPacket: 0,
        mFramesPerPacket: 0,
        mBytesPerFrame: 0,
        mChannelsPerFrame: OPUS_CHANNELS,
        mBitsPerChannel: 0,
        mReserved: 0,
    }
}

/// Wrapper for raw `AudioQueueBufferRef` stored in the player's owned pool.
struct OwnedBuffer(AudioQueueBufferRef);

// SAFETY: Buffers are exclusively owned by either `AudioQueue` (while enqueued) or
// `OpusAudioPlayer` (while listed in `free_indices`), synchronized via the mutex.
unsafe impl Send for OwnedBuffer {}

pub(crate) struct OpusAudioPlayer {
    queue: AudioQueueRef,
    _dispatch: dispatch2::DispatchRetained<DispatchQueue>,
    _callback: RcBlock<dyn Fn(AudioQueueRef, AudioQueueBufferRef)>,
    buffers: Vec<OwnedBuffer>,
    free_indices: Arc<Mutex<Vec<usize>>>,
    started: bool,
}

// SAFETY: `OpusAudioPlayer` is driven solely from the media receiver worker thread,
// and its AudioQueue callbacks only touch the mutex-protected `free_indices`.
unsafe impl Send for OpusAudioPlayer {}

impl OpusAudioPlayer {
    pub(crate) fn new() -> Result<Self> {
        let dispatch = DispatchQueue::new("oplus-connect.cast-audio", DispatchQueueAttr::SERIAL);
        let free_indices: Arc<Mutex<Vec<usize>>> =
            Arc::new(Mutex::new(Vec::with_capacity(BUFFER_COUNT)));
        let cb_free = Arc::clone(&free_indices);

        let callback = RcBlock::new(move |_aq: AudioQueueRef, buf: AudioQueueBufferRef| {
            if buf.is_null() {
                return;
            }
            // SAFETY: `mUserData` stores the buffer's pool index as a pointer-sized integer.
            let index = unsafe { (*buf).mUserData as usize };
            if let Ok(mut list) = cb_free.lock()
                && !list.contains(&index)
            {
                list.push(index);
            }
        });

        let mut asbd = opus_asbd();
        let mut queue: AudioQueueRef = ptr::null_mut();
        // SAFETY: `queue` and `asbd` are valid pointers; `callback` is kept alive in `Self`.
        let status = unsafe {
            AudioQueueNewOutputWithDispatchQueue(
                NonNull::from(&mut queue),
                NonNull::from(&mut asbd),
                0,
                &dispatch,
                &*callback as *const _ as *mut _,
            )
        };
        if status != 0 || queue.is_null() {
            bail!("AudioQueueNewOutputWithDispatchQueue(Opus) failed (OSStatus {status})");
        }

        let mut buffers = Vec::with_capacity(BUFFER_COUNT);
        for index in 0..BUFFER_COUNT {
            let mut buf: AudioQueueBufferRef = ptr::null_mut();
            // SAFETY: allocates a buffer owned by `queue` with 1 packet description slot.
            let status = unsafe {
                AudioQueueAllocateBufferWithPacketDescriptions(
                    queue,
                    BUFFER_CAPACITY_BYTES,
                    1,
                    NonNull::from(&mut buf),
                )
            };
            if status != 0 || buf.is_null() {
                // SAFETY: clean up partially initialized queue on error.
                unsafe {
                    AudioQueueDispose(queue, true);
                }
                bail!("AudioQueueAllocateBufferWithPacketDescriptions failed (OSStatus {status})");
            }
            // SAFETY: `buf` is freshly allocated and exclusively owned by us.
            unsafe {
                (*buf).mUserData = index as *mut _;
            }
            buffers.push(OwnedBuffer(buf));
            free_indices
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(index);
        }

        Ok(Self {
            queue,
            _dispatch: dispatch,
            _callback: callback,
            buffers,
            free_indices,
            started: false,
        })
    }

    pub(crate) fn probe() -> Result<()> {
        let _ = Self::new()?;
        Ok(())
    }

    pub(crate) fn push_packet(&mut self, packet: &[u8]) -> Result<()> {
        if packet.is_empty() || packet.len() > BUFFER_CAPACITY_BYTES as usize {
            return Ok(());
        }
        let Some(frame_count) = opus_packet_frame_count(packet) else {
            return Ok(());
        };
        let Some(index) = self
            .free_indices
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop()
        else {
            // Bounded 8-buffer queue: drop overflow packet to keep playout low-latency.
            return Ok(());
        };

        let buf = self.buffers[index].0;
        // SAFETY: `buf` was popped from `free_indices`, so we have exclusive access until enqueue.
        unsafe {
            ptr::copy_nonoverlapping(
                packet.as_ptr(),
                (*buf).mAudioData.as_ptr().cast(),
                packet.len(),
            );
            (*buf).mAudioDataByteSize = packet.len() as u32;
            let desc = AudioStreamPacketDescription {
                mStartOffset: 0,
                mVariableFramesInPacket: frame_count,
                mDataByteSize: packet.len() as u32,
            };
            if !(*buf).mPacketDescriptions.is_null() {
                *(*buf).mPacketDescriptions.cast_mut() = desc;
                (*buf).mPacketDescriptionCount = 1;
            }
        }

        // SAFETY: `buf` was allocated with packet descriptions, so pass 0 / null here per Apple docs.
        let status = unsafe { AudioQueueEnqueueBuffer(self.queue, buf, 0, ptr::null()) };
        if status != 0 {
            self.free_indices
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(index);
            bail!("AudioQueueEnqueueBuffer failed (OSStatus {status})");
        }

        if !self.started {
            // SAFETY: starts playback immediately on the first queued packet.
            let start_status = unsafe { AudioQueueStart(self.queue, ptr::null()) };
            if start_status != 0 {
                bail!("AudioQueueStart failed (OSStatus {start_status})");
            }
            self.started = true;
        }
        Ok(())
    }
}

impl Drop for OpusAudioPlayer {
    fn drop(&mut self) {
        // SAFETY: synchronous stop + dispose ensures no callbacks run after `Drop`.
        unsafe {
            AudioQueueStop(self.queue, true);
            AudioQueueDispose(self.queue, true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rfc6716_opus_toc_frame_counts() {
        // Config 19 (CELT FB 20ms), code 0 (1 frame) => 960 samples
        assert_eq!(opus_packet_frame_count(&[19 << 3]), Some(960));
        // Config 18 (CELT FB 10ms), code 0 (1 frame) => 480 samples
        assert_eq!(opus_packet_frame_count(&[18 << 3]), Some(480));
        // Config 19 (20ms), code 1 (2 frames) => 1920 samples
        assert_eq!(opus_packet_frame_count(&[(19 << 3) | 1]), Some(1920));
        // Config 3 (SILK 60ms), code 3 (3 frames) => 8640 samples
        assert_eq!(opus_packet_frame_count(&[(3 << 3) | 3, 3]), Some(8640));
        // Invalid / empty
        assert_eq!(opus_packet_frame_count(&[]), None);
        assert_eq!(opus_packet_frame_count(&[(19 << 3) | 3]), None);
        assert_eq!(opus_packet_frame_count(&[(19 << 3) | 3, 0]), None);
    }

    #[test]
    fn audiotoolbox_initializes_and_enqueues_opus_frame() {
        // Verifies macOS AudioToolbox recognizes `kAudioFormatOpus` and accepts a
        // valid RFC 6716 20ms stereo silence packet with zero external libraries.
        OpusAudioPlayer::probe().unwrap();
        let mut player = OpusAudioPlayer::new().unwrap();
        // Config 31 (CELT FB 20ms), stereo=1, code=0 (1 frame), standard silence payload.
        let opus_silence = [0xFC, 0xFF, 0xFE];
        player.push_packet(&opus_silence).unwrap();
    }
}
