//! Decodifica dei frame ricevuti: video in GPU quando possibile, audio Opus.
//!
//! Il video viene decodificato dalla GPU (D3D11VA su Windows, VAAPI su Linux, CUDA se
//! c'è una scheda NVIDIA) e poi copiato in memoria per la finestra. Se nessun
//! acceleratore funziona si passa alla decodifica software, senza interrompere.
//! `KAAST_HWDEC=0` forza la decodifica software.

use std::ptr;

use ff::ffi;
use ff::format::Pixel;
use ff::software::scaling;
use ffmpeg_next as ff;
use kaast_net::VideoFormat;

use crate::{init, MediaError};

/// Un'immagine pronta da mostrare, in RGBA a 8 bit.
#[derive(Debug, Clone)]
pub struct VideoFrame {
    pub pts_us: i64,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Dove avviene la decodifica video.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeBackend {
    Hardware(&'static str),
    Software,
}

impl std::fmt::Display for DecodeBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Hardware(name) => write!(f, "GPU ({name})"),
            Self::Software => f.write_str("software"),
        }
    }
}

pub struct VideoDecoder {
    decoder: ff::decoder::Video,
    backend: DecodeBackend,
    scaler: Option<(Pixel, u32, u32, scaling::Context)>,
}

// SAFETY: il decoder e lo scaler sono usati da un solo thread alla volta (&mut self).
unsafe impl Send for VideoDecoder {}

const MICROS: ff::Rational = ff::Rational(1, 1_000_000);

impl VideoDecoder {
    /// Prova gli acceleratori della piattaforma, poi il software.
    pub fn new(format: VideoFormat) -> Result<Self, MediaError> {
        let hw_allowed = std::env::var("KAAST_HWDEC").map_or(true, |v| v != "0");
        if hw_allowed {
            // Gli acceleratori assenti (ad esempio CUDA senza scheda NVIDIA) fanno solo rumore.
            let level = ff::log::get_level().unwrap_or(ff::log::Level::Error);
            ff::log::set_level(ff::log::Level::Quiet);
            let found = hw_candidates()
                .iter()
                .find_map(|&(kind, name)| Self::open(format, Some((kind, name))).ok());
            ff::log::set_level(level);
            if let Some(dec) = found {
                return Ok(dec);
            }
        }
        Self::open(format, None)
    }

    /// Solo software (per i test e come ripiego esplicito).
    pub fn software(format: VideoFormat) -> Result<Self, MediaError> {
        Self::open(format, None)
    }

    fn open(
        format: VideoFormat,
        hw: Option<(ffi::AVHWDeviceType, &'static str)>,
    ) -> Result<Self, MediaError> {
        init()?;
        let id = match format {
            VideoFormat::H264 => ff::codec::Id::H264,
            VideoFormat::H265 => ff::codec::Id::HEVC,
            VideoFormat::Av1 => ff::codec::Id::AV1,
        };
        let codec = ff::decoder::find(id).ok_or(MediaError::Ffmpeg(ff::Error::DecoderNotFound))?;
        let mut ctx = ff::codec::context::Context::new_with_codec(codec);
        // SAFETY: configurazione del contesto appena creato, prima dell'apertura.
        unsafe {
            let raw = ctx.as_mut_ptr();
            (*raw).pkt_timebase = MICROS.into();
            (*raw).time_base = MICROS.into();
            if let Some((kind, _)) = hw {
                let mut device = ptr::null_mut();
                let r =
                    ffi::av_hwdevice_ctx_create(&mut device, kind, ptr::null(), ptr::null_mut(), 0);
                if r < 0 {
                    return Err(MediaError::Ffmpeg(ff::Error::from(r)));
                }
                // Il contesto prende il riferimento; il decoder sceglie da solo il formato GPU.
                (*raw).hw_device_ctx = device;
            } else {
                (*raw).thread_count = 0; // automatico
            }
        }
        let decoder = ctx.decoder().video()?;
        Ok(Self {
            decoder,
            backend: hw.map_or(DecodeBackend::Software, |(_, n)| DecodeBackend::Hardware(n)),
            scaler: None,
        })
    }

    pub fn backend(&self) -> DecodeBackend {
        self.backend
    }

    /// Decodifica un'unità di accesso (Annex B o OBU) e restituisce le immagini pronte,
    /// in ordine di presentazione.
    pub fn decode(&mut self, pts_us: i64, data: &[u8]) -> Result<Vec<VideoFrame>, MediaError> {
        let mut packet = ff::Packet::copy(data);
        packet.set_pts(Some(pts_us));
        match self.decoder.send_packet(&packet) {
            // Dati danneggiati (ad esempio dopo una perdita): si salta e si va avanti.
            Err(ff::Error::InvalidData) => return Ok(Vec::new()),
            r => r?,
        }
        self.drain()
    }

    /// Dimentica le immagini in corso (dopo un salto): il prossimo frame deve essere un keyframe.
    pub fn reset(&mut self) {
        self.decoder.flush();
    }

    /// Restituisce le immagini ancora trattenute dal decoder (fine trasmissione).
    pub fn flush(&mut self) -> Result<Vec<VideoFrame>, MediaError> {
        self.decoder.send_eof()?;
        self.drain()
    }

    fn drain(&mut self) -> Result<Vec<VideoFrame>, MediaError> {
        let mut out = Vec::new();
        let mut frame = ff::frame::Video::empty();
        while self.decoder.receive_frame(&mut frame).is_ok() {
            let pts = frame.timestamp().or(frame.pts()).unwrap_or(0);
            let sw = to_system_memory(&frame)?;
            let sw = sw.as_ref().unwrap_or(&frame);
            out.push(self.convert_rgba(sw, pts)?);
        }
        Ok(out)
    }

    fn convert_rgba(
        &mut self,
        frame: &ff::frame::Video,
        pts_us: i64,
    ) -> Result<VideoFrame, MediaError> {
        let (fmt, w, h) = (frame.format(), frame.width(), frame.height());
        if !matches!(&self.scaler, Some((f, sw, sh, _)) if *f == fmt && *sw == w && *sh == h) {
            let ctx =
                scaling::Context::get(fmt, w, h, Pixel::RGBA, w, h, scaling::Flags::BILINEAR)?;
            self.scaler = Some((fmt, w, h, ctx));
        }
        let (.., scaler) = self.scaler.as_mut().expect("scaler appena creato");
        let mut rgba = ff::frame::Video::empty();
        scaler.run(frame, &mut rgba)?;
        // Le righe di FFmpeg possono avere un'imbottitura: si copiano solo i pixel utili.
        let stride = rgba.stride(0);
        let row = w as usize * 4;
        let mut pixels = Vec::with_capacity(row * h as usize);
        for y in 0..h as usize {
            pixels.extend_from_slice(&rgba.data(0)[y * stride..y * stride + row]);
        }
        Ok(VideoFrame {
            pts_us,
            width: w,
            height: h,
            rgba: pixels,
        })
    }
}

/// Copia un frame dalla GPU alla memoria di sistema. `None` se è già in memoria.
fn to_system_memory(frame: &ff::frame::Video) -> Result<Option<ff::frame::Video>, MediaError> {
    // SAFETY: lettura del contesto hardware e copia con le funzioni di FFmpeg su frame validi.
    unsafe {
        if (*frame.as_ptr()).hw_frames_ctx.is_null() {
            return Ok(None);
        }
        let mut sw = ff::frame::Video::empty();
        let r = ffi::av_hwframe_transfer_data(sw.as_mut_ptr(), frame.as_ptr(), 0);
        if r < 0 {
            return Err(MediaError::Ffmpeg(ff::Error::from(r)));
        }
        Ok(Some(sw))
    }
}

fn hw_candidates() -> &'static [(ffi::AVHWDeviceType, &'static str)] {
    #[cfg(windows)]
    {
        &[
            (ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA, "D3D11VA"),
            (ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA, "CUDA"),
        ]
    }
    #[cfg(target_os = "linux")]
    {
        &[
            (ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI, "VAAPI"),
            (ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA, "CUDA"),
        ]
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        &[]
    }
}

/// Decoder Opus: pacchetti a 48 kHz stereo, campioni f32 interlacciati.
pub struct OpusDecoder {
    decoder: ff::decoder::Audio,
    resampler: Option<ff::software::resampling::Context>,
}

// SAFETY: come per il decoder video.
unsafe impl Send for OpusDecoder {}

pub const AUDIO_RATE: u32 = 48_000;
pub const AUDIO_CHANNELS: usize = 2;

impl OpusDecoder {
    pub fn new() -> Result<Self, MediaError> {
        init()?;
        let codec = ff::decoder::find(ff::codec::Id::OPUS)
            .ok_or(MediaError::Ffmpeg(ff::Error::DecoderNotFound))?;
        let mut ctx = ff::codec::context::Context::new_with_codec(codec);
        // SAFETY: configurazione del contesto appena creato, prima dell'apertura.
        unsafe {
            let raw = ctx.as_mut_ptr();
            (*raw).sample_rate = AUDIO_RATE as i32;
            (*raw).pkt_timebase = MICROS.into();
            ffi::av_channel_layout_default(&mut (*raw).ch_layout, AUDIO_CHANNELS as i32);
        }
        Ok(Self {
            decoder: ctx.decoder().audio()?,
            resampler: None,
        })
    }

    /// Decodifica un pacchetto. Un pacchetto danneggiato produce silenzio della stessa
    /// durata dell'ultimo (lo gestisce il chiamante), qui viene solo saltato.
    pub fn decode(&mut self, data: &[u8]) -> Result<Vec<f32>, MediaError> {
        let packet = ff::Packet::copy(data);
        match self.decoder.send_packet(&packet) {
            Err(ff::Error::InvalidData) => return Ok(Vec::new()),
            r => r?,
        }
        let mut out = Vec::new();
        let mut frame = ff::frame::Audio::empty();
        while self.decoder.receive_frame(&mut frame).is_ok() {
            if self.resampler.is_none() {
                self.resampler = Some(ff::software::resampling::Context::get(
                    frame.format(),
                    frame.channel_layout(),
                    frame.rate(),
                    ff::format::Sample::F32(ff::format::sample::Type::Packed),
                    ff::ChannelLayout::STEREO,
                    AUDIO_RATE,
                )?);
            }
            let resampler = self.resampler.as_mut().expect("resampler appena creato");
            let mut packed = ff::frame::Audio::new(
                ff::format::Sample::F32(ff::format::sample::Type::Packed),
                frame.samples() + 256,
                ff::ChannelLayout::STEREO,
            );
            resampler.run(&frame, &mut packed)?;
            let n = packed.samples() * AUDIO_CHANNELS;
            let bytes = &packed.data(0)[..n * 4];
            out.extend(
                bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|b| f32::from_ne_bytes(*b)),
            );
        }
        Ok(out)
    }
}
