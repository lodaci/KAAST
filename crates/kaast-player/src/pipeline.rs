//! Dal flusso WebRTC (o dall'host stesso) alle code di riproduzione.
//!
//! Un thread legge gli eventi della connessione: l'audio viene decodificato subito e
//! messo in coda, il video passa a un secondo thread che lo decodifica (spesso in GPU)
//! e mette le immagini in ordine di presentazione. La riproduzione parte quando c'è
//! abbastanza audio in coda per assorbire le irregolarità della rete.
//!
//! I messaggi di controllo dell'host mettono in pausa e fanno ripartire l'orologio; un
//! frame di un tratto nuovo (dopo un salto) svuota le code e fa ripartire da capo.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kaast_media::play::{
    AudioQueue, DecodeBackend, OpusDecoder, PlaybackClock, VideoDecoder, VideoQueue,
};
use kaast_media::Recorder;
use kaast_net::{
    Action, Control, PeerEvent, PlaybackState, ReceivedFrame, ReceiverPeer, StreamInfo, Track,
};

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
    /// Tempo totale e massimo per decodificare e convertire un frame, in µs.
    pub decode_us_total: AtomicU64,
    pub decode_us_max: AtomicU64,
    /// Immagini mostrate dalla finestra, e quante in ritardo di oltre 50 ms.
    pub shown: AtomicU64,
    pub shown_late: AtomicU64,
    /// Immagini mostrate a un intervallo irregolare (scatti).
    pub shown_uneven: AtomicU64,
}

/// Chi riceve le richieste di pausa e salto: l'host (per uno spettatore) o la
/// riproduzione comune stessa (sul computer di chi ospita).
pub type Controller = Box<dyn Fn(Action) + Send>;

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
    /// Ultimo stato della riproduzione comunicato dall'host.
    state: Mutex<Option<(PlaybackState, Instant)>>,
    controller: Mutex<Option<Controller>>,
    backend: Mutex<Option<DecodeBackend>>,
}

enum VideoMsg {
    Frame(ReceivedFrame),
    /// Salto: le immagini in corso non servono più.
    Reset,
}

/// `true` se il tratto `a` viene dopo `b` (con il giro dei numeri).
fn epoch_after(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) > 0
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
            state: Mutex::new(None),
            controller: Mutex::new(None),
            backend: Mutex::new(None),
        })
    }

    /// Dove viene decodificato il video (noto dopo il primo frame).
    pub fn backend(&self) -> Option<DecodeBackend> {
        *self.backend.lock().expect("backend")
    }

    /// In pausa per decisione dell'host.
    pub fn is_paused(&self) -> bool {
        self.clock.is_paused()
    }

    /// Ultimo stato comunicato dall'host, con la posizione aggiornata a adesso.
    pub fn playback_state(&self) -> Option<PlaybackState> {
        let (mut s, at) = (*self.state.lock().expect("stato"))?;
        if !s.paused {
            s.position_us += at.elapsed().as_micros() as i64;
        }
        Some(s)
    }

    /// Imposta chi riceve le richieste di pausa e salto (vedi [`Self::request`]).
    pub fn set_controller(&self, c: Controller) {
        *self.controller.lock().expect("controller") = Some(c);
    }

    /// Chiede pausa, ripresa o un salto per tutti. Decide l'host.
    pub fn request(&self, action: Action) {
        if let Some(c) = self.controller.lock().expect("controller").as_ref() {
            c(action);
        }
    }

    /// Avvia i thread di ricezione e decodifica per uno spettatore. `recorder`, se
    /// presente, salva anche tutto quello che arriva. Le richieste di pausa e salto
    /// vanno all'host.
    pub fn spawn(self: &Arc<Self>, peer: ReceiverPeer, recorder: Option<Recorder>) {
        let controller = peer.controller();
        self.set_controller(Box::new(move |a| {
            let _ = controller.send(Control::Request(a));
        }));
        let this = self.clone();
        self.spawn_with(move |video_tx| {
            let events = peer.events();
            this.receive(events, || peer.request_keyframe(), video_tx, recorder);
        });
    }

    /// Avvia la riproduzione di frame e stato che arrivano direttamente da questo
    /// processo (la riproduzione sul computer di chi ospita).
    pub fn spawn_local(self: &Arc<Self>, events: mpsc::Receiver<PeerEvent>) {
        let this = self.clone();
        self.spawn_with(move |video_tx| this.receive(&events, || {}, video_tx, None));
    }

    fn spawn_with(self: &Arc<Self>, receive: impl FnOnce(mpsc::Sender<VideoMsg>) + Send + 'static) {
        let (video_tx, video_rx) = mpsc::channel::<VideoMsg>();
        if let Some(format) = self.info.video {
            let this = self.clone();
            std::thread::Builder::new()
                .name("kaast-video-decoder".into())
                .spawn(move || this.decode_video(format, video_rx))
                .expect("thread di decodifica");
        }
        std::thread::Builder::new()
            .name("kaast-receiver".into())
            .spawn(move || receive(video_tx))
            .expect("thread di ricezione");
    }

    fn receive(
        &self,
        events: &mpsc::Receiver<PeerEvent>,
        request_keyframe: impl Fn(),
        video_tx: mpsc::Sender<VideoMsg>,
        mut recorder: Option<Recorder>,
    ) {
        let mut opus = OpusDecoder::new().ok();
        let mut first_video: Option<(Instant, i64)> = None;
        let mut audio_seen = false;
        let mut epoch = 0u32;
        loop {
            let event = match events.recv_timeout(Duration::from_millis(50)) {
                Ok(e) => Some(e),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            };
            match event {
                Some(PeerEvent::Frame(f)) => {
                    if f.epoch != epoch {
                        if !epoch_after(f.epoch, epoch) {
                            // Frame rimasto in viaggio da prima del salto.
                            continue;
                        }
                        epoch = f.epoch;
                        self.reset_for_seek();
                        let _ = video_tx.send(VideoMsg::Reset);
                        opus = OpusDecoder::new().ok();
                        first_video = None;
                        audio_seen = false;
                    }
                    self.stats
                        .bytes
                        .fetch_add(f.data.len() as u64, Ordering::Relaxed);
                    if !f.contiguous {
                        self.stats.gaps.fetch_add(1, Ordering::Relaxed);
                        // Il decoder si riprende al keyframe successivo.
                        request_keyframe();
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
                            let _ = video_tx.send(VideoMsg::Frame(f));
                        }
                    }
                }
                Some(PeerEvent::Control(Control::State(s))) => self.apply_state(s),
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

    /// Pausa e ripresa decise dall'host.
    fn apply_state(&self, s: PlaybackState) {
        *self.state.lock().expect("stato") = Some((s, Instant::now()));
        if s.paused {
            self.clock.pause(Instant::now());
        } else {
            self.clock.resume(Instant::now());
        }
    }

    /// Dopo un salto: code vuote e nuova attesa del buffer iniziale.
    fn reset_for_seek(&self) {
        self.started.store(false, Ordering::Relaxed);
        *self.audio.lock().expect("coda audio") = AudioQueue::new();
        self.video.lock().expect("coda video").clear();
        self.clock.reset();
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

    fn decode_video(&self, format: kaast_net::VideoFormat, rx: mpsc::Receiver<VideoMsg>) {
        let mut decoder = match VideoDecoder::new(format) {
            Ok(d) => d,
            Err(e) => {
                eprintln!("decoder video non disponibile: {e}");
                return;
            }
        };
        *self.backend.lock().expect("backend") = Some(decoder.backend());
        // Dopo un salto si aspetta un keyframe: i frame che dipendono da prima darebbero errori.
        let mut need_keyframe = false;
        for msg in rx {
            let f = match msg {
                VideoMsg::Frame(f) => f,
                VideoMsg::Reset => {
                    decoder.reset();
                    // Immagini del tratto precedente decodificate nel frattempo.
                    self.video.lock().expect("coda video").clear();
                    need_keyframe = true;
                    continue;
                }
            };
            if need_keyframe && !f.keyframe {
                continue;
            }
            need_keyframe = false;
            let started = Instant::now();
            let result = decoder.decode(f.pts_us, &f.data);
            let us = started.elapsed().as_micros() as u64;
            self.stats.decode_us_total.fetch_add(us, Ordering::Relaxed);
            self.stats.decode_us_max.fetch_max(us, Ordering::Relaxed);
            match result {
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
