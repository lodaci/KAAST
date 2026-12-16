//! Chi ospita: trasmette un file locale agli spettatori di una stanza e lo guarda con loro.
//!
//! ```text
//! kaast-host <file> [--server ws://IP:8787/ws] [--audio-track I] [--wait N] [--no-window] [--lan] [--relay] [--bind IP] [--json] [--stats FILE.csv]
//! ```
//!
//! Apre una stanza sul server di segnalazione e stampa il codice da dare agli amici, poi
//! apre la finestra del film, che parte in pausa. Spazio avvia e mette in pausa per tutti,
//! le frecce saltano avanti e indietro (anche gli spettatori possono chiederlo).
//! Con `--wait N` parte da solo quando N spettatori sono collegati. `--no-window`
//! trasmette senza riprodurre: si comanda dal terminale. `--json` aggiunge righe
//! `@kaast {...}` con gli eventi, lette dall'app desktop.

use std::io::BufRead;
use std::net::IpAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kaast_media::broadcast::Session;
use kaast_media::FileSource;
use kaast_net::{local_ip, Action, HostRoom, PeerConfig, PlaybackState, RoomEvent, Viewers};
use kaast_player::audio_out::AudioOutput;
use kaast_player::window::{self, format_time};
use kaast_player::Pipeline;

const USAGE: &str = "uso: kaast-host <file> [--server ws://IP:8787/ws] [--audio-track I] [--wait N] [--no-window] [--lan] [--relay] [--bind IP] [--json] [--stats FILE.csv]";
const DEFAULT_SERVER: &str = "ws://127.0.0.1:8787/ws";

const COMMANDS: &str =
    "Comandi dal terminale: Invio o p = avvia/pausa, +N o -N = salta di N secondi, \
     vai 1:23:45 = salta a quel punto, q = esci.";

struct Args {
    file: PathBuf,
    server: String,
    audio_track: Option<usize>,
    wait: Option<usize>,
    window: bool,
    bind: IpAddr,
    lan: bool,
    relay: bool,
    stats: Option<PathBuf>,
    json: bool,
}

fn parse_args() -> Result<Args, String> {
    let mut it = std::env::args().skip(1);
    let file = it.next().ok_or(USAGE)?.into();
    let mut args = Args {
        file,
        server: std::env::var("KAAST_SERVER").unwrap_or_else(|_| DEFAULT_SERVER.into()),
        audio_track: None,
        wait: None,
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
            "--audio-track" => {
                args.audio_track = Some(value()?.parse().map_err(|_| "--audio-track non valido")?)
            }
            "--wait" => args.wait = Some(value()?.parse().map_err(|_| "--wait non valido")?),
            "--no-window" => args.window = false,
            "--lan" => args.lan = true,
            "--json" => args.json = true,
            "--relay" => args.relay = true,
            "--stats" => args.stats = Some(value()?.into()),
            "--bind" => args.bind = value()?.parse().map_err(|_| "--bind non valido")?,
            other => return Err(format!("opzione sconosciuta: {other}\n{USAGE}")),
        }
    }
    Ok(args)
}

/// Legge un tempo come `1:23:45`, `23:45` o `90` (secondi).
fn parse_time(text: &str) -> Option<i64> {
    let mut secs = 0i64;
    for part in text.trim().split(':') {
        secs = secs * 60 + part.trim().parse::<i64>().ok()?;
    }
    Some(secs * 1_000_000)
}

/// Comando scritto nel terminale. `None` per uscire.
fn parse_command(line: &str) -> Option<Option<Action>> {
    let line = line.trim();
    let action = match line {
        "" | "p" | "pausa" | "play" => Some(Action::TogglePause),
        "q" | "esci" => return None,
        _ if line.starts_with('+') || line.starts_with('-') => {
            line.parse::<i64>().ok().map(|s| Action::SeekBy {
                delta_us: s * 1_000_000,
            })
        }
        _ => line
            .strip_prefix("vai")
            .and_then(parse_time)
            .map(|position_us| Action::SeekTo { position_us }),
    };
    if action.is_none() {
        println!("Comando non riconosciuto. {COMMANDS}");
    }
    Some(action)
}

/// Legge i comandi dal terminale finché l'utente esce (o lo standard input si chiude).
fn spawn_terminal(actions: Sender<Action>, quit: Sender<()>) {
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            match parse_command(&line) {
                Some(Some(a)) => {
                    if actions.send(a).is_err() {
                        break;
                    }
                }
                Some(None) => {
                    let _ = quit.send(());
                    break;
                }
                None => break,
            }
        }
    });
}

fn print_state(s: &PlaybackState, last: &mut Option<PlaybackState>, json: bool) {
    if json {
        emit(&serde_json::json!({ "event": "state", "state": s }));
    }
    let prev = last.replace(*s);
    let changed = prev.is_none_or(|p| p.paused != s.paused || p.epoch != s.epoch);
    if !changed {
        return;
    }
    let total = if s.duration_us > 0 {
        format!(" / {}", format_time(s.duration_us))
    } else {
        String::new()
    };
    let what = if s.paused {
        "in pausa"
    } else {
        "in riproduzione"
    };
    println!("  {what} a {}{total}", format_time(s.position_us));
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
            "questo video va ricodificato: per ora ICARO invia solo H.264, HEVC e AV1".into(),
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
    if args.json {
        emit(&serde_json::json!({
            "event": "room",
            "code": room.code().to_string(),
            "title": title,
            "width": info.width,
            "height": info.height,
        }));
    }
    println!("Traffico WebRTC da {}", args.bind);

    let viewers: Viewers = Arc::new(Mutex::new(Vec::new()));
    {
        let viewers = viewers.clone();
        let json = args.json;
        std::thread::spawn(move || {
            let result = room.serve(&viewers, |e| {
                let (id, what) = match e {
                    RoomEvent::ViewerJoined(id) => {
                        println!("  spettatore {id} entrato, collegamento in corso");
                        (id, "joined")
                    }
                    RoomEvent::ViewerConnecting(id) => {
                        println!("  spettatore {id} ha risposto");
                        (id, "connecting")
                    }
                    RoomEvent::ViewerLeft(id) => {
                        println!("  spettatore {id} uscito");
                        (id, "left")
                    }
                };
                if json {
                    emit(&serde_json::json!({ "event": "viewer", "id": id, "what": what }));
                }
            });
            if let Err(e) = result {
                eprintln!("server di segnalazione: {e}");
                if json {
                    emit(
                        &serde_json::json!({ "event": "error", "message": format!("server delle stanze: {e}") }),
                    );
                }
            }
        });
    }

    let (actions_tx, actions_rx) = mpsc::channel::<Action>();
    let (quit_tx, quit_rx) = mpsc::channel::<()>();
    spawn_terminal(actions_tx.clone(), quit_tx);

    match args.wait {
        Some(n) => {
            println!("Parte da solo quando {n} spettatori sono collegati.");
            let viewers = viewers.clone();
            let actions = actions_tx.clone();
            std::thread::spawn(move || {
                while viewers.lock().expect("lista spettatori").len() < n {
                    std::thread::sleep(Duration::from_millis(100));
                }
                // Lascia il tempo a ICE e DTLS di completarsi.
                std::thread::sleep(Duration::from_secs(1));
                let _ = actions.send(Action::Resume);
            });
        }
        None if args.window => {
            println!("Premi Spazio nella finestra (o Invio qui) per avviare la riproduzione.")
        }
        None => println!("Premi Invio per avviare la riproduzione."),
    }
    println!("{COMMANDS}");

    // Riproduzione anche qui: riceve gli stessi frame degli spettatori, nello stesso momento.
    let local = args.window.then(|| {
        let pipeline = Pipeline::new(info.clone());
        let (tx, rx) = mpsc::channel();
        pipeline.spawn_local(rx);
        let actions = Mutex::new(actions_tx.clone());
        pipeline.set_controller(Box::new(move |a| {
            let _ = actions.lock().expect("azioni").send(a);
        }));
        (pipeline, tx)
    });
    drop(actions_tx);

    let session_viewers = viewers.clone();
    let local_tx = local.as_ref().map(|(_, tx)| tx.clone());
    let stay_open = args.window;
    let json = args.json;
    let session = std::thread::spawn(move || {
        let mut session = Session::new(&mut source, &session_viewers).start_paused();
        if stay_open {
            session = session.stay_open();
        }
        if let Some(tx) = local_tx {
            session = session.with_local(tx);
        }
        let mut last = None;
        session.run(&actions_rx, |s| print_state(s, &mut last, json))
    });

    if let Some((pipeline, tx)) = local {
        drop(tx);
        let _audio = match AudioOutput::open(pipeline.clone()) {
            Ok(out) => {
                println!("Audio su «{}» ({} canali).", out.device_name, out.channels);
                Some(out)
            }
            Err(e) => {
                eprintln!("{e}: riproduco senza audio.");
                pipeline.audio_enabled.store(false, Ordering::Relaxed);
                None
            }
        };
        // Il comando q del terminale chiude anche la finestra: basta uscire dal processo.
        std::thread::spawn(move || {
            if quit_rx.recv().is_ok() {
                std::process::exit(0);
            }
        });
        window::run(pipeline, title, "pronto: premi Spazio per iniziare")?;
    } else {
        // Senza finestra si esce a fine film o con q.
        loop {
            if session.is_finished() || quit_rx.try_recv().is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        if session.is_finished() {
            let stats = session.join().map_err(|_| "invio interrotto")??;
            println!(
                "Fine: {} frame video e {} pacchetti audio, {:.1} MB per spettatore.",
                stats.video_frames,
                stats.audio_frames,
                stats.bytes as f64 / 1e6
            );
        }
    }

    // Chiude le connessioni lasciando partire gli ultimi pacchetti.
    let peers: Vec<_> = viewers
        .lock()
        .expect("lista spettatori")
        .drain(..)
        .collect();
    for p in peers {
        let _ = p.close();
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_commands() {
        assert_eq!(parse_command(""), Some(Some(Action::TogglePause)));
        assert_eq!(parse_command("q"), None);
        assert_eq!(
            parse_command("-30"),
            Some(Some(Action::SeekBy {
                delta_us: -30_000_000
            }))
        );
        assert_eq!(
            parse_command("vai 1:02:03"),
            Some(Some(Action::SeekTo {
                position_us: 3_723_000_000
            }))
        );
        assert_eq!(parse_command("boh"), Some(None));
    }
}
