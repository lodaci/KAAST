//! Spettatore ICARO: entra in una stanza con il codice e guarda il film dell'host.
//!
//! ```text
//! kaast-viewer <codice> [--server ws://IP:8787/ws] [--out ricevuto.mkv] [--no-window] [--lan] [--relay] [--bind IP] [--json] [--stats FILE.csv]
//! ```
//!
//! Apre una finestra con il video sincronizzato all'audio (F o doppio clic per lo
//! schermo intero). Spazio mette in pausa per tutti, le frecce saltano avanti e indietro
//! (decide l'host). `--out` salva anche quello che arriva; `--no-window` riceve e
//! salva soltanto, senza riprodurre. `--lan` non contatta i server STUN (solo rete locale).

use std::net::IpAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use kaast_core::SessionCode;
use kaast_media::Recorder;
use kaast_net::{join_room, local_ip, PeerConfig};
use kaast_player::audio_out::AudioOutput;
use kaast_player::{window, Pipeline};

const USAGE: &str = "uso: kaast-viewer <codice> [--server ws://IP:8787/ws] [--out ricevuto.mkv] [--no-window] [--lan] [--relay] [--bind IP] [--json] [--stats FILE.csv]";
const DEFAULT_SERVER: &str = "ws://127.0.0.1:8787/ws";

struct Args {
    code: SessionCode,
    server: String,
    out: Option<PathBuf>,
    window: bool,
    bind: IpAddr,
    lan: bool,
    relay: bool,
    stats: Option<PathBuf>,
    json: bool,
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
        out: None,
        window: true,
        bind: local_ip(),
        lan: false,
        relay: false,
        stats: None,
        json: false,
    };
    while let Some(flag) = it.next() {
        let mut value = || {
            it.next()
                .ok_or_else(|| format!("manca il valore di {flag}"))
        };
        match flag.as_str() {
            "--server" => args.server = value()?,
            "--out" => args.out = Some(value()?.into()),
            "--no-window" => args.window = false,
            "--lan" => args.lan = true,
            "--json" => args.json = true,
            "--relay" => args.relay = true,
            "--stats" => args.stats = Some(value()?.into()),
            "--bind" => args.bind = value()?.parse().map_err(|_| "--bind non valido")?,
            other => return Err(format!("opzione sconosciuta: {other}\n{USAGE}")),
        }
    }
    if !args.window && args.out.is_none() {
        args.out = Some("ricevuto.mkv".into());
    }
    Ok(args)
}

fn run(args: Args) -> Result<(), Box<dyn std::error::Error>> {
    let mut cfg = PeerConfig::receiver(args.bind);
    if !args.lan {
        cfg = cfg.with_internet();
        // Tutto attraverso il relay TURN: per provarlo, o per non mostrare il proprio indirizzo.
        cfg.relay_only = args.relay;
    }
    let joined = join_room(&args.server, &args.code, cfg)?;
    let info = joined.info.clone();
    println!(
        "Entrato nella stanza {}: «{}» ({:?} {}x{}).",
        args.code, info.title, info.video, info.width, info.height
    );
    if args.json {
        emit(&serde_json::json!({
            "event": "joined",
            "code": args.code.to_string(),
            "title": info.title,
            "width": info.width,
            "height": info.height,
        }));
    }
    let recorder = match &args.out {
        Some(path) => Some(Recorder::create(path, info.clone())?),
        None => None,
    };
    let pipeline = Pipeline::new(info.clone());

    // L'uscita audio va aperta prima di ricevere: senza, l'orologio segue il tempo reale.
    let _audio = if args.window {
        match AudioOutput::open(pipeline.clone()) {
            Ok(out) => {
                println!("Audio su «{}» ({} canali).", out.device_name, out.channels);
                Some(out)
            }
            Err(e) => {
                eprintln!("{e}: riproduco senza audio.");
                pipeline.audio_enabled.store(false, Ordering::Relaxed);
                None
            }
        }
    } else {
        pipeline.audio_enabled.store(false, Ordering::Relaxed);
        None
    };
    pipeline.spawn(joined.peer, recorder);

    if args.window {
        window::run(pipeline.clone(), info.title.clone(), "in attesa dell'host…")?;
    } else {
        println!("Ricezione senza finestra: Ctrl+C per interrompere.");
        // Finisce quando la connessione cade o non arriva nulla per 5 secondi dopo l'inizio.
        let (mut last_bytes, mut last_change) = (0, Instant::now());
        while !pipeline.ended.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(200));
            let bytes = pipeline.stats.bytes.load(Ordering::Relaxed);
            if bytes != last_bytes {
                (last_bytes, last_change) = (bytes, Instant::now());
            } else if bytes > 0 && last_change.elapsed() > Duration::from_secs(5) {
                println!("Nessun dato da 5 s: trasmissione finita.");
                break;
            }
        }
    }

    let s = &pipeline.stats;
    println!(
        "Ricevuti {} frame video e {} pacchetti audio, {:.1} MB, {} buchi, {} errori di decodifica.",
        s.video_frames.load(Ordering::Relaxed),
        s.audio_packets.load(Ordering::Relaxed),
        s.bytes.load(Ordering::Relaxed) as f64 / 1e6,
        s.gaps.load(Ordering::Relaxed),
        s.decode_errors.load(Ordering::Relaxed),
    );
    if let Some(b) = pipeline.backend() {
        println!("Decodifica video: {b}.");
    }
    let decoded = s.video_frames.load(Ordering::Relaxed).max(1);
    println!(
        "Tempo per decodificare e convertire un'immagine: in media {:.1} ms, al massimo {:.1} ms.",
        s.decode_us_total.load(Ordering::Relaxed) as f64 / decoded as f64 / 1000.0,
        s.decode_us_max.load(Ordering::Relaxed) as f64 / 1000.0,
    );
    if args.window {
        println!(
            "Immagini mostrate {}, di cui {} in ritardo e {} a intervallo irregolare; saltate {}.",
            s.shown.load(Ordering::Relaxed),
            s.shown_late.load(Ordering::Relaxed),
            s.shown_uneven.load(Ordering::Relaxed),
            pipeline.video.lock().expect("coda video").dropped,
        );
    }
    if let Some(path) = &args.out {
        // Il salvataggio si chiude quando finisce la ricezione.
        let deadline = Instant::now() + Duration::from_secs(10);
        while !pipeline.ended.load(Ordering::Relaxed) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
        println!("Salvato in {}", path.display());
    }
    Ok(())
}

/// Riga di evento per l'app desktop.
fn emit(value: &serde_json::Value) {
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "@kaast {value}");
    let _ = out.flush();
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    let stats = match &args.stats {
        Some(path) => kaast_net::stats::enable(path).map(|()| Some(path.clone())),
        None => kaast_net::stats::enable_from_env()
            .map(|()| std::env::var_os("KAAST_STATS").map(PathBuf::from)),
    };
    match stats {
        Ok(Some(path)) => println!("Statistiche di rete in {}.", path.display()),
        Ok(None) => {}
        Err(e) => eprintln!("statistiche di rete non attive: {e}"),
    }
    let json = args.json;
    match run(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("errore: {e}");
            if json {
                emit(&serde_json::json!({ "event": "error", "message": e.to_string() }));
            }
            ExitCode::FAILURE
        }
    }
}
