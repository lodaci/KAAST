//! Configurazione di uno stream video: modalità, codec, risoluzione e bitrate.

use serde::{Deserialize, Serialize};

/// Modalità di qualità scelta da chi ospita.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Predefinita per film e video: 4:2:0 a 10 bit, priorità alla fluidità.
    Fluida,
    /// Per testo e desktop: 4:4:4, priorità alla nitidezza.
    Fedele,
}

impl Mode {
    /// Formato colore usato dalla modalità.
    pub fn chroma(self) -> ChromaFormat {
        match self {
            Mode::Fluida => ChromaFormat::Yuv420,
            Mode::Fedele => ChromaFormat::Yuv444,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VideoCodec {
    Av1,
    Hevc,
    H264,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ChromaFormat {
    Yuv420,
    Yuv444,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Resolution {
    pub width: u32,
    pub height: u32,
}

impl Resolution {
    pub const FHD: Self = Self::new(1920, 1080);
    pub const QHD: Self = Self::new(2560, 1440);
    pub const UHD_4K: Self = Self::new(3840, 2160);
    pub const UHD_8K: Self = Self::new(7680, 4320);

    pub const fn new(width: u32, height: u32) -> Self {
        Self { width, height }
    }

    pub fn pixels(self) -> u64 {
        u64::from(self.width) * u64::from(self.height)
    }
}

/// Parametri di uno stream video verso gli spettatori.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StreamConfig {
    pub resolution: Resolution,
    pub fps: u32,
    pub mode: Mode,
    pub codec: VideoCodec,
    pub bit_depth: u8,
    /// Bitrate obiettivo in kbit/s.
    pub bitrate_kbps: u32,
}

impl StreamConfig {
    /// Configurazione consigliata per risoluzione, fps e modalità.
    ///
    /// Il bitrate segue le stime del piano (da validare nella Fase 0):
    /// circa 30 Mbit/s per 4K60 in modalità Fluida e 100 Mbit/s in Fedele,
    /// scalati in proporzione a pixel e fps.
    pub fn recommended(resolution: Resolution, fps: u32, mode: Mode) -> Self {
        let codec = match mode {
            Mode::Fluida => VideoCodec::Av1,
            Mode::Fedele => VideoCodec::Hevc,
        };
        Self {
            resolution,
            fps,
            mode,
            codec,
            bit_depth: 10,
            bitrate_kbps: estimate_bitrate_kbps(resolution, fps, mode),
        }
    }
}

/// Stima del bitrate in kbit/s, scalata da un riferimento 4K a 60 fps.
pub fn estimate_bitrate_kbps(resolution: Resolution, fps: u32, mode: Mode) -> u32 {
    let reference_kbps: u64 = match mode {
        Mode::Fluida => 30_000,
        Mode::Fedele => 100_000,
    };
    let reference_load = Resolution::UHD_4K.pixels() * 60;
    let load = resolution.pixels() * u64::from(fps.max(1));
    // Il bitrate non cresce in modo lineare con i pixel: usiamo la radice del
    // rapporto come compromesso, poi limitiamo a valori ragionevoli.
    let ratio = (load as f64 / reference_load as f64).sqrt();
    let kbps = (reference_kbps as f64 * ratio).round() as u64;
    kbps.clamp(2_000, 400_000) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fluida_4k60_is_reference() {
        let cfg = StreamConfig::recommended(Resolution::UHD_4K, 60, Mode::Fluida);
        assert_eq!(cfg.bitrate_kbps, 30_000);
        assert_eq!(cfg.codec, VideoCodec::Av1);
        assert_eq!(cfg.mode.chroma(), ChromaFormat::Yuv420);
    }

    #[test]
    fn fedele_uses_hevc_444() {
        let cfg = StreamConfig::recommended(Resolution::QHD, 60, Mode::Fedele);
        assert_eq!(cfg.codec, VideoCodec::Hevc);
        assert_eq!(cfg.mode.chroma(), ChromaFormat::Yuv444);
    }

    #[test]
    fn bitrate_grows_with_resolution() {
        let fhd = estimate_bitrate_kbps(Resolution::FHD, 60, Mode::Fluida);
        let uhd = estimate_bitrate_kbps(Resolution::UHD_4K, 60, Mode::Fluida);
        let uhd8 = estimate_bitrate_kbps(Resolution::UHD_8K, 30, Mode::Fluida);
        assert!(fhd < uhd && uhd < uhd8);
    }
}
