//! Riproduzione per lo spettatore: decodifica, orologio e sincronia audio/video.

pub mod clock;
pub mod decode;

pub use clock::{AudioQueue, PlaybackClock, VideoQueue};
pub use decode::{
    DecodeBackend, OpusDecoder, VideoDecoder, VideoFrame, AUDIO_CHANNELS, AUDIO_RATE,
};
