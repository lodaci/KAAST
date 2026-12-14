//! Cattura di video e audio.
//!
//! Ogni piattaforma implementa [`VideoSource`] e [`AudioSource`]:
//! - Windows: Windows Graphics Capture (ripiego DXGI) e WASAPI application loopback;
//! - Linux (Fedora, Bazzite): xdg-desktop-portal ScreenCast e PipeWire;
//! - macOS (dopo l'MVP): ScreenCaptureKit.
//!
//! [`TestPattern`] genera frame sintetici per provare la pipeline senza cattura reale.

pub mod platform;
mod test_pattern;

use std::time::Duration;

use kaast_core::Resolution;

pub use test_pattern::TestPattern;

#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    #[error("cattura non ancora implementata su questa piattaforma: {0}")]
    Unsupported(&'static str),
    #[error("permesso di cattura negato dall'utente o dal sistema")]
    PermissionDenied,
    #[error("errore della piattaforma: {0}")]
    Platform(String),
}

/// Formato dei pixel di un frame catturato.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    Bgra8,
    /// 10 bit per canale, usato per contenuti HDR.
    Rgb10A2,
    Nv12,
    P010,
}

/// Dove si trovano i pixel: in memoria di sistema o già in GPU.
#[derive(Debug)]
pub enum FrameData {
    /// Pixel in memoria di sistema (usato da test e ripieghi software).
    Cpu(Vec<u8>),
    /// Handle opaco di una texture GPU (D3D11, DMA-BUF, IOSurface).
    /// La pipeline reale passa la texture all'encoder senza copie.
    Gpu(u64),
}

/// Un frame video con il suo timestamp di presentazione.
#[derive(Debug)]
pub struct VideoFrame {
    /// Tempo dall'inizio della cattura, sullo stesso orologio dell'audio.
    pub pts: Duration,
    pub resolution: Resolution,
    pub format: PixelFormat,
    pub data: FrameData,
}

/// Un blocco di campioni audio PCM float interlacciati.
#[derive(Debug)]
pub struct AudioChunk {
    pub pts: Duration,
    pub sample_rate: u32,
    pub channels: u16,
    pub samples: Vec<f32>,
}

/// Cosa catturare.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureTarget {
    /// Un monitor, per indice.
    Monitor(u32),
    /// Una finestra, per identificatore della piattaforma.
    Window(u64),
    /// Lascia scegliere all'utente con il selettore di sistema (portale su Wayland).
    SystemPicker,
}

pub trait VideoSource {
    /// Restituisce il prossimo frame, oppure `None` se lo schermo non è cambiato.
    fn next_frame(&mut self) -> Result<Option<VideoFrame>, CaptureError>;
    fn resolution(&self) -> Resolution;
}

pub trait AudioSource {
    fn next_chunk(&mut self) -> Result<Option<AudioChunk>, CaptureError>;
}
