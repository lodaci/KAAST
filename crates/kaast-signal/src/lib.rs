//! Server di segnalazione: abbina host e spettatori tramite il codice di sessione
//! e inoltra i messaggi WebRTC. Non vede mai audio o video.

pub mod hub;
pub mod turn;
pub use kaast_core::signal as protocol;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::response::IntoResponse;
use axum::routing::get;
use axum::Router;
use futures_util::{SinkExt, StreamExt};
use tokio::sync::{mpsc, Mutex};

use hub::{Hub, Outbox};
use protocol::{ClientMsg, PeerId, ServerMsg};

#[derive(Clone)]
pub struct AppState {
    inner: Arc<Inner>,
}

struct Inner {
    hub: Mutex<Hub>,
    peers: Mutex<HashMap<PeerId, mpsc::UnboundedSender<ServerMsg>>>,
    next_id: AtomicU64,
    turn: Option<turn::TurnConfig>,
}

impl AppState {
    pub fn new(max_viewers: usize) -> Self {
        Self {
            inner: Arc::new(Inner {
                hub: Mutex::new(Hub::new(max_viewers)),
                peers: Mutex::new(HashMap::new()),
                next_id: AtomicU64::new(1),
                turn: None,
            }),
        }
    }

    /// Offre a host e spettatori il relay TURN descritto da `turn`.
    pub fn with_turn(max_viewers: usize, turn: turn::TurnConfig) -> Self {
        let mut state = Self::new(max_viewers);
        Arc::get_mut(&mut state.inner).expect("appena creato").turn = Some(turn);
        state
    }

    async fn deliver(&self, outbox: Outbox) {
        let peers = self.inner.peers.lock().await;
        for (to, mut msg) in outbox {
            // Credenziali TURN nuove per ogni ingresso in una stanza.
            if let (ServerMsg::Hosted { turn, .. } | ServerMsg::Joined { turn, .. }, Some(cfg)) =
                (&mut msg, &self.inner.turn)
            {
                *turn = Some(cfg.credentials(std::time::SystemTime::now()));
            }
            if let Some(tx) = peers.get(&to) {
                let _ = tx.send(msg);
            }
        }
    }
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/ws", get(ws_handler))
        .route("/health", get(|| async { "ok" }))
        .with_state(state)
}

/// Serve le richieste su `listener` finché il processo resta attivo.
pub async fn run(listener: tokio::net::TcpListener, state: AppState) -> std::io::Result<()> {
    axum::serve(listener, router(state)).await
}

async fn ws_handler(ws: WebSocketUpgrade, State(state): State<AppState>) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_socket(socket, state))
}

async fn handle_socket(socket: WebSocket, state: AppState) {
    let id = state.inner.next_id.fetch_add(1, Ordering::Relaxed);
    let (tx, mut rx) = mpsc::unbounded_channel::<ServerMsg>();
    state.inner.peers.lock().await.insert(id, tx);
    let (mut sink, mut stream) = socket.split();

    let writer = tokio::spawn(async move {
        while let Some(msg) = rx.recv().await {
            let text = serde_json::to_string(&msg).expect("messaggio serializzabile");
            if sink.send(Message::Text(text.into())).await.is_err() {
                break;
            }
        }
    });

    while let Some(Ok(frame)) = stream.next().await {
        let Message::Text(text) = frame else { continue };
        let outbox = match serde_json::from_str::<ClientMsg>(&text) {
            Ok(msg) => state.inner.hub.lock().await.handle(id, msg),
            Err(e) => vec![(
                id,
                ServerMsg::Error {
                    message: format!("messaggio non valido: {e}"),
                },
            )],
        };
        state.deliver(outbox).await;
    }

    let outbox = state.inner.hub.lock().await.disconnect(id);
    state.deliver(outbox).await;
    state.inner.peers.lock().await.remove(&id);
    writer.abort();
}
