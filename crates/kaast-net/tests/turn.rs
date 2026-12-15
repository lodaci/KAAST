//! Relay TURN contro un vero coturn. Il test parte solo se `turnserver` è installato
//! (in CI sì): altrimenti lo dice e termina.

use std::net::{IpAddr, Ipv4Addr, TcpListener, UdpSocket};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use kaast_net::{
    OutgoingFrame, PeerConfig, PeerEvent, ReceiverPeer, SenderOffer, Track, TurnCredentials,
};
use kaast_signal::turn::TurnConfig;

const LOCALHOST: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
const SECRET: &str = "segreto-di-prova";

struct Coturn {
    child: Child,
    port: u16,
}

impl Drop for Coturn {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn free_port() -> u16 {
    // Libera sia in UDP sia in TCP: coturn le apre entrambe.
    loop {
        let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = udp.local_addr().unwrap().port();
        if TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
}

fn start_coturn() -> Option<Coturn> {
    let port = free_port();
    let child = Command::new("turnserver")
        .args([
            "-n",
            "--no-cli",
            "--no-tls",
            "--no-dtls",
            "--listening-ip=127.0.0.1",
            "--relay-ip=127.0.0.1",
            "--allow-loopback-peers",
            "--use-auth-secret",
            &format!("--static-auth-secret={SECRET}"),
            "--realm=kaast",
            &format!("--listening-port={port}"),
            "--min-port=49160",
            "--max-port=49999",
            "--log-file=stdout",
            "--simple-log",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let child = match child {
        Ok(c) => c,
        Err(e) => {
            eprintln!("turnserver non disponibile ({e}): test TURN saltato");
            return None;
        }
    };
    let coturn = Coturn { child, port };
    // Attende che risponda: basta una richiesta STUN.
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if kaast_net::stun::public_address(
            &socket,
            &[format!("127.0.0.1:{port}")],
            Duration::from_millis(200),
        )
        .is_some()
        {
            return Some(coturn);
        }
    }
    panic!("coturn non risponde");
}

fn credentials(port: u16) -> TurnCredentials {
    TurnConfig {
        urls: vec![format!("turn:127.0.0.1:{port}?transport=udp")],
        secret: SECRET.into(),
        ttl: Duration::from_secs(600),
    }
    .credentials(std::time::SystemTime::now())
}

fn relay_config(port: u16) -> PeerConfig {
    let mut cfg = PeerConfig::new(LOCALHOST, None);
    cfg.turn = Some(credentials(port));
    cfg.relay_only = true;
    cfg
}

/// Collega i due capi, invia 200 pacchetti audio e conta quelli arrivati.
fn transfer(sender_cfg: &PeerConfig, viewer_cfg: &PeerConfig) -> usize {
    let offer = SenderOffer::new(sender_cfg).unwrap();
    let (viewer, answer) = ReceiverPeer::accept(viewer_cfg, offer.sdp()).unwrap();
    let sender = offer.accept(&answer).unwrap();
    assert!(
        matches!(
            sender.events().recv_timeout(Duration::from_secs(10)),
            Ok(PeerEvent::Connected)
        ),
        "l'host non si è collegato"
    );
    assert!(matches!(
        viewer.events().recv_timeout(Duration::from_secs(10)),
        Ok(PeerEvent::Connected)
    ));
    for i in 0..200i64 {
        sender
            .send(OutgoingFrame {
                track: Track::Audio,
                pts_us: i * 20_000,
                keyframe: true,
                epoch: 0,
                data: Arc::from(vec![i as u8; 120]),
            })
            .unwrap();
        std::thread::sleep(Duration::from_millis(2));
    }
    let mut received = 0;
    let deadline = Instant::now() + Duration::from_secs(5);
    while received < 200 && Instant::now() < deadline {
        if let Ok(PeerEvent::Frame(f)) = viewer.events().recv_timeout(Duration::from_millis(200)) {
            assert_eq!(f.track, Track::Audio);
            received += 1;
        }
    }
    sender.close().unwrap();
    viewer.close().unwrap();
    received
}

#[test]
fn relay_works_with_coturn() {
    let Some(coturn) = start_coturn() else { return };

    // Solo relay da entrambe le parti: tutto passa da coturn.
    let cfg = relay_config(coturn.port);
    let offer = SenderOffer::new(&cfg).unwrap();
    assert!(
        offer.sdp().contains("typ relay"),
        "manca il candidato relay"
    );
    assert!(!offer.sdp().contains("typ host"));
    drop(offer);
    let got = transfer(&cfg, &cfg);
    assert!(got >= 195, "via relay arrivati solo {got} pacchetti su 200");

    // Host solo relay, spettatore con il solo indirizzo locale.
    let got = transfer(&cfg, &PeerConfig::receiver(LOCALHOST));
    assert!(
        got >= 195,
        "relay da un lato: arrivati solo {got} pacchetti su 200"
    );

    // Credenziali sbagliate: errore subito, senza bloccare.
    let mut bad = relay_config(coturn.port);
    bad.turn.as_mut().unwrap().credential = "sbagliata".into();
    let started = Instant::now();
    assert!(SenderOffer::new(&bad).is_err());
    assert!(started.elapsed() < Duration::from_secs(3));
}

/// Prova un relay già avviato, ad esempio quello di `deploy/`:
/// `KAAST_TEST_TURN=host:porta KAAST_TEST_TURN_SECRET=... KAAST_TEST_BIND=IP cargo test -p kaast-net --test turn -- --ignored`
/// `KAAST_TEST_BIND` è l'indirizzo locale da usare: coturn rifiuta i peer su 127.0.0.1.
#[test]
#[ignore = "richiede un relay TURN esterno"]
fn relay_works_with_external_server() {
    let server = std::env::var("KAAST_TEST_TURN").expect("KAAST_TEST_TURN=host:porta");
    let bind: IpAddr = std::env::var("KAAST_TEST_BIND")
        .map(|v| v.parse().expect("KAAST_TEST_BIND non valido"))
        .unwrap_or_else(|_| kaast_net::local_ip());
    let creds = TurnConfig {
        urls: vec![format!("turn:{server}")],
        secret: std::env::var("KAAST_TEST_TURN_SECRET").expect("KAAST_TEST_TURN_SECRET"),
        ttl: Duration::from_secs(600),
    }
    .credentials(std::time::SystemTime::now());
    let mut cfg = PeerConfig::new(bind, None);
    cfg.turn = Some(creds);
    cfg.relay_only = true;
    let got = transfer(&cfg, &cfg);
    assert!(got >= 195, "via relay arrivati solo {got} pacchetti su 200");
}

/// Il server delle stanze dà le credenziali del relay a host e spettatore: con il solo
/// relay ammesso, la connessione riesce soltanto se le credenziali sono buone.
#[test]
fn rooms_hand_out_relay_credentials() {
    let Some(coturn) = start_coturn() else { return };
    let turn = TurnConfig {
        urls: vec![format!("turn:127.0.0.1:{}", coturn.port)],
        secret: SECRET.into(),
        ttl: Duration::from_secs(600),
    };
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            tx.send(listener.local_addr().unwrap()).unwrap();
            kaast_signal::run(listener, kaast_signal::AppState::with_turn(5, turn))
                .await
                .unwrap();
        });
    });
    let url = format!("ws://{}/ws", rx.recv().unwrap());

    let mut cfg = PeerConfig::new(LOCALHOST, None);
    cfg.internet = true;
    cfg.relay_only = true;
    let room = kaast_net::HostRoom::open(&url, cfg.clone(), Default::default()).unwrap();
    let code = room.code().clone();
    let viewers: kaast_net::Viewers = Default::default();
    {
        let viewers = viewers.clone();
        std::thread::spawn(move || room.serve(&viewers, |_| {}));
    }
    let joined = kaast_net::join_room(&url, &code, cfg).unwrap();
    assert!(matches!(
        joined.peer.events().recv_timeout(Duration::from_secs(10)),
        Ok(PeerEvent::Connected)
    ));
}
