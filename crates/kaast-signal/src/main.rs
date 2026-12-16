use std::net::SocketAddr;

use kaast_signal::turn::TurnConfig;
use kaast_signal::{router, AppState};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> std::io::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();

    let addr: SocketAddr = std::env::var("KAAST_SIGNAL_ADDR")
        .unwrap_or_else(|_| "0.0.0.0:8787".into())
        .parse()
        .expect("KAAST_SIGNAL_ADDR non valido");
    let max_viewers = std::env::var("KAAST_MAX_VIEWERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(5);

    let state = match TurnConfig::from_env() {
        Some(turn) => {
            tracing::info!(urls = ?turn.urls, "relay TURN offerto ai partecipanti");
            AppState::with_turn(max_viewers, turn)
        }
        None => AppState::new(max_viewers),
    };

    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!(%addr, max_viewers, "server di segnalazione ICARO in ascolto");
    axum::serve(listener, router(state))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
}
