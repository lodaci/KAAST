//! Prove della modalità file su video generati con la CLI di FFmpeg.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use ffmpeg_next as ff;
use kaast_core::{ChromaFormat, Resolution, VideoCodec};
use kaast_media::{probe, FileSource, MediaPacket};

fn fixtures() -> &'static PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("kaast-media-fixtures");
        std::fs::create_dir_all(&dir).unwrap();
        // HEVC 10 bit + AC-3 5.1 a 44,1 kHz, keyframe ogni 2 s: il caso tipico di un file locale.
        ffmpeg(
            &dir.join("hevc10_ac3.mkv"),
            &[
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=1280x720:rate=24",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=44100",
                "-t",
                "10",
                "-map",
                "0:v",
                "-map",
                "1:a",
                "-c:v",
                "libx265",
                "-pix_fmt",
                "yuv420p10le",
                "-x265-params",
                "log-level=error:keyint=48:min-keyint=48",
                "-b:v",
                "4M",
                "-c:a",
                "ac3",
                "-ac",
                "6",
            ],
        );
        // Audio che parte mezzo secondo dopo il video.
        ffmpeg(
            &dir.join("late_audio.mp4"),
            &[
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=640x360:rate=30",
                "-itsoffset",
                "0.5",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=1000:sample_rate=48000",
                "-t",
                "5",
                "-map",
                "0:v",
                "-map",
                "1:a",
                "-c:v",
                "libx264",
                "-c:a",
                "aac",
            ],
        );
        // Un secondo di audio mancante (da 2 a 3 s), con i timestamp originali.
        // Il buco si crea togliendo pacchetti in remux: non dipende da come la CLI
        // di ffmpeg ritempora l'audio filtrato.
        ffmpeg(
            &dir.join("continuous.mkv"),
            &[
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x240:rate=25",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=660:sample_rate=48000",
                "-t",
                "5",
                "-map",
                "0:v",
                "-map",
                "1:a",
                "-c:v",
                "libx264",
                "-c:a",
                "flac",
            ],
        );
        remux_without_audio_between(
            &dir.join("continuous.mkv"),
            &dir.join("audio_gap.mkv"),
            2.0,
            3.0,
        );
        dir
    })
}

fn ffmpeg(out: &Path, args: &[&str]) {
    if out.exists() {
        return;
    }
    let status = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(args)
        .arg(out)
        .status()
        .expect("serve la CLI di ffmpeg (con libx264 e libx265) per generare i video di prova");
    assert!(
        status.success(),
        "ffmpeg non è riuscito a creare {}",
        out.display()
    );
}

fn remux_without_audio_between(input: &Path, output: &Path, from_s: f64, to_s: f64) {
    if output.exists() {
        return;
    }
    kaast_media::init().unwrap();
    let mut ictx = ff::format::input(input).unwrap();
    let mut octx = ff::format::output(output).unwrap();
    let mut kinds = Vec::new();
    for ist in ictx.streams() {
        let mut ost = octx
            .add_stream(ff::encoder::find(ff::codec::Id::None))
            .unwrap();
        ost.set_parameters(ist.parameters());
        // SAFETY: tag del codec azzerato sul contesto di uscita appena creato, come `-c copy`.
        unsafe { (*ost.parameters().as_mut_ptr()).codec_tag = 0 };
        kinds.push((ist.parameters().medium(), ist.time_base()));
    }
    octx.write_header().unwrap();
    for (stream, mut packet) in ictx.packets() {
        let (medium, itb) = kinds[stream.index()];
        if medium == ff::media::Type::Audio {
            let t = packet.pts().unwrap_or(0) as f64 * f64::from(itb);
            if (from_s..to_s).contains(&t) {
                continue;
            }
        }
        let otb = octx.stream(stream.index()).unwrap().time_base();
        packet.rescale_ts(itb, otb);
        packet.set_position(-1);
        packet.write_interleaved(&mut octx).unwrap();
    }
    octx.write_trailer().unwrap();
}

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
