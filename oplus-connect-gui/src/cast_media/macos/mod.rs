//! macOS media backend for `cast_media::engine` (VideoToolbox + AudioToolbox).
mod audio;
mod video;

use anyhow::Result;

pub(crate) use audio::OpusAudioPlayer;
pub(crate) use video::{DecodeOutcome, VideoCodec};

pub(crate) struct VideoDecoder(video::VideoToolboxDecoder);

impl VideoDecoder {
    pub(crate) fn probe(_is_h265: bool) -> Result<()> {
        video::VideoToolboxDecoder::probe()
    }

    pub(crate) fn new(codec: VideoCodec) -> Result<Self> {
        Ok(Self(video::VideoToolboxDecoder::new(codec)))
    }

    pub(crate) fn decode_annex_b(&mut self, data: &[u8], pts_90khz: i64) -> Result<DecodeOutcome> {
        self.0.decode_annex_b(data, pts_90khz)
    }
}
