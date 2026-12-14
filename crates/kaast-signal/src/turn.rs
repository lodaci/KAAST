//! Credenziali a tempo per un relay TURN (coturn con `use-auth-secret`): il server
//! delle stanze e coturn condividono un segreto, e ogni credenziale vale poche ore.
//!
//! utente = `<scadenza unix>:kaast`, password = base64(HMAC-SHA1(segreto, utente)).

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use hmac::{Hmac, Mac};
use kaast_core::signal::TurnCredentials;
use sha1::Sha1;

#[derive(Debug, Clone)]
pub struct TurnConfig {
    /// Indirizzi del relay, come `turn:203.0.113.9:3478`.
    pub urls: Vec<String>,
    pub secret: String,
    /// Validità di ogni credenziale.
    pub ttl: Duration,
}

impl TurnConfig {
    /// Da `KAAST_TURN_URLS` (separati da virgola) e `KAAST_TURN_SECRET`; `KAAST_TURN_TTL`
    /// in secondi (predefinito 6 ore). `None` se il relay non è configurato.
    pub fn from_env() -> Option<Self> {
        let urls: Vec<String> = std::env::var("KAAST_TURN_URLS")
            .ok()?
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        let secret = std::env::var("KAAST_TURN_SECRET").ok()?;
        if urls.is_empty() || secret.is_empty() {
            return None;
        }
        let ttl = std::env::var("KAAST_TURN_TTL")
            .ok()
            .and_then(|v| v.parse().ok())
            .map_or(Duration::from_secs(6 * 3600), Duration::from_secs);
        Some(Self { urls, secret, ttl })
    }

    pub fn credentials(&self, now: SystemTime) -> TurnCredentials {
        let expiry = (now + self.ttl)
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let username = format!("{expiry}:kaast");
        let mut mac =
            Hmac::<Sha1>::new_from_slice(self.secret.as_bytes()).expect("HMAC accetta ogni chiave");
        mac.update(username.as_bytes());
        let credential =
            base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes());
        TurnCredentials {
            urls: self.urls.clone(),
            username,
            credential,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_follow_the_coturn_rest_scheme() {
        let cfg = TurnConfig {
            urls: vec!["turn:203.0.113.9:3478".into()],
            secret: "segreto".into(),
            ttl: Duration::from_secs(3600),
        };
        let now = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let c = cfg.credentials(now);
        assert_eq!(c.username, "1700003600:kaast");
        // echo -n 1700003600:kaast | openssl dgst -sha1 -hmac segreto -binary | base64
        assert_eq!(c.credential, "L0Bdr7DV6HKaxOx/SAXPSGIC4qg=");
    }
}
