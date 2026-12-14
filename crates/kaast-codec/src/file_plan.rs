//! Modalità file: decide se il video di un file locale può essere inviato
//! così com'è (senza ricodifica) oppure va ricodificato.
//!
//! Il video originale arriva agli spettatori bit per bit quando:
//! 1. ogni spettatore sa decodificare codec, formato colore, profondità e risoluzione del file;
//! 2. la banda in upload basta per il bitrate di picco del file.
//!
//! L'audio viene sempre convertito in Opus: costa poco, è supportato da tutti
//! e semplifica la sincronia (i file locali usano spesso AC-3, DTS o E-AC-3).

use kaast_core::{ChromaFormat, Resolution, VideoCodec};

use crate::Profile;

/// Traccia video di un file, letta dal demuxer senza decodificarla.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileVideoTrack {
    pub codec: VideoCodec,
    pub chroma: ChromaFormat,
    pub bit_depth: u8,
    pub resolution: Resolution,
    /// Bitrate di picco stimato in kbit/s (dal container o da una scansione iniziale).
    pub peak_bitrate_kbps: u32,
}

/// Capacità di decodifica di uno spettatore.
#[derive(Debug, Clone, Default)]
pub struct DecoderCaps {
    pub profiles: Vec<Profile>,
}

impl DecoderCaps {
    fn can_decode(&self, track: &FileVideoTrack) -> bool {
        self.profiles.iter().any(|p| {
            p.codec == track.codec
                && p.chroma == track.chroma
                && p.max_bit_depth >= track.bit_depth
                && p.max_resolution.width >= track.resolution.width
                && p.max_resolution.height >= track.resolution.height
        })
    }
}

/// Come arriva il video agli spettatori.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Topology {
    /// L'host invia una copia a ogni spettatore.
    PeerToPeer,
    /// L'host invia una sola copia a un SFU che la inoltra.
    Sfu,
}

/// Perché il video va ricodificato invece di essere inviato così com'è.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TranscodeReason {
    /// Indici degli spettatori che non sanno decodificare il file.
    UnsupportedByViewers(Vec<usize>),
    /// Il bitrate necessario supera la banda in upload disponibile.
    NotEnoughUpload {
        needed_kbps: u64,
        available_kbps: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VideoPlan {
    Passthrough,
    Transcode(TranscodeReason),
}

/// Decide il piano per il video. L'audio è sempre ricodificato in Opus.
pub fn plan_video(
    track: &FileVideoTrack,
    viewers: &[DecoderCaps],
    topology: Topology,
    upload_kbps: u64,
) -> VideoPlan {
    let unsupported: Vec<usize> = viewers
        .iter()
        .enumerate()
        .filter(|(_, caps)| !caps.can_decode(track))
        .map(|(i, _)| i)
        .collect();
    if !unsupported.is_empty() {
        return VideoPlan::Transcode(TranscodeReason::UnsupportedByViewers(unsupported));
    }

    let copies = match topology {
        Topology::PeerToPeer => viewers.len().max(1) as u64,
        Topology::Sfu => 1,
    };
    // Margine del 20% per ritrasmissioni, audio e controllo.
    let needed_kbps = u64::from(track.peak_bitrate_kbps) * copies * 6 / 5;
    if needed_kbps > upload_kbps {
        return VideoPlan::Transcode(TranscodeReason::NotEnoughUpload {
            needed_kbps,
            available_kbps: upload_kbps,
        });
    }
    VideoPlan::Passthrough
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hevc_10bit_4k() -> FileVideoTrack {
        FileVideoTrack {
            codec: VideoCodec::Hevc,
            chroma: ChromaFormat::Yuv420,
            bit_depth: 10,
            resolution: Resolution::UHD_4K,
            peak_bitrate_kbps: 40_000,
        }
    }

    fn decoder(codec: VideoCodec, bit_depth: u8) -> DecoderCaps {
        DecoderCaps {
            profiles: vec![Profile {
                codec,
                chroma: ChromaFormat::Yuv420,
                max_bit_depth: bit_depth,
                max_resolution: Resolution::UHD_8K,
            }],
        }
    }

    #[test]
    fn passthrough_when_everyone_decodes_and_upload_is_enough() {
        let viewers = vec![decoder(VideoCodec::Hevc, 10); 2];
        // 40 Mbit/s × 2 copie × 1,2 = 96 Mbit/s
        let plan = plan_video(&hevc_10bit_4k(), &viewers, Topology::PeerToPeer, 100_000);
        assert_eq!(plan, VideoPlan::Passthrough);
    }

    #[test]
    fn transcode_when_a_viewer_cannot_decode() {
        let viewers = vec![decoder(VideoCodec::Hevc, 10), decoder(VideoCodec::Hevc, 8)];
        let plan = plan_video(&hevc_10bit_4k(), &viewers, Topology::PeerToPeer, 1_000_000);
        assert_eq!(
            plan,
            VideoPlan::Transcode(TranscodeReason::UnsupportedByViewers(vec![1]))
        );
    }

    #[test]
    fn five_viewers_p2p_exceed_upload_but_sfu_fits() {
        let viewers = vec![decoder(VideoCodec::Hevc, 10); 5];
        let track = hevc_10bit_4k();
        let p2p = plan_video(&track, &viewers, Topology::PeerToPeer, 100_000);
        assert_eq!(
            p2p,
            VideoPlan::Transcode(TranscodeReason::NotEnoughUpload {
                needed_kbps: 240_000,
                available_kbps: 100_000
            })
        );
        let sfu = plan_video(&track, &viewers, Topology::Sfu, 100_000);
        assert_eq!(sfu, VideoPlan::Passthrough);
    }
}
