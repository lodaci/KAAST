use std::io::ErrorKind;
use std::net::{SocketAddr, UdpSocket};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use str0m::change::{SdpAnswer, SdpOffer, SdpPendingOffer};
use str0m::channel::ChannelId;
use str0m::format::Codec;
use str0m::media::{Direction, MediaKind, MediaTime, Mid};
use str0m::net::{Protocol, Receive};
use str0m::rtp::{Extension, ExtensionSerializer, ExtensionValues};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc};

use crate::pacing::Pacer;
use crate::turn::{Incoming, TurnClient};
use crate::{
    init_crypto, Control, NetError, OutgoingFrame, PeerConfig, PeerEvent, ReceivedFrame, Track,
    VideoFormat,
};

/// I timestamp RTP non possono essere negativi: tutto viene spostato di 10 s.
const RTP_OFFSET_US: i64 = 10_000_000;
/// Attesa massima tra due controlli del socket e dei comandi.
const POLL_SLICE: Duration = Duration::from_micros(500);
/// Attesa massima per ogni server STUN.
const STUN_TIMEOUT: Duration = Duration::from_millis(700);
/// Attesa massima per ogni server TURN.
const TURN_TIMEOUT: Duration = Duration::from_millis(1500);
/// Tempo concesso dopo la chiusura per spedire i pacchetti ancora in coda.
const CLOSE_GRACE: Duration = Duration::from_millis(300);
/// Pacchetti video trattenuti per i reinvii: un keyframe 4K occupa centinaia di pacchetti.
const VIDEO_SEND_BUFFER: usize = 8_000;
/// Dopo un salto il timestamp RTP riparte poco più avanti dell'ultimo inviato, così resta
/// crescente anche tornando indietro nel film (str0m e chi riceve se lo aspettano).
const EPOCH_RTP_GAP_US: i64 = 1_000_000;
/// Nome del canale dati per i messaggi di controllo.
const CONTROL_CHANNEL: &str = "kaast-control";

/// Il tempo di presentazione viaggia in un'estensione dell'header RTP.
///
/// Il timestamp RTP deve crescere nell'ordine di invio (ordine di decodifica), altrimenti
/// str0m riordina i frame per timestamp e i B-frame arriverebbero nell'ordine sbagliato
/// per il decoder. Per questo il timestamp RTP è solo crescente e il PTS vero sta qui,
/// insieme al tratto di riproduzione (8 byte di PTS, poi 4 di tratto; gli host
/// precedenti mandano solo il PTS).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PresentationTime {
    pts_us: i64,
    epoch: u32,
}

#[derive(Debug)]
struct PresentationTimeSerializer;

impl ExtensionSerializer for PresentationTimeSerializer {
    fn write_to(&self, buf: &mut [u8], ev: &ExtensionValues) -> usize {
        match ev.user_values.get::<PresentationTime>() {
            Some(v) if buf.len() >= 12 => {
                buf[..8].copy_from_slice(&v.pts_us.to_be_bytes());
                buf[8..12].copy_from_slice(&v.epoch.to_be_bytes());
                12
            }
            _ => 0,
        }
    }

    fn parse_value(&self, buf: &[u8], ev: &mut ExtensionValues) -> bool {
        let Some(bytes) = buf.get(..8) else {
            return false;
        };
        let epoch = buf
            .get(8..12)
            .map_or(0, |b| u32::from_be_bytes(b.try_into().expect("4 byte")));
        ev.user_values.set(PresentationTime {
            pts_us: i64::from_be_bytes(bytes.try_into().expect("8 byte")),
            epoch,
        });
        true
    }

    fn is_audio(&self) -> bool {
        true
    }

    fn is_video(&self) -> bool {
        true
    }
}

const PTS_EXTENSION_ID: u8 = 12;
const PTS_EXTENSION_URI: &str = "urn:kaast:presentation-time-us";

/// Chi riceve accetta tutti i codec video: sceglie l'host, nell'offerta.
fn build_rtc(cfg: &PeerConfig, receiving: bool) -> Rtc {
    init_crypto();
    let mut b = Rtc::builder()
        .clear_codecs()
        .set_send_buffer_video(VIDEO_SEND_BUFFER)
        // 10 s di pacchetti Opus (il predefinito è 50, cioè 1 s).
        .set_send_buffer_audio(500)
        .set_stats_interval(crate::stats::enabled().then_some(crate::stats::INTERVAL))
        .set_extension(
            PTS_EXTENSION_ID,
            Extension::with_serializer(PTS_EXTENSION_URI, PresentationTimeSerializer),
        );
    if cfg.audio {
        b = b.enable_opus(true, false);
    }
    if receiving {
        return b
            .enable_h264(true)
            .enable_h265(true)
            .enable_av1(true)
            .build(Instant::now());
    }
    b = match cfg.video {
        Some(VideoFormat::H264) => b.enable_h264(true),
        Some(VideoFormat::H265) => b.enable_h265(true),
        Some(VideoFormat::Av1) => b.enable_av1(true),
        None => b,
    };
    b.build(Instant::now())
}

/// Socket della connessione con i suoi candidati ICE già aggiunti a `rtc`.
struct Transport {
    socket: UdpSocket,
    turn: Option<TurnClient>,
}

fn bind(cfg: &PeerConfig, rtc: &mut Rtc) -> Result<Transport, NetError> {
    let socket = UdpSocket::bind(SocketAddr::new(cfg.bind_ip, 0))?;
    // I buffer predefiniti (su Windows anche solo 8-64 KB) non reggono i picchi di un
    // keyframe: pacchetti persi già in rete locale. Il sistema può ridurli, non è un errore.
    let sock = socket2::SockRef::from(&socket);
    let _ = sock.set_recv_buffer_size(4 << 20);
    let _ = sock.set_send_buffer_size(1 << 20);
    let addr = socket.local_addr()?;
    let add = |rtc: &mut Rtc, c: Result<Candidate, _>, what: &str| match c {
        Ok(c) => {
            rtc.add_local_candidate(c);
            true
        }
        Err(e) => {
            tracing::warn!(error = %e, "candidato {what} non valido");
            false
        }
    };
    if !cfg.relay_only {
        let candidate =
            Candidate::host(addr, "udp").map_err(|e| NetError::Candidate(e.to_string()))?;
        rtc.add_local_candidate(candidate);
    }
    // Indirizzo pubblico visto da Internet: permette il collegamento diretto attraverso il router.
    let mut public = None;
    if !cfg.relay_only && !cfg.stun_servers.is_empty() {
        public = crate::stun::public_address(&socket, &cfg.stun_servers, STUN_TIMEOUT);
        match public {
            Some(p) if p != addr => {
                tracing::info!(public = %p, local = %addr, "indirizzo pubblico trovato con STUN");
                add(rtc, Candidate::server_reflexive(p, addr, "udp"), "STUN");
            }
            Some(_) => {}
            None => tracing::warn!("nessun server STUN ha risposto"),
        }
    }
    // Relay: l'ultima risorsa quando nessun collegamento diretto riesce.
    let mut turn = None;
    if let Some(creds) = &cfg.turn {
        match crate::turn::allocate(&socket, creds, TURN_TIMEOUT) {
            Some(a) => {
                tracing::info!(relay = %a.relayed, "relay TURN pronto");
                // Il server TURN vede anche l'indirizzo pubblico: utile se lo STUN non ha risposto.
                if let (None, Some(mapped), false) = (public, a.mapped, cfg.relay_only) {
                    if mapped != addr {
                        add(
                            rtc,
                            Candidate::server_reflexive(mapped, addr, "udp"),
                            "STUN",
                        );
                    }
                }
                if add(rtc, Candidate::relayed(a.relayed, addr, "udp"), "TURN") {
                    turn = Some(a.client);
                }
            }
            None => tracing::warn!("relay TURN non disponibile"),
        }
    }
    if cfg.relay_only && turn.is_none() {
        return Err(NetError::Candidate(
            "relay TURN richiesto ma non disponibile".into(),
        ));
    }
    Ok(Transport { socket, turn })
}

/// Offerta dell'host per uno spettatore, in attesa della risposta.
pub struct SenderOffer {
    rtc: Rtc,
    transport: Transport,
    pending: SdpPendingOffer,
    video_mid: Option<Mid>,
    audio_mid: Option<Mid>,
    sdp: String,
}

impl SenderOffer {
    pub fn new(cfg: &PeerConfig) -> Result<Self, NetError> {
        let mut rtc = build_rtc(cfg, false);
        let transport = bind(cfg, &mut rtc)?;
        let mut change = rtc.sdp_api();
        let video_mid = cfg
            .video
            .map(|_| change.add_media(MediaKind::Video, Direction::SendOnly, None, None, None));
        let audio_mid = cfg
            .audio
            .then(|| change.add_media(MediaKind::Audio, Direction::SendOnly, None, None, None));
        // Affidabile e in ordine: pausa, salti e richieste degli spettatori.
        change.add_channel(CONTROL_CHANNEL.into());
        let (offer, pending) = change.apply().expect("almeno una traccia nell'offerta");
        Ok(Self {
            rtc,
            transport,
            pending,
            video_mid,
            audio_mid,
            sdp: offer.to_sdp_string(),
        })
    }

    /// Testo SDP da inviare allo spettatore.
    pub fn sdp(&self) -> &str {
        &self.sdp
    }

    /// Applica la risposta e avvia la connessione in un thread dedicato.
    pub fn accept(mut self, answer_sdp: &str) -> Result<SenderPeer, NetError> {
        let answer = SdpAnswer::from_sdp_string(answer_sdp)?;
        self.rtc.sdp_api().accept_answer(self.pending, answer)?;
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (evt_tx, evt_rx) = mpsc::channel();
        let state = LoopState::sender(self.video_mid, self.audio_mid);
        let thread = std::thread::Builder::new()
            .name("kaast-sender".into())
            .spawn(move || run(self.rtc, self.transport, cmd_rx, evt_tx, state))?;
        Ok(SenderPeer {
            commands: cmd_tx,
            events: evt_rx,
            thread: Some(thread),
        })
    }
}

/// Connessione dell'host verso uno spettatore.
pub struct SenderPeer {
    commands: Sender<Command>,
    events: Receiver<PeerEvent>,
    thread: Option<JoinHandle<Result<(), NetError>>>,
}

impl SenderPeer {
    /// Mette in coda un frame. Prima della connessione i frame vengono scartati,
    /// e il video riparte sempre da un keyframe.
    pub fn send(&self, frame: OutgoingFrame) -> Result<(), NetError> {
        self.commands
            .send(Command::Send(frame))
            .map_err(|_| NetError::Closed)
    }

    pub fn events(&self) -> &Receiver<PeerEvent> {
        &self.events
    }

    /// Invia un messaggio sul canale di controllo (appena è aperto).
    pub fn control(&self, msg: Control) -> Result<(), NetError> {
        self.commands
            .send(Command::Control(msg))
            .map_err(|_| NetError::Closed)
    }

    pub fn close(mut self) -> Result<(), NetError> {
        let _ = self.commands.send(Command::Close);
        self.thread
            .take()
            .map(|t| t.join().unwrap_or(Err(NetError::Closed)))
            .unwrap_or(Ok(()))
    }
}

impl Drop for SenderPeer {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Close);
    }
}

/// Connessione di uno spettatore verso l'host.
pub struct ReceiverPeer {
    commands: Sender<Command>,
    events: Receiver<PeerEvent>,
    thread: Option<JoinHandle<Result<(), NetError>>>,
}

impl ReceiverPeer {
    /// Accetta l'offerta dell'host. Restituisce la connessione e la risposta SDP da rimandare.
    pub fn accept(cfg: &PeerConfig, offer_sdp: &str) -> Result<(Self, String), NetError> {
        let mut rtc = build_rtc(cfg, true);
        let transport = bind(cfg, &mut rtc)?;
        let offer = SdpOffer::from_sdp_string(offer_sdp)?;
        let answer = rtc.sdp_api().accept_offer(offer)?;
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (evt_tx, evt_rx) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("kaast-receiver".into())
            .spawn(move || run(rtc, transport, cmd_rx, evt_tx, LoopState::receiver()))?;
        Ok((
            Self {
                commands: cmd_tx,
                events: evt_rx,
                thread: Some(thread),
            },
            answer.to_sdp_string(),
        ))
    }

    pub fn events(&self) -> &Receiver<PeerEvent> {
        &self.events
    }

    /// Chiede all'host un keyframe (dopo una perdita di pacchetti).
    pub fn request_keyframe(&self) {
        let _ = self.commands.send(Command::RequestKeyframe);
    }

    /// Invia messaggi di controllo all'host anche da altri thread (ad esempio la finestra).
    pub fn controller(&self) -> ControlSender {
        ControlSender(self.commands.clone())
    }

    pub fn close(mut self) -> Result<(), NetError> {
        let _ = self.commands.send(Command::Close);
        self.thread
            .take()
            .map(|t| t.join().unwrap_or(Err(NetError::Closed)))
            .unwrap_or(Ok(()))
    }
}

impl Drop for ReceiverPeer {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Close);
    }
}

enum Command {
    Send(OutgoingFrame),
    Control(Control),
    RequestKeyframe,
    Close,
}

/// Invia messaggi sul canale di controllo di una connessione; si può clonare.
#[derive(Clone)]
pub struct ControlSender(Sender<Command>);

impl ControlSender {
    pub fn send(&self, msg: Control) -> Result<(), NetError> {
        self.0
            .send(Command::Control(msg))
            .map_err(|_| NetError::Closed)
    }
}

struct LoopState {
    video_mid: Option<Mid>,
    audio_mid: Option<Mid>,
    connected: bool,
    waiting_keyframe: bool,
    start: Instant,
    /// Ultimo timestamp RTP video inviato (90 kHz), per tenerlo crescente.
    last_video_rtp: Option<u64>,
    /// Frame video in ricomposizione: str0m può consegnare un'unità di accesso in più
    /// parti con lo stesso timestamp (ad esempio i parametri HEVC separati dall'immagine).
    pending_video: Option<(MediaTime, ReceivedFrame, Instant)>,
    /// Canale di controllo, quando è aperto.
    channel: Option<ChannelId>,
    /// Messaggi di controllo in attesa dell'apertura del canale.
    pending_controls: Vec<Control>,
    /// Tratto di riproduzione dell'ultimo frame inviato.
    epoch: u32,
    /// Spostamento (µs) tra PTS e timestamp RTP nel tratto attuale.
    rtp_shift_us: i64,
    /// Massimo timestamp RTP inviato, in µs.
    last_rtp_us: i64,
}

impl LoopState {
    fn sender(video_mid: Option<Mid>, audio_mid: Option<Mid>) -> Self {
        Self {
            video_mid,
            audio_mid,
            connected: false,
            waiting_keyframe: true,
            start: Instant::now(),
            last_video_rtp: None,
            pending_video: None,
            channel: None,
            pending_controls: Vec::new(),
            epoch: 0,
            rtp_shift_us: RTP_OFFSET_US,
            last_rtp_us: 0,
        }
    }

    fn receiver() -> Self {
        Self {
            video_mid: None,
            audio_mid: None,
            connected: false,
            waiting_keyframe: false,
            start: Instant::now(),
            last_video_rtp: None,
            pending_video: None,
            channel: None,
            pending_controls: Vec::new(),
            epoch: 0,
            rtp_shift_us: RTP_OFFSET_US,
            last_rtp_us: 0,
        }
    }
}

fn run(
    mut rtc: Rtc,
    transport: Transport,
    commands: Receiver<Command>,
    events: Sender<PeerEvent>,
    mut state: LoopState,
) -> Result<(), NetError> {
    let Transport { socket, mut turn } = transport;
    let mut buf = vec![0u8; 2000];
    let local = socket.local_addr()?;
    // Messaggi di controllo TURN da spedire al server (permessi, rinnovi).
    let mut turn_out: Vec<Vec<u8>> = Vec::new();
    let send = |data: &[u8], to: SocketAddr| {
        if let Err(e) = socket.send_to(data, to) {
            tracing::debug!("invio UDP non riuscito: {e}");
        }
    };
    // Socket non bloccante e attese brevi con `thread::sleep`: su Windows il timeout di
    // lettura del socket ha una risoluzione di ~15 ms, troppo grossolana per il ritmo
    // di invio di str0m (l'audio restava indietro e veniva scartato).
    socket.set_nonblocking(true)?;
    // Dopo la chiusura si continua per poco a spedire quello che str0m ha ancora in coda.
    let mut closing: Option<Instant> = None;
    // Pacchetti di str0m, distribuiti nel tempo invece che a raffica.
    let mut pacer = Pacer::new(Instant::now());
    let mut stats = crate::stats::Collector::new();
    loop {
        // Svuota l'output di str0m fino al prossimo timeout.
        let rtc_timeout = loop {
            match rtc.poll_output()? {
                Output::Timeout(t) => break t,
                Output::Transmit(t) => match turn.as_mut() {
                    // Dal candidato relay: il pacchetto va incapsulato e spedito al server.
                    Some(tc) if t.source == tc.relayed() => {
                        let now = Instant::now();
                        let wrapped = tc.wrap(now, t.destination, &t.contents, &mut turn_out);
                        let server = tc.server();
                        for m in turn_out.drain(..) {
                            send(&m, server);
                        }
                        pacer.push(now, wrapped, server);
                    }
                    _ => pacer.push(Instant::now(), t.contents.to_vec(), t.destination),
                },
                Output::Event(Event::PeerStats(s)) => {
                    let view = crate::stats::LoopView {
                        relay: turn.as_ref().map(|tc| tc.relayed()),
                        pacer_queue_max: pacer.take_queue_max(),
                        pacer_rate_kbps: pacer.rate_kbps(),
                    };
                    stats.peer(&s, view);
                }
                Output::Event(Event::MediaEgressStats(s)) => {
                    let video = Some(s.mid) == state.video_mid;
                    stats.egress(&s, video);
                }
                Output::Event(Event::MediaIngressStats(s)) => {
                    let video = Some(s.mid) == state.video_mid;
                    stats.ingress(&s, video);
                }
                Output::Event(e) => {
                    if !handle_event(e, &mut state, &events) {
                        return Ok(());
                    }
                    write_controls(&mut rtc, &mut state);
                }
            }
        };

        let mut timeout = rtc_timeout;
        if let Some(next) = pacer.drain(Instant::now(), |data, to| send(data, to)) {
            timeout = timeout.min(next);
        }

        // Rinnovi e ritrasmissioni del relay.
        if let Some(tc) = turn.as_mut() {
            let now = Instant::now();
            if tc.next_timeout() <= now {
                tc.poll(now, &mut turn_out);
                let server = tc.server();
                for m in turn_out.drain(..) {
                    send(&m, server);
                }
            }
            timeout = timeout.min(tc.next_timeout());
        }

        // Un frame video in attesa da più di 30 ms è completo: nessuna parte nuova è arrivata.
        if state
            .pending_video
            .as_ref()
            .is_some_and(|(_, _, t)| t.elapsed() > Duration::from_millis(30))
            && !flush_video(&mut state, &events)
        {
            return Ok(());
        }

        // Una mutazione alla volta: comando dell'applicazione, pacchetto o timeout.
        if let Some(deadline) = closing {
            if Instant::now() >= deadline {
                rtc.disconnect();
                // Libera subito il relay sul server invece di aspettarne la scadenza.
                if let Some(tc) = &turn {
                    send(&tc.release(), tc.server());
                }
                return Ok(());
            }
        } else {
            match commands.try_recv() {
                Ok(Command::Close) | Err(TryRecvError::Disconnected) => {
                    flush_video(&mut state, &events);
                    closing = Some(Instant::now() + CLOSE_GRACE);
                }
                Ok(Command::Send(frame)) => {
                    write_frame(&mut rtc, &mut state, frame)?;
                    continue;
                }
                Ok(Command::Control(msg)) => {
                    // Se il canale non si apre, si tengono solo gli ultimi messaggi.
                    if state.pending_controls.len() >= 32 {
                        state.pending_controls.remove(0);
                    }
                    state.pending_controls.push(msg);
                    write_controls(&mut rtc, &mut state);
                    continue;
                }
                Ok(Command::RequestKeyframe) => {
                    if let Some(mid) = state.video_mid {
                        if let Some(mut w) = rtc.writer(mid) {
                            let _ =
                                w.request_keyframe(None, str0m::media::KeyframeRequestKind::Pli);
                        }
                    }
                    continue;
                }
                Err(TryRecvError::Empty) => {}
            }
        }

        buf.resize(2000, 0);
        let input = match socket.recv_from(&mut buf) {
            Ok((n, source)) => {
                buf.truncate(n);
                let now = Instant::now();
                let (source, destination, range) = match turn.as_mut() {
                    Some(tc) => match tc.handle(now, source, &buf, &mut turn_out) {
                        Incoming::Data { peer, range } => (peer, tc.relayed(), range),
                        Incoming::Handled => {
                            let server = tc.server();
                            for m in turn_out.drain(..) {
                                send(&m, server);
                            }
                            continue;
                        }
                        Incoming::NotTurn => (source, local, 0..n),
                    },
                    None => (source, local, 0..n),
                };
                match buf[range].try_into() {
                    Ok(contents) => Input::Receive(
                        now,
                        Receive {
                            proto: Protocol::Udp,
                            source,
                            destination,
                            contents,
                        },
                    ),
                    Err(_) => continue,
                }
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                let now = Instant::now();
                if now < timeout {
                    std::thread::sleep((timeout - now).min(POLL_SLICE));
                    continue;
                }
                Input::Timeout(now)
            }
            // Su Windows un ICMP "porta non raggiungibile" arriva come errore di lettura:
            // non riguarda questa connessione, si ignora.
            Err(e) if e.kind() == ErrorKind::ConnectionReset => continue,
            Err(e) => return Err(e.into()),
        };
        rtc.handle_input(input)?;
    }
}

/// Consegna il frame video in attesa. Restituisce `false` se nessuno ascolta più.
fn flush_video(state: &mut LoopState, events: &Sender<PeerEvent>) -> bool {
    match state.pending_video.take() {
        Some((_, frame, _)) => events.send(PeerEvent::Frame(frame)).is_ok(),
        None => true,
    }
}

/// Restituisce `false` quando la connessione è terminata.
fn handle_event(event: Event, state: &mut LoopState, events: &Sender<PeerEvent>) -> bool {
    match event {
        Event::Connected => {
            state.connected = true;
            let _ = events.send(PeerEvent::Connected);
        }
        Event::IceConnectionStateChange(IceConnectionState::Disconnected) => {
            flush_video(state, events);
            let _ = events.send(PeerEvent::Disconnected);
            return false;
        }
        Event::MediaAdded(m) => match m.kind {
            MediaKind::Video => state.video_mid = Some(m.mid),
            MediaKind::Audio => state.audio_mid = Some(m.mid),
        },
        Event::KeyframeRequest(_) => {
            let _ = events.send(PeerEvent::KeyframeRequested);
        }
        Event::ChannelOpen(id, label) if label == CONTROL_CHANNEL => state.channel = Some(id),
        Event::ChannelClose(id) if state.channel == Some(id) => state.channel = None,
        Event::ChannelData(d) if state.channel == Some(d.id) => match Control::decode(&d.data) {
            Some(msg) => return events.send(PeerEvent::Control(msg)).is_ok(),
            None => tracing::debug!("messaggio di controllo non riconosciuto"),
        },
        Event::MediaData(d) => {
            let track = if d.params.spec().codec.is_audio() {
                Track::Audio
            } else {
                Track::Video
            };
            let (pts_us, epoch) = match d.ext_vals.user_values.get::<PresentationTime>() {
                Some(p) => (p.pts_us, p.epoch),
                None => (
                    d.time.rebase(str0m::media::Frequency::MICROS).numer() as i64 - RTP_OFFSET_US,
                    0,
                ),
            };
            let keyframe = d.is_keyframe();
            let frame = ReceivedFrame {
                track,
                pts_us,
                keyframe,
                contiguous: d.contiguous,
                epoch,
                data: d.data,
            };
            if track == Track::Audio {
                return events.send(PeerEvent::Frame(frame)).is_ok();
            }
            // Stesso timestamp del frame in attesa: è un'altra parte della stessa unità di accesso.
            if let Some((time, pending, _)) = state.pending_video.as_mut() {
                if *time == d.time {
                    let mut joined = Vec::with_capacity(pending.data.len() + frame.data.len());
                    joined.extend_from_slice(&pending.data);
                    joined.extend_from_slice(&frame.data);
                    pending.data = joined.into();
                    pending.keyframe |= frame.keyframe;
                    pending.contiguous &= frame.contiguous;
                    return true;
                }
            }
            if !flush_video(state, events) {
                return false;
            }
            state.pending_video = Some((d.time, frame, Instant::now()));
        }
        _ => {}
    }
    true
}

fn write_frame(rtc: &mut Rtc, state: &mut LoopState, frame: OutgoingFrame) -> Result<(), NetError> {
    if !state.connected {
        return Ok(());
    }
    let mid = match frame.track {
        Track::Video => {
            if state.waiting_keyframe && !frame.keyframe {
                return Ok(());
            }
            state.waiting_keyframe = false;
            state.video_mid
        }
        Track::Audio => state.audio_mid,
    };
    let Some(mid) = mid else { return Ok(()) };
    let Some(writer) = rtc.writer(mid) else {
        return Ok(());
    };
    let Some(pt) = writer
        .payload_params()
        .find(|p| p.spec().codec != Codec::Rtx)
        .map(|p| p.pt())
    else {
        return Ok(());
    };
    if frame.epoch != state.epoch {
        // Salto: il nuovo tratto riparte poco dopo l'ultimo timestamp inviato.
        state.epoch = frame.epoch;
        state.rtp_shift_us = state.last_rtp_us + EPOCH_RTP_GAP_US - frame.pts_us;
    }
    let us = (frame.pts_us + state.rtp_shift_us).max(0);
    state.last_rtp_us = state.last_rtp_us.max(us);
    let us = us as u64;
    let time = match frame.track {
        Track::Video => {
            // Crescente nell'ordine di decodifica, anche con i B-frame.
            let rtp = us * 9 / 100;
            let rtp = state.last_video_rtp.map_or(rtp, |last| rtp.max(last + 1));
            state.last_video_rtp = Some(rtp);
            MediaTime::from_90khz(rtp)
        }
        Track::Audio => MediaTime::new(us * 48 / 1000, str0m::media::Frequency::FORTY_EIGHT_KHZ),
    };
    // str0m ordina i pacchetti in uscita per wallclock: deve seguire l'ordine di invio come il
    // timestamp RTP, quindi si ricava da quello e non dal PTS.
    let wallclock = state.start + Duration::from(time);
    let writer = writer.user_extension_value(PresentationTime {
        pts_us: frame.pts_us,
        epoch: frame.epoch,
    });
    writer.write(pt, wallclock, time, frame.data)?;
    Ok(())
}

/// Spedisce i messaggi di controllo in attesa, se il canale è aperto.
fn write_controls(rtc: &mut Rtc, state: &mut LoopState) {
    let Some(id) = state.channel else { return };
    if state.pending_controls.is_empty() {
        return;
    }
    let Some(mut channel) = rtc.channel(id) else {
        return;
    };
    for msg in state.pending_controls.drain(..) {
        if let Err(e) = channel.write(false, &msg.encode()) {
            tracing::warn!(error = %e, "messaggio di controllo non inviato");
        }
    }
}
