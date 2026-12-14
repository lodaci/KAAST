//! Codifica e decodifica video.
//!
//! Le implementazioni hardware (NVENC, Quick Sync, AMF, VAAPI) arriveranno dietro
//! il trait [`VideoEncoder`]. Qui c'è già la logica che sceglie il codec in base
//! alle capacità della GPU e alla modalità scelta, e in [`file_plan`] quella che
//! decide se un file locale può essere inviato senza ricodifica.

pub mod file_plan;

use kaast_core::{ChromaFormat, Mode, Resolution, VideoCodec};

/// Fornitore dell'encoder hardware.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    Nvenc,
    QuickSync,
    Amf,
    Vaapi,
    VideoToolbox,
    /// Ripiego software (ad esempio x265 o SVT-AV1).
    Software,
}

/// Una combinazione codec + formato colore che l'encoder sa produrre.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Profile {
    pub codec: VideoCodec,
    pub chroma: ChromaFormat,
    pub max_bit_depth: u8,
    pub max_resolution: Resolution,
}

/// Capacità di un encoder rilevate all'avvio.
#[derive(Debug, Clone)]
pub struct EncoderCaps {
    pub backend: Backend,
    pub profiles: Vec<Profile>,
}

impl EncoderCaps {
    fn supports(
        &self,
        codec: VideoCodec,
        chroma: ChromaFormat,
        res: Resolution,
    ) -> Option<&Profile> {
        self.profiles.iter().find(|p| {
            p.codec == codec
                && p.chroma == chroma
                && p.max_resolution.width >= res.width
                && p.max_resolution.height >= res.height
        })
    }
}

/// Risultato della scelta: cosa usare e se si è dovuto ripiegare.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    pub backend: Backend,
    pub codec: VideoCodec,
    pub chroma: ChromaFormat,
    pub bit_depth: u8,
    /// `true` se la modalità richiesta non era disponibile e si è usato un ripiego.
    pub degraded: bool,
}

/// Sceglie il codec migliore per la modalità richiesta.
///
/// - Fluida (film e video): AV1, poi HEVC, poi H.264, sempre 4:2:0.
/// - Fedele (testo e desktop): HEVC 4:4:4; se manca, si ripiega sulla Fluida.
pub fn select(encoders: &[EncoderCaps], mode: Mode, res: Resolution) -> Option<Selection> {
    const FLUIDA_ORDER: [VideoCodec; 3] = [VideoCodec::Av1, VideoCodec::Hevc, VideoCodec::H264];

    let pick = |codec: VideoCodec, chroma: ChromaFormat, software: bool, degraded: bool| {
        encoders
            .iter()
            .filter(|enc| (enc.backend == Backend::Software) == software)
            .find_map(|enc| {
                enc.supports(codec, chroma, res).map(|p| Selection {
                    backend: enc.backend,
                    codec,
                    chroma,
                    bit_depth: p.max_bit_depth.min(10),
                    degraded,
                })
            })
    };

    // Prima ogni opzione in hardware, poi le stesse in software: un AV1 software
    // a 4K60 satura la CPU, meglio un HEVC hardware.
    [false, true].into_iter().find_map(|software| {
        if mode == Mode::Fedele {
            if let Some(sel) = pick(VideoCodec::Hevc, ChromaFormat::Yuv444, software, false) {
                return Some(sel);
            }
        }
        let degraded = mode == Mode::Fedele;
        FLUIDA_ORDER
            .iter()
            .find_map(|&codec| pick(codec, ChromaFormat::Yuv420, software, degraded))
    })
}

#[derive(Debug, thiserror::Error)]
pub enum CodecError {
    #[error("encoder non disponibile: {0}")]
    Unavailable(String),
    #[error("errore dell'encoder: {0}")]
    Encoder(String),
}

/// Un pacchetto compresso pronto per il trasporto.
#[derive(Debug)]
pub struct EncodedPacket {
    pub pts_us: u64,
    pub keyframe: bool,
    pub data: Vec<u8>,
}

/// Interfaccia comune degli encoder video.
pub trait VideoEncoder {
    fn selection(&self) -> &Selection;
    /// Cambia il bitrate al volo (richiesto dal controllo di congestione).
    fn set_bitrate_kbps(&mut self, kbps: u32);
    /// Forza un keyframe (richiesto da uno spettatore che si è appena unito o ha perso pacchetti).
    fn request_keyframe(&mut self);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(codec: VideoCodec, chroma: ChromaFormat) -> Profile {
        Profile {
            codec,
            chroma,
            max_bit_depth: 10,
            max_resolution: Resolution::UHD_8K,
        }
    }

    fn nvidia_ada() -> EncoderCaps {
        EncoderCaps {
            backend: Backend::Nvenc,
            profiles: vec![
                profile(VideoCodec::Av1, ChromaFormat::Yuv420),
                profile(VideoCodec::Hevc, ChromaFormat::Yuv420),
                profile(VideoCodec::Hevc, ChromaFormat::Yuv444),
                profile(VideoCodec::H264, ChromaFormat::Yuv420),
            ],
        }
    }

    fn gpu_without_444() -> EncoderCaps {
        EncoderCaps {
            backend: Backend::Vaapi,
            profiles: vec![
                profile(VideoCodec::Hevc, ChromaFormat::Yuv420),
                profile(VideoCodec::H264, ChromaFormat::Yuv420),
            ],
        }
    }

    #[test]
    fn fluida_prefers_av1() {
        let sel = select(&[nvidia_ada()], Mode::Fluida, Resolution::UHD_4K).unwrap();
        assert_eq!(sel.codec, VideoCodec::Av1);
        assert_eq!(sel.chroma, ChromaFormat::Yuv420);
        assert!(!sel.degraded);
    }

    #[test]
    fn fedele_uses_hevc_444_when_available() {
        let sel = select(&[nvidia_ada()], Mode::Fedele, Resolution::UHD_4K).unwrap();
        assert_eq!(
            (sel.codec, sel.chroma),
            (VideoCodec::Hevc, ChromaFormat::Yuv444)
        );
    }

    #[test]
    fn fedele_falls_back_without_444() {
        let sel = select(&[gpu_without_444()], Mode::Fedele, Resolution::UHD_4K).unwrap();
        assert_eq!(
            (sel.codec, sel.chroma),
            (VideoCodec::Hevc, ChromaFormat::Yuv420)
        );
        assert!(sel.degraded);
    }

    #[test]
    fn hardware_beats_software() {
        let sw = EncoderCaps {
            backend: Backend::Software,
            ..nvidia_ada()
        };
        let sel = select(&[sw, gpu_without_444()], Mode::Fluida, Resolution::UHD_4K).unwrap();
        assert_eq!(sel.backend, Backend::Vaapi);
        assert_eq!(sel.codec, VideoCodec::Hevc);
    }

    #[test]
    fn too_large_resolution_has_no_selection() {
        let small = EncoderCaps {
            backend: Backend::Nvenc,
            profiles: vec![Profile {
                max_resolution: Resolution::FHD,
                ..profile(VideoCodec::H264, ChromaFormat::Yuv420)
            }],
        };
        assert!(select(&[small], Mode::Fluida, Resolution::UHD_4K).is_none());
    }
}
