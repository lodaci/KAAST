//! Client STUN minimo (RFC 5389): chiede a un server pubblico con che indirizzo e porta
//! questo socket viene visto da Internet. Quell'indirizzo diventa un candidato ICE
//! "server reflexive": attraverso la maggior parte dei router di casa basta a collegare
//! direttamente host e spettatore.
//!
//! La richiesta parte dallo stesso socket che poi porterà audio e video, prima che la
//! connessione WebRTC lo usi.

use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
use std::time::{Duration, Instant};

const BINDING_REQUEST: u16 = 0x0001;
const BINDING_SUCCESS: u16 = 0x0101;
pub(crate) const MAGIC_COOKIE: u32 = 0x2112_A442;
const ATTR_MAPPED_ADDRESS: u16 = 0x0001;
const ATTR_XOR_MAPPED_ADDRESS: u16 = 0x0020;

/// Server STUN usati se non se ne configurano altri (`KAAST_STUN`).
pub const DEFAULT_STUN_SERVERS: &[&str] = &["stun.cloudflare.com:3478", "stun.l.google.com:19302"];

/// Server STUN da usare: `KAAST_STUN` (separati da virgola, vuoto per nessuno) o i predefiniti.
pub fn configured_servers() -> Vec<String> {
    match std::env::var("KAAST_STUN") {
        Ok(list) => list
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect(),
        Err(_) => DEFAULT_STUN_SERVERS
            .iter()
            .map(|s| (*s).to_owned())
            .collect(),
    }
}

fn binding_request(transaction: &[u8; 12]) -> [u8; 20] {
    let mut msg = [0u8; 20];
    msg[0..2].copy_from_slice(&BINDING_REQUEST.to_be_bytes());
    // Lunghezza degli attributi: nessuno.
    msg[4..8].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
    msg[8..20].copy_from_slice(transaction);
    msg
}

/// Indirizzo pubblico contenuto in una risposta di successo per `transaction`.
fn parse_response(msg: &[u8], transaction: &[u8; 12]) -> Option<SocketAddr> {
    if msg.len() < 20
        || u16::from_be_bytes([msg[0], msg[1]]) != BINDING_SUCCESS
        || msg[4..8] != MAGIC_COOKIE.to_be_bytes()
        || &msg[8..20] != transaction
    {
        return None;
    }
    let len = usize::from(u16::from_be_bytes([msg[2], msg[3]]));
    let attrs = msg.get(20..20 + len)?;
    let mut fallback = None;
    let mut i = 0;
    while i + 4 <= attrs.len() {
        let kind = u16::from_be_bytes([attrs[i], attrs[i + 1]]);
        let alen = usize::from(u16::from_be_bytes([attrs[i + 2], attrs[i + 3]]));
        let value = attrs.get(i + 4..i + 4 + alen)?;
        match kind {
            ATTR_XOR_MAPPED_ADDRESS => return decode_address(value, Some(transaction)),
            ATTR_MAPPED_ADDRESS => fallback = decode_address(value, None),
            _ => {}
        }
        // Gli attributi sono allineati a 4 byte.
        i += 4 + alen.div_ceil(4) * 4;
    }
    fallback
}

pub(crate) fn decode_address(v: &[u8], xor: Option<&[u8; 12]>) -> Option<SocketAddr> {
    if v.len() < 8 {
        return None;
    }
    let cookie = MAGIC_COOKIE.to_be_bytes();
    let mut port = u16::from_be_bytes([v[2], v[3]]);
    if xor.is_some() {
        port ^= (MAGIC_COOKIE >> 16) as u16;
    }
    match v[1] {
        0x01 => {
            let mut ip = [v[4], v[5], v[6], v[7]];
            if xor.is_some() {
                for (b, k) in ip.iter_mut().zip(cookie) {
                    *b ^= k;
                }
            }
            Some(SocketAddr::from((ip, port)))
        }
        0x02 if v.len() >= 20 => {
            let mut ip: [u8; 16] = v[4..20].try_into().ok()?;
            if let Some(t) = xor {
                let key: Vec<u8> = cookie.iter().chain(t.iter()).copied().collect();
                for (b, k) in ip.iter_mut().zip(key) {
                    *b ^= k;
                }
            }
            Some(SocketAddr::from((ip, port)))
        }
        _ => None,
    }
}

/// Chiede l'indirizzo pubblico ai server indicati, uno dopo l'altro, e restituisce il
/// primo che risponde. Ogni server ha `timeout` in tutto (con ritrasmissioni).
/// Lascia il socket nello stato in cui l'ha trovato, tranne il timeout di lettura.
pub fn public_address(
    socket: &UdpSocket,
    servers: &[String],
    timeout: Duration,
) -> Option<SocketAddr> {
    let local = socket.local_addr().ok()?;
    let mut buf = [0u8; 512];
    for server in servers {
        let Some(target) = server
            .to_socket_addrs()
            .ok()
            .and_then(|mut addrs| addrs.find(|a| a.is_ipv4() == local.is_ipv4()))
        else {
            tracing::debug!(server, "server STUN non risolto");
            continue;
        };
        let transaction: [u8; 12] = rand_bytes();
        let request = binding_request(&transaction);
        let deadline = Instant::now() + timeout;
        // Ritrasmissione ogni 100 ms: un pacchetto UDP può andare perso.
        while Instant::now() < deadline {
            if socket.send_to(&request, target).is_err() {
                break;
            }
            let resend_at = (Instant::now() + Duration::from_millis(100)).min(deadline);
            while let Some(wait) = resend_at
                .checked_duration_since(Instant::now())
                .filter(|w| !w.is_zero())
            {
                let _ = socket.set_read_timeout(Some(wait));
                match socket.recv_from(&mut buf) {
                    Ok((n, from)) if from == target => {
                        if let Some(addr) = parse_response(&buf[..n], &transaction) {
                            let _ = socket.set_read_timeout(None);
                            return Some(addr);
                        }
                    }
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
        }
    }
    let _ = socket.set_read_timeout(None);
    None
}

/// Identificativo di transazione: non serve che sia crittografico, solo diverso ogni volta.
pub(crate) fn rand_bytes() -> [u8; 12] {
    use std::hash::{BuildHasher, Hasher};
    let mut out = [0u8; 12];
    for chunk in out.chunks_mut(8) {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u128(Instant::now().elapsed().as_nanos());
        let v = h.finish().to_ne_bytes();
        chunk.copy_from_slice(&v[..chunk.len()]);
    }
    out
}

/// Server STUN minimo per i test: risponde a ogni richiesta con l'indirizzo indicato.
#[doc(hidden)]
pub fn test_server_reply(request: &[u8], reported: SocketAddr) -> Option<Vec<u8>> {
    if request.len() < 20 || u16::from_be_bytes([request[0], request[1]]) != BINDING_REQUEST {
        return None;
    }
    let transaction: [u8; 12] = request[8..20].try_into().ok()?;
    let cookie = MAGIC_COOKIE.to_be_bytes();
    let SocketAddr::V4(v4) = reported else {
        return None;
    };
    let mut value = vec![0, 0x01];
    value.extend_from_slice(&(v4.port() ^ (MAGIC_COOKIE >> 16) as u16).to_be_bytes());
    value.extend(v4.ip().octets().iter().zip(cookie).map(|(b, k)| b ^ k));
    let mut msg = Vec::with_capacity(32);
    msg.extend_from_slice(&BINDING_SUCCESS.to_be_bytes());
    msg.extend_from_slice(&((4 + value.len()) as u16).to_be_bytes());
    msg.extend_from_slice(&cookie);
    msg.extend_from_slice(&transaction);
    msg.extend_from_slice(&ATTR_XOR_MAPPED_ADDRESS.to_be_bytes());
    msg.extend_from_slice(&(value.len() as u16).to_be_bytes());
    msg.extend_from_slice(&value);
    Some(msg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_and_response_roundtrip() {
        let t = rand_bytes();
        let req = binding_request(&t);
        assert_eq!(&req[4..8], &MAGIC_COOKIE.to_be_bytes());
        let addr: SocketAddr = "203.0.113.7:54321".parse().unwrap();
        let resp = test_server_reply(&req, addr).unwrap();
        assert_eq!(parse_response(&resp, &t), Some(addr));
        // Risposta a un'altra transazione: ignorata.
        assert_eq!(parse_response(&resp, &[0; 12]), None);
    }

    #[test]
    fn decodes_rfc5769_ipv4_vector() {
        // Risposta di esempio dell'RFC 5769 (2.2), senza gli attributi di integrità.
        let t: [u8; 12] = [
            0xb7, 0xe7, 0xa7, 0x01, 0xbc, 0x34, 0xd6, 0x86, 0xfa, 0x87, 0xdf, 0xae,
        ];
        let mut msg = vec![0x01, 0x01, 0x00, 0x0c, 0x21, 0x12, 0xa4, 0x42];
        msg.extend_from_slice(&t);
        msg.extend_from_slice(&[
            0x00, 0x20, 0x00, 0x08, 0x00, 0x01, 0xa1, 0x47, 0xe1, 0x12, 0xa6, 0x43,
        ]);
        assert_eq!(
            parse_response(&msg, &t),
            Some("192.0.2.1:32853".parse().unwrap())
        );
    }
}
