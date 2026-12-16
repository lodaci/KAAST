//! Invio di un file a tutti gli spettatori collegati, in tempo reale, con pausa e salti.
//!
//! [`Session`] legge il file e rilascia ogni frame al momento giusto verso gli spettatori
//! e, se richiesto, verso la riproduzione locale di chi ospita. Pausa, ripresa e salti
//! arrivano da chi ospita (canale di azioni) o dagli spettatori (richieste sul canale di
//! controllo); a ogni cambiamento tutti ricevono il nuovo [`PlaybackState`].
//!
//! Un salto apre un nuovo *tratto* (`epoch`): i frame portano il numero del tratto, così
//! chi riceve svuota le code e riparte dal keyframe del nuovo punto.

use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::time::{Duration, Instant};

use kaast_core::VideoCodec;
use kaast_net::{
    Action, Control, OutgoingFrame, PeerEvent, PlaybackState, ReceivedFrame, Track, VideoFormat,
};

use crate::{FileSource, MediaError, MediaPacket, Pacer};

/// Anticipo con cui i frame partono rispetto al loro momento (buffer degli spettatori).
pub const SEND_LEAD: Duration = Duration::from_millis(200);
/// Attesa massima tra due controlli di azioni e richieste.
const POLL: Duration = Duration::from_millis(20);
/// Ogni quanto lo stato viene ripetuto a tutti (posizione per le interfacce).
const STATE_EVERY: Duration = Duration::from_secs(2);
/// Pacchetti letti al massimo dopo un salto per trovare il primo keyframe.
const SEEK_SCAN_PACKETS: usize = 5_000;

/// Formato WebRTC corrispondente al codec del file, se ICARO lo invia senza ricodifica.
pub fn video_format(codec: VideoCodec) -> VideoFormat {
    match codec {
        VideoCodec::H264 => VideoFormat::H264,
        VideoCodec::Hevc => VideoFormat::H265,
        VideoCodec::Av1 => VideoFormat::Av1,
    }
}

fn outgoing(p: MediaPacket, epoch: u32) -> OutgoingFrame {
    match p {
        MediaPacket::Video {
            pts_us,
            keyframe,
            data,
            ..
        } => OutgoingFrame {
            track: Track::Video,
            pts_us,
            keyframe,
            epoch,
            data: data.into(),
        },
        MediaPacket::Audio { pts_us, data } => OutgoingFrame {
            track: Track::Audio,
            pts_us,
            keyframe: true,
            epoch,
            data: data.into(),
        },
    }
}

impl From<MediaPacket> for OutgoingFrame {
    fn from(p: MediaPacket) -> Self {
        outgoing(p, 0)
    }
}

/// Il frame come lo riceverebbe uno spettatore senza perdite (per la riproduzione locale).
pub fn as_received(f: &OutgoingFrame) -> ReceivedFrame {
    ReceivedFrame {
        track: f.track,
        pts_us: f.pts_us,
        keyframe: f.keyframe,
        contiguous: true,
        epoch: f.epoch,
        data: f.data.clone(),
    }
}

pub use kaast_net::Viewers;

/// Totali dell'invio.
#[derive(Debug, Default, Clone)]
pub struct BroadcastStats {
    pub video_frames: u64,
    pub audio_frames: u64,
    pub bytes: u64,
}

/// Legge il file fino alla fine e invia ogni frame a tutti gli spettatori al momento giusto.
/// Gli spettatori che si disconnettono vengono tolti dalla lista.
pub fn broadcast(
    source: &mut FileSource,
    viewers: &Viewers,
    speed: f64,
) -> Result<BroadcastStats, MediaError> {
    // Nessuno manda azioni: il canale resta aperto finché serve.
    let (_keep, actions) = std::sync::mpsc::channel();
    Session::new(source, viewers)
        .with_speed(speed)
        .run(&actions, |_| {})
}

/// Riproduzione comune di un file: invio agli spettatori, pausa e salti.
pub struct Session<'a> {
    source: &'a mut FileSource,
    viewers: &'a Viewers,
    speed: f64,
    stay_open: bool,
    local: Option<Sender<PeerEvent>>,
    pacer: Pacer,
    state: PlaybackState,
    /// Pacchetti letti e non ancora inviati.
    pending: VecDeque<MediaPacket>,
    /// Dopo un salto: l'audio prima del keyframe di ripartenza non serve.
    epoch_start_us: i64,
    at_end: bool,
    known_viewers: usize,
    last_state: Instant,
    stats: BroadcastStats,
}

impl<'a> Session<'a> {
    pub fn new(source: &'a mut FileSource, viewers: &'a Viewers) -> Self {
        let duration_us = source.duration_us().unwrap_or(0);
        Self {
            source,
            viewers,
            speed: 1.0,
            stay_open: false,
            local: None,
            pacer: Pacer::new(Instant::now(), 0, SEND_LEAD),
            state: PlaybackState {
                duration_us,
                ..Default::default()
            },
            pending: VecDeque::new(),
            epoch_start_us: i64::MIN,
            at_end: false,
            known_viewers: 0,
            last_state: Instant::now(),
            stats: BroadcastStats::default(),
        }
    }

    /// Velocità di invio (1.0 = tempo reale; i test usano valori più alti).
    pub fn with_speed(mut self, speed: f64) -> Self {
        self.speed = speed;
        self
    }

    /// A fine file resta in pausa in attesa di salti, invece di terminare. La sessione
    /// finisce quando il canale delle azioni si chiude.
    pub fn stay_open(mut self) -> Self {
        self.stay_open = true;
        self
    }

    /// Parte in pausa: la riproduzione inizia con [`Action::Resume`] (o `TogglePause`).
    pub fn start_paused(mut self) -> Self {
        self.state.paused = true;
        self
    }

    /// Manda anche a questo canale tutto quello che riceverebbe uno spettatore (frame e
    /// stato): serve alla riproduzione sul computer di chi ospita.
    pub fn with_local(mut self, local: Sender<PeerEvent>) -> Self {
        self.local = Some(local);
        self
    }

    /// Invia il file finché finisce (o, con [`stay_open`](Self::stay_open), finché
    /// `actions` si chiude). `on_state` riceve ogni nuovo stato della riproduzione.
    pub fn run(
        mut self,
        actions: &Receiver<Action>,
        mut on_state: impl FnMut(&PlaybackState),
    ) -> Result<BroadcastStats, MediaError> {
        self.pacer = Pacer::new(Instant::now(), 0, SEND_LEAD).with_speed(self.speed);
        if self.state.paused {
            self.pacer.pause(Instant::now());
        }
        self.announce(&mut on_state);
        loop {
            // Azioni di chi ospita e richieste degli spettatori.
            loop {
                match actions.try_recv() {
                    Ok(a) => self.apply(a, &mut on_state)?,
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) if self.stay_open => {
                        return Ok(self.stats);
                    }
                    Err(TryRecvError::Disconnected) => break,
                }
            }
            for a in self.viewer_requests() {
                self.apply(a, &mut on_state)?;
            }
            if self.viewers_changed() || self.last_state.elapsed() >= STATE_EVERY {
                self.announce(&mut on_state);
            }

            if self.state.paused || self.at_end {
                if self.at_end && !self.stay_open {
                    return Ok(self.stats);
                }
                self.wait_action(actions, POLL, &mut on_state)?;
                continue;
            }

            if self.pending.is_empty() {
                match self.source.next_packets()? {
                    Some(p) => self.pending.extend(p),
                    None => {
                        self.reach_end(&mut on_state);
                        continue;
                    }
                }
                continue;
            }

            let pts = self.pending.front().expect("pacchetto").pts_us();
            if let Some(wait) = self.pacer.wait_for(pts, Instant::now()) {
                if !wait.is_zero() {
                    self.wait_action(actions, wait.min(POLL), &mut on_state)?;
                    continue;
                }
            }
            let packet = self.pending.pop_front().expect("pacchetto");
            if matches!(packet, MediaPacket::Audio { .. }) && packet.pts_us() < self.epoch_start_us
            {
                continue;
            }
            self.send(outgoing(packet, self.state.epoch));
        }
    }

    fn send(&mut self, frame: OutgoingFrame) {
        match frame.track {
            Track::Video => self.stats.video_frames += 1,
            Track::Audio => self.stats.audio_frames += 1,
        }
        self.stats.bytes += frame.data.len() as u64;
        if let Some(local) = &self.local {
            if local.send(PeerEvent::Frame(as_received(&frame))).is_err() {
                self.local = None;
            }
        }
        let mut list = self.viewers.lock().expect("lista spettatori");
        list.retain(|v| v.send(frame.clone()).is_ok());
        self.known_viewers = list.len();
    }

    /// Aspetta al massimo `timeout` un'azione di chi ospita.
    fn wait_action(
        &mut self,
        actions: &Receiver<Action>,
        timeout: Duration,
        on_state: &mut impl FnMut(&PlaybackState),
    ) -> Result<(), MediaError> {
        match actions.recv_timeout(timeout) {
            Ok(a) => self.apply(a, on_state),
            Err(RecvTimeoutError::Timeout) => Ok(()),
            // Nessuno manda più azioni (la chiusura si gestisce all'inizio del ciclo).
            Err(RecvTimeoutError::Disconnected) => {
                std::thread::sleep(timeout);
                Ok(())
            }
        }
    }

    fn viewer_requests(&self) -> Vec<Action> {
        let list = self.viewers.lock().expect("lista spettatori");
        let mut out = Vec::new();
        for v in list.iter() {
            while let Ok(ev) = v.events().try_recv() {
                if let PeerEvent::Control(Control::Request(a)) = ev {
                    out.push(a);
                }
            }
        }
        out
    }

    fn viewers_changed(&mut self) -> bool {
        let n = self.viewers.lock().expect("lista spettatori").len();
        let changed = n > self.known_viewers;
        self.known_viewers = n;
        changed
    }

    fn position_us(&self) -> i64 {
        self.pacer.position_us(Instant::now())
    }

    /// Manda lo stato attuale a tutti.
    fn announce(&mut self, on_state: &mut impl FnMut(&PlaybackState)) {
        if !self.state.paused && !self.at_end {
            self.state.position_us = self.position_us().max(0);
        }
        self.last_state = Instant::now();
        let msg = Control::State(self.state);
        if let Some(local) = &self.local {
            if local.send(PeerEvent::Control(msg)).is_err() {
                self.local = None;
            }
        }
        let mut list = self.viewers.lock().expect("lista spettatori");
        list.retain(|v| v.control(msg).is_ok());
        self.known_viewers = list.len();
        drop(list);
        on_state(&self.state);
    }

    fn reach_end(&mut self, on_state: &mut impl FnMut(&PlaybackState)) {
        self.at_end = true;
        if self.stay_open {
            let now = Instant::now();
            self.state.position_us = self.pacer.position_us(now).max(0);
            self.pacer.pause(now);
            self.state.paused = true;
            self.announce(on_state);
        }
    }

    fn apply(
        &mut self,
        action: Action,
        on_state: &mut impl FnMut(&PlaybackState),
    ) -> Result<(), MediaError> {
        let now = Instant::now();
        match action {
            Action::TogglePause if self.state.paused => {
                return self.apply(Action::Resume, on_state)
            }
            Action::TogglePause => return self.apply(Action::Pause, on_state),
            Action::Pause if !self.state.paused => {
                self.state.position_us = self.pacer.position_us(now).max(0);
                self.pacer.pause(now);
                self.state.paused = true;
            }
            Action::Resume if self.state.paused => {
                if self.at_end {
                    // A fine film «riprendi» ricomincia dall'inizio.
                    return self.seek(0, on_state, false);
                }
                self.pacer.resume(now);
                self.state.paused = false;
            }
            Action::SeekBy { delta_us } => {
                let from = if self.state.paused {
                    self.state.position_us
                } else {
                    self.position_us()
                };
                return self.seek(from + delta_us, on_state, delta_us > 0);
            }
            Action::SeekTo { position_us } => {
                let forward = position_us > self.state.position_us;
                return self.seek(position_us, on_state, forward);
            }
            Action::Pause | Action::Resume => return Ok(()),
        }
        self.announce(on_state);
        Ok(())
    }

    /// Salta a `target_us` e apre un nuovo tratto. La riproduzione riparte dal keyframe
    /// più vicino (successivo per i salti in avanti, precedente per quelli indietro).
    fn seek(
        &mut self,
        target_us: i64,
        on_state: &mut impl FnMut(&PlaybackState),
        forward: bool,
    ) -> Result<(), MediaError> {
        // Da fine film un salto fa ripartire la riproduzione (la pausa era automatica).
        let restart = self.at_end && self.state.paused;
        let mut target = target_us.max(0);
        if self.state.duration_us > 0 {
            target = target.min(self.state.duration_us);
        }
        if forward {
            self.source.seek_forward(target)?;
        } else {
            self.source.seek(target)?;
        }
        self.pending.clear();
        // Si riparte dal primo keyframe video; l'audio di prima viene scartato.
        let mut keyframe_pts = None;
        let mut scanned = 0;
        while keyframe_pts.is_none() && scanned < SEEK_SCAN_PACKETS {
            let Some(packets) = self.source.next_packets()? else {
                break;
            };
            scanned += 1;
            for p in packets {
                match &p {
                    MediaPacket::Video {
                        keyframe: true,
                        pts_us,
                        ..
                    } if keyframe_pts.is_none() => {
                        keyframe_pts = Some(*pts_us);
                        self.pending.push_back(p);
                    }
                    MediaPacket::Video { .. } if keyframe_pts.is_none() => {}
                    _ => self.pending.push_back(p),
                }
            }
        }
        let now = Instant::now();
        self.state.epoch = self.state.epoch.wrapping_add(1);
        match keyframe_pts {
            Some(kf) => {
                self.at_end = false;
                self.epoch_start_us = kf;
                self.pacer.seek(now, kf);
                self.state.position_us = kf;
                if restart {
                    self.pacer.resume(now);
                    self.state.paused = false;
                }
            }
            None => {
                // Oltre l'ultimo keyframe: è la fine del film.
                self.pending.clear();
                self.at_end = true;
                self.state.position_us = target;
                self.pacer.seek(now, target);
                if self.stay_open && !self.state.paused {
                    self.pacer.pause(now);
                    self.state.paused = true;
                }
            }
        }
        self.announce(on_state);
        Ok(())
    }
}
