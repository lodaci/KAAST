//! Codici di sessione da condividere con gli amici, ad esempio `K7QM-2XPA`.

use std::fmt;
use std::str::FromStr;

use rand::Rng;
use serde::{Deserialize, Serialize};

/// Alfabeto senza caratteri ambigui (niente 0/O, 1/I/L).
const ALPHABET: &[u8] = b"23456789ABCDEFGHJKMNPQRSTUVWXYZ";
const LEN: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct SessionCode(String);

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SessionCodeError {
    #[error("il codice deve avere {LEN} caratteri")]
    Length,
    #[error("carattere non valido nel codice: {0:?}")]
    Char(char),
}

impl SessionCode {
    pub fn generate() -> Self {
        let mut rng = rand::rng();
        let code = (0..LEN)
            .map(|_| ALPHABET[rng.random_range(0..ALPHABET.len())] as char)
            .collect();
        Self(code)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SessionCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (a, b) = self.0.split_at(LEN / 2);
        write!(f, "{a}-{b}")
    }
}

impl FromStr for SessionCode {
    type Err = SessionCodeError;

    /// Accetta maiuscole o minuscole, con o senza trattino e spazi.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let cleaned: String = s
            .chars()
            .filter(|c| !matches!(c, '-' | ' '))
            .map(|c| c.to_ascii_uppercase())
            .collect();
        if cleaned.chars().count() != LEN {
            return Err(SessionCodeError::Length);
        }
        if let Some(bad) = cleaned
            .chars()
            .find(|c| !ALPHABET.contains(&(*c as u8)) || !c.is_ascii())
        {
            return Err(SessionCodeError::Char(bad));
        }
        Ok(Self(cleaned))
    }
}

impl TryFrom<String> for SessionCode {
    type Error = SessionCodeError;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        value.parse()
    }
}

impl From<SessionCode> for String {
    fn from(value: SessionCode) -> Self {
        value.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_code_round_trips() {
        let code = SessionCode::generate();
        let parsed: SessionCode = code.to_string().parse().unwrap();
        assert_eq!(parsed, code);
    }

    #[test]
    fn parse_is_lenient() {
        let code: SessionCode = "k7qm 2xpa".parse().unwrap();
        assert_eq!(code.to_string(), "K7QM-2XPA");
    }

    #[test]
    fn rejects_ambiguous_chars() {
        assert_eq!(
            "K7QM-2XP0".parse::<SessionCode>(),
            Err(SessionCodeError::Char('0'))
        );
        assert_eq!("ABC".parse::<SessionCode>(), Err(SessionCodeError::Length));
    }
}
