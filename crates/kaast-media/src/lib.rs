//! Modalità file: legge un video locale e produce i pacchetti da inviare agli spettatori.
//!
//! - il video passa **senza ricodifica**, pacchetto per pacchetto, con i timestamp originali;
//! - l'audio (spesso AC-3, DTS, E-AC-3 nei file locali) viene decodificato, portato a
//!   48 kHz stereo e codificato in Opus, mantenendo l'allineamento con il video.
//!
//! Tutti i timestamp sono in microsecondi dall'inizio del file, sullo stesso orologio
//! per audio e video.

mod annexb;
mod audio;
pub mod broadcast;
pub mod play;
mod probe;
mod record;
mod source;

pub mod pacer;

pub use annexb::{split_nals, AnnexB};
pub use audio::{OpusTranscoder, SyncStats};
pub use pacer::Pacer;
pub use probe::{probe, AudioTrackInfo, MediaInfo};
pub use record::Recorder;
pub use source::{FileSource, MediaPacket};

#[derive(Debug, thiserror::Error)]
pub enum MediaError {
    #[error("errore di FFmpeg: {0}")]
    Ffmpeg(#[from] ffmpeg_next::Error),
    #[error("il file non contiene una traccia video")]
    NoVideo,
    #[error("encoder Opus non disponibile in questa build di FFmpeg")]
    NoOpusEncoder,
}

/// Inizializza FFmpeg una sola volta.
pub fn init() -> Result<(), MediaError> {
    static INIT: std::sync::OnceLock<Result<(), ffmpeg_next::Error>> = std::sync::OnceLock::new();
    INIT.get_or_init(|| {
        ffmpeg_next::init()?;
        ffmpeg_next::log::set_level(ffmpeg_next::log::Level::Error);
        Ok(())
    })
    .map_err(MediaError::from)
}

/// Converte un timestamp nella base tempi di uno stream in microsecondi.
pub(crate) fn to_micros(ts: i64, time_base: ffmpeg_next::Rational) -> i64 {
    let num = i128::from(time_base.numerator());
    let den = i128::from(time_base.denominator()).max(1);
    (i128::from(ts) * num * 1_000_000 / den) as i64
}
