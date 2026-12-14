//! Messaggi JSON scambiati tra app e server di segnalazione.

use kaast_core::SessionCode;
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
    },
    Joined {
        code: SessionCode,
        peer_id: PeerId,
        host_id: PeerId,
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
