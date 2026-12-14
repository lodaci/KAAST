//! Messaggi JSON scambiati tra app e server di segnalazione.

use crate::SessionCode;
use serde::{Deserialize, Serialize};

pub type PeerId = u64;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum ClientMsg {
    /// Chi ospita apre una nuova stanza.
    Host,
    /// Uno spettatore entra con il codice ricevuto.
    Join { code: SessionCode },
    /// Offerta, risposta o candidato ICE, inoltrati senza leggerli.
    Signal {
        to: PeerId,
        payload: serde_json::Value,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum ServerMsg {
    Hosted {
        code: SessionCode,
        peer_id: PeerId,
        /// Relay TURN offerto dal server, se configurato.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn: Option<TurnCredentials>,
    },
    Joined {
        code: SessionCode,
        peer_id: PeerId,
        host_id: PeerId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn: Option<TurnCredentials>,
    },
    PeerJoined {
        peer_id: PeerId,
    },
    PeerLeft {
        peer_id: PeerId,
    },
    Signal {
        from: PeerId,
        payload: serde_json::Value,
    },
    RoomClosed,
    Error {
        message: String,
    },
}

/// Accesso a un relay TURN (formato di `RTCIceServer`). Le credenziali del server delle
/// stanze scadono dopo qualche ora: valgono solo per la visione appena iniziata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnCredentials {
    /// Indirizzi come `turn:203.0.113.9:3478`.
    pub urls: Vec<String>,
    pub username: String,
    pub credential: String,
}
