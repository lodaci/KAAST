//! Distribuisce nel tempo i pacchetti UDP in uscita ("pacing").
//!
//! str0m consegna tutti i pacchetti di un frame nello stesso istante: un keyframe 4K
//! diventa una raffica di centinaia di pacchetti. In rete locale non è un problema, ma
//! su Internet router e operatori hanno code corte e ne scartano una parte, e il
//! video arriva a pezzi. Qui i pacchetti passano da un secchiello di gettoni (token
//! bucket): escono a una velocità pari a qualche volta il bitrate medio recente, con
//! un piccolo margine di raffica. Il bitrate medio resta lo stesso; cambia solo la
//! forma del traffico, che si allarga di qualche millisecondo.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

/// Velocità di uscita rispetto al bitrate medio: un keyframe grande 10 frame medi
/// esce in circa 2,5 intervalli tra frame.
const RATE_FACTOR: f64 = 4.0;
/// Velocità minima, in byte al secondo (16 Mbit/s): audio, controllo e video leggeri
/// non vengono mai rallentati in modo percepibile.
const MIN_RATE: f64 = 16_000_000.0 / 8.0;
/// Raffica consentita: circa 20 pacchetti pieni...
const MIN_BURST: f64 = 24_000.0;
/// ...o i byte di 4 ms alla velocità corrente, se di più: su Windows un'attesa breve
/// può durare un paio di millisecondi, e il secchiello non deve diventare il limite.
const BURST_TIME: f64 = 0.004;
/// Ogni quanto si aggiorna la stima del bitrate medio.
const WINDOW: Duration = Duration::from_millis(250);
/// Peso della finestra più recente nella media mobile.
const SMOOTHING: f64 = 0.25;

pub(crate) struct Pacer {
    queue: VecDeque<(Vec<u8>, SocketAddr)>,
    /// Byte che si possono spedire subito.
    tokens: f64,
    last_refill: Instant,
    window_start: Instant,
    window_bytes: usize,
    /// Bitrate medio recente, in byte al secondo.
    average: f64,
    /// Massima lunghezza della coda dall'ultima lettura (per le statistiche).
    queue_max: usize,
}

impl Pacer {
    pub(crate) fn new(now: Instant) -> Self {
        Self {
            queue: VecDeque::new(),
            tokens: MIN_BURST,
            last_refill: now,
            window_start: now,
            window_bytes: 0,
            average: 0.0,
            queue_max: 0,
        }
    }

    /// Velocità di uscita attuale, in byte al secondo.
    fn rate(&self) -> f64 {
        (self.average * RATE_FACTOR).max(MIN_RATE)
    }

    fn burst(&self) -> f64 {
        (self.rate() * BURST_TIME).max(MIN_BURST)
    }

    /// Mette in coda un pacchetto.
    pub(crate) fn push(&mut self, now: Instant, data: Vec<u8>, to: SocketAddr) {
        self.update_average(now);
        self.window_bytes += data.len();
        self.queue.push_back((data, to));
        self.queue_max = self.queue_max.max(self.queue.len());
    }

    fn update_average(&mut self, now: Instant) {
        let elapsed = now.saturating_duration_since(self.window_start);
        if elapsed < WINDOW {
            return;
        }
        let measured = self.window_bytes as f64 / elapsed.as_secs_f64();
        // Una salita improvvisa (inizio del film) si segue subito, una discesa piano.
        self.average = if measured > self.average {
            measured
        } else {
            self.average + (measured - self.average) * SMOOTHING
        };
        self.window_start = now;
        self.window_bytes = 0;
    }

    fn refill(&mut self, now: Instant) {
        let elapsed = now
            .saturating_duration_since(self.last_refill)
            .as_secs_f64();
        self.tokens = (self.tokens + elapsed * self.rate()).min(self.burst());
        self.last_refill = now;
    }

    /// Velocità di uscita attuale, in kbit/s.
    pub(crate) fn rate_kbps(&self) -> u64 {
        (self.rate() * 8.0 / 1000.0) as u64
    }

    /// Massima lunghezza raggiunta dalla coda dall'ultima chiamata.
    pub(crate) fn take_queue_max(&mut self) -> usize {
        std::mem::replace(&mut self.queue_max, self.queue.len())
    }

    /// Spedisce con `send` i pacchetti che possono uscire adesso. Restituisce l'istante
    /// in cui potrà uscire il prossimo, se la coda non è vuota.
    pub(crate) fn drain(
        &mut self,
        now: Instant,
        mut send: impl FnMut(&[u8], SocketAddr),
    ) -> Option<Instant> {
        self.update_average(now);
        self.refill(now);
        while let Some((data, to)) = self.queue.front() {
            let size = data.len() as f64;
            // Un pacchetto esce appena il secchiello ha abbastanza gettoni; i gettoni
            // possono andare sotto zero solo per un pacchetto più grande della raffica.
            if self.tokens < size.min(self.burst()) {
                let missing = size.min(self.burst()) - self.tokens;
                return Some(now + Duration::from_secs_f64(missing / self.rate()));
            }
            send(data, *to);
            self.tokens -= size;
            self.queue.pop_front();
        }
        None
    }

    #[cfg(test)]
    fn queued(&self) -> usize {
        self.queue.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addr() -> SocketAddr {
        "192.0.2.1:5000".parse().unwrap()
    }

    #[test]
    fn small_traffic_goes_out_at_once() {
        let t0 = Instant::now();
        let mut p = Pacer::new(t0);
        for _ in 0..10 {
            p.push(t0, vec![0; 200], addr());
        }
        let mut sent = 0;
        assert_eq!(p.drain(t0, |_, _| sent += 1), None);
        assert_eq!(sent, 10);
    }

    #[test]
    fn a_burst_is_spread_over_time() {
        let t0 = Instant::now();
        let mut p = Pacer::new(t0);
        // Un keyframe da 300 pacchetti (circa 360 kB).
        for _ in 0..300 {
            p.push(t0, vec![0; 1200], addr());
        }
        let mut sent = 0;
        let next = p
            .drain(t0, |_, _| sent += 1)
            .expect("resta qualcosa in coda");
        assert_eq!(sent, 20, "esce solo la raffica consentita");
        assert!(next > t0);

        // Alla velocità minima (2 MB/s) 360 kB richiedono circa 170 ms.
        let mut now = t0;
        while p.queued() > 0 {
            now += Duration::from_millis(1);
            p.drain(now, |_, _| {});
        }
        let took = now - t0;
        assert!(
            took > Duration::from_millis(140) && took < Duration::from_millis(200),
            "{took:?}"
        );
    }

    #[test]
    fn the_rate_follows_the_average_bitrate() {
        let t0 = Instant::now();
        let mut p = Pacer::new(t0);
        // 1 s a 40 Mbit/s (5 MB/s), consegnato a pezzi ogni millisecondo.
        let mut now = t0;
        for _ in 0..1000 {
            for _ in 0..4 {
                p.push(now, vec![0; 1250], addr());
            }
            p.drain(now, |_, _| {});
            now += Duration::from_millis(1);
        }
        assert!(p.average > 4_500_000.0, "{}", p.average);
        assert!(p.rate() > 18_000_000.0, "{}", p.rate());
        // Con quella velocità la coda non cresce.
        assert!(p.queued() < 50, "{}", p.queued());
    }

    #[test]
    fn order_is_kept() {
        let t0 = Instant::now();
        let mut p = Pacer::new(t0);
        for i in 0..100u8 {
            p.push(t0, vec![i; 1200], addr());
        }
        let mut seen = Vec::new();
        let mut now = t0;
        while p.queued() > 0 {
            p.drain(now, |d, _| seen.push(d[0]));
            now += Duration::from_millis(1);
        }
        assert_eq!(seen, (0..100).collect::<Vec<_>>());
    }
}
