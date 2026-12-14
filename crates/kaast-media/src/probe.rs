use std::path::Path;
use std::time::Duration;

use ff::codec::Id;
use ff::media::Type;
use ffmpeg_next as ff;
use kaast_codec::file_plan::FileVideoTrack;
use kaast_core::{ChromaFormat, Resolution, VideoCodec};

use crate::{init, to_micros, MediaError};

/// Informazioni su un file, lette senza decodificare il video.
#[derive(Debug, Clone)]
pub struct MediaInfo {
    pub duration: Option<Duration>,
    pub container: String,
    /// Codec video come lo chiama FFmpeg (ad esempio `hevc`).
    pub video_codec_name: String,
    /// `None` se il codec non è tra quelli che KAAST invia senza ricodifica.
    pub video: Option<FileVideoTrack>,
    pub video_resolution: Resolution,
    pub pixel_format: String,
    pub frame_rate: f64,
    pub audio_tracks: Vec<AudioTrackInfo>,
}

#[derive(Debug, Clone)]
pub struct AudioTrackInfo {
    pub index: usize,
    pub codec_name: String,
    pub channels: u16,
    pub sample_rate: u32,
    pub language: Option<String>,
}

/// Legge le caratteristiche del file e stima il bitrate video di picco su finestre di 1 secondo.
pub fn probe(path: &Path) -> Result<MediaInfo, MediaError> {
    init()?;
    let mut ictx = ff::format::input(path)?;
    let container = ictx.format().name().to_owned();
    let duration = (ictx.duration() > 0).then(|| {
        Duration::from_micros(ictx.duration() as u64 * 1_000_000 / ff::ffi::AV_TIME_BASE as u64)
    });

    let vstream = ictx
        .streams()
        .best(Type::Video)
        .ok_or(MediaError::NoVideo)?;
    let v_index = vstream.index();
    let v_tb = vstream.time_base();
    let rate = vstream.avg_frame_rate();
    let frame_rate = if rate.denominator() != 0 {
        f64::from(rate)
    } else {
        0.0
    };
    let vdec = ff::codec::context::Context::from_parameters(vstream.parameters())?
        .decoder()
        .video()?;
    let video_codec_name = vdec.id().name().to_owned();
    let resolution = Resolution::new(vdec.width(), vdec.height());
    let pixel_format = format!("{:?}", vdec.format());
    let (chroma, bit_depth) = chroma_and_depth(vdec.format());
    let codec = match vdec.id() {
        Id::HEVC => Some(VideoCodec::Hevc),
        Id::H264 => Some(VideoCodec::H264),
        Id::AV1 => Some(VideoCodec::Av1),
        _ => None,
    };

    let audio_tracks = ictx
        .streams()
        .filter(|s| s.parameters().medium() == Type::Audio)
        .filter_map(|s| {
            let dec = ff::codec::context::Context::from_parameters(s.parameters())
                .ok()?
                .decoder()
                .audio()
                .ok()?;
            Some(AudioTrackInfo {
                index: s.index(),
                codec_name: dec.id().name().to_owned(),
                channels: dec.channels(),
                sample_rate: dec.rate(),
                language: s.metadata().get("language").map(str::to_owned),
            })
        })
        .collect();

    // Bitrate di picco: byte del video per ogni secondo di presentazione.
    let mut per_second: std::collections::BTreeMap<i64, u64> = std::collections::BTreeMap::new();
    for (stream, packet) in ictx.packets() {
        if stream.index() != v_index {
            continue;
        }
        let ts = packet.pts().or(packet.dts()).unwrap_or(0);
        let second = to_micros(ts, v_tb).div_euclid(1_000_000);
        *per_second.entry(second).or_default() += packet.size() as u64;
    }
    let peak_bitrate_kbps = per_second
        .values()
        .max()
        .map(|b| (b * 8 / 1000) as u32)
        .unwrap_or(0);

    Ok(MediaInfo {
        duration,
        container,
        video_codec_name,
        video: codec.map(|codec| FileVideoTrack {
            codec,
            chroma,
            bit_depth,
            resolution,
            peak_bitrate_kbps,
        }),
        video_resolution: resolution,
        pixel_format,
        frame_rate,
        audio_tracks,
    })
}

/// Deduce formato colore e profondità dal nome del formato pixel di FFmpeg (es. `YUV420P10LE`).
fn chroma_and_depth(format: ff::format::Pixel) -> (ChromaFormat, u8) {
    let name = format!("{format:?}").to_ascii_uppercase();
    let chroma = if name.contains("444") || name.starts_with("GBR") {
        ChromaFormat::Yuv444
    } else {
        ChromaFormat::Yuv420
    };
    let depth = if name.contains("P16") || name.contains("16LE") || name.contains("16BE") {
        16
    } else if name.contains("12") {
        12
    } else if name.contains("10") || name.starts_with("P010") {
        10
    } else {
        8
    };
    (chroma, depth)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ff::format::Pixel;

    #[test]
    fn pixel_formats() {
        assert_eq!(chroma_and_depth(Pixel::YUV420P), (ChromaFormat::Yuv420, 8));
        assert_eq!(
            chroma_and_depth(Pixel::YUV420P10LE),
            (ChromaFormat::Yuv420, 10)
        );
        assert_eq!(chroma_and_depth(Pixel::YUV444P), (ChromaFormat::Yuv444, 8));
        assert_eq!(
            chroma_and_depth(Pixel::YUV444P12LE),
            (ChromaFormat::Yuv444, 12)
        );
    }
}
