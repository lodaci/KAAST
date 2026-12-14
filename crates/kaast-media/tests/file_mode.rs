//! Prove della modalità file su video generati con la CLI di FFmpeg.

use std::path::Path;

mod common;
use common::fixtures;

use ffmpeg_next as ff;
use kaast_core::{ChromaFormat, Resolution, VideoCodec};
use kaast_media::{probe, FileSource, MediaPacket};

fn run_all(path: &Path) -> (FileSource, Vec<MediaPacket>) {
    let mut src = FileSource::open(path, None).unwrap();
    let mut all = Vec::new();
    while let Some(p) = src.next_packets().unwrap() {
        all.extend(p);
    }
    (src, all)
}

fn audio_start_us(path: &Path) -> i64 {
    let ictx = ff::format::input(path).unwrap();
    let s = ictx.streams().best(ff::media::Type::Audio).unwrap();
    let tb = s.time_base();
    s.start_time() * 1_000_000 * i64::from(tb.numerator()) / i64::from(tb.denominator())
}

#[test]
fn probe_reads_hevc_10bit() {
    let info = probe(&fixtures().join("hevc10_ac3.mkv")).unwrap();
    let v = info.video.unwrap();
    assert_eq!(v.codec, VideoCodec::Hevc);
    assert_eq!(v.chroma, ChromaFormat::Yuv420);
    assert_eq!(v.bit_depth, 10);
    assert_eq!(v.resolution, Resolution::new(1280, 720));
    assert!(
        v.peak_bitrate_kbps > 1_000,
        "picco {} kbit/s",
        v.peak_bitrate_kbps
    );
    assert_eq!(info.audio_tracks[0].codec_name, "ac3");
    assert_eq!(info.audio_tracks[0].channels, 6);
}

#[test]
fn video_is_passed_through_bit_exact() {
    let path = fixtures().join("hevc10_ac3.mkv");
    let (_, packets) = run_all(&path);
    let ours: Vec<u8> = packets
        .iter()
        .filter_map(|p| match p {
            MediaPacket::Video { data, .. } => Some(data.as_slice()),
            _ => None,
        })
        .flatten()
        .copied()
        .collect();

    let mut ictx = ff::format::input(&path).unwrap();
    let vi = ictx.streams().best(ff::media::Type::Video).unwrap().index();
    let original: Vec<u8> = ictx
        .packets()
        .filter(|(s, _)| s.index() == vi)
        .flat_map(|(_, p)| p.data().unwrap_or_default().to_vec())
        .collect();
    assert_eq!(ours.len(), original.len());
    assert!(
        ours == original,
        "il video deve arrivare identico all'originale"
    );
}

#[test]
fn ac3_51_becomes_opus_in_sync() {
    // Stampa i primi blocchi audio: visibili solo se il test fallisce.
    std::env::set_var("KAAST_DEBUG_AUDIO", "1");
    let (src, packets) = run_all(&fixtures().join("hevc10_ac3.mkv"));
    let stats = src.audio_stats().unwrap();
    assert!(
        stats.max_drift_us <= 5_000,
        "scarto {} µs",
        stats.max_drift_us
    );
    assert_eq!(stats.gaps_filled, 0);
    // 10 s di audio in frame Opus da 20 ms: circa 500 pacchetti.
    let audio = packets
        .iter()
        .filter(|p| matches!(p, MediaPacket::Audio { .. }))
        .count();
    assert!((495..=510).contains(&audio), "{audio} pacchetti Opus");
    let last = packets
        .iter()
        .filter(|p| matches!(p, MediaPacket::Audio { .. }))
        .map(|p| p.pts_us())
        .max()
        .unwrap();
    assert!(
        (9_900_000..=10_100_000).contains(&last),
        "ultimo pacchetto a {last} µs"
    );
}

#[test]
fn late_audio_keeps_its_offset() {
    let path = fixtures().join("late_audio.mp4");
    let expected = audio_start_us(&path);
    let (_, packets) = run_all(&path);
    let first_audio = packets
        .iter()
        .find(|p| matches!(p, MediaPacket::Audio { .. }))
        .unwrap()
        .pts_us();
    // Opus anticipa il primo pacchetto del suo ritardo di codifica (6,5 ms), poi scartato dal decoder.
    let diff = (first_audio - expected).abs();
    assert!(
        diff <= 10_000,
        "audio a {first_audio} µs, atteso circa {expected} µs"
    );
    assert!(expected > 400_000);
}

/// Il buco più lungo tra la fine di un pacchetto audio e l'inizio del successivo, in µs.
fn largest_audio_gap_us(path: &Path) -> i64 {
    let mut ictx = ff::format::input(path).unwrap();
    let ai = ictx.streams().best(ff::media::Type::Audio).unwrap().index();
    let tb = ictx.stream(ai).unwrap().time_base();
    let us = |t: i64| t * 1_000_000 * i64::from(tb.numerator()) / i64::from(tb.denominator());
    let mut prev_end: Option<i64> = None;
    let mut largest = 0;
    for (s, p) in ictx.packets() {
        if s.index() != ai {
            continue;
        }
        let start = us(p.pts().unwrap());
        if let Some(end) = prev_end {
            largest = largest.max(start - end);
        }
        prev_end = Some(start + us(p.duration()));
    }
    largest
}

#[test]
fn audio_gap_is_filled_with_silence() {
    let path = fixtures().join("audio_gap.mkv");
    let gap = largest_audio_gap_us(&path);
    // Il buco reale dipende dalla dimensione dei pacchetti FLAC: circa 1 s.
    assert!(
        (900_000..=1_200_000).contains(&gap),
        "buco nel file di {gap} µs"
    );
    let (src, _) = run_all(&path);
    let stats = src.audio_stats().unwrap();
    assert_eq!(stats.gaps_filled, 1);
    let diff = (stats.silence_inserted_us - gap).abs();
    assert!(
        diff <= 5_000,
        "{} µs di silenzio per un buco di {gap} µs",
        stats.silence_inserted_us
    );
}

#[test]
fn seek_restarts_from_a_keyframe() {
    let mut src = FileSource::open(&fixtures().join("hevc10_ac3.mkv"), None).unwrap();
    src.seek(5_000_000).unwrap();
    let first_video = loop {
        let packets = src
            .next_packets()
            .unwrap()
            .expect("pacchetti dopo il salto");
        if let Some(v) = packets
            .into_iter()
            .find(|p| matches!(p, MediaPacket::Video { .. }))
        {
            break v;
        }
    };
    let MediaPacket::Video {
        pts_us, keyframe, ..
    } = first_video
    else {
        unreachable!()
    };
    assert!(keyframe, "dopo un salto si riparte da un keyframe");
    assert!(
        (3_000_000..=5_000_000).contains(&pts_us),
        "ripartito da {pts_us} µs"
    );
}
