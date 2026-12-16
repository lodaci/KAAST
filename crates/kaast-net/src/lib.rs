//! Trasporto WebRTC tra chi ospita e ogni spettatore, basato su [str0m].
//!
//! Ogni spettatore ha la sua connessione (`Rtc`) e il suo thread con un socket UDP.
//! L'host crea l'offerta, lo spettatore risponde; i testi SDP passano dal server di
//! segnalazione (vedi [`signaling`]).
//!
//! - Il video viaggia così com'è (H.264, HEVC o AV1 in Annex B / OBU), senza ricodifica.
//! - L'audio è Opus a 48 kHz.
//! - Uno spettatore che entra a film iniziato riceve il video dal keyframe successivo.

mod control;
mod pacing;
mod peer;
pub mod signaling;
pub mod stats;
pub mod stun;
pub mod turn;

use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::sync::Arc;

pub use control::{Action, Control, PlaybackState};
pub use peer::{ControlSender, ReceiverPeer, SenderOffer, SenderPeer};
pub use signaling::{join_room, HostRoom, JoinedRoom, RoomEvent, SignalClient, Viewers};
pub use turn::TurnCredentials;

/// Codec video negoziabili per l'invio diretto.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VideoFormat {
    H264,
    H265,
    Av1,
}

/// Cosa trasmette l'host, inviato allo spettatore insieme all'offerta
/// (serve per preparare il decoder prima del primo frame).
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct StreamInfo {
    pub video: Option<VideoFormat>,
    pub width: u32,
    pub height: u32,
    /// Quanti frame al massimo il decoder deve trattenere per riordinare i B-frame
    /// (0 se il video non ne ha).
    #[serde(default)]
    pub reorder_depth: u8,
    /// Titolo da mostrare (di solito il nome del file).
    pub title: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Track {
    Video,
    Audio,
}

/// Un frame da inviare: un'unità di accesso video completa o un pacchetto Opus.
#[derive(Debug, Clone)]
pub struct OutgoingFrame {
    pub track: Track,
    /// Tempo di presentazione in µs (può essere leggermente negativo per l'audio Opus).
    pub pts_us: i64,
    pub keyframe: bool,
    /// Tratto continuo di riproduzione: cresce a ogni salto, così chi riceve sa che
    /// i frame successivi non seguono i precedenti.
    pub epoch: u32,
    pub data: Arc<[u8]>,
}

/// Un frame ricevuto e già ricomposto dai pacchetti RTP.
#[derive(Debug, Clone)]
pub struct ReceivedFrame {
    pub track: Track,
    pub pts_us: i64,
    pub keyframe: bool,
    /// `false` se mancano pacchetti tra questo frame e il precedente.
    pub contiguous: bool,
    /// Tratto di riproduzione (vedi [`OutgoingFrame::epoch`]); 0 con host che non lo indicano.
    pub epoch: u32,
    pub data: Arc<[u8]>,
}

#[derive(Debug, Clone)]
pub enum PeerEvent {
    Connected,
    Disconnected,
    Frame(ReceivedFrame),
    /// Lo spettatore chiede un keyframe (ad esempio dopo una perdita di pacchetti).
    KeyframeRequested,
    /// Messaggio sul canale di controllo (pausa, salti, richieste degli spettatori).
    Control(Control),
}

#[derive(Debug, thiserror::Error)]
pub enum NetError {
    #[error("errore WebRTC: {0}")]
    Rtc(#[from] str0m::RtcError),
    #[error("SDP non valido: {0}")]
    Sdp(#[from] str0m::error::SdpError),
    #[error("errore di rete: {0}")]
    Io(#[from] std::io::Error),
    #[error("indirizzo non utilizzabile come candidato ICE: {0}")]
    Candidate(String),
    #[error("segnalazione: {0}")]
    Signal(String),
    #[error("la connessione è chiusa")]
    Closed,
}

/// Configurazione comune a host e spettatori.
#[derive(Debug, Clone)]
pub struct PeerConfig {
    /// Indirizzo IP locale su cui aprire il socket UDP (quello visto dall'altro capo).
    pub bind_ip: IpAddr,
    /// Codec video da negoziare. `None` per una sessione solo audio.
    pub video: Option<VideoFormat>,
    pub audio: bool,
    /// Server STUN per scoprire l'indirizzo pubblico (`host:porta`). Vuoto: solo rete locale.
    pub stun_servers: Vec<String>,
    /// Collegamento via Internet: accetta il relay TURN offerto dal server delle stanze.
    pub internet: bool,
    /// Relay TURN da usare quando il collegamento diretto non riesce.
    pub turn: Option<TurnCredentials>,
    /// Solo attraverso il relay (per provarlo, o per non rivelare il proprio indirizzo).
    pub relay_only: bool,
}

impl PeerConfig {
    pub fn new(bind_ip: IpAddr, video: Option<VideoFormat>) -> Self {
        Self {
            bind_ip,
            video,
            audio: true,
            stun_servers: Vec::new(),
            internet: false,
            turn: None,
            relay_only: false,
        }
    }

    /// Aggiunge i server STUN configurati (`KAAST_STUN` o quelli predefiniti) e il relay
    /// TURN (`KAAST_TURN`, altrimenti quello del server delle stanze), per collegarsi
    /// anche attraverso Internet.
    pub fn with_internet(mut self) -> Self {
        self.stun_servers = stun::configured_servers();
        self.internet = true;
        self.turn = turn::configured_server();
        self
    }

    /// Usa il relay offerto dal server delle stanze, se non ne è già configurato uno.
    pub(crate) fn offer_turn(&mut self, turn: Option<TurnCredentials>) {
        if self.internet && self.turn.is_none() {
            self.turn = turn;
        }
    }

    /// Configurazione dello spettatore: accetta qualunque codec video offerto dall'host.
    pub fn receiver(bind_ip: IpAddr) -> Self {
        Self::new(bind_ip, None)
    }
}

/// Indirizzo IP con cui questo computer raggiunge la rete locale.
/// Non invia pacchetti: chiede solo al sistema quale interfaccia userebbe.
pub fn local_ip() -> IpAddr {
    UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
        .and_then(|s| {
            s.connect((Ipv4Addr::new(192, 0, 2, 1), 9))?;
            s.local_addr()
        })
        .map(|a| a.ip())
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST))
}

/// Inizializza la crittografia di str0m (una volta per processo).
pub(crate) fn init_crypto() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| str0m::crypto::from_feature_flags().install_process_default());
}
