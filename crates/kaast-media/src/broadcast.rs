//! Invio di un file a tutti gli spettatori collegati, in tempo reale.

use std::time::{Duration, Instant};

use kaast_core::VideoCodec;
use kaast_net::{OutgoingFrame, Track, VideoFormat};

use crate::{MediaError, MediaPacket, Pacer};

/// Formato WebRTC corrispondente al codec del file, se KAAST lo invia senza ricodifica.
pub fn video_format(codec: VideoCodec) -> VideoFormat {
    match codec {
        VideoCodec::H264 => VideoFormat::H264,
        VideoCodec::Hevc => VideoFormat::H265,
        VideoCodec::Av1 => VideoFormat::Av1,
    }
}

impl From<MediaPacket> for OutgoingFrame {
    fn from(p: MediaPacket) -> Self {
        match p {
            MediaPacket::Video {
                pts_us,
                keyframe,
                data,
                ..
            } => OutgoingFrame {
                track: Track::Video,
                pts_us,
                keyframe,
                data: data.into(),
            },
            MediaPacket::Audio { pts_us, data } => OutgoingFrame {
                track: Track::Audio,
                pts_us,
                keyframe: true,
                data: data.into(),
            },
        }
    }
}

pub use kaast_net::Viewers;

/// Totali dell'invio.
#[derive(Debug, Default, Clone)]
pub struct BroadcastStats {
    pub video_frames: u64,
    pub audio_frames: u64,
    pub bytes: u64,
}

/// Legge il file fino alla fine e invia ogni frame a tutti gli spettatori al momento giusto.
/// Gli spettatori che si disconnettono vengono tolti dalla lista.
pub fn broadcast(
    source: &mut crate::FileSource,
    viewers: &Viewers,
    speed: f64,
) -> Result<BroadcastStats, MediaError> {
    let pacer = Pacer::new(Instant::now(), 0, Duration::from_millis(200)).with_speed(speed);
    let mut stats = BroadcastStats::default();
    while let Some(packets) = source.next_packets()? {
        for packet in packets {
            if let Some(wait) = pacer.wait_for(packet.pts_us(), Instant::now()) {
                if !wait.is_zero() {
                    std::thread::sleep(wait);
                }
            }
            let frame = OutgoingFrame::from(packet);
            match frame.track {
                Track::Video => stats.video_frames += 1,
                Track::Audio => stats.audio_frames += 1,
            }
            stats.bytes += frame.data.len() as u64;
            let mut list = viewers.lock().expect("lista spettatori");
            list.retain(|v| v.send(frame.clone()).is_ok());
        }
    }
    Ok(stats)
}
