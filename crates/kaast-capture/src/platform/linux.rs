//! Linux (Fedora, Bazzite): xdg-desktop-portal ScreenCast per scegliere cosa condividere,
//! PipeWire per ricevere i frame (DMA-BUF) e l'audio.

use crate::{AudioSource, CaptureError, CaptureTarget, VideoSource};

pub fn open_video(_target: CaptureTarget) -> Result<Box<dyn VideoSource>, CaptureError> {
    // TODO(Fase 1): org.freedesktop.portal.ScreenCast (via ashpd) + stream PipeWire.
    Err(CaptureError::Unsupported("portale ScreenCast e PipeWire"))
}

pub fn open_audio(_process_id: Option<u32>) -> Result<Box<dyn AudioSource>, CaptureError> {
    // TODO(Fase 1): nodo monitor del sink PipeWire o nodo della singola applicazione.
    Err(CaptureError::Unsupported("audio PipeWire"))
}
