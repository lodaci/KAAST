//! Canale di controllo e salti: i messaggi passano in entrambe le direzioni e dopo un
//! salto all'indietro i frame arrivano con il nuovo tratto e il PTS giusto.

use std::net::{IpAddr, Ipv4Addr};
use std::time::{Duration, Instant};

use kaast_net::{
    Action, Control, OutgoingFrame, PeerConfig, PeerEvent, PlaybackState, ReceiverPeer,
    SenderOffer, Track,
};

const LOCALHOST: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

fn audio(pts_us: i64, epoch: u32) -> OutgoingFrame {
    OutgoingFrame {
        track: Track::Audio,
        pts_us,
        keyframe: true,
        epoch,
        data: vec![7; 40].into(),
    }
}

#[test]
fn control_messages_and_epochs() {
    let offer = SenderOffer::new(&PeerConfig::new(LOCALHOST, None)).unwrap();
    let (viewer, answer) =
        ReceiverPeer::accept(&PeerConfig::receiver(LOCALHOST), offer.sdp()).unwrap();
    let host = offer.accept(&answer).unwrap();

    // Inviato prima che il canale sia aperto: parte appena si apre.
    let state = PlaybackState {
        paused: true,
        epoch: 0,
        position_us: 5_000_000,
        duration_us: 60_000_000,
    };
    host.control(Control::State(state)).unwrap();
    let controller = viewer.controller();
    controller
        .send(Control::Request(Action::SeekBy {
            delta_us: -10_000_000,
        }))
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut viewer_got = None;
    let mut host_got = None;
    // Frame dal tratto 0 (fino a 2 s), poi dal tratto 1 che torna a 0.
    let mut next = 0i64;
    let mut epoch = 0u32;
    let mut frames = Vec::new();
    while Instant::now() < deadline
        && (viewer_got.is_none()
            || host_got.is_none()
            || !frames
                .iter()
                .any(|f: &(u32, i64)| f.0 == 1 && f.1 >= 200_000))
    {
        host.send(audio(next, epoch)).unwrap();
        next += 20_000;
        if epoch == 0 && next > 2_000_000 {
            (epoch, next) = (1, 0);
        }
        while let Ok(ev) = viewer.events().recv_timeout(Duration::from_millis(5)) {
            match ev {
                PeerEvent::Control(c) => viewer_got = Some(c),
                PeerEvent::Frame(f) => frames.push((f.epoch, f.pts_us)),
                _ => {}
            }
        }
        while let Ok(ev) = host.events().try_recv() {
            if let PeerEvent::Control(c) = ev {
                host_got = Some(c);
            }
        }
    }
    assert_eq!(viewer_got, Some(Control::State(state)));
    assert_eq!(
        host_got,
        Some(Control::Request(Action::SeekBy {
            delta_us: -10_000_000
        }))
    );
    let after: Vec<_> = frames.iter().filter(|f| f.0 == 1).collect();
    assert!(!after.is_empty(), "nessun frame dopo il salto: {frames:?}");
    assert!(after.iter().any(|f| f.1 == 0), "il tratto 1 riparte da 0");
    // Nel tratto 1 i PTS crescono di nuovo da zero.
    assert!(after.windows(2).all(|w| w[0].1 < w[1].1));
}
