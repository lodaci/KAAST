//! Strumento della Fase 0: trasmette un file locale agli spettatori di una stanza.
//!
//! ```text
//! kaast-host <file> [--server ws://IP:8787/ws] [--audio-track I] [--wait N] [--lan] [--relay] [--bind IP]
//! ```
//!
//! Apre una stanza sul server di segnalazione e stampa il codice da dare agli amici.
//! La riproduzione parte quando premi Invio (oppure, con `--wait N`, quando N
//! spettatori sono collegati).

use std::io::BufRead;
use std::net::IpAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kaast_media::broadcast::broadcast;
use kaast_media::FileSource;
use kaast_net::{local_ip, HostRoom, PeerConfig, RoomEvent, Viewers};

const USAGE: &str =
    "uso: kaast-host <file> [--server ws://IP:8787/ws] [--audio-track I] [--wait N] [--lan] [--relay] [--bind IP]";
const DEFAULT_SERVER: &str = "ws://127.0.0.1:8787/ws";

struct Args {
    file: PathBuf,
    server: String,
    audio_track: Option<usize>,
    wait: Option<usize>,
    bind: IpAddr,
    lan: bool,
    relay: bool,
}

fn parse_args() -> Result<Args, String> {
    let mut it = std::env::args().skip(1);
    let file = it.next().ok_or(USAGE)?.into();
    let mut args = Args {
        file,
        server: std::env::var("KAAST_SERVER").unwrap_or_else(|_| DEFAULT_SERVER.into()),
        audio_track: None,
        wait: None,
        bind: local_ip(),
        lan: false,
        relay: false,
    };
    while let Some(flag) = it.next() {
        let mut value = || {
            it.next()
                .ok_or_else(|| format!("manca il valore di {flag}"))
        };
        match flag.as_str() {
            "--server" => args.server = value()?,
            "--audio-track" => {
                args.audio_track = Some(value()?.parse().map_err(|_| "--audio-track non valido")?)
            }
            "--wait" => args.wait = Some(value()?.parse().map_err(|_| "--wait non valido")?),
            "--lan" => args.lan = true,
            "--relay" => args.relay = true,
            "--bind" => args.bind = value()?.parse().map_err(|_| "--bind non valido")?,
            other => return Err(format!("opzione sconosciuta: {other}\n{USAGE}")),
        }
    }
    Ok(args)
}

fn run(args: Args) -> Result<(), Box<dyn std::error::Error>> {
    let mut source = FileSource::open(&args.file, args.audio_track)?.with_annexb()?;
    let title = args
        .file
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let info = source.stream_info(&title);
    let Some(format) = info.video else {
        return Err(
            "questo video va ricodificato: per ora KAAST invia solo H.264, HEVC e AV1".into(),
        );
    };

    let mut cfg = PeerConfig::new(args.bind, Some(format));
    if !args.lan {
        cfg = cfg.with_internet();
        // Tutto attraverso il relay TURN: per provarlo, o per non mostrare il proprio indirizzo.
        cfg.relay_only = args.relay;
    }
    let room = HostRoom::open(&args.server, cfg, info.clone())?;
    println!(
        "Stanza aperta per «{title}» ({format:?} {}x{}).",
        info.width, info.height
    );
    println!("Codice per gli spettatori: {}", room.code());
    println!("Traffico WebRTC da {}", args.bind);

    let viewers: Viewers = Arc::new(Mutex::new(Vec::new()));
    {
        let viewers = viewers.clone();
        std::thread::spawn(move || {
            let result = room.serve(&viewers, |e| match e {
                RoomEvent::ViewerJoined(id) => {
                    println!("  spettatore {id} entrato, collegamento in corso")
                }
                RoomEvent::ViewerConnecting(id) => println!("  spettatore {id} ha risposto"),
                RoomEvent::ViewerLeft(id) => println!("  spettatore {id} uscito"),
            });
            if let Err(e) = result {
                eprintln!("server di segnalazione: {e}");
            }
        });
    }

    match args.wait {
        Some(n) => {
            println!("In attesa di {n} spettatori...");
            while viewers.lock().expect("lista spettatori").len() < n {
                std::thread::sleep(Duration::from_millis(100));
            }
            // Lascia il tempo a ICE e DTLS di completarsi.
            std::thread::sleep(Duration::from_secs(1));
        }
        None => {
            println!("Premi Invio per avviare la riproduzione.");
            std::io::stdin().lock().lines().next();
        }
    }

    println!("Riproduzione avviata.");
    let started = Instant::now();
    let stats = broadcast(&mut source, &viewers, 1.0)?;
    let secs = started.elapsed().as_secs_f64();
    println!(
        "Fine: {} frame video e {} pacchetti audio in {secs:.1} s, {:.1} Mbit/s per spettatore",
        stats.video_frames,
        stats.audio_frames,
        stats.bytes as f64 * 8.0 / secs.max(0.001) / 1e6
    );
    // Lascia partire gli ultimi pacchetti prima di chiudere le connessioni.
    std::thread::sleep(Duration::from_secs(1));
    Ok(())
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    match run(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("errore: {e}");
            ExitCode::FAILURE
        }
    }
}
