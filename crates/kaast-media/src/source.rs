use std::path::Path;

use ff::media::Type;
use ffmpeg_next as ff;

use crate::annexb::AnnexB;
use crate::audio::OpusTranscoder;
use crate::{init, to_micros, MediaError};

/// Un pacchetto pronto per il trasporto verso gli spettatori.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaPacket {
    /// Video del file, byte per byte come nel file originale.
    Video {
        pts_us: i64,
        /// Timestamp di decodifica, se il container lo fornisce (MKV spesso no).
        dts_us: Option<i64>,
        keyframe: bool,
        data: Vec<u8>,
    },
    /// Audio già convertito in Opus.
    Audio { pts_us: i64, data: Vec<u8> },
}

impl MediaPacket {
    pub fn pts_us(&self) -> i64 {
        match self {
            MediaPacket::Video { pts_us, .. } | MediaPacket::Audio { pts_us, .. } => *pts_us,
        }
    }
}

/// Legge un file locale e produce pacchetti video (senza ricodifica) e Opus.
pub struct FileSource {
    ictx: ff::format::context::Input,
    video_index: usize,
    video_tb: ff::Rational,
    audio_index: Option<usize>,
    audio: Option<OpusTranscoder>,
    start_offset_us: i64,
    finished: bool,
    annexb: Option<AnnexB>,
}

impl FileSource {
    /// Apre il file. `audio_track` sceglie la traccia audio (indice dello stream);
    /// se `None` usa quella che FFmpeg considera migliore.
    pub fn open(path: &Path, audio_track: Option<usize>) -> Result<Self, MediaError> {
        init()?;
        let ictx = ff::format::input(path)?;
        let vstream = ictx
            .streams()
            .best(Type::Video)
            .ok_or(MediaError::NoVideo)?;
        let video_index = vstream.index();
        let video_tb = vstream.time_base();
        // SAFETY: lettura di un campo del contesto aperto, valido finché vive `ictx`.
        let start_time = unsafe { (*ictx.as_ptr()).start_time };
        let start_offset_us = if start_time == ff::ffi::AV_NOPTS_VALUE {
            0
        } else {
            start_time
        };
        let audio_stream = match audio_track {
            Some(i) => ictx
                .stream(i)
                .filter(|s| s.parameters().medium() == Type::Audio),
            None => ictx.streams().best(Type::Audio),
        };
        let audio = audio_stream
            .as_ref()
            .map(|s| OpusTranscoder::new(s, start_offset_us, 160_000))
            .transpose()?;
        let audio_index = audio_stream.map(|s| s.index());
        Ok(Self {
            ictx,
            video_index,
            video_tb,
            audio_index,
            audio,
            start_offset_us,
            finished: false,
            annexb: None,
        })
    }

    /// Converte il video H.264/HEVC in Annex B (start code), come serve a RTP.
    /// I NAL restano identici; per AV1 non cambia nulla.
    pub fn with_annexb(mut self) -> Result<Self, MediaError> {
        self.annexb = AnnexB::new(&self.video_parameters(), self.video_tb)?;
        Ok(self)
    }

    /// Parametri del codec video (servono allo spettatore per configurare il decoder).
    pub fn video_parameters(&self) -> ff::codec::Parameters {
        self.ictx
            .stream(self.video_index)
            .expect("stream video")
            .parameters()
    }

    /// Cosa annunciare agli spettatori. `video` è `None` se il codec va ricodificato.
    pub fn stream_info(&self, title: &str) -> kaast_net::StreamInfo {
        let par = self.video_parameters();
        let video = match par.id() {
            ff::codec::Id::H264 => Some(kaast_net::VideoFormat::H264),
            ff::codec::Id::HEVC => Some(kaast_net::VideoFormat::H265),
            ff::codec::Id::AV1 => Some(kaast_net::VideoFormat::Av1),
            _ => None,
        };
        // SAFETY: lettura di campi dei parametri appena copiati.
        let (width, height, delay) = unsafe {
            let p = par.as_ptr();
            ((*p).width, (*p).height, (*p).video_delay)
        };
        kaast_net::StreamInfo {
            video,
            width: width.max(0) as u32,
            height: height.max(0) as u32,
            reorder_depth: delay.clamp(0, 16) as u8,
            title: title.to_owned(),
        }
    }

    pub fn video_time_base(&self) -> ff::Rational {
        self.video_tb
    }

    pub fn audio_encoder(&self) -> Option<&ff::encoder::Audio> {
        self.audio.as_ref().map(OpusTranscoder::encoder)
    }

    pub fn audio_stats(&self) -> Option<&crate::SyncStats> {
        self.audio.as_ref().map(OpusTranscoder::stats)
    }

    /// Restituisce i pacchetti prodotti dal prossimo pacchetto del file
    /// (zero, uno o più), oppure `None` a fine file.
    pub fn next_packets(&mut self) -> Result<Option<Vec<MediaPacket>>, MediaError> {
        if self.finished {
            return Ok(None);
        }
        let next = self.ictx.packets().next();
        let Some((stream, packet)) = next else {
            self.finished = true;
            let tail = match self.audio.as_mut() {
                Some(a) => a.finish()?,
                None => Vec::new(),
            };
            return Ok(Some(
                tail.into_iter()
                    .map(|(pts_us, data)| MediaPacket::Audio { pts_us, data })
                    .collect(),
            ));
        };
        let index = stream.index();
        if index == self.video_index {
            let pts = packet.pts().or(packet.dts()).unwrap_or(0);
            return Ok(Some(vec![MediaPacket::Video {
                pts_us: to_micros(pts, self.video_tb) - self.start_offset_us,
                dts_us: packet
                    .dts()
                    .map(|d| to_micros(d, self.video_tb) - self.start_offset_us),
                keyframe: packet.is_key(),
                data: match self.annexb.as_mut() {
                    Some(conv) => conv.convert(packet.data().unwrap_or_default())?,
                    None => packet.data().map(<[u8]>::to_vec).unwrap_or_default(),
                },
            }]));
        }
        if Some(index) == self.audio_index {
            if let Some(audio) = self.audio.as_mut() {
                let out = audio.push(&packet)?;
                return Ok(Some(
                    out.into_iter()
                        .map(|(pts_us, data)| MediaPacket::Audio { pts_us, data })
                        .collect(),
                ));
            }
        }
        Ok(Some(Vec::new()))
    }

    /// Salta a una posizione (µs dall'inizio). Riprende dal keyframe precedente.
    pub fn seek(&mut self, position_us: i64) -> Result<(), MediaError> {
        let target = position_us + self.start_offset_us;
        self.ictx.seek(target, ..target)?;
        self.after_seek();
        Ok(())
    }

    /// Salta in avanti: riprende dal primo keyframe da `position_us` in poi, così un
    /// salto in avanti non torna mai indietro, anche con keyframe molto distanti.
    /// Se dopo non ci sono keyframe, ripiega sul precedente.
    pub fn seek_forward(&mut self, position_us: i64) -> Result<(), MediaError> {
        let target = position_us + self.start_offset_us;
        if self.ictx.seek(target, target..).is_err() {
            self.ictx.seek(target, ..target)?;
        }
        self.after_seek();
        Ok(())
    }

    fn after_seek(&mut self) {
        if let Some(a) = self.audio.as_mut() {
            a.reset();
        }
        self.finished = false;
    }

    /// Durata del video in µs, se il container la indica.
    pub fn duration_us(&self) -> Option<i64> {
        let d = self.ictx.duration();
        (d > 0).then(|| d * 1_000_000 / i64::from(ff::ffi::AV_TIME_BASE))
    }
}
