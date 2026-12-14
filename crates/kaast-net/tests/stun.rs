//! STUN: l'indirizzo pubblico restituito dal server finisce nell'offerta come candidato
//! "srflx", e la connessione funziona comunque.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::time::Duration;

use kaast_net::{stun, PeerConfig, PeerEvent, ReceiverPeer, SenderOffer};

const LOCALHOST: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

/// Server STUN finto su 127.0.0.1 che dichiara a tutti lo stesso indirizzo "pubblico".
fn fake_stun_server(reported: SocketAddr) -> String {
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    let addr = socket.local_addr().unwrap();
    std::thread::spawn(move || {
        let mut buf = [0u8; 512];
        while let Ok((n, from)) = socket.recv_from(&mut buf) {
            if let Some(reply) = stun::test_server_reply(&buf[..n], reported) {
                let _ = socket.send_to(&reply, from);
            }
        }
    });
    addr.to_string()
}

#[test]
fn public_address_becomes_a_server_reflexive_candidate() {
    let public: SocketAddr = "203.0.113.9:40000".parse().unwrap();
    let server = fake_stun_server(public);
    let mut cfg = PeerConfig::new(LOCALHOST, None);
    cfg.stun_servers = vec!["127.0.0.1:1".into(), server];

    let offer = SenderOffer::new(&cfg).unwrap();
    let sdp = offer.sdp().to_owned();
    assert!(
        sdp.lines()
            .any(|l| l.contains("typ srflx") && l.contains("203.0.113.9 40000")),
        "manca il candidato srflx:\n{sdp}"
    );
    assert!(sdp.lines().any(|l| l.contains("typ host")));

    // Il candidato in più non impedisce la connessione diretta.
    let (viewer, answer) = ReceiverPeer::accept(&PeerConfig::receiver(LOCALHOST), &sdp).unwrap();
    let sender = offer.accept(&answer).unwrap();
    assert!(matches!(
        sender.events().recv_timeout(Duration::from_secs(10)),
        Ok(PeerEvent::Connected)
    ));
    assert!(matches!(
        viewer.events().recv_timeout(Duration::from_secs(10)),
        Ok(PeerEvent::Connected)
    ));
}

#[test]
fn unreachable_stun_servers_do_not_block_the_offer() {
    let mut cfg = PeerConfig::new(LOCALHOST, None);
    cfg.stun_servers = vec!["127.0.0.1:1".into()];
    let started = std::time::Instant::now();
    let offer = SenderOffer::new(&cfg).unwrap();
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(!offer.sdp().contains("typ srflx"));
}
