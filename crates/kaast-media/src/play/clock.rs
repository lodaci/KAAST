//! Orologio di riproduzione e code di audio e video.
//!
//! L'audio comanda: la scheda audio consuma campioni a un ritmo fisso e ogni volta che
//! ne prende un blocco l'orologio viene riallineato al PTS di quel blocco. Il video
//! mostra sempre l'immagine più recente il cui PTS è già passato secondo l'orologio.
//! Senza audio l'orologio segue il tempo reale.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::decode::{VideoFrame, AUDIO_CHANNELS, AUDIO_RATE};

/// Oltre questo tempo senza aggiornamenti dall'audio l'orologio si ferma: se l'audio
/// si blocca (rete lenta) anche il video aspetta, invece di correre avanti da solo.
const MAX_EXTRAPOLATION: Duration = Duration::from_millis(150);

#[derive(Debug, Clone, Copy)]
struct Anchor {
    pts_us: i64,
    at: Instant,
    /// `true` se l'ancora arriva dall'audio (e quindi va limitata), `false` se dal tempo reale.
    from_audio: bool,
}

/// Orologio condiviso tra uscita audio e finestra.
#[derive(Clone, Default)]
pub struct PlaybackClock {
    inner: Arc<Mutex<ClockState>>,
}

#[derive(Default)]
struct ClockState {
    anchor: Option<Anchor>,
    /// In pausa: il tempo resta fermo a questo valore (`None` se non era ancora partito).
    paused: Option<Option<i64>>,
}

impl ClockState {
    fn now_us(&self, now: Instant) -> Option<i64> {
        if let Some(frozen) = self.paused {
            return frozen;
        }
        let a = self.anchor?;
        let mut elapsed = now.saturating_duration_since(a.at);
        if a.from_audio {
            elapsed = elapsed.min(MAX_EXTRAPOLATION);
        }
        Some(a.pts_us + elapsed.as_micros() as i64)
    }
}

impl PlaybackClock {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ClockState> {
        self.inner.lock().expect("orologio")
    }

    /// Chiamato dall'uscita audio: il campione con questo PTS esce dalle casse in `at`.
    /// In pausa viene ignorato.
    pub fn sync_to_audio(&self, pts_us: i64, at: Instant) {
        let mut s = self.lock();
        if s.paused.is_none() {
            s.anchor = Some(Anchor {
                pts_us,
                at,
                from_audio: true,
            });
        }
    }

    /// Avvia l'orologio sul tempo reale (trasmissione senza audio).
    pub fn start_wallclock(&self, pts_us: i64, at: Instant) {
        let mut s = self.lock();
        s.anchor = Some(Anchor {
            pts_us,
            at,
            from_audio: false,
        });
        if s.paused.is_some() {
            s.paused = Some(Some(pts_us));
        }
    }

    /// Tempo di riproduzione attuale in µs, `None` prima dell'avvio.
    pub fn now_us(&self, now: Instant) -> Option<i64> {
        self.lock().now_us(now)
    }

    /// Ferma il tempo dove si trova.
    pub fn pause(&self, now: Instant) {
        let mut s = self.lock();
        if s.paused.is_none() {
            s.paused = Some(s.now_us(now));
        }
    }

    /// Riparte da dove si era fermato.
    pub fn resume(&self, now: Instant) {
        let mut s = self.lock();
        if let Some(frozen) = s.paused.take() {
            if let (Some(pts_us), Some(a)) = (frozen, s.anchor) {
                s.anchor = Some(Anchor {
                    pts_us,
                    at: now,
                    from_audio: a.from_audio,
                });
            }
        }
    }

    pub fn is_paused(&self) -> bool {
        self.lock().paused.is_some()
    }

    /// Dopo un salto: l'orologio riparte con i nuovi campioni (resta in pausa se lo era).
    pub fn reset(&self) {
        let mut s = self.lock();
        s.anchor = None;
        if s.paused.is_some() {
            s.paused = Some(None);
        }
    }
}

/// Campioni audio in attesa di uscire, con il PTS del primo.
#[derive(Default)]
pub struct AudioQueue {
    samples: VecDeque<f32>,
    /// PTS del primo campione in coda.
    head_pts_us: Option<i64>,
    /// Campioni di silenzio inseriti al posto di audio mancante.
    pub silence_inserted: u64,
}

fn samples_to_us(frames: usize) -> i64 {
    frames as i64 * 1_000_000 / i64::from(AUDIO_RATE)
}

fn us_to_frames(us: i64) -> usize {
    (us.max(0) * i64::from(AUDIO_RATE) / 1_000_000) as usize
}

impl AudioQueue {
    pub fn new() -> Self {
        Self::default()
    }

    /// Durata dell'audio in coda.
    pub fn buffered(&self) -> Duration {
        Duration::from_micros(samples_to_us(self.samples.len() / AUDIO_CHANNELS) as u64)
    }

    /// PTS del prossimo campione che uscirà.
    pub fn head_pts_us(&self) -> Option<i64> {
        self.head_pts_us
    }

    /// Aggiunge un blocco decodificato. I buchi (pacchetti persi) diventano silenzio,
    /// l'audio già superato viene scartato.
    pub fn push(&mut self, pts_us: i64, samples: &[f32]) {
        let Some(head) = self.head_pts_us else {
            self.head_pts_us = Some(pts_us);
            self.samples.extend(samples);
            return;
        };
        let expected = head + samples_to_us(self.samples.len() / AUDIO_CHANNELS);
        let gap = pts_us - expected;
        if gap > 10_000 {
            let frames = us_to_frames(gap);
            self.silence_inserted += frames as u64;
            self.samples
                .extend(std::iter::repeat_n(0.0, frames * AUDIO_CHANNELS));
            self.samples.extend(samples);
        } else if gap < -10_000 {
            let skip = (us_to_frames(-gap) * AUDIO_CHANNELS).min(samples.len());
            self.samples.extend(&samples[skip..]);
        } else {
            self.samples.extend(samples);
        }
    }

    /// Riempie `out` (interlacciato) e restituisce il PTS del primo campione scritto.
    /// Se la coda finisce, il resto è silenzio.
    pub fn pull(&mut self, out: &mut [f32]) -> Option<i64> {
        let pts = self.head_pts_us;
        let n = out.len().min(self.samples.len());
        for (o, s) in out.iter_mut().zip(self.samples.drain(..n)) {
            *o = s;
        }
        out[n..].fill(0.0);
        if let Some(h) = self.head_pts_us.as_mut() {
            *h += samples_to_us(n / AUDIO_CHANNELS);
        }
        pts.filter(|_| n > 0)
    }
}

/// Immagini decodificate in attesa del loro momento.
pub struct VideoQueue {
    frames: VecDeque<VideoFrame>,
    capacity: usize,
    pub dropped: u64,
}

impl VideoQueue {
    pub fn new(capacity: usize) -> Self {
        Self {
            frames: VecDeque::new(),
            capacity,
            dropped: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.frames.len()
    }

    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// Svuota la coda (dopo un salto).
    pub fn clear(&mut self) {
        self.frames.clear();
    }

    /// PTS della prima immagine in coda.
    pub fn first_pts_us(&self) -> Option<i64> {
        self.frames.front().map(|f| f.pts_us)
    }

    /// Inserisce mantenendo l'ordine di presentazione. Se la coda è piena scarta la più vecchia.
    pub fn push(&mut self, frame: VideoFrame) {
        let pos = self.frames.partition_point(|f| f.pts_us <= frame.pts_us);
        self.frames.insert(pos, frame);
        if self.frames.len() > self.capacity {
            self.frames.pop_front();
            self.dropped += 1;
        }
    }

    /// L'immagine da mostrare adesso: la più recente con PTS non oltre `clock_us`.
    /// Quelle precedenti, ormai in ritardo, vengono scartate.
    pub fn take_due(&mut self, clock_us: i64) -> Option<VideoFrame> {
        let due = self.frames.partition_point(|f| f.pts_us <= clock_us);
        if due == 0 {
            return None;
        }
        self.dropped += (due - 1) as u64;
        let mut taken = self.frames.drain(..due);
        taken.next_back()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(pts_us: i64) -> VideoFrame {
        VideoFrame {
            pts_us,
            width: 1,
            height: 1,
            rgba: vec![0; 4],
        }
    }

    #[test]
    fn clock_follows_audio_and_stops_when_audio_stalls() {
        let clock = PlaybackClock::new();
        let t0 = Instant::now();
        assert_eq!(clock.now_us(t0), None);
        clock.sync_to_audio(1_000_000, t0);
        assert_eq!(
            clock.now_us(t0 + Duration::from_millis(20)),
            Some(1_020_000)
        );
        // Audio fermo da un secondo: l'orologio non va oltre 150 ms.
        assert_eq!(clock.now_us(t0 + Duration::from_secs(1)), Some(1_150_000));
    }

    #[test]
    fn pause_freezes_and_resume_continues() {
        let clock = PlaybackClock::new();
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        clock.sync_to_audio(1_000_000, t0);
        clock.pause(t0 + ms(40));
        // L'audio in pausa non sposta l'orologio.
        clock.sync_to_audio(5_000_000, t0 + ms(50));
        assert_eq!(clock.now_us(t0 + ms(3_000)), Some(1_040_000));
        clock.resume(t0 + ms(3_000));
        assert_eq!(clock.now_us(t0 + ms(3_020)), Some(1_060_000));
        clock.reset();
        assert_eq!(clock.now_us(t0 + ms(3_020)), None);
    }

    #[test]
    fn wallclock_runs_freely() {
        let clock = PlaybackClock::new();
        let t0 = Instant::now();
        clock.start_wallclock(0, t0);
        assert_eq!(clock.now_us(t0 + Duration::from_secs(2)), Some(2_000_000));
    }

    #[test]
    fn video_queue_reorders_and_skips_late_frames() {
        let mut q = VideoQueue::new(10);
        for pts in [0, 100, 33, 66, 133] {
            q.push(frame(pts));
        }
        assert_eq!(q.take_due(-1).map(|f| f.pts_us), None);
        assert_eq!(q.take_due(0).map(|f| f.pts_us), Some(0));
        // In ritardo: 33 e 66 sono già passati, si mostra 100.
        assert_eq!(q.take_due(110).map(|f| f.pts_us), Some(100));
        assert_eq!(q.dropped, 2);
        assert_eq!(q.take_due(120).map(|f| f.pts_us), None);
        assert_eq!(q.len(), 1);
    }

    #[test]
    fn video_queue_is_bounded() {
        let mut q = VideoQueue::new(3);
        for pts in 0..5 {
            q.push(frame(pts));
        }
        assert_eq!(q.len(), 3);
        assert_eq!(q.first_pts_us(), Some(2));
        assert_eq!(q.dropped, 2);
    }

    #[test]
    fn audio_queue_fills_gaps_and_tracks_pts() {
        let mut q = AudioQueue::new();
        let block = vec![0.5f32; 960 * AUDIO_CHANNELS]; // 20 ms
        q.push(0, &block);
        q.push(20_000, &block);
        // Pacchetto a 60 ms: mancano 20 ms (un pacchetto perso).
        q.push(60_000, &block);
        assert_eq!(q.silence_inserted, 960);
        assert_eq!(q.buffered(), Duration::from_millis(80));

        let mut out = vec![1.0f32; 960 * AUDIO_CHANNELS];
        assert_eq!(q.pull(&mut out), Some(0));
        assert_eq!(q.head_pts_us(), Some(20_000));
        q.pull(&mut out);
        assert_eq!(q.pull(&mut out), Some(40_000));
        assert!(out.iter().all(|&s| s == 0.0), "il buco è silenzio");
        assert_eq!(q.pull(&mut out), Some(60_000));
        assert_eq!(out[0], 0.5);
        // Coda vuota: silenzio e nessun PTS.
        assert_eq!(q.pull(&mut out), None);
    }

    #[test]
    fn audio_queue_drops_overlap() {
        let mut q = AudioQueue::new();
        let block = vec![0.5f32; 960 * AUDIO_CHANNELS];
        q.push(0, &block);
        // Duplicato dello stesso intervallo: viene scartato.
        q.push(0, &block);
        assert_eq!(q.buffered(), Duration::from_millis(20));
    }
}
