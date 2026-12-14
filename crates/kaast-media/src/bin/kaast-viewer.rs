//! Strumento della Fase 0: entra in una stanza e riceve il film dell'host.
//!
//! ```text
//! kaast-viewer <codice> [--server ws://IP:8787/ws] [--out ricevuto.mkv] [--bind IP]
//! ```
//!
//! Non riproduce ancora: salva quello che arriva in un MKV da aprire con mpv o VLC e
//! stampa le statistiche di ricezione.

use std::net::IpAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use kaast_core::SessionCode;
use kaast_media::Recorder;
use kaast_net::{join_room, local_ip, PeerEvent, Track};

const USAGE: &str =
    "uso: kaast-viewer <codice> [--server ws://IP:8787/ws] [--out ricevuto.mkv] [--bind IP]";
const DEFAULT_SERVER: &str = "ws://127.0.0.1:8787/ws";
/// Dopo questo silenzio la trasmissione è considerata finita.
const IDLE_TIMEOUT: Duration = Duration::from_secs(5);

struct Args {
    code: SessionCode,
    server: String,
    out: PathBuf,
    bind: IpAddr,
}

fn parse_args() -> Result<Args, String> {
    let mut it = std::env::args().skip(1);
    let code = it
        .next()
        .ok_or(USAGE)?
        .parse()
        .map_err(|e| format!("codice non valido: {e}"))?;
    let mut args = Args {
        code,
        server: std::env::var("KAAST_SERVER").unwrap_or_else(|_| DEFAULT_SERVER.into()),
        out: "ricevuto.mkv".into(),
        bind: local_ip(),
    };
    while let Some(flag) = it.next() {
        let mut value = || {
            it.next()
                .ok_or_else(|| format!("manca il valore di {flag}"))
        };
        match flag.as_str() {
            "--server" => args.server = value()?,
            "--out" => args.out = value()?.into(),
            "--bind" => args.bind = value()?.parse().map_err(|_| "--bind non valido")?,
            other => return Err(format!("opzione sconosciuta: {other}\n{USAGE}")),
        }
    }
    Ok(args)
}

#[derive(Default)]
struct Stats {
    video: u64,
    keyframes: u64,
    audio: u64,
    bytes: u64,
    /// Frame arrivati con pacchetti mancanti prima di loro.
    gaps: u64,
}

fn run(args: Args) -> Result<(), Box<dyn std::error::Error>> {
    let joined = join_room(&args.server, &args.code, args.bind)?;
    let info = joined.info.clone();
    println!(
        "Entrato nella stanza {}: «{}» ({:?} {}x{}).",
        args.code, info.title, info.video, info.width, info.height
    );
    let mut recorder = Recorder::create(&args.out, info)?;
    let mut stats = Stats::default();
    let mut first_frame: Option<Instant> = None;
    let mut last_report = Instant::now();

    loop {
        match joined.peer.events().recv_timeout(IDLE_TIMEOUT) {
            Ok(PeerEvent::Connected) => println!("Collegato direttamente all'host."),
            Ok(PeerEvent::Frame(f)) => {
                first_frame.get_or_insert_with(Instant::now);
                match f.track {
                    Track::Video => {
                        stats.video += 1;
                        stats.keyframes += u64::from(f.keyframe);
                    }
                    Track::Audio => stats.audio += 1,
                }
                stats.bytes += f.data.len() as u64;
                if !f.contiguous {
                    stats.gaps += 1;
                    joined.peer.request_keyframe();
                }
                recorder.write(&f)?;
                if last_report.elapsed() >= Duration::from_secs(5) {
                    last_report = Instant::now();
                    let secs = first_frame.map_or(0.0, |t| t.elapsed().as_secs_f64());
                    println!(
                        "  {:.0} s: {} frame video, {} audio, {:.1} Mbit/s, {} buchi",
                        secs,
                        stats.video,
                        stats.audio,
                        stats.bytes as f64 * 8.0 / secs.max(0.001) / 1e6,
                        stats.gaps
                    );
                }
            }
            Ok(PeerEvent::Disconnected) => {
                println!("L'host ha chiuso la connessione.");
                break;
            }
            Ok(PeerEvent::KeyframeRequested) => {}
            Err(_) if first_frame.is_some() => {
                println!(
                    "Nessun frame da {} s: trasmissione finita.",
                    IDLE_TIMEOUT.as_secs()
                );
                break;
            }
            Err(_) => println!("In attesa che l'host avvii la riproduzione..."),
        }
    }
    recorder.finish()?;
    println!(
        "Ricevuti {} frame video ({} keyframe) e {} pacchetti audio, {:.1} MB, {} buchi.",
        stats.video,
        stats.keyframes,
        stats.audio,
        stats.bytes as f64 / 1e6,
        stats.gaps
    );
    println!("Salvato in {}", args.out.display());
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
