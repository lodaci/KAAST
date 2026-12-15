//! Host e spettatore si trovano tramite il vero server di segnalazione e si collegano.

use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kaast_core::SessionCode;
use kaast_net::{
    join_room, HostRoom, OutgoingFrame, PeerConfig, PeerEvent, RoomEvent, StreamInfo, Track,
    Viewers,
};

const LOCALHOST: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

/// Avvia il server di segnalazione su una porta libera e restituisce l'URL WebSocket.
fn start_server() -> String {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            tx.send(listener.local_addr().unwrap()).unwrap();
            kaast_signal::run(listener, kaast_signal::AppState::new(5))
                .await
                .unwrap();
        });
    });
    format!("ws://{}/ws", rx.recv().unwrap())
}

fn info() -> StreamInfo {
    StreamInfo {
        title: "prova".into(),
        ..Default::default()
    }
}

fn opus_like(i: u8) -> OutgoingFrame {
    OutgoingFrame {
        track: Track::Audio,
        pts_us: i64::from(i) * 20_000,
        keyframe: true,
        epoch: 0,
        data: vec![i; 40].into(),
    }
}

#[test]
fn viewer_joins_with_code_and_receives_audio() {
    let url = start_server();
    let room = HostRoom::open(&url, PeerConfig::new(LOCALHOST, None), info()).unwrap();
    let code = room.code().clone();
    let viewers: Viewers = Arc::new(Mutex::new(Vec::new()));
    let events = Arc::new(Mutex::new(Vec::new()));
    {
        let (viewers, events) = (viewers.clone(), events.clone());
        std::thread::spawn(move || room.serve(&viewers, |e| events.lock().unwrap().push(e)));
    }

    let joined = join_room(&url, &code, PeerConfig::receiver(LOCALHOST)).unwrap();
    let viewer = &joined.peer;
    assert_eq!(joined.info, info());
    assert!(matches!(
        viewer.events().recv_timeout(Duration::from_secs(10)),
        Ok(PeerEvent::Connected)
    ));

    // Il lato host può risultare collegato un attimo dopo: si invia finché arriva qualcosa.
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut received = Vec::new();
    let mut i = 0u8;
    while received.len() < 20 && Instant::now() < deadline {
        viewers
            .lock()
            .unwrap()
            .iter()
            .for_each(|v| v.send(opus_like(i)).unwrap());
        i = i.wrapping_add(1);
        while let Ok(ev) = viewer.events().recv_timeout(Duration::from_millis(20)) {
            if let PeerEvent::Frame(f) = ev {
                received.push(f);
            }
        }
    }
    assert!(
        received.len() >= 20,
        "ricevuti {} pacchetti",
        received.len()
    );
    for f in &received {
        let n = (f.pts_us / 20_000) as u8;
        assert_eq!(&f.data[..], &[n; 40][..], "contenuto del pacchetto {n}");
    }
    let events = events.lock().unwrap();
    assert!(
        matches!(events[..], [RoomEvent::ViewerJoined(id), RoomEvent::ViewerConnecting(id2)] if id == id2)
    );
}

#[test]
fn wrong_code_is_refused() {
    let url = start_server();
    let _room = HostRoom::open(&url, PeerConfig::new(LOCALHOST, None), info()).unwrap();
    let code: SessionCode = "ZZZZ-ZZZZ".parse().unwrap();
    assert!(join_room(&url, &code, PeerConfig::receiver(LOCALHOST)).is_err());
}

#[test]
fn wss_urls_use_tls() {
    // Un server che accetta e chiude: la connessione wss deve fallire con un errore,
    // non andare in panico per la configurazione TLS mancante.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        if let Ok((s, _)) = listener.accept() {
            drop(s);
        }
    });
    let result = kaast_net::SignalClient::connect(&format!("wss://{addr}/ws"));
    assert!(result.is_err());
}
