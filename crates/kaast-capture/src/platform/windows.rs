//! Windows: Windows Graphics Capture (ripiego DXGI Desktop Duplication) per il video,
//! WASAPI application loopback (Windows 10 build 20348+) per l'audio.

use crate::{AudioSource, CaptureError, CaptureTarget, VideoSource};

pub fn open_video(_target: CaptureTarget) -> Result<Box<dyn VideoSource>, CaptureError> {
    // TODO(Fase 0): GraphicsCaptureItem + Direct3D11CaptureFramePool, texture condivisa con l'encoder.
    Err(CaptureError::Unsupported("Windows Graphics Capture"))
}

pub fn open_audio(_process_id: Option<u32>) -> Result<Box<dyn AudioSource>, CaptureError> {
    // TODO(Fase 0): ActivateAudioInterfaceAsync con AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS.
    Err(CaptureError::Unsupported("WASAPI loopback"))
}
