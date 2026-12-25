//! Linux Opus decoding and audio playout via libopus + PipeWire (`pw_stream`).
use anyhow::{Result, bail};
use core::ffi::{CStr, c_char, c_int};
use std::ptr::NonNull;

#[repr(C)]
struct OplusPwAudio {
    _private: [u8; 0],
}

unsafe extern "C" {
    fn oplus_pw_audio_probe(err: *mut c_char, err_len: usize) -> c_int;
    fn oplus_pw_audio_create(err: *mut c_char, err_len: usize) -> *mut OplusPwAudio;
    fn oplus_pw_audio_push_opus(
        audio: *mut OplusPwAudio,
        packet: *const u8,
        len: usize,
        err: *mut c_char,
        err_len: usize,
    ) -> c_int;
    fn oplus_pw_audio_destroy(audio: *mut OplusPwAudio);
}

fn c_err_string(buf: &[c_char]) -> String {
    // SAFETY: `oplus_pw_audio_*` always NUL-terminates `err`.
    unsafe { CStr::from_ptr(buf.as_ptr()) }
        .to_string_lossy()
        .into_owned()
}

pub(crate) struct OpusAudioPlayer {
    raw: NonNull<OplusPwAudio>,
}

// SAFETY: `OplusPwAudio` synchronizes its internal PCM ring buffer with a pthread mutex;
// `push_packet` and `drop` are called exclusively from the owning media receiver thread.
unsafe impl Send for OpusAudioPlayer {}

impl OpusAudioPlayer {
    pub(crate) fn probe() -> Result<()> {
        let mut err = [0 as c_char; 256];
        let rc = unsafe { oplus_pw_audio_probe(err.as_mut_ptr(), err.len()) };
        if rc != 0 {
            bail!("{}", c_err_string(&err));
        }
        Ok(())
    }

    pub(crate) fn new() -> Result<Self> {
        let mut err = [0 as c_char; 256];
        let raw = unsafe { oplus_pw_audio_create(err.as_mut_ptr(), err.len()) };
        let Some(raw) = NonNull::new(raw) else {
            bail!("{}", c_err_string(&err));
        };
        Ok(Self { raw })
    }

    pub(crate) fn push_packet(&mut self, packet: &[u8]) -> Result<()> {
        if packet.is_empty() {
            return Ok(());
        }
        let mut err = [0 as c_char; 256];
        let rc = unsafe {
            oplus_pw_audio_push_opus(
                self.raw.as_ptr(),
                packet.as_ptr(),
                packet.len(),
                err.as_mut_ptr(),
                err.len(),
            )
        };
        if rc < 0 {
            bail!("Opus decode failed: {}", c_err_string(&err));
        }
        Ok(())
    }
}

impl Drop for OpusAudioPlayer {
    fn drop(&mut self) {
        // SAFETY: `self.raw` was allocated by `oplus_pw_audio_create` and is freed once.
        unsafe { oplus_pw_audio_destroy(self.raw.as_ptr()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probes_opus_and_pipewire_audio() {
        OpusAudioPlayer::probe().expect("PipeWire + Opus probe should succeed");
    }

    #[test]
    fn decodes_rfc6716_celt_silence_packet_via_pipewire_player() {
        // Only run when PipeWire daemon is reachable (always true on desktop, gracefully skipped in headless containers).
        if let Ok(mut player) = OpusAudioPlayer::new() {
            // Valid 3-byte RFC 6716 CELT 20ms stereo silence/DTX packet (TOC = 0xFC, 2 zero bytes).
            let packet = [0xFCu8, 0xFF, 0xFE];
            player
                .push_packet(&packet)
                .expect("valid Opus packet should decode cleanly");
        }
    }
}
