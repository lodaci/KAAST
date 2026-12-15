//! Riproduzione comune: l'host guarda insieme a uno spettatore (WebRTC su 127.0.0.1),
//! mette in pausa, riprende e salta; lo spettatore chiede un salto all'host. Le due
//! riproduzioni devono restare allineate e seguire ogni comando.

use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use kaast_media::broadcast::Session;
use kaast_media::play::AUDIO_CHANNELS;
use kaast_media::FileSource;
use kaast_net::{Action, PeerConfig, PeerEvent, ReceiverPeer, SenderOffer};
use kaast_player::Pipeline;

const LOCALHOST: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

/// 12 s di H.264 a 30 fps con un keyframe al secondo e audio AAC.
fn fixture() -> PathBuf {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("kaast-session-h264.mp4");
    if !path.exists() {
        let ok = Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi"])
            .args(["-i", "testsrc2=size=320x180:rate=30"])
            .args(["-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000"])
            .args(["-t", "12", "-c:v", "libx264", "-bf", "2", "-g", "30"])
            .args(["-c:a", "aac"])
            .arg(&path)
            .status()
            .unwrap()
            .success();
        assert!(ok, "ffmpeg non è riuscito a creare il video di prova");
    }
    path
}

/// Scheda audio e finestra finte: prelevano 20 ms ogni 20 ms (tranne in pausa) e
/// consumano le immagini in tempo.
fn fake_output(p: Arc<Pipeline>, stop: Arc<AtomicBool>) {
    std::thread::spawn(move || {
        let mut block = vec![0.0f32; 960 * AUDIO_CHANNELS];
        let mut next = Instant::now();
        while !stop.load(Ordering::Relaxed) {
            next += Duration::from_millis(20);
            std::thread::sleep(next.saturating_duration_since(Instant::now()));
            if p.started.load(Ordering::Relaxed) && !p.is_paused() {
                if let Some(pts) = p.audio.lock().unwrap().pull(&mut block) {
                    p.clock.sync_to_audio(pts - 20_000, Instant::now());
                }
            }
            if let Some(c) = p.clock.now_us(Instant::now()) {
                p.video.lock().unwrap().take_due(c);
            }
        }
    });
}

fn clock(p: &Pipeline) -> Option<i64> {
    p.clock.now_us(Instant::now())
}

/// Aspetta finché `cond` è vera su entrambe le riproduzioni.
fn wait_both(host: &Pipeline, viewer: &Pipeline, what: &str, cond: impl Fn(&Pipeline) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !(cond(host) && cond(viewer)) {
        assert!(
            Instant::now() < deadline,
            "{what}: host {:?} {:?} {}, spettatore {:?} {:?} {}",
            clock(host),
            host.playback_state(),
            host.started.load(Ordering::Relaxed),
            clock(viewer),
            viewer.playback_state(),
            viewer.started.load(Ordering::Relaxed),
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn pause_resume_and_seek_for_everyone() {
    let path = fixture();
    let mut src = FileSource::open(&path, None)
        .unwrap()
        .with_annexb()
        .unwrap();
    let info = src.stream_info("prova");
    let offer = SenderOffer::new(&PeerConfig::new(LOCALHOST, info.video)).unwrap();
    let (peer, answer) =
        ReceiverPeer::accept(&PeerConfig::receiver(LOCALHOST), offer.sdp()).unwrap();
    let sender = offer.accept(&answer).unwrap();
    assert!(matches!(
        sender.events().recv_timeout(Duration::from_secs(10)),
        Ok(PeerEvent::Connected)
    ));

    let viewer = Pipeline::new(info.clone());
    viewer.spawn(peer, None);
    let host = Pipeline::new(info);
    let (local_tx, local_rx) = mpsc::channel();
    host.spawn_local(local_rx);
    let stop = Arc::new(AtomicBool::new(false));
    fake_output(host.clone(), stop.clone());
    fake_output(viewer.clone(), stop.clone());

    let viewers = Arc::new(Mutex::new(vec![sender]));
    let (actions, actions_rx) = mpsc::channel();
    let session = std::thread::spawn(move || {
        Session::new(&mut src, &viewers)
            .start_paused()
            .stay_open()
            .with_local(local_tx)
            .run(&actions_rx, |_| {})
            .unwrap()
    });

    // Parte in pausa: nessuno riproduce finché l'host non avvia.
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(clock(&host), None);
    assert_eq!(clock(&viewer), None);
    actions.send(Action::Resume).unwrap();
    wait_both(&host, &viewer, "avvio", |p| {
        clock(p).is_some_and(|c| c > 1_500_000)
    });
    let gap = (clock(&host).unwrap() - clock(&viewer).unwrap()).abs();
    assert!(gap < 150_000, "host e spettatore distanti {gap} µs");

    // Pausa: gli orologi si fermano.
    actions.send(Action::Pause).unwrap();
    wait_both(&host, &viewer, "pausa", |p| p.is_paused());
    let (h, v) = (clock(&host).unwrap(), clock(&viewer).unwrap());
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(clock(&host), Some(h));
    assert_eq!(clock(&viewer), Some(v));
    assert!((h - v).abs() < 150_000, "in pausa a {h} e {v}");

    // Ripresa: si riparte dal punto della pausa.
    actions.send(Action::Resume).unwrap();
    wait_both(&host, &viewer, "ripresa", |p| {
        clock(p).is_some_and(|c| c > h.max(v) + 300_000)
    });
    let after_resume = clock(&host).unwrap();
    assert!(after_resume < h + 2_000_000, "ripresa da {after_resume}");

    // Lo spettatore chiede un salto in avanti di 5 s: decide l'host, saltano tutti.
    viewer.request(Action::SeekBy {
        delta_us: 5_000_000,
    });
    wait_both(&host, &viewer, "salto avanti", |p| {
        p.playback_state().is_some_and(|s| s.epoch == 1)
            && clock(p).is_some_and(|c| c >= after_resume + 4_000_000)
    });

    // Salto all'indietro a 1 s.
    actions
        .send(Action::SeekTo {
            position_us: 1_000_000,
        })
        .unwrap();
    wait_both(&host, &viewer, "salto indietro", |p| {
        p.playback_state().is_some_and(|s| s.epoch == 2)
            && clock(p).is_some_and(|c| (1_000_000..3_000_000).contains(&c))
    });
    // E la riproduzione continua da lì.
    let c = clock(&viewer).unwrap();
    wait_both(&host, &viewer, "dopo il salto", |p| {
        clock(p).is_some_and(|x| x > c + 500_000)
    });
    let gap = (clock(&host).unwrap() - clock(&viewer).unwrap()).abs();
    assert!(
        gap < 150_000,
        "dopo i salti host e spettatore distanti {gap} µs"
    );

    stop.store(true, Ordering::Relaxed);
    drop(actions);
    let stats = session.join().unwrap();
    assert!(stats.video_frames > 0);
    for p in [&host, &viewer] {
        assert_eq!(p.stats.decode_errors.load(Ordering::Relaxed), 0);
    }
}
