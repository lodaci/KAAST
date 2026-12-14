//! Salva in un MKV quello che uno spettatore riceve, per controllarlo con un player qualsiasi.
//!
//! Il video arriva in Annex B senza parametri del codec a parte: li ricaviamo dal primo
//! keyframe (SPS/PPS per H.264, VPS/SPS/PPS per HEVC) e il muxer Matroska li converte
//! nel formato del contenitore.

use std::path::Path;

use ff::ffi;
use ffmpeg_next as ff;
use kaast_net::{ReceivedFrame, StreamInfo, Track, VideoFormat};

use crate::{init, split_nals, MediaError};

/// Scrive i frame ricevuti in un file Matroska.
pub struct Recorder {
    octx: ff::format::context::Output,
    info: StreamInfo,
    video_index: Option<usize>,
    audio_index: usize,
    header_written: bool,
    /// Audio arrivato prima del primo keyframe video (serve per scrivere l'intestazione).
    early_audio: Vec<ReceivedFrame>,
}

impl Recorder {
    pub fn create(path: &Path, info: StreamInfo) -> Result<Self, MediaError> {
        init()?;
        let octx = ff::format::output_as(path, "matroska")?;
        let mut rec = Self {
            octx,
            info,
            video_index: None,
            audio_index: 0,
            header_written: false,
            early_audio: Vec::new(),
        };
        if rec.info.video.is_none() {
            rec.audio_index = rec.add_audio_stream()?;
            rec.write_header()?;
        }
        Ok(rec)
    }

    pub fn write(&mut self, frame: &ReceivedFrame) -> Result<(), MediaError> {
        if !self.header_written {
            match frame.track {
                Track::Audio => {
                    self.early_audio.push(frame.clone());
                    return Ok(());
                }
                Track::Video if !frame.keyframe => return Ok(()),
                Track::Video => {
                    let format = self.info.video.expect("video annunciato dall'host");
                    self.video_index = Some(self.add_video_stream(format, &frame.data)?);
                    self.audio_index = self.add_audio_stream()?;
                    self.write_header()?;
                    for a in std::mem::take(&mut self.early_audio) {
                        self.write_packet(&a)?;
                    }
                }
            }
        }
        self.write_packet(frame)
    }

    pub fn finish(mut self) -> Result<(), MediaError> {
        if self.header_written {
            self.octx.write_trailer()?;
        }
        Ok(())
    }

    fn write_header(&mut self) -> Result<(), MediaError> {
        self.octx.write_header()?;
        self.header_written = true;
        Ok(())
    }

    fn write_packet(&mut self, frame: &ReceivedFrame) -> Result<(), MediaError> {
        let index = match frame.track {
            Track::Video => self.video_index.expect("stream video"),
            Track::Audio => self.audio_index,
        };
        let tb = self
            .octx
            .stream(index)
            .expect("stream di uscita")
            .time_base();
        let mut p = ff::Packet::copy(&frame.data);
        p.set_pts(Some(frame.pts_us));
        // I B-frame arrivano in ordine di decodifica con PTS non crescenti: Matroska
        // usa solo il PTS, quindi il DTS resta vuoto.
        p.set_dts((frame.track == Track::Audio).then_some(frame.pts_us));
        p.rescale_ts((1, 1_000_000), tb);
        p.set_stream(index);
        if frame.keyframe {
            p.set_flags(ff::packet::Flags::KEY);
        }
        p.write_interleaved(&mut self.octx)?;
        Ok(())
    }

    fn add_video_stream(
        &mut self,
        format: VideoFormat,
        keyframe: &[u8],
    ) -> Result<usize, MediaError> {
        let (codec_id, extradata) = match format {
            VideoFormat::H264 => (
                ffi::AVCodecID::AV_CODEC_ID_H264,
                parameter_sets(keyframe, |n| matches!(n[0] & 0x1f, 7 | 8)),
            ),
            VideoFormat::H265 => (
                ffi::AVCodecID::AV_CODEC_ID_HEVC,
                parameter_sets(keyframe, |n| matches!((n[0] >> 1) & 0x3f, 32..=34)),
            ),
            VideoFormat::Av1 => (ffi::AVCodecID::AV_CODEC_ID_AV1, Vec::new()),
        };
        let stream = self
            .octx
            .add_stream(ff::encoder::find(ff::codec::Id::None))?;
        let index = stream.index();
        // SAFETY: parametri del flusso appena creato, posseduti dal contesto di uscita;
        // l'extradata è allocata con av_mallocz e liberata da FFmpeg con il contesto.
        unsafe {
            let par = (*stream.as_ptr()).codecpar;
            (*par).codec_type = ffi::AVMediaType::AVMEDIA_TYPE_VIDEO;
            (*par).codec_id = codec_id;
            (*par).width = self.info.width as i32;
            (*par).height = self.info.height as i32;
            // Con il ritardo di riordino il muxer ricava da solo i DTS dai PTS.
            (*par).video_delay = i32::from(self.info.reorder_depth);
            set_extradata(par, &extradata);
        }
        Ok(index)
    }

    fn add_audio_stream(&mut self) -> Result<usize, MediaError> {
        let mut stream = self
            .octx
            .add_stream(ff::encoder::find(ff::codec::Id::None))?;
        stream.set_time_base((1, 48_000));
        let index = stream.index();
        // SAFETY: come sopra.
        unsafe {
            let par = (*stream.as_ptr()).codecpar;
            (*par).codec_type = ffi::AVMediaType::AVMEDIA_TYPE_AUDIO;
            (*par).codec_id = ffi::AVCodecID::AV_CODEC_ID_OPUS;
            (*par).sample_rate = 48_000;
            // Come scrive l'encoder libopus: deve coincidere con il pre-skip dell'OpusHead
            // (in Matroska diventa CodecDelay). I PTS ricevuti tengono già conto di questo ritardo.
            (*par).initial_padding = i32::from(OPUS_PRE_SKIP);
            (*par).frame_size = 960;
            ffi::av_channel_layout_default(&mut (*par).ch_layout, 2);
            set_extradata(par, &opus_head());
        }
        Ok(index)
    }
}

/// Unità NAL dei parametri del codec, ciascuna con il suo start code.
fn parameter_sets(data: &[u8], wanted: impl Fn(&[u8]) -> bool) -> Vec<u8> {
    let mut out = Vec::new();
    for nal in split_nals(data)
        .into_iter()
        .filter(|n| !n.is_empty() && wanted(n))
    {
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(nal);
    }
    out
}

/// Campioni iniziali che il decoder scarta (lookahead di libopus a 48 kHz).
const OPUS_PRE_SKIP: u16 = 312;

/// Intestazione Opus (RFC 7845) per 48 kHz stereo, richiesta dal contenitore.
fn opus_head() -> Vec<u8> {
    let mut h = b"OpusHead".to_vec();
    h.push(1); // versione
    h.push(2); // canali
    h.extend_from_slice(&OPUS_PRE_SKIP.to_le_bytes());
    h.extend_from_slice(&48_000u32.to_le_bytes());
    h.extend_from_slice(&0i16.to_le_bytes()); // guadagno
    h.push(0); // mappatura dei canali
    h
}

/// # Safety
/// `par` deve puntare a parametri validi senza extradata.
unsafe fn set_extradata(par: *mut ffi::AVCodecParameters, data: &[u8]) {
    if data.is_empty() {
        return;
    }
    let size = data.len() + ffi::AV_INPUT_BUFFER_PADDING_SIZE as usize;
    let buf = ffi::av_mallocz(size) as *mut u8;
    std::ptr::copy_nonoverlapping(data.as_ptr(), buf, data.len());
    (*par).extradata = buf;
    (*par).extradata_size = data.len() as i32;
}
