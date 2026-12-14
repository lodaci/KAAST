//! Client TURN minimo (RFC 8656, solo UDP): quando host e spettatore non riescono a
//! collegarsi direttamente (router o reti aziendali restrittivi), il traffico passa da
//! un server relay. Il server assegna un indirizzo pubblico ("relayed") che diventa un
//! candidato ICE: str0m lo usa solo se nessun collegamento diretto funziona.
//!
//! I pacchetti verso l'altro capo partono come indicazioni Send e arrivano come
//! indicazioni Data, tutto sullo stesso socket UDP della connessione.
//! Le credenziali sono quelle a scadenza del server delle stanze (coturn con
//! `use-auth-secret`), oppure fisse da `KAAST_TURN`.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::time::{Duration, Instant};

use hmac::{Hmac, Mac};
use md5::{Digest, Md5};
use sha1::Sha1;

pub use kaast_core::signal::TurnCredentials;

use crate::stun::{decode_address, rand_bytes, MAGIC_COOKIE};

const ALLOCATE: u16 = 0x0003;
const REFRESH: u16 = 0x0004;
const SEND: u16 = 0x0006;
const DATA: u16 = 0x0007;
const CREATE_PERMISSION: u16 = 0x0008;

const CLASS_INDICATION: u16 = 0x0010;
const CLASS_SUCCESS: u16 = 0x0100;
const CLASS_ERROR: u16 = 0x0110;
const CLASS_MASK: u16 = 0x0110;

const ATTR_USERNAME: u16 = 0x0006;
const ATTR_MESSAGE_INTEGRITY: u16 = 0x0008;
const ATTR_ERROR_CODE: u16 = 0x0009;
const ATTR_LIFETIME: u16 = 0x000D;
const ATTR_XOR_PEER_ADDRESS: u16 = 0x0012;
const ATTR_DATA: u16 = 0x0013;
const ATTR_REALM: u16 = 0x0014;
const ATTR_NONCE: u16 = 0x0015;
const ATTR_XOR_RELAYED_ADDRESS: u16 = 0x0016;
const ATTR_REQUESTED_TRANSPORT: u16 = 0x0019;
const ATTR_XOR_MAPPED_ADDRESS: u16 = 0x0020;

const UDP: u8 = 17;
/// Durata dei permessi stabilita dal protocollo.
const PERMISSION_LIFETIME: Duration = Duration::from_secs(300);
/// Margine con cui si rinnovano allocazione e permessi prima della scadenza.
const RENEW_MARGIN: Duration = Duration::from_secs(60);
/// Ritrasmissione delle richieste senza risposta (UDP può perderle).
const RETRANSMIT: Duration = Duration::from_millis(500);

/// Credenziali TURN fisse da `KAAST_TURN` (`utente:password@host:porta`), se presenti.
pub fn configured_server() -> Option<TurnCredentials> {
    let value = std::env::var("KAAST_TURN").ok()?;
    let (auth, host) = value.trim().rsplit_once('@')?;
    let (username, credential) = auth.split_once(':')?;
    Some(TurnCredentials {
        urls: vec![host.to_owned()],
        username: username.to_owned(),
        credential: credential.to_owned(),
    })
}

/// `turn:host:porta?transport=udp` → `host:porta` (porta 3478 se manca).
/// Restituisce `None` per gli indirizzi che questo client non sa usare (`turns:`, TCP).
pub(crate) fn server_address(url: &str) -> Option<String> {
    if url.starts_with("turns:") || url.contains("transport=tcp") {
        return None;
    }
    let rest = url.strip_prefix("turn:").unwrap_or(url);
    let host = rest.split('?').next()?;
    if host.is_empty() {
        return None;
    }
    // IPv6 tra parentesi quadre oppure host con porta.
    let has_port = match host.rfind(']') {
        Some(end) => host[end..].contains(':'),
        None => host.contains(':'),
    };
    Some(if has_port {
        host.to_owned()
    } else {
        format!("{host}:3478")
    })
}

/// Messaggio STUN in costruzione.
struct MessageBuilder {
    buf: Vec<u8>,
}

impl MessageBuilder {
    fn new(kind: u16, transaction: &[u8; 12]) -> Self {
        let mut buf = Vec::with_capacity(128);
        buf.extend_from_slice(&kind.to_be_bytes());
        buf.extend_from_slice(&[0, 0]);
        buf.extend_from_slice(&MAGIC_COOKIE.to_be_bytes());
        buf.extend_from_slice(transaction);
        Self { buf }
    }

    fn attr(mut self, kind: u16, value: &[u8]) -> Self {
        self.buf.extend_from_slice(&kind.to_be_bytes());
        self.buf
            .extend_from_slice(&(value.len() as u16).to_be_bytes());
        self.buf.extend_from_slice(value);
        let pad = value.len().div_ceil(4) * 4 - value.len();
        self.buf.extend(std::iter::repeat_n(0, pad));
        self.set_length(self.buf.len() - 20);
        self
    }

    fn set_length(&mut self, len: usize) {
        self.buf[2..4].copy_from_slice(&(len as u16).to_be_bytes());
    }

    /// Chiude il messaggio con MESSAGE-INTEGRITY (HMAC-SHA1 con la chiave lunga).
    fn sign(mut self, key: &[u8]) -> Vec<u8> {
        // La lunghezza nell'intestazione deve già includere l'attributo di integrità.
        self.set_length(self.buf.len() - 20 + 24);
        let mut mac = Hmac::<Sha1>::new_from_slice(key).expect("HMAC accetta ogni chiave");
        mac.update(&self.buf);
        let digest = mac.finalize().into_bytes();
        self.buf
            .extend_from_slice(&ATTR_MESSAGE_INTEGRITY.to_be_bytes());
        self.buf.extend_from_slice(&20u16.to_be_bytes());
        self.buf.extend_from_slice(&digest);
        self.buf
    }

    fn finish(self) -> Vec<u8> {
        self.buf
    }
}

fn xor_address(addr: SocketAddr, transaction: &[u8; 12]) -> Vec<u8> {
    let cookie = MAGIC_COOKIE.to_be_bytes();
    let port = addr.port() ^ (MAGIC_COOKIE >> 16) as u16;
    let mut v = Vec::with_capacity(20);
    match addr.ip() {
        IpAddr::V4(ip) => {
            v.extend_from_slice(&[0, 0x01]);
            v.extend_from_slice(&port.to_be_bytes());
            v.extend(ip.octets().iter().zip(cookie).map(|(b, k)| b ^ k));
        }
        IpAddr::V6(ip) => {
            v.extend_from_slice(&[0, 0x02]);
            v.extend_from_slice(&port.to_be_bytes());
            let key = cookie.iter().chain(transaction.iter());
            v.extend(ip.octets().iter().zip(key).map(|(b, k)| b ^ k));
        }
    }
    v
}

/// Messaggio STUN ricevuto.
struct Message<'a> {
    kind: u16,
    transaction: [u8; 12],
    attrs: Vec<(u16, &'a [u8])>,
}

impl<'a> Message<'a> {
    fn parse(buf: &'a [u8]) -> Option<Self> {
        if buf.len() < 20 || buf[0] & 0xC0 != 0 || buf[4..8] != MAGIC_COOKIE.to_be_bytes() {
            return None;
        }
        let len = usize::from(u16::from_be_bytes([buf[2], buf[3]]));
        let body = buf.get(20..20 + len)?;
        let mut attrs = Vec::new();
        let mut i = 0;
        while i + 4 <= body.len() {
            let kind = u16::from_be_bytes([body[i], body[i + 1]]);
            let alen = usize::from(u16::from_be_bytes([body[i + 2], body[i + 3]]));
            attrs.push((kind, body.get(i + 4..i + 4 + alen)?));
            i += 4 + alen.div_ceil(4) * 4;
        }
        Some(Self {
            kind: u16::from_be_bytes([buf[0], buf[1]]),
            transaction: buf[8..20].try_into().ok()?,
            attrs,
        })
    }

    fn method(&self) -> u16 {
        self.kind & !CLASS_MASK
    }

    fn class(&self) -> u16 {
        self.kind & CLASS_MASK
    }

    fn get(&self, kind: u16) -> Option<&'a [u8]> {
        self.attrs.iter().find(|(k, _)| *k == kind).map(|(_, v)| *v)
    }

    fn address(&self, kind: u16) -> Option<SocketAddr> {
        decode_address(self.get(kind)?, Some(&self.transaction))
    }

    fn error_code(&self) -> Option<u16> {
        let v = self.get(ATTR_ERROR_CODE)?;
        (v.len() >= 4).then(|| u16::from(v[2] & 0x7) * 100 + u16::from(v[3]))
    }

    fn lifetime(&self) -> Option<Duration> {
        let v: [u8; 4] = self.get(ATTR_LIFETIME)?.try_into().ok()?;
        Some(Duration::from_secs(u32::from_be_bytes(v).into()))
    }
}

/// Credenziali di lunga durata (RFC 8489 §9.2): chiave = MD5(utente:realm:password).
struct Auth {
    username: String,
    realm: Vec<u8>,
    nonce: Vec<u8>,
    key: [u8; 16],
}

impl Auth {
    fn new(username: &str, password: &str, realm: &[u8], nonce: &[u8]) -> Self {
        let mut h = Md5::new();
        h.update(username.as_bytes());
        h.update(b":");
        h.update(realm);
        h.update(b":");
        h.update(password.as_bytes());
        Self {
            username: username.to_owned(),
            realm: realm.to_vec(),
            nonce: nonce.to_vec(),
            key: h.finalize().into(),
        }
    }

    fn signed(&self, msg: MessageBuilder) -> Vec<u8> {
        msg.attr(ATTR_USERNAME, self.username.as_bytes())
            .attr(ATTR_REALM, &self.realm)
            .attr(ATTR_NONCE, &self.nonce)
            .sign(&self.key)
    }
}

/// Allocazione ottenuta dal server.
pub(crate) struct Allocation {
    pub relayed: SocketAddr,
    /// Indirizzo pubblico di questo socket visto dal server TURN.
    pub mapped: Option<SocketAddr>,
    pub client: TurnClient,
}

/// Chiede un'allocazione al primo server che risponde. Blocca al massimo `timeout`
/// per server; lascia il socket senza timeout di lettura.
pub(crate) fn allocate(
    socket: &UdpSocket,
    creds: &TurnCredentials,
    timeout: Duration,
) -> Option<Allocation> {
    let local = socket.local_addr().ok()?;
    for url in &creds.urls {
        let Some(host) = server_address(url) else {
            continue;
        };
        let Some(server) = host
            .to_socket_addrs()
            .ok()
            .and_then(|mut a| a.find(|a| a.is_ipv4() == local.is_ipv4()))
        else {
            tracing::debug!(url, "server TURN non risolto");
            continue;
        };
        match allocate_on(socket, server, creds, timeout) {
            Some(a) => {
                let _ = socket.set_read_timeout(None);
                return Some(a);
            }
            None => tracing::warn!(url, "il server TURN non ha concesso un relay"),
        }
    }
    let _ = socket.set_read_timeout(None);
    None
}

fn allocate_on(
    socket: &UdpSocket,
    server: SocketAddr,
    creds: &TurnCredentials,
    timeout: Duration,
) -> Option<Allocation> {
    let deadline = Instant::now() + timeout;
    let mut auth: Option<Auth> = None;
    let mut buf = [0u8; 1500];
    // Al massimo: richiesta senza credenziali (401), con credenziali, nonce scaduto (438).
    for _ in 0..3 {
        let transaction = rand_bytes();
        let msg = MessageBuilder::new(ALLOCATE, &transaction)
            .attr(ATTR_REQUESTED_TRANSPORT, &[UDP, 0, 0, 0]);
        let request = match &auth {
            Some(a) => a.signed(msg),
            None => msg.finish(),
        };
        let reply = exchange(socket, server, &request, &transaction, deadline, &mut buf)?;
        let reply = Message::parse(&buf[..reply])?;
        match reply.class() {
            CLASS_SUCCESS => {
                let relayed = reply.address(ATTR_XOR_RELAYED_ADDRESS)?;
                let lifetime = reply.lifetime().unwrap_or(Duration::from_secs(600));
                let now = Instant::now();
                return Some(Allocation {
                    relayed,
                    mapped: reply.address(ATTR_XOR_MAPPED_ADDRESS),
                    client: TurnClient {
                        server,
                        relayed,
                        auth: auth?,
                        password: creds.credential.clone(),
                        refresh_at: now + lifetime.saturating_sub(RENEW_MARGIN),
                        permissions: HashMap::new(),
                        pending: HashMap::new(),
                    },
                });
            }
            CLASS_ERROR => {
                let code = reply.error_code();
                let (Some(realm), Some(nonce)) = (reply.get(ATTR_REALM), reply.get(ATTR_NONCE))
                else {
                    tracing::warn!(?code, "il server TURN ha rifiutato l'allocazione");
                    return None;
                };
                match code {
                    // Prima risposta (servono credenziali) o nonce scaduto.
                    Some(401) if auth.is_none() => {}
                    Some(438) => {}
                    _ => {
                        tracing::warn!(?code, "credenziali TURN rifiutate");
                        return None;
                    }
                }
                let realm = match &auth {
                    Some(a) => a.realm.clone(),
                    None => realm.to_vec(),
                };
                auth = Some(Auth::new(&creds.username, &creds.credential, &realm, nonce));
            }
            _ => return None,
        }
    }
    None
}

/// Invia `request` finché arriva la risposta con la stessa transazione. Restituisce
/// la lunghezza della risposta in `buf`.
fn exchange(
    socket: &UdpSocket,
    server: SocketAddr,
    request: &[u8],
    transaction: &[u8; 12],
    deadline: Instant,
    buf: &mut [u8],
) -> Option<usize> {
    while Instant::now() < deadline {
        socket.send_to(request, server).ok()?;
        let resend_at = (Instant::now() + Duration::from_millis(200)).min(deadline);
        while let Some(wait) = resend_at
            .checked_duration_since(Instant::now())
            .filter(|w| !w.is_zero())
        {
            let _ = socket.set_read_timeout(Some(wait));
            match socket.recv_from(buf) {
                Ok((n, from)) if from == server && n >= 20 && &buf[8..20] == transaction => {
                    return Some(n);
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
    }
    None
}

#[derive(Debug, Clone, Copy)]
enum Permission {
    /// Richiesta inviata, in attesa di risposta.
    Pending,
    Active {
        expires: Instant,
    },
}

#[derive(Debug, Clone, Copy)]
enum Request {
    Permission(IpAddr),
    Refresh,
}

struct InFlight {
    request: Request,
    bytes: Vec<u8>,
    resend_at: Instant,
    attempts: u8,
}

/// Cosa fare di un pacchetto arrivato dal server TURN.
pub(crate) enum Incoming {
    /// Dati dell'altro capo: `range` indica il contenuto nel buffer ricevuto.
    Data {
        peer: SocketAddr,
        range: std::ops::Range<usize>,
    },
    /// Messaggio di controllo, già gestito.
    Handled,
    /// Non è un messaggio TURN: va passato a str0m così com'è.
    NotTurn,
}

/// Allocazione attiva, gestita dal ciclo della connessione.
pub(crate) struct TurnClient {
    server: SocketAddr,
    relayed: SocketAddr,
    auth: Auth,
    password: String,
    refresh_at: Instant,
    permissions: HashMap<IpAddr, Permission>,
    pending: HashMap<[u8; 12], InFlight>,
}

impl TurnClient {
    pub fn server(&self) -> SocketAddr {
        self.server
    }

    pub fn relayed(&self) -> SocketAddr {
        self.relayed
    }

    /// Prepara l'invio di `data` a `peer` attraverso il relay. Se manca il permesso per
    /// quell'indirizzo, aggiunge a `out` la richiesta per ottenerlo.
    pub fn wrap(
        &mut self,
        now: Instant,
        peer: SocketAddr,
        data: &[u8],
        out: &mut Vec<Vec<u8>>,
    ) -> Vec<u8> {
        if let std::collections::hash_map::Entry::Vacant(e) = self.permissions.entry(peer.ip()) {
            e.insert(Permission::Pending);
            self.request(now, Request::Permission(peer.ip()), out);
        }
        let transaction = rand_bytes();
        MessageBuilder::new(SEND | CLASS_INDICATION, &transaction)
            .attr(ATTR_XOR_PEER_ADDRESS, &xor_address(peer, &transaction))
            .attr(ATTR_DATA, data)
            .finish()
    }

    fn request(&mut self, now: Instant, request: Request, out: &mut Vec<Vec<u8>>) {
        let bytes = self.build(request);
        out.push(bytes.clone());
        let transaction: [u8; 12] = bytes[8..20].try_into().expect("intestazione STUN");
        self.pending.insert(
            transaction,
            InFlight {
                request,
                bytes,
                resend_at: now + RETRANSMIT,
                attempts: 1,
            },
        );
    }

    fn build(&self, request: Request) -> Vec<u8> {
        let transaction = rand_bytes();
        let msg = match request {
            Request::Permission(ip) => MessageBuilder::new(CREATE_PERMISSION, &transaction).attr(
                ATTR_XOR_PEER_ADDRESS,
                &xor_address(SocketAddr::new(ip, 0), &transaction),
            ),
            Request::Refresh => MessageBuilder::new(REFRESH, &transaction),
        };
        self.auth.signed(msg)
    }

    /// Esamina un pacchetto arrivato da `source`.
    pub fn handle(
        &mut self,
        now: Instant,
        source: SocketAddr,
        packet: &[u8],
        out: &mut Vec<Vec<u8>>,
    ) -> Incoming {
        if source != self.server {
            return Incoming::NotTurn;
        }
        let Some(msg) = Message::parse(packet) else {
            return Incoming::NotTurn;
        };
        if msg.kind == DATA | CLASS_INDICATION {
            let (Some(peer), Some(data)) = (msg.address(ATTR_XOR_PEER_ADDRESS), msg.get(ATTR_DATA))
            else {
                return Incoming::Handled;
            };
            let start = data.as_ptr() as usize - packet.as_ptr() as usize;
            return Incoming::Data {
                peer,
                range: start..start + data.len(),
            };
        }
        let Some(inflight) = self.pending.remove(&msg.transaction) else {
            // Risposte a ritrasmissioni già soddisfatte, o messaggi STUN di ICE.
            return if matches!(msg.method(), ALLOCATE | REFRESH | CREATE_PERMISSION) {
                Incoming::Handled
            } else {
                Incoming::NotTurn
            };
        };
        match (msg.class(), inflight.request) {
            (CLASS_SUCCESS, Request::Permission(ip)) => {
                tracing::debug!(%ip, "permesso TURN concesso");
                self.permissions.insert(
                    ip,
                    Permission::Active {
                        expires: now + PERMISSION_LIFETIME,
                    },
                );
            }
            (CLASS_SUCCESS, Request::Refresh) => {
                let lifetime = msg.lifetime().unwrap_or(Duration::from_secs(600));
                self.refresh_at = now + lifetime.saturating_sub(RENEW_MARGIN);
            }
            (CLASS_ERROR, request) => {
                let code = msg.error_code();
                match (code, msg.get(ATTR_NONCE)) {
                    // Nonce scaduto: si ripete con quello nuovo.
                    (Some(438), Some(nonce)) if inflight.attempts < 4 => {
                        self.auth = Auth::new(
                            &self.auth.username.clone(),
                            &self.password,
                            &self.auth.realm.clone(),
                            nonce,
                        );
                        let bytes = self.build(request);
                        out.push(bytes.clone());
                        let transaction: [u8; 12] = bytes[8..20].try_into().expect("intestazione");
                        self.pending.insert(
                            transaction,
                            InFlight {
                                request,
                                bytes,
                                resend_at: now + RETRANSMIT,
                                attempts: inflight.attempts + 1,
                            },
                        );
                    }
                    _ => {
                        tracing::warn!(?code, ?request, "richiesta TURN rifiutata");
                        if let Request::Permission(ip) = request {
                            // Si riprova al prossimo invio verso quell'indirizzo.
                            self.permissions.remove(&ip);
                        }
                    }
                }
            }
            _ => {}
        }
        Incoming::Handled
    }

    /// Prossimo momento in cui [`Self::poll`] ha qualcosa da fare.
    pub fn next_timeout(&self) -> Instant {
        let perms = self.permissions.values().filter_map(|p| match p {
            Permission::Active { expires } => Some(*expires - RENEW_MARGIN),
            Permission::Pending => None,
        });
        let resends = self.pending.values().map(|p| p.resend_at);
        perms.chain(resends).fold(self.refresh_at, Instant::min)
    }

    /// Ritrasmissioni e rinnovi di allocazione e permessi.
    pub fn poll(&mut self, now: Instant, out: &mut Vec<Vec<u8>>) {
        let mut expired = Vec::new();
        for (transaction, p) in &mut self.pending {
            if p.resend_at <= now {
                if p.attempts >= 6 {
                    expired.push(*transaction);
                    continue;
                }
                p.attempts += 1;
                p.resend_at = now + RETRANSMIT;
                out.push(p.bytes.clone());
            }
        }
        for t in expired {
            if let Some(InFlight {
                request: Request::Permission(ip),
                ..
            }) = self.pending.remove(&t)
            {
                self.permissions.remove(&ip);
            }
        }
        let renew: Vec<IpAddr> = self
            .permissions
            .iter()
            .filter(|(_, p)| matches!(p, Permission::Active { expires } if *expires - RENEW_MARGIN <= now))
            .map(|(ip, _)| *ip)
            .collect();
        for ip in renew {
            self.permissions.insert(ip, Permission::Pending);
            self.request(now, Request::Permission(ip), out);
        }
        if self.refresh_at <= now {
            // Fino alla risposta si riprova tra un po', non a ogni giro.
            self.refresh_at = now + Duration::from_secs(30);
            self.request(now, Request::Refresh, out);
        }
    }

    /// Richiesta che libera subito l'allocazione sul server (alla chiusura).
    pub fn release(&self) -> Vec<u8> {
        let transaction = rand_bytes();
        self.auth.signed(
            MessageBuilder::new(REFRESH, &transaction).attr(ATTR_LIFETIME, &0u32.to_be_bytes()),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_addresses() {
        assert_eq!(
            server_address("turn:1.2.3.4").as_deref(),
            Some("1.2.3.4:3478")
        );
        assert_eq!(
            server_address("turn:example.org:3479?transport=udp").as_deref(),
            Some("example.org:3479")
        );
        assert_eq!(
            server_address("1.2.3.4:5000").as_deref(),
            Some("1.2.3.4:5000")
        );
        assert_eq!(server_address("turn:[::1]").as_deref(), Some("[::1]:3478"));
        assert_eq!(
            server_address("turn:[::1]:4000").as_deref(),
            Some("[::1]:4000")
        );
        assert_eq!(server_address("turns:example.org"), None);
        assert_eq!(server_address("turn:example.org?transport=tcp"), None);
    }

    #[test]
    fn xor_address_roundtrip() {
        let t = rand_bytes();
        for addr in ["203.0.113.9:40000", "[2001:db8::7]:1234"] {
            let addr: SocketAddr = addr.parse().unwrap();
            assert_eq!(decode_address(&xor_address(addr, &t), Some(&t)), Some(addr));
        }
    }
}
