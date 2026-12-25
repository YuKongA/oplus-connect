//! Linux media backend for `cast_media::engine` (FFmpeg VA-API/SW + PipeWire/Opus).
mod audio;
pub(crate) mod video;

pub(crate) use audio::OpusAudioPlayer;
pub(crate) use video::{VideoCodec, VideoDecoder};
