//! Backend di cattura per piattaforma. Per ora sono segnaposto:
//! le implementazioni reali arrivano nel prototipo della Fase 0.

use crate::{AudioSource, CaptureError, CaptureTarget, VideoSource};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "windows")]
mod windows;

/// Apre la sorgente video nativa per la piattaforma corrente.
pub fn open_video(target: CaptureTarget) -> Result<Box<dyn VideoSource>, CaptureError> {
    #[cfg(target_os = "windows")]
    return windows::open_video(target);
    #[cfg(target_os = "linux")]
    return linux::open_video(target);
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        let _ = target;
        Err(CaptureError::Unsupported("macOS e altre piattaforme"))
    }
}

/// Apre la cattura dell'audio di sistema (o di una sola applicazione, se `process_id` è indicato).
pub fn open_audio(process_id: Option<u32>) -> Result<Box<dyn AudioSource>, CaptureError> {
    #[cfg(target_os = "windows")]
    return windows::open_audio(process_id);
    #[cfg(target_os = "linux")]
    return linux::open_audio(process_id);
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        let _ = process_id;
        Err(CaptureError::Unsupported("macOS e altre piattaforme"))
    }
}
