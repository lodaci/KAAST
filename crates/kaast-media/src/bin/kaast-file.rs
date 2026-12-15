//! Strumento della Fase 0 per provare la modalità file su un video locale.
//!
//! ```text
//! kaast-file probe <file> [--viewers N] [--upload-mbit X] [--sfu]
//! kaast-file run   <file> [--out verifica.mkv] [--realtime] [--audio-track I]
//! ```

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use ffmpeg_next as ff;
use kaast_codec::file_plan::{plan_video, DecoderCaps, Topology, TranscodeReason, VideoPlan};
use kaast_codec::Profile;
use kaast_core::{ChromaFormat, Resolution, VideoCodec};
use kaast_media::{probe, FileSource, MediaPacket, Pacer};

const USAGE: &str = "uso:
  kaast-file probe <file> [--viewers N] [--upload-mbit X] [--sfu]
  kaast-file run   <file> [--out verifica.mkv] [--realtime] [--audio-track I]";

struct Args {
    command: String,
    file: PathBuf,
    viewers: usize,
    upload_mbit: u64,
    sfu: bool,
    out: Option<PathBuf>,
    realtime: bool,
    audio_track: Option<usize>,
}

fn parse_args() -> Result<Args, String> {
    let mut it = std::env::args().skip(1);
    let command = it.next().ok_or(USAGE)?;
    let file = it.next().ok_or(USAGE)?.into();
    let mut args = Args {
        command,
        file,
        viewers: 5,
        upload_mbit: 100,
        sfu: false,
        out: None,
        realtime: false,
        audio_track: None,
    };
    while let Some(flag) = it.next() {
        let mut value = || {
            it.next()
                .ok_or_else(|| format!("manca il valore di {flag}"))
        };
        match flag.as_str() {
            "--viewers" => args.viewers = value()?.parse().map_err(|_| "--viewers non valido")?,
            "--upload-mbit" => {
                args.upload_mbit = value()?.parse().map_err(|_| "--upload-mbit non valido")?
            }
            "--audio-track" => {
                args.audio_track = Some(value()?.parse().map_err(|_| "--audio-track non valido")?)
            }
            "--out" => args.out = Some(value()?.into()),
            "--sfu" => args.sfu = true,
            "--realtime" => args.realtime = true,
            other => return Err(format!("opzione sconosciuta: {other}\n{USAGE}")),
        }
    }
    Ok(args)
}

/// Spettatore con una GPU recente: AV1, HEVC e H.264 4:2:0 fino a 10 bit e 8K.
fn typical_viewer() -> DecoderCaps {
    let p = |codec| Profile {
        codec,
        chroma: ChromaFormat::Yuv420,
        max_bit_depth: 10,
        max_resolution: Resolution::UHD_8K,
    };
    DecoderCaps {
        profiles: vec![p(VideoCodec::Av1), p(VideoCodec::Hevc), p(VideoCodec::H264)],
    }
}

fn cmd_probe(args: &Args) -> Result<(), Box<dyn std::error::Error>> {
    let info = probe(&args.file)?;
    println!("File:        {}", args.file.display());
    println!("Contenitore: {}", info.container);
    if let Some(d) = info.duration {
        println!("Durata:      {:.1} s", d.as_secs_f64());
    }
    println!(
        "Video:       {} {}x{} {:.3} fps, {}",
        info.video_codec_name,
        info.video_resolution.width,
        info.video_resolution.height,
        info.frame_rate,
        info.pixel_format
    );
    for a in &info.audio_tracks {
        println!(
            "Audio #{}:    {} {} canali {} Hz{}",
            a.index,
            a.codec_name,
            a.channels,
            a.sample_rate,
            a.language
                .as_deref()
                .map(|l| format!(" ({l})"))
                .unwrap_or_default()
        );
    }
    let Some(track) = info.video else {
        println!(
            "\nPiano: il codec {} va ricodificato (ICARO invia diretti solo H.264, HEVC e AV1).",
            info.video_codec_name
        );
        return Ok(());
    };
    println!(
        "Picco video: {:.1} Mbit/s (finestre di 1 s)",
        f64::from(track.peak_bitrate_kbps) / 1000.0
    );

    let topology = if args.sfu {
        Topology::Sfu
    } else {
        Topology::PeerToPeer
    };
    let viewers = vec![typical_viewer(); args.viewers];
    let plan = plan_video(&track, &viewers, topology, args.upload_mbit * 1000);
    println!(
        "\nPiano per {} spettatori ({}), upload {} Mbit/s:",
        args.viewers,
        if args.sfu { "SFU" } else { "P2P" },
        args.upload_mbit
    );
    match plan {
        VideoPlan::Passthrough => {
            println!("  video inviato senza ricodifica; audio convertito in Opus")
        }
        VideoPlan::Transcode(TranscodeReason::NotEnoughUpload {
            needed_kbps,
            available_kbps,
        }) => println!(
            "  ricodifica: servono {:.0} Mbit/s, disponibili {:.0}",
            needed_kbps as f64 / 1000.0,
            available_kbps as f64 / 1000.0
        ),
        VideoPlan::Transcode(TranscodeReason::UnsupportedByViewers(v)) => {
            println!("  ricodifica: gli spettatori {v:?} non decodificano questo video")
        }
    }
    Ok(())
}

fn cmd_run(args: &Args) -> Result<(), Box<dyn std::error::Error>> {
    let mut source = FileSource::open(&args.file, args.audio_track)?;

    let mut output = match &args.out {
        Some(path) => Some(Output::create(path, &source)?),
        None => None,
    };

    let started = Instant::now();
    let pacer = Pacer::new(started, 0, Duration::from_millis(200));
    let (mut video_packets, mut video_bytes, mut keyframes, mut audio_packets) =
        (0u64, 0u64, 0u64, 0u64);
    let (mut first_video, mut first_audio, mut last_pts) = (None, None, 0i64);

    while let Some(packets) = source.next_packets()? {
        for packet in packets {
            if args.realtime {
                if let Some(wait) = pacer.wait_for(packet.pts_us(), Instant::now()) {
                    std::thread::sleep(wait);
                }
            }
            last_pts = last_pts.max(packet.pts_us());
            match &packet {
                MediaPacket::Video {
                    pts_us,
                    keyframe,
                    data,
                    ..
                } => {
                    video_packets += 1;
                    video_bytes += data.len() as u64;
                    keyframes += u64::from(*keyframe);
                    first_video.get_or_insert(*pts_us);
                }
                MediaPacket::Audio { pts_us, .. } => {
                    audio_packets += 1;
                    first_audio.get_or_insert(*pts_us);
                }
            }
            if let Some(out) = output.as_mut() {
                out.write(&packet)?;
            }
        }
    }
    if let Some(out) = output.as_mut() {
        out.finish()?;
    }

    let elapsed = started.elapsed().as_secs_f64();
    let media_secs = last_pts as f64 / 1e6;
    println!("Video: {video_packets} pacchetti ({keyframes} keyframe), {:.1} MB, media {:.1} Mbit/s, inviati senza ricodifica",
        video_bytes as f64 / 1e6,
        if media_secs > 0.0 { video_bytes as f64 * 8.0 / media_secs / 1e6 } else { 0.0 });
    println!("Audio: {audio_packets} pacchetti Opus");
    if let (Some(v), Some(a)) = (first_video, first_audio) {
        println!(
            "Inizio: video a {:.1} ms, audio a {:.1} ms",
            v as f64 / 1000.0,
            a as f64 / 1000.0
        );
    }
    if let Some(s) = source.audio_stats() {
        println!(
            "Sincronia audio: scarto massimo {:.1} ms, {} buchi riempiti ({:.1} ms di silenzio), {:.1} ms sovrapposti scartati",
            s.max_drift_us as f64 / 1000.0,
            s.gaps_filled,
            s.silence_inserted_us as f64 / 1000.0,
            s.overlap_dropped_us as f64 / 1000.0
        );
    }
    println!(
        "Tempo: {elapsed:.2} s per {media_secs:.1} s di contenuto ({:.0}x tempo reale)",
        if elapsed > 0.0 {
            media_secs / elapsed
        } else {
            0.0
        }
    );
    if let Some(path) = &args.out {
        println!("File di verifica scritto in {}", path.display());
    }
    Ok(())
}

/// Scrive video (copiato) e audio (Opus) in un MKV per controllare a orecchio e a occhio.
struct Output {
    octx: ff::format::context::Output,
    video_index: usize,
    audio_index: Option<usize>,
}

impl Output {
    fn create(path: &std::path::Path, source: &FileSource) -> Result<Self, ff::Error> {
        let mut octx = ff::format::output_as(path, "matroska")?;
        let mut vst = octx.add_stream(ff::encoder::find(ff::codec::Id::None))?;
        vst.set_parameters(source.video_parameters());
        // SAFETY: azzeriamo il tag del codec, come fa `ffmpeg -c copy`, sul contesto appena creato.
        unsafe { (*vst.parameters().as_mut_ptr()).codec_tag = 0 };
        let video_index = vst.index();
        let audio_index = match source.audio_encoder() {
            Some(enc) => {
                let mut ast = octx.add_stream(enc.codec())?;
                ast.set_parameters(enc);
                ast.set_time_base((1, 48_000));
                Some(ast.index())
            }
            None => None,
        };
        octx.write_header()?;
        Ok(Self {
            octx,
            video_index,
            audio_index,
        })
    }

    fn write(&mut self, packet: &MediaPacket) -> Result<(), ff::Error> {
        let (index, pts, dts, key, data) = match packet {
            MediaPacket::Video {
                pts_us,
                dts_us,
                keyframe,
                data,
            } => (self.video_index, *pts_us, *dts_us, *keyframe, data),
            MediaPacket::Audio { pts_us, data } => match self.audio_index {
                Some(i) => (i, *pts_us, Some(*pts_us), true, data),
                None => return Ok(()),
            },
        };
        let tb = self
            .octx
            .stream(index)
            .expect("stream di uscita")
            .time_base();
        let mut p = ff::Packet::copy(data);
        p.set_pts(Some(pts));
        p.set_dts(dts);
        p.rescale_ts((1, 1_000_000), tb);
        p.set_stream(index);
        if key {
            p.set_flags(ff::packet::Flags::KEY);
        }
        p.write_interleaved(&mut self.octx)
    }

    fn finish(&mut self) -> Result<(), ff::Error> {
        self.octx.write_trailer()
    }
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    let result = match args.command.as_str() {
        "probe" => cmd_probe(&args),
        "run" => cmd_run(&args),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("errore: {e}");
            ExitCode::FAILURE
        }
    }
}
