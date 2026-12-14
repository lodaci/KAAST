//! Client del server di segnalazione (WebSocket sincrono).
//!
//! L'host apre una stanza e riceve il codice da dare agli spettatori; per ogni
//! spettatore che entra crea un'offerta e, quando arriva la risposta, aggiunge la
//! connessione alla lista di chi riceve il film. Lo spettatore entra con il codice,
//! risponde all'offerta dell'host e da lì in poi parla solo con lui.
//!
//! Gli SDP contengono già i candidati ICE dell'host (niente trickle): uno scambio
//! offerta/risposta basta per collegarsi.

use std::collections::HashMap;
use std::net::TcpStream;
use std::sync::{Arc, Mutex};

use kaast_core::signal::{ClientMsg, PeerId, ServerMsg};
use kaast_core::SessionCode;
use serde::{Deserialize, Serialize};
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

use crate::{NetError, PeerConfig, ReceiverPeer, SenderOffer, SenderPeer, StreamInfo};

/// Connessioni dell'host verso gli spettatori, condivise con chi invia i frame.
pub type Viewers = Arc<Mutex<Vec<SenderPeer>>>;

/// Contenuto dei messaggi `signal` che il server inoltra senza leggerli.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
enum Payload {
    Offer { sdp: String, info: StreamInfo },
    Answer { sdp: String },
}

/// Connessione WebSocket al server di segnalazione.
pub struct SignalClient {
    ws: WebSocket<MaybeTlsStream<TcpStream>>,
}

impl SignalClient {
    /// `url` è l'indirizzo del server, ad esempio `ws://192.168.1.10:8787/ws`.
    pub fn connect(url: &str) -> Result<Self, NetError> {
        let (ws, _) = tungstenite::connect(url).map_err(signal_err)?;
        Ok(Self { ws })
    }

    pub fn send(&mut self, msg: &ClientMsg) -> Result<(), NetError> {
        let text = serde_json::to_string(msg).expect("messaggio serializzabile");
        self.ws.send(Message::text(text)).map_err(signal_err)
    }

    /// Prossimo messaggio del server. Errore se il server chiude la connessione.
    pub fn recv(&mut self) -> Result<ServerMsg, NetError> {
        loop {
            match self.ws.read().map_err(signal_err)? {
                Message::Text(text) => {
                    return serde_json::from_str(&text)
                        .map_err(|e| NetError::Signal(format!("messaggio non valido: {e}")));
                }
                Message::Close(_) => return Err(NetError::Closed),
                _ => {}
            }
        }
    }

    fn send_payload(&mut self, to: PeerId, payload: &Payload) -> Result<(), NetError> {
        let payload = serde_json::to_value(payload).expect("payload serializzabile");
        self.send(&ClientMsg::Signal { to, payload })
    }
}

fn signal_err(e: tungstenite::Error) -> NetError {
    NetError::Signal(e.to_string())
}

fn server_error(msg: ServerMsg) -> NetError {
    match msg {
        ServerMsg::Error { message } => NetError::Signal(message),
        ServerMsg::RoomClosed => NetError::Signal("la stanza è stata chiusa".into()),
        other => NetError::Signal(format!("risposta inattesa dal server: {other:?}")),
    }
}

/// Cosa succede nella stanza dell'host, per mostrarlo all'utente.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoomEvent {
    /// Uno spettatore è entrato: l'offerta è partita.
    ViewerJoined(PeerId),
    /// Lo spettatore ha risposto: la connessione diretta è avviata.
    ViewerConnecting(PeerId),
    ViewerLeft(PeerId),
}

/// Stanza aperta dall'host.
pub struct HostRoom {
    client: SignalClient,
    code: SessionCode,
    cfg: PeerConfig,
    info: StreamInfo,
}

impl HostRoom {
    /// Apre una stanza sul server. `cfg` descrive cosa verrà inviato (codec video e audio),
    /// `info` arriva a ogni spettatore insieme all'offerta.
    pub fn open(url: &str, mut cfg: PeerConfig, info: StreamInfo) -> Result<Self, NetError> {
        let mut client = SignalClient::connect(url)?;
        client.send(&ClientMsg::Host)?;
        match client.recv()? {
            ServerMsg::Hosted { code, turn, .. } => {
                cfg.offer_turn(turn);
                Ok(Self {
                    client,
                    code,
                    cfg,
                    info,
                })
            }
            other => Err(server_error(other)),
        }
    }

    /// Codice da dare agli spettatori.
    pub fn code(&self) -> &SessionCode {
        &self.code
    }

    /// Accoglie gli spettatori finché il server resta raggiungibile.
    /// Ogni connessione accettata viene aggiunta a `viewers`.
    pub fn serve(
        mut self,
        viewers: &Viewers,
        mut on_event: impl FnMut(RoomEvent),
    ) -> Result<(), NetError> {
        let mut offers: HashMap<PeerId, SenderOffer> = HashMap::new();
        loop {
            match self.client.recv()? {
                ServerMsg::PeerJoined { peer_id } => {
                    let offer = SenderOffer::new(&self.cfg)?;
                    self.client.send_payload(
                        peer_id,
                        &Payload::Offer {
                            sdp: offer.sdp().to_owned(),
                            info: self.info.clone(),
                        },
                    )?;
                    offers.insert(peer_id, offer);
                    on_event(RoomEvent::ViewerJoined(peer_id));
                }
                ServerMsg::Signal { from, payload } => {
                    let Ok(Payload::Answer { sdp }) = serde_json::from_value(payload) else {
                        tracing::warn!(from, "messaggio di segnalazione ignorato");
                        continue;
                    };
                    let Some(offer) = offers.remove(&from) else {
                        continue;
                    };
                    match offer.accept(&sdp) {
                        Ok(peer) => {
                            viewers.lock().expect("lista spettatori").push(peer);
                            on_event(RoomEvent::ViewerConnecting(from));
                        }
                        Err(e) => {
                            tracing::warn!(from, error = %e, "risposta dello spettatore non valida")
                        }
                    }
                }
                ServerMsg::PeerLeft { peer_id } => {
                    // Se era già collegato, la sua connessione si chiude da sola e
                    // chi invia i frame lo toglie dalla lista.
                    offers.remove(&peer_id);
                    on_event(RoomEvent::ViewerLeft(peer_id));
                }
                other => return Err(server_error(other)),
            }
        }
    }
}

/// Spettatore entrato in una stanza.
pub struct JoinedRoom {
    pub peer: ReceiverPeer,
    pub host_id: PeerId,
    pub info: StreamInfo,
    /// Resta aperta per tutta la visione: chiuderla dice all'host che lo spettatore è uscito.
    _signal: SignalClient,
}

/// Entra nella stanza `code` e si collega direttamente all'host.
/// `cfg` dice da quale indirizzo locale passa il traffico WebRTC e quali server STUN usare
/// (di solito `PeerConfig::receiver(local_ip()).with_internet()`).
pub fn join_room(
    url: &str,
    code: &SessionCode,
    mut cfg: PeerConfig,
) -> Result<JoinedRoom, NetError> {
    let mut client = SignalClient::connect(url)?;
    client.send(&ClientMsg::Join { code: code.clone() })?;
    let host_id = match client.recv()? {
        ServerMsg::Joined { host_id, turn, .. } => {
            cfg.offer_turn(turn);
            host_id
        }
        other => return Err(server_error(other)),
    };
    loop {
        match client.recv()? {
            ServerMsg::Signal { from, payload } if from == host_id => {
                let Ok(Payload::Offer { sdp, info }) = serde_json::from_value(payload) else {
                    continue;
                };
                let (peer, answer) = ReceiverPeer::accept(&cfg, &sdp)?;
                client.send_payload(host_id, &Payload::Answer { sdp: answer })?;
                return Ok(JoinedRoom {
                    peer,
                    host_id,
                    info,
                    _signal: client,
                });
            }
            ServerMsg::Signal { .. }
            | ServerMsg::PeerJoined { .. }
            | ServerMsg::PeerLeft { .. } => {}
            other => return Err(server_error(other)),
        }
    }
}
