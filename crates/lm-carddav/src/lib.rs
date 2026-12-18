//! CardDAV, vCard 3.0/4.0, and autocomplete ranking — [05 §8](../../../docs/05-calendar-contacts.md#8-contacts-fr-6).

#![forbid(unsafe_code)]

pub mod client;
pub mod ranking;
pub mod vcard;
pub mod xml;

pub use client::CardDavClient;

pub const MULTIGET_BATCH_SIZE: usize = 50;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CardDavError {
    Denied(lm_policy::Denied),
    Transport(String),
    SyncTokenExpired,
    Unauthorized,
    HttpStatus { code: u16, body: String },
    Xml(String),
    Url(String),
}

impl std::fmt::Display for CardDavError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CardDavError::Denied(d) => write!(f, "{d}"),
            CardDavError::Transport(e) => write!(f, "CardDAV transport: {e}"),
            CardDavError::SyncTokenExpired => write!(f, "CardDAV sync token expired"),
            CardDavError::Unauthorized => write!(f, "CardDAV authentication failed (401/403)"),
            CardDavError::HttpStatus { code, body } => write!(f, "CardDAV HTTP {code}: {body}"),
            CardDavError::Xml(e) => write!(f, "CardDAV XML error: {e}"),
            CardDavError::Url(e) => write!(f, "CardDAV URL error: {e}"),
        }
    }
}

impl std::error::Error for CardDavError {}

impl From<lm_policy::HttpError> for CardDavError {
    fn from(err: lm_policy::HttpError) -> Self {
        match err {
            lm_policy::HttpError::Denied(d) => CardDavError::Denied(d),
            lm_policy::HttpError::Transport(s) => CardDavError::Transport(s),
            lm_policy::HttpError::Status { code, body } => CardDavError::HttpStatus { code, body },
        }
    }
}
