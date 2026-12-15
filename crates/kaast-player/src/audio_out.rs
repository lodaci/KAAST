//! Uscita audio con cpal. La scheda audio chiede campioni a ritmo costante: ogni
//! richiesta riallinea l'orologio di riproduzione al PTS dei campioni consegnati.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Instant;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use kaast_media::play::{AUDIO_CHANNELS, AUDIO_RATE};

use crate::Pipeline;

/// Mantiene aperta l'uscita audio finché esiste.
pub struct AudioOutput {
    _stream: cpal::Stream,
    pub device_name: String,
    pub channels: u16,
}

#[derive(Debug, thiserror::Error)]
pub enum AudioError {
    #[error("nessuna uscita audio")]
    NoDevice,
    #[error("l'uscita audio non accetta 48 kHz in virgola mobile")]
    Unsupported,
    #[error("errore audio: {0}")]
    Cpal(String),
}

fn cpal_err(e: impl std::fmt::Display) -> AudioError {
    AudioError::Cpal(e.to_string())
}

impl AudioOutput {
    /// Apre l'uscita predefinita del sistema e inizia a consumare la coda audio
    /// appena la riproduzione parte.
    pub fn open(pipeline: Arc<Pipeline>) -> Result<Self, AudioError> {
        let host = cpal::default_host();
        let device = host.default_output_device().ok_or(AudioError::NoDevice)?;
        let device_name = device
            .description()
            .map(|d| d.to_string())
            .unwrap_or_else(|_| "uscita predefinita".into());
        // 48 kHz float, preferibilmente stereo; con più canali si usano i primi due.
        let supported = device
            .supported_output_configs()
            .map_err(cpal_err)?
            .filter(|c| c.sample_format() == cpal::SampleFormat::F32)
            .filter(|c| c.min_sample_rate() <= AUDIO_RATE && AUDIO_RATE <= c.max_sample_rate())
            .filter(|c| c.channels() >= AUDIO_CHANNELS as u16)
            .min_by_key(|c| c.channels())
            .ok_or(AudioError::Unsupported)?
            .with_sample_rate(AUDIO_RATE);
        let config: cpal::StreamConfig = supported.into();
        let channels = config.channels as usize;

        let mut stereo: Vec<f32> = Vec::with_capacity(48_000);
        let stream = device
            .build_output_stream(
                config,
                move |out: &mut [f32], _| {
                    let frames = out.len() / channels;
                    if !pipeline.started.load(Ordering::Relaxed) || pipeline.is_paused() {
                        out.fill(0.0);
                        return;
                    }
                    stereo.resize(frames * AUDIO_CHANNELS, 0.0);
                    let pts = pipeline.audio.lock().expect("coda audio").pull(&mut stereo);
                    if let Some(pts) = pts {
                        // Questi campioni suoneranno dopo quelli già nel buffer della scheda:
                        // l'orologio "adesso" è indietro di circa un buffer.
                        let buffer_us = frames as i64 * 1_000_000 / i64::from(AUDIO_RATE);
                        pipeline
                            .clock
                            .sync_to_audio(pts - buffer_us, Instant::now());
                    }
                    for (dst, src) in out.chunks_mut(channels).zip(stereo.chunks(AUDIO_CHANNELS)) {
                        dst[..AUDIO_CHANNELS].copy_from_slice(src);
                        dst[AUDIO_CHANNELS..].fill(0.0);
                    }
                },
                |e| eprintln!("uscita audio: {e}"),
                None,
            )
            .map_err(cpal_err)?;
        stream.play().map_err(cpal_err)?;
        Ok(Self {
            _stream: stream,
            device_name,
            channels: config.channels,
        })
    }
}
