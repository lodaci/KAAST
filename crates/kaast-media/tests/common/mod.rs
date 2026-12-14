//! Video di prova generati con la CLI di FFmpeg, condivisi dai test.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use ffmpeg_next as ff;

pub fn fixtures() -> &'static PathBuf {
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

pub fn ffmpeg(out: &Path, args: &[&str]) {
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

pub fn remux_without_audio_between(input: &Path, output: &Path, from_s: f64, to_s: f64) {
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
