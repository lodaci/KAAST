//! Riproduzione completa senza finestra né scheda audio: l'host invia via WebRTC su
//! 127.0.0.1, il test fa da scheda audio (preleva 20 ms ogni 20 ms) e da finestra
//! (chiede l'immagine da mostrare ogni 4 ms). Controlla che le immagini escano in
//! ordine, quasi tutte, e in tempo rispetto all'audio.

use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kaast_media::broadcast::broadcast;
use kaast_media::play::AUDIO_CHANNELS;
use kaast_media::FileSource;
use kaast_net::{PeerConfig, PeerEvent, ReceiverPeer, SenderOffer};
use kaast_player::Pipeline;

const LOCALHOST: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

/// 4 s di H.264 con B-frame a 30 fps e audio AAC, generati con la CLI di FFmpeg.
fn fixture() -> PathBuf {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("kaast-player-h264.mp4");
    if !path.exists() {
        let ok = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=640x360:rate=30",
            ])
            .args([
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=1000:sample_rate=48000",
                "-t",
                "4",
            ])
            .args(["-c:v", "libx264", "-bf", "2", "-g", "30", "-c:a", "aac"])
            .arg(&path)
            .status()
            .unwrap()
            .success();
        assert!(ok, "ffmpeg non è riuscito a creare il video di prova");
    }
    path
}

#[test]
fn video_follows_the_audio_clock() {
    let path = fixture();
    let mut src = FileSource::open(&path, None)
        .unwrap()
        .with_annexb()
        .unwrap();
    let info = src.stream_info("prova");
    let cfg = PeerConfig::new(LOCALHOST, info.video);

    let offer = SenderOffer::new(&cfg).unwrap();
    let (viewer, answer) =
        ReceiverPeer::accept(&PeerConfig::receiver(LOCALHOST), offer.sdp()).unwrap();
    let sender = offer.accept(&answer).unwrap();
    assert!(matches!(
        sender.events().recv_timeout(Duration::from_secs(10)),
        Ok(PeerEvent::Connected)
    ));
    let total_frames = {
        let mut n = 0;
        let mut s = FileSource::open(&path, None).unwrap();
        while let Some(p) = s.next_packets().unwrap() {
            n += p
                .iter()
                .filter(|p| matches!(p, kaast_media::MediaPacket::Video { .. }))
                .count();
        }
        n
    };

    let pipeline = Pipeline::new(info);
    pipeline.spawn(viewer, None);
    let viewers = Arc::new(Mutex::new(vec![sender]));
    let host = std::thread::spawn(move || broadcast(&mut src, &viewers, 1.0).unwrap());

    // Scheda audio finta: 20 ms ogni 20 ms, dal momento in cui la riproduzione parte.
    let audio_pipeline = pipeline.clone();
    let audio = std::thread::spawn(move || {
        let mut block = vec![0.0f32; 960 * AUDIO_CHANNELS];
        let mut next = Instant::now();
        let mut idle = 0;
        while idle < 50 {
            next += Duration::from_millis(20);
            std::thread::sleep(next.saturating_duration_since(Instant::now()));
            if !audio_pipeline.started.load(Ordering::Relaxed) {
                continue;
            }
            match audio_pipeline.audio.lock().unwrap().pull(&mut block) {
                Some(pts) => {
                    idle = 0;
                    audio_pipeline
                        .clock
                        .sync_to_audio(pts - 20_000, Instant::now());
                }
                None => idle += 1,
            }
        }
    });

    // Finestra finta: annota quando ogni immagine viene mostrata e quanto è in ritardo.
    let mut shown: Vec<(i64, i64)> = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(20);
    while !audio.is_finished() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(4));
        if let Some(clock) = pipeline.clock.now_us(Instant::now()) {
            if let Some(f) = pipeline.video.lock().unwrap().take_due(clock) {
                shown.push((f.pts_us, clock - f.pts_us));
            }
        }
    }
    host.join().unwrap();
    audio.join().unwrap();

    let pts: Vec<i64> = shown.iter().map(|s| s.0).collect();
    assert!(
        pts.windows(2).all(|w| w[0] < w[1]),
        "immagini in ordine di presentazione"
    );
    assert!(
        shown.len() * 100 >= total_frames * 95,
        "mostrate {} immagini su {total_frames}",
        shown.len()
    );
    // Mostrate entro un intervallo di aggiornamento della finestra più un frame.
    let late: Vec<_> = shown.iter().filter(|s| s.1 > 45_000).collect();
    assert!(
        late.len() * 100 <= shown.len() * 2,
        "immagini in ritardo: {late:?}"
    );
    let s = &pipeline.stats;
    assert_eq!(s.gaps.load(Ordering::Relaxed), 0);
    assert_eq!(s.decode_errors.load(Ordering::Relaxed), 0);
    eprintln!(
        "mostrate {}/{total_frames}, saltate {}, ritardo massimo {:.1} ms, decodifica {:?}",
        shown.len(),
        pipeline.video.lock().unwrap().dropped,
        shown.iter().map(|s| s.1).max().unwrap_or(0) as f64 / 1000.0,
        pipeline.backend()
    );
}
