//! Prova completa: host e spettatore sulla stessa macchina, collegati via WebRTC su 127.0.0.1.

use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

mod common;
use common::fixtures;

use kaast_media::broadcast::{broadcast, video_format, Viewers};
use kaast_media::{probe, split_nals, FileSource, MediaPacket, Recorder};
use kaast_net::{PeerConfig, PeerEvent, ReceivedFrame, ReceiverPeer, SenderOffer, Track};

const LOCALHOST: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

/// Collega uno spettatore all'host scambiando direttamente gli SDP (senza server di segnalazione).
fn connect(path: &Path) -> (Viewers, ReceiverPeer) {
    let codec = probe(path).unwrap().video.unwrap().codec;
    let cfg = PeerConfig::new(LOCALHOST, Some(video_format(codec)));
    let offer = SenderOffer::new(&cfg).unwrap();
    let (viewer, answer) = ReceiverPeer::accept(&cfg, offer.sdp()).unwrap();
    let sender = offer.accept(&answer).unwrap();
    let connected = sender
        .events()
        .recv_timeout(Duration::from_secs(10))
        .unwrap();
    assert!(
        matches!(connected, PeerEvent::Connected),
        "atteso Connected, ricevuto {connected:?}"
    );
    (Arc::new(Mutex::new(vec![sender])), viewer)
}

fn collect(viewer: &ReceiverPeer) -> Vec<ReceivedFrame> {
    let mut frames = Vec::new();
    // Si ferma dopo 2 s senza frame nuovi.
    while let Ok(ev) = viewer.events().recv_timeout(Duration::from_secs(2)) {
        if let PeerEvent::Frame(f) = ev {
            frames.push(f);
        }
    }
    frames
}

/// Video e audio come li prepara l'host (video in Annex B), dal primo keyframe.
fn expected(path: &Path) -> Vec<MediaPacket> {
    let mut src = FileSource::open(path, None).unwrap().with_annexb().unwrap();
    let mut all = Vec::new();
    while let Some(p) = src.next_packets().unwrap() {
        all.extend(p);
    }
    all
}

fn stream_and_receive(name: &str) -> (Vec<MediaPacket>, Vec<ReceivedFrame>) {
    let path = fixtures().join(name);
    let (viewers, viewer) = connect(&path);
    let host_path = path.clone();
    let host = std::thread::spawn(move || {
        let mut src = FileSource::open(&host_path, None)
            .unwrap()
            .with_annexb()
            .unwrap();
        // 4 volte il tempo reale: la prova dura pochi secondi.
        broadcast(&mut src, &viewers, 4.0).unwrap()
    });
    let received = collect(&viewer);
    let stats = host.join().unwrap();
    assert!(stats.video_frames > 0);
    (expected(&path), received)
}

/// Salva quello che è arrivato come farebbe `kaast-viewer` e controlla che il file
/// si rilegga e si decodifichi senza errori.
fn check_recording(name: &str, received: &[ReceivedFrame], sent_video: usize) {
    let source = probe(&fixtures().join(name)).unwrap();
    let info = FileSource::open(&fixtures().join(name), None)
        .unwrap()
        .stream_info(name);
    assert_eq!(
        info.video,
        source.video.as_ref().map(|v| video_format(v.codec))
    );
    let out = fixtures().join(format!("ricevuto_{name}.mkv"));
    let mut rec = Recorder::create(&out, info).unwrap();
    for f in received {
        rec.write(f).unwrap();
    }
    rec.finish().unwrap();

    let recorded = probe(&out).unwrap();
    assert_eq!(recorded.video_codec_name, source.video_codec_name);
    assert_eq!(recorded.video_resolution, source.video_resolution);
    assert_eq!(recorded.audio_tracks[0].codec_name, "opus");
    let mut src = FileSource::open(&out, None).unwrap();
    let mut video = 0;
    while let Some(p) = src.next_packets().unwrap() {
        video += p
            .iter()
            .filter(|p| matches!(p, MediaPacket::Video { .. }))
            .count();
    }
    assert_eq!(video, sent_video, "frame video nel file salvato");
    let decode = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-xerror", "-i"])
        .arg(&out)
        .args(["-f", "null", "-"])
        .output()
        .unwrap();
    if !(decode.status.success() && decode.stderr.is_empty()) {
        // Dettagli per capire quale pacchetto audio rifiuta il decoder.
        let audio: Vec<_> = received
            .iter()
            .filter(|f| f.track == Track::Audio)
            .collect();
        let describe = |f: &&ReceivedFrame| {
            let head: Vec<String> = f.data.iter().take(4).map(|b| format!("{b:02x}")).collect();
            format!("pts {} len {} [{}]", f.pts_us, f.data.len(), head.join(" "))
        };
        // Pacchetti non "normali": codice di frame diverso da 0 o troppo grandi.
        let unusual: Vec<_> = audio
            .iter()
            .filter(|f| f.data.is_empty() || f.data[0] & 3 != 0 || f.data.len() > 1276)
            .copied()
            .collect();
        // Pacchetti audio come li vede il demuxer: quelli con dimensioni mai ricevute.
        let listing = std::process::Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-select_streams",
                "a",
                "-show_entries",
                "packet=pts,size,flags",
                "-of",
                "csv=p=0",
            ])
            .arg(&out)
            .output()
            .unwrap();
        let listing = String::from_utf8_lossy(&listing.stdout).into_owned();
        let sizes: std::collections::HashSet<usize> = audio.iter().map(|f| f.data.len()).collect();
        let foreign: Vec<&str> = listing
            .lines()
            .filter(|l| {
                l.split(',')
                    .nth(1)
                    .and_then(|s| s.parse::<usize>().ok())
                    .is_none_or(|n| !sizes.contains(&n))
            })
            .take(6)
            .collect();
        // Lo stesso controllo su un MKV Opus creato da FFmpeg stesso.
        let reference = fixtures().join("riferimento_opus.mkv");
        let make = std::process::Command::new("ffmpeg")
            .args([
                "-v", "error", "-y", "-f", "lavfi", "-i", "sine=d=1", "-ac", "2", "-c:a", "libopus",
            ])
            .arg(&reference)
            .status()
            .unwrap();
        let ref_decode = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-xerror", "-i"])
            .arg(&reference)
            .args(["-f", "null", "-"])
            .output()
            .unwrap();
        eprintln!(
            "nostro: uscita {:?}; riferimento (creato: {make}): uscita {:?}, stderr {:?}",
            decode.status.code(),
            ref_decode.status.code(),
            String::from_utf8_lossy(&ref_decode.stderr)
        );
        eprintln!(
            "ffprobe: {} pacchetti audio nel file, {} ricevuti; estranei: {foreign:?}",
            listing.lines().count(),
            audio.len()
        );
        let mut by_size = audio.clone();
        by_size.sort_by_key(|f| std::cmp::Reverse(f.data.len()));
        panic!(
            "il file salvato non si decodifica: {}\nprimi: {:?}\nultimi: {:?}\npiù grandi: {:?}\ninsoliti ({}): {:?}",
            String::from_utf8_lossy(&decode.stderr),
            audio.iter().take(3).map(describe).collect::<Vec<_>>(),
            audio.iter().rev().take(3).map(describe).collect::<Vec<_>>(),
            by_size.iter().take(4).map(describe).collect::<Vec<_>>(),
            unusual.len(),
            unusual.iter().take(6).map(describe).collect::<Vec<_>>(),
        );
    }
}

fn check(name: &str) {
    let (sent, received) = stream_and_receive(name);

    let sent_video: Vec<_> = sent
        .iter()
        .filter_map(|p| match p {
            MediaPacket::Video { pts_us, data, .. } => Some((*pts_us, data)),
            _ => None,
        })
        .collect();
    let recv_video: Vec<_> = received
        .iter()
        .filter(|f| f.track == Track::Video)
        .collect();
    assert_eq!(recv_video.len(), sent_video.len(), "frame video ricevuti");
    assert!(
        recv_video[0].keyframe,
        "il primo frame ricevuto è un keyframe"
    );
    for (i, (r, (pts, data))) in recv_video.iter().zip(&sent_video).enumerate() {
        assert!(r.contiguous, "frame {i}: pacchetti persi");
        // RTP video ha una risoluzione di 1/90000 s: fino a 11 µs di arrotondamento.
        assert!(
            (r.pts_us - pts).abs() <= 12,
            "frame {i}: pts {} invece di {pts}",
            r.pts_us
        );
        assert_eq!(
            split_nals(&r.data),
            split_nals(data),
            "frame {i}: contenuto diverso"
        );
    }

    let sent_audio: Vec<_> = sent
        .iter()
        .filter(|p| matches!(p, MediaPacket::Audio { .. }))
        .collect();
    let recv_audio: Vec<_> = received
        .iter()
        .filter(|f| f.track == Track::Audio)
        .collect();
    // L'audio inviato prima della connessione non arriva: al massimo qualche pacchetto in meno.
    assert!(
        recv_audio.len() + 5 >= sent_audio.len(),
        "{} pacchetti audio su {}",
        recv_audio.len(),
        sent_audio.len()
    );
    for r in &recv_audio {
        let s = sent_audio
            .iter()
            .find(|s| (s.pts_us() - r.pts_us).abs() <= 21)
            .expect("pacchetto audio con lo stesso pts");
        let MediaPacket::Audio { data, .. } = s else {
            unreachable!()
        };
        assert_eq!(&r.data[..], &data[..]);
    }

    check_recording(name, &received, sent_video.len());
}

#[test]
fn hevc_10bit_arrives_identical_over_webrtc() {
    check("hevc10_ac3.mkv");
}

#[test]
fn h264_arrives_identical_over_webrtc() {
    check("late_audio.mp4");
}
