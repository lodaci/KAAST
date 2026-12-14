//! Dal flusso WebRTC alle code di riproduzione.
//!
//! Un thread legge gli eventi della connessione: l'audio viene decodificato subito e
//! messo in coda, il video passa a un secondo thread che lo decodifica (spesso in GPU)
//! e mette le immagini in ordine di presentazione. La riproduzione parte quando c'è
//! abbastanza audio in coda per assorbire le irregolarità della rete.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kaast_media::play::{
    AudioQueue, DecodeBackend, OpusDecoder, PlaybackClock, VideoDecoder, VideoQueue,
};
use kaast_media::Recorder;
use kaast_net::{PeerEvent, ReceivedFrame, ReceiverPeer, StreamInfo, Track};

/// Audio da accumulare prima di partire (margine contro il jitter della rete).
pub const START_BUFFER: Duration = Duration::from_millis(250);
/// Se dopo il primo frame video non arriva audio entro questo tempo, si parte senza.
const NO_AUDIO_TIMEOUT: Duration = Duration::from_millis(800);
/// Immagini decodificate in attesa: oltre, le più vecchie vengono scartate.
const VIDEO_QUEUE_FRAMES: usize = 48;

#[derive(Default)]
pub struct PipelineStats {
    pub video_frames: AtomicU64,
    pub audio_packets: AtomicU64,
    pub bytes: AtomicU64,
    /// Frame arrivati dopo pacchetti persi.
    pub gaps: AtomicU64,
    pub decode_errors: AtomicU64,
}

/// Stato condiviso tra rete, decodifica, uscita audio e finestra.
pub struct Pipeline {
    pub info: StreamInfo,
    pub clock: PlaybackClock,
    pub audio: Mutex<AudioQueue>,
    pub video: Mutex<VideoQueue>,
    pub stats: PipelineStats,
    /// La riproduzione è partita (l'uscita audio consuma la coda).
    pub started: AtomicBool,
    /// La trasmissione è finita o la connessione è caduta.
    pub ended: AtomicBool,
    /// `false` se non c'è un'uscita audio: l'audio viene ignorato e l'orologio
    /// segue il tempo reale.
    pub audio_enabled: AtomicBool,
    backend: Mutex<Option<DecodeBackend>>,
}

impl Pipeline {
    pub fn new(info: StreamInfo) -> Arc<Self> {
        Arc::new(Self {
            info,
            clock: PlaybackClock::new(),
            audio: Mutex::new(AudioQueue::new()),
            video: Mutex::new(VideoQueue::new(VIDEO_QUEUE_FRAMES)),
            stats: PipelineStats::default(),
            started: AtomicBool::new(false),
            ended: AtomicBool::new(false),
            audio_enabled: AtomicBool::new(true),
            backend: Mutex::new(None),
        })
    }

    /// Dove viene decodificato il video (noto dopo il primo frame).
    pub fn backend(&self) -> Option<DecodeBackend> {
        *self.backend.lock().expect("backend")
    }

    /// Avvia i thread di ricezione e decodifica. `recorder`, se presente, salva anche
    /// tutto quello che arriva.
    pub fn spawn(self: &Arc<Self>, peer: ReceiverPeer, recorder: Option<Recorder>) {
        let (video_tx, video_rx) = mpsc::channel::<ReceivedFrame>();
        if let Some(format) = self.info.video {
            let this = self.clone();
            std::thread::Builder::new()
                .name("kaast-video-decoder".into())
                .spawn(move || this.decode_video(format, video_rx))
                .expect("thread di decodifica");
        }
        let this = self.clone();
        std::thread::Builder::new()
            .name("kaast-receiver".into())
            .spawn(move || this.receive(peer, video_tx, recorder))
            .expect("thread di ricezione");
    }

    fn receive(
        &self,
        peer: ReceiverPeer,
        video_tx: mpsc::Sender<ReceivedFrame>,
        mut recorder: Option<Recorder>,
    ) {
        let mut opus = OpusDecoder::new().ok();
        let mut first_video: Option<(Instant, i64)> = None;
        let mut audio_seen = false;
        loop {
            let event = match peer.events().recv_timeout(Duration::from_millis(50)) {
                Ok(e) => Some(e),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            };
            match event {
                Some(PeerEvent::Frame(f)) => {
                    self.stats
                        .bytes
                        .fetch_add(f.data.len() as u64, Ordering::Relaxed);
                    if !f.contiguous {
                        self.stats.gaps.fetch_add(1, Ordering::Relaxed);
                        // Il decoder si riprende al keyframe successivo.
                        peer.request_keyframe();
                    }
                    if let Some(rec) = recorder.as_mut() {
                        if rec.write(&f).is_err() {
                            recorder = None;
                        }
                    }
                    match f.track {
                        Track::Audio if !self.audio_enabled.load(Ordering::Relaxed) => {
                            self.stats.audio_packets.fetch_add(1, Ordering::Relaxed);
                        }
                        Track::Audio => {
                            audio_seen = true;
                            self.stats.audio_packets.fetch_add(1, Ordering::Relaxed);
                            if let Some(dec) = opus.as_mut() {
                                match dec.decode(&f.data) {
                                    Ok(samples) => self
                                        .audio
                                        .lock()
                                        .expect("coda audio")
                                        .push(f.pts_us, &samples),
                                    Err(_) => {
                                        self.stats.decode_errors.fetch_add(1, Ordering::Relaxed);
                                    }
                                }
                            }
                        }
                        Track::Video => {
                            first_video.get_or_insert((Instant::now(), f.pts_us));
                            let _ = video_tx.send(f);
                        }
                    }
                }
                Some(PeerEvent::Disconnected) => break,
                Some(_) => {}
                None => {}
            }
            self.maybe_start(audio_seen, first_video);
        }
        if let Some(rec) = recorder {
            let _ = rec.finish();
        }
        self.ended.store(true, Ordering::Relaxed);
    }

    /// Avvia la riproduzione quando c'è abbastanza audio, oppure sul tempo reale se
    /// l'audio non arriva.
    fn maybe_start(&self, audio_seen: bool, first_video: Option<(Instant, i64)>) {
        if self.started.load(Ordering::Relaxed) {
            return;
        }
        if audio_seen {
            if self.audio.lock().expect("coda audio").buffered() >= START_BUFFER {
                self.started.store(true, Ordering::Relaxed);
            }
        } else if let Some((at, pts)) = first_video {
            if at.elapsed() >= NO_AUDIO_TIMEOUT {
                self.clock.start_wallclock(pts, Instant::now());
                self.started.store(true, Ordering::Relaxed);
            }
        }
    }

    fn decode_video(&self, format: kaast_net::VideoFormat, rx: mpsc::Receiver<ReceivedFrame>) {
        let mut decoder = match VideoDecoder::new(format) {
            Ok(d) => d,
            Err(e) => {
                eprintln!("decoder video non disponibile: {e}");
                return;
            }
        };
        *self.backend.lock().expect("backend") = Some(decoder.backend());
        for f in rx {
            match decoder.decode(f.pts_us, &f.data) {
                Ok(frames) => {
                    self.stats.video_frames.fetch_add(1, Ordering::Relaxed);
                    let mut q = self.video.lock().expect("coda video");
                    frames.into_iter().for_each(|img| q.push(img));
                }
                Err(_) => {
                    self.stats.decode_errors.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        if let Ok(frames) = decoder.flush() {
            let mut q = self.video.lock().expect("coda video");
            frames.into_iter().for_each(|img| q.push(img));
        }
    }
}
