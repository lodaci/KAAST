//! Messaggi di controllo della riproduzione, sul canale dati WebRTC accanto ad audio e video.
//!
//! L'host comanda: manda a ogni spettatore lo stato della riproduzione (in pausa o no,
//! posizione, tratto) a ogni cambiamento e quando uno spettatore si collega. Gli
//! spettatori possono chiedere all'host di mettere in pausa o di saltare: decide l'host,
//! che poi avvisa tutti. I messaggi sono JSON, affidabili e in ordine.

use serde::{Deserialize, Serialize};

/// Stato della riproduzione deciso dall'host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PlaybackState {
    pub paused: bool,
    /// Tratto di riproduzione in corso: cresce a ogni salto (vedi `OutgoingFrame::epoch`).
    pub epoch: u32,
    /// Posizione dell'host in µs quando ha inviato il messaggio.
    pub position_us: i64,
    /// Durata del video in µs (0 se non nota).
    #[serde(default)]
    pub duration_us: i64,
}

/// Cosa si può chiedere alla riproduzione comune.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "kebab-case")]
pub enum Action {
    Pause,
    Resume,
    TogglePause,
    /// Salto relativo alla posizione attuale (negativo: indietro).
    SeekBy {
        delta_us: i64,
    },
    /// Salto a una posizione dall'inizio del video.
    SeekTo {
        position_us: i64,
    },
}

/// Messaggio del canale di controllo.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum Control {
    /// Dall'host: stato attuale della riproduzione.
    State(PlaybackState),
    /// Da uno spettatore: chiede all'host un'azione.
    Request(Action),
}

impl Control {
    pub(crate) fn encode(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("messaggio serializzabile")
    }

    pub(crate) fn decode(data: &[u8]) -> Option<Self> {
        serde_json::from_slice(data).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        for msg in [
            Control::State(PlaybackState {
                paused: true,
                epoch: 3,
                position_us: 61_000_000,
                duration_us: 7_200_000_000,
            }),
            Control::Request(Action::SeekBy {
                delta_us: -10_000_000,
            }),
            Control::Request(Action::TogglePause),
        ] {
            assert_eq!(Control::decode(&msg.encode()), Some(msg));
        }
        assert_eq!(Control::decode(b"{\"type\":\"chat\"}"), None);
    }
}
