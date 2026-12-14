//! Logica delle stanze, senza rete: riceve messaggi e restituisce cosa inviare a chi.

use std::collections::HashMap;

use kaast_core::SessionCode;

use crate::protocol::{ClientMsg, PeerId, ServerMsg};

#[derive(Debug, Default)]
struct Room {
    host: PeerId,
    viewers: Vec<PeerId>,
}

impl Room {
    fn members(&self) -> impl Iterator<Item = PeerId> + '_ {
        std::iter::once(self.host).chain(self.viewers.iter().copied())
    }
}

/// Stato di tutte le stanze attive.
#[derive(Debug)]
pub struct Hub {
    rooms: HashMap<SessionCode, Room>,
    room_of: HashMap<PeerId, SessionCode>,
    max_viewers: usize,
}

pub type Outbox = Vec<(PeerId, ServerMsg)>;

impl Hub {
    pub fn new(max_viewers: usize) -> Self {
        Self {
            rooms: HashMap::new(),
            room_of: HashMap::new(),
            max_viewers,
        }
    }

    pub fn room_count(&self) -> usize {
        self.rooms.len()
    }

    pub fn handle(&mut self, from: PeerId, msg: ClientMsg) -> Outbox {
        match msg {
            ClientMsg::Host => self.host(from),
            ClientMsg::Join { code } => self.join(from, code),
            ClientMsg::Signal { to, payload } => self.signal(from, to, payload),
        }
    }

    fn host(&mut self, from: PeerId) -> Outbox {
        if self.room_of.contains_key(&from) {
            return vec![(from, error("sei già in una stanza"))];
        }
        let code = loop {
            let code = SessionCode::generate();
            if !self.rooms.contains_key(&code) {
                break code;
            }
        };
        self.rooms.insert(
            code.clone(),
            Room {
                host: from,
                viewers: Vec::new(),
            },
        );
        self.room_of.insert(from, code.clone());
        vec![(
            from,
            ServerMsg::Hosted {
                code,
                peer_id: from,
                turn: None,
            },
        )]
    }

    fn join(&mut self, from: PeerId, code: SessionCode) -> Outbox {
        if self.room_of.contains_key(&from) {
            return vec![(from, error("sei già in una stanza"))];
        }
        let Some(room) = self.rooms.get_mut(&code) else {
            return vec![(from, error("stanza non trovata"))];
        };
        if room.viewers.len() >= self.max_viewers {
            return vec![(from, error("la stanza è piena"))];
        }
        room.viewers.push(from);
        let host_id = room.host;
        self.room_of.insert(from, code.clone());
        vec![
            (
                from,
                ServerMsg::Joined {
                    code,
                    peer_id: from,
                    host_id,
                    turn: None,
                },
            ),
            (host_id, ServerMsg::PeerJoined { peer_id: from }),
        ]
    }

    fn signal(&mut self, from: PeerId, to: PeerId, payload: serde_json::Value) -> Outbox {
        let same_room = match (self.room_of.get(&from), self.room_of.get(&to)) {
            (Some(a), Some(b)) => a == b,
            _ => false,
        };
        if !same_room || from == to {
            return vec![(from, error("destinatario non presente nella stanza"))];
        }
        vec![(to, ServerMsg::Signal { from, payload })]
    }

    /// Da chiamare quando una connessione si chiude.
    pub fn disconnect(&mut self, peer: PeerId) -> Outbox {
        let Some(code) = self.room_of.remove(&peer) else {
            return Vec::new();
        };
        let Some(room) = self.rooms.get_mut(&code) else {
            return Vec::new();
        };
        if room.host == peer {
            // Senza host la stanza non ha senso: si chiude per tutti.
            let room = self.rooms.remove(&code).expect("stanza presente");
            for v in &room.viewers {
                self.room_of.remove(v);
            }
            room.viewers
                .into_iter()
                .map(|v| (v, ServerMsg::RoomClosed))
                .collect()
        } else {
            room.viewers.retain(|v| *v != peer);
            room.members()
                .map(|m| (m, ServerMsg::PeerLeft { peer_id: peer }))
                .collect()
        }
    }
}

fn error(message: &str) -> ServerMsg {
    ServerMsg::Error {
        message: message.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn hosted_code(out: &Outbox) -> SessionCode {
        match &out[0].1 {
            ServerMsg::Hosted { code, .. } => code.clone(),
            other => panic!("atteso Hosted, ricevuto {other:?}"),
        }
    }

    #[test]
    fn host_join_and_signal() {
        let mut hub = Hub::new(8);
        let code = hosted_code(&hub.handle(1, ClientMsg::Host));

        let out = hub.handle(2, ClientMsg::Join { code: code.clone() });
        assert_eq!(
            out[0],
            (
                2,
                ServerMsg::Joined {
                    code,
                    peer_id: 2,
                    host_id: 1,
                    turn: None,
                }
            )
        );
        assert_eq!(out[1], (1, ServerMsg::PeerJoined { peer_id: 2 }));

        let out = hub.handle(
            1,
            ClientMsg::Signal {
                to: 2,
                payload: json!({"sdp": "offer"}),
            },
        );
        assert_eq!(
            out,
            vec![(
                2,
                ServerMsg::Signal {
                    from: 1,
                    payload: json!({"sdp": "offer"})
                }
            )]
        );
    }

    #[test]
    fn signal_outside_room_is_rejected() {
        let mut hub = Hub::new(8);
        hub.handle(1, ClientMsg::Host);
        let out = hub.handle(
            1,
            ClientMsg::Signal {
                to: 99,
                payload: json!(null),
            },
        );
        assert!(matches!(out[0].1, ServerMsg::Error { .. }));
    }

    #[test]
    fn room_is_full() {
        let mut hub = Hub::new(1);
        let code = hosted_code(&hub.handle(1, ClientMsg::Host));
        hub.handle(2, ClientMsg::Join { code: code.clone() });
        let out = hub.handle(3, ClientMsg::Join { code });
        assert!(matches!(out[0].1, ServerMsg::Error { .. }));
    }

    #[test]
    fn host_leaving_closes_room() {
        let mut hub = Hub::new(8);
        let code = hosted_code(&hub.handle(1, ClientMsg::Host));
        hub.handle(2, ClientMsg::Join { code: code.clone() });
        hub.handle(3, ClientMsg::Join { code });
        let out = hub.disconnect(1);
        assert_eq!(
            out,
            vec![(2, ServerMsg::RoomClosed), (3, ServerMsg::RoomClosed)]
        );
        assert_eq!(hub.room_count(), 0);
        // Gli spettatori possono entrare in una nuova stanza.
        assert!(matches!(
            hub.handle(2, ClientMsg::Host)[0].1,
            ServerMsg::Hosted { .. }
        ));
    }

    #[test]
    fn viewer_leaving_notifies_others() {
        let mut hub = Hub::new(8);
        let code = hosted_code(&hub.handle(1, ClientMsg::Host));
        hub.handle(2, ClientMsg::Join { code: code.clone() });
        hub.handle(3, ClientMsg::Join { code });
        let out = hub.disconnect(2);
        assert_eq!(
            out,
            vec![
                (1, ServerMsg::PeerLeft { peer_id: 2 }),
                (3, ServerMsg::PeerLeft { peer_id: 2 })
            ]
        );
    }
}
