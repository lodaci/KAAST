//! Statistiche di rete di ogni connessione, per capire con dati alla mano come va
//! una visione: percorso (diretto o relay), RTT, banda, perdite, richieste di
//! ritrasmissione e coda del pacing.
//!
//! Spente se non richieste. Si accendono con [`enable`] (opzione `--stats FILE` degli
//! strumenti) o con la variabile `KAAST_STATS=FILE`: ogni secondo, per ogni
//! connessione, viene aggiunta una riga al file CSV, e ogni 5 secondi un riepilogo
//! compare sulla console.

use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Ogni quanto str0m produce le statistiche.
pub(crate) const INTERVAL: Duration = Duration::from_secs(1);
/// Una riga di riepilogo sulla console ogni tanti campioni.
const CONSOLE_EVERY: u64 = 5;

const HEADER: &str = "secondi,ora_unix,connessione,ruolo,percorso,locale,remoto,rtt_ms,\
invio_kbit_s,ricezione_kbit_s,perdita_uscita,perdita_entrata,nack,pli,pacchetti_video,\
coda_pacing_max,velocita_pacing_kbit_s";

struct Log {
    out: BufWriter<File>,
    started: Instant,
}

static LOG: OnceLock<Mutex<Log>> = OnceLock::new();
static NEXT_PEER: AtomicU32 = AtomicU32::new(1);

/// Scrive le statistiche in `path` (CSV, sovrascritto). Vale per tutte le connessioni
/// aperte da qui in avanti; una seconda chiamata non cambia file.
pub fn enable(path: &Path) -> io::Result<()> {
    if LOG.get().is_some() {
        return Ok(());
    }
    let mut out = BufWriter::new(File::create(path)?);
    writeln!(out, "{HEADER}")?;
    out.flush()?;
    let _ = LOG.set(Mutex::new(Log {
        out,
        started: Instant::now(),
    }));
    Ok(())
}

/// Accende le statistiche se è impostata `KAAST_STATS` (percorso del file CSV).
pub fn enable_from_env() -> io::Result<()> {
    match std::env::var_os("KAAST_STATS") {
        Some(path) if !path.is_empty() => enable(Path::new(&path)),
        _ => Ok(()),
    }
}

pub(crate) fn enabled() -> bool {
    LOG.get().is_some()
}

/// Valori cumulativi letti da str0m e da accumulare tra un campione e l'altro.
#[derive(Default)]
pub(crate) struct Collector {
    peer: u32,
    samples: u64,
    sending: bool,
    last_bytes: Option<(u64, u64, Instant)>,
    nacks: u64,
    plis: u64,
    packets: u64,
    /// Valori del riepilogo precedente sulla console, per mostrarne la differenza.
    console_nacks: u64,
}

/// Quello che il ciclo della connessione sa del proprio stato.
pub(crate) struct LoopView {
    pub relay: Option<SocketAddr>,
    pub pacer_queue_max: usize,
    pub pacer_rate_kbps: u64,
}

impl Collector {
    pub(crate) fn new() -> Self {
        Self {
            peer: NEXT_PEER.fetch_add(1, Ordering::Relaxed),
            ..Self::default()
        }
    }

    pub(crate) fn egress(&mut self, s: &str0m::stats::MediaEgressStats, video: bool) {
        if s.packets > 0 {
            self.sending = true;
        }
        if !video {
            return;
        }
        self.nacks = s.nacks;
        self.plis = s.plis;
        self.packets = s.packets;
    }

    pub(crate) fn ingress(&mut self, s: &str0m::stats::MediaIngressStats, video: bool) {
        if !video || self.sending {
            return;
        }
        self.nacks = s.nacks;
        self.plis = s.plis;
        self.packets = s.packets;
    }

    /// Chiamata a ogni statistica generale di str0m: scrive una riga.
    pub(crate) fn peer(&mut self, s: &str0m::stats::PeerStats, view: LoopView) {
        let Some(log) = LOG.get() else {
            return;
        };
        let (tx_kbps, rx_kbps) = match self.last_bytes {
            Some((tx, rx, at)) => {
                let secs = s.timestamp.saturating_duration_since(at).as_secs_f64();
                if secs > 0.0 {
                    (
                        (s.peer_bytes_tx.saturating_sub(tx) as f64 * 8.0 / 1000.0 / secs) as u64,
                        (s.peer_bytes_rx.saturating_sub(rx) as f64 * 8.0 / 1000.0 / secs) as u64,
                    )
                } else {
                    (0, 0)
                }
            }
            None => (0, 0),
        };
        self.last_bytes = Some((s.peer_bytes_tx, s.peer_bytes_rx, s.timestamp));

        let pair = s.selected_candidate_pair.as_ref();
        let local = pair.map(|p| p.local.addr);
        let remote = pair.map(|p| p.remote.addr);
        let route = match (local, view.relay) {
            (None, _) => "?",
            (Some(l), Some(r)) if l == r => "relay",
            _ => "diretto",
        };
        let rtt = s
            .rtt
            .or_else(|| pair.and_then(|p| p.current_round_trip_time));
        let role = if self.sending { "invio" } else { "ricezione" };
        // Perdite dell'ultimo secondo: in uscita dai rapporti dello spettatore, in
        // entrata contate qui.
        let loss_out = s.egress_loss_fraction;
        let loss_in = s.ingress_loss_fraction;

        let mut log = log.lock().expect("file delle statistiche");
        let secs = log.started.elapsed().as_secs_f64();
        let unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let fmt_opt = |v: Option<f32>| v.map(|x| format!("{x:.4}")).unwrap_or_default();
        let _ = writeln!(
            log.out,
            "{secs:.1},{unix},{},{role},{route},{},{},{},{tx_kbps},{rx_kbps},{},{},{},{},{},{},{}",
            self.peer,
            local.map(|a| a.to_string()).unwrap_or_default(),
            remote.map(|a| a.to_string()).unwrap_or_default(),
            rtt.map(|d| format!("{:.1}", d.as_secs_f64() * 1000.0))
                .unwrap_or_default(),
            fmt_opt(loss_out),
            fmt_opt(loss_in),
            self.nacks,
            self.plis,
            self.packets,
            view.pacer_queue_max,
            view.pacer_rate_kbps,
        );
        let _ = log.out.flush();
        drop(log);

        self.samples += 1;
        if self.samples.is_multiple_of(CONSOLE_EVERY) {
            let loss = if self.sending { loss_out } else { loss_in };
            eprintln!(
                "[rete {}] {role} {route}, rtt {}, {:.1} Mbit/s, perdita {}, nack +{}",
                self.peer,
                rtt.map(|d| format!("{} ms", d.as_millis()))
                    .unwrap_or_else(|| "?".into()),
                (if self.sending { tx_kbps } else { rx_kbps }) as f64 / 1000.0,
                loss.map(|l| format!("{:.1}%", l * 100.0))
                    .unwrap_or_else(|| "?".into()),
                self.nacks.saturating_sub(self.console_nacks),
            );
            self.console_nacks = self.nacks;
        }
    }
}
