//! Le statistiche di rete finiscono nel file CSV, una riga al secondo per connessione.

use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kaast_net::{
    join_room, HostRoom, OutgoingFrame, PeerConfig, PeerEvent, StreamInfo, Track, Viewers,
};

const LOCALHOST: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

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

#[test]
fn stats_are_written_for_both_sides() {
    let path = std::env::temp_dir().join(format!("kaast-stats-{}.csv", std::process::id()));
    kaast_net::stats::enable(&path).unwrap();

    let url = start_server();
    let info = StreamInfo {
        title: "prova".into(),
        ..Default::default()
    };
    let room = HostRoom::open(&url, PeerConfig::new(LOCALHOST, None), info).unwrap();
    let code = room.code().clone();
    let viewers: Viewers = Arc::new(Mutex::new(Vec::new()));
    {
        let viewers = viewers.clone();
        std::thread::spawn(move || room.serve(&viewers, |_| {}));
    }
    let joined = join_room(&url, &code, PeerConfig::receiver(LOCALHOST)).unwrap();
    assert!(matches!(
        joined.peer.events().recv_timeout(Duration::from_secs(10)),
        Ok(PeerEvent::Connected)
    ));

    // 4 secondi di pacchetti audio da 20 ms.
    let end = Instant::now() + Duration::from_secs(4);
    let mut i = 0i64;
    while Instant::now() < end {
        for v in viewers.lock().unwrap().iter() {
            let _ = v.send(OutgoingFrame {
                track: Track::Audio,
                pts_us: i * 20_000,
                keyframe: true,
                epoch: 0,
                data: vec![7; 160].into(),
            });
        }
        i += 1;
        while joined
            .peer
            .events()
            .recv_timeout(Duration::from_millis(20))
            .is_ok()
        {}
    }

    let csv = std::fs::read_to_string(&path).unwrap();
    let _ = std::fs::remove_file(&path);
    let mut lines = csv.lines();
    let header: Vec<&str> = lines.next().unwrap().split(',').collect();
    let col = |name: &str| header.iter().position(|h| *h == name).unwrap();
    let rows: Vec<Vec<&str>> = lines.map(|l| l.split(',').collect()).collect();
    assert!(rows.iter().all(|r| r.len() == header.len()), "{csv}");

    let senders: Vec<_> = rows.iter().filter(|r| r[col("ruolo")] == "invio").collect();
    let receivers: Vec<_> = rows
        .iter()
        .filter(|r| r[col("ruolo")] == "ricezione")
        .collect();
    assert!(senders.len() >= 2, "{csv}");
    assert!(receivers.len() >= 2, "{csv}");
    assert!(
        rows.iter()
            .filter(|r| !r[col("locale")].is_empty())
            .all(|r| r[col("percorso")] == "diretto"),
        "{csv}"
    );
    // 50 pacchetti al secondo da 160 byte: qualche decina di kbit/s in uscita.
    let sent: u64 = senders
        .iter()
        .map(|r| r[col("invio_kbit_s")].parse::<u64>().unwrap())
        .max()
        .unwrap();
    assert!(sent > 40, "{csv}");
}
