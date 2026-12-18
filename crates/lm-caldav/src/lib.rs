//! CalDAV (RFC 4791) and WebDAV-Sync (RFC 6578) client — [05 §1–2](../../../docs/05-calendar-contacts.md).
//!
//! All network requests route strictly through [`lm_policy::HttpClient`].

#![forbid(unsafe_code)]

pub mod client;
pub mod sync;
pub mod xml;

pub use client::CalDavClient;

use serde::{Deserialize, Serialize};

/// RFC 4791 / 05 §2: batch size for `calendar-multiget`.
pub const MULTIGET_BATCH_SIZE: usize = 50;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CalDavError {
    Denied(lm_policy::Denied),
    Transport(String),
    SyncTokenExpired,
    Unauthorized,
    HttpStatus { code: u16, body: String },
    Xml(String),
    Url(String),
}

impl std::fmt::Display for CalDavError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CalDavError::Denied(d) => write!(f, "{d}"),
            CalDavError::Transport(e) => write!(f, "CalDAV transport: {e}"),
            CalDavError::SyncTokenExpired => write!(f, "CalDAV sync token expired"),
            CalDavError::Unauthorized => write!(f, "CalDAV authentication failed (401/403)"),
            CalDavError::HttpStatus { code, body } => write!(f, "CalDAV HTTP {code}: {body}"),
            CalDavError::Xml(e) => write!(f, "CalDAV XML error: {e}"),
            CalDavError::Url(e) => write!(f, "CalDAV URL error: {e}"),
        }
    }
}

impl std::error::Error for CalDavError {}

impl From<lm_policy::HttpError> for CalDavError {
    fn from(err: lm_policy::HttpError) -> Self {
        match err {
            lm_policy::HttpError::Denied(d) => CalDavError::Denied(d),
            lm_policy::HttpError::Transport(s) => CalDavError::Transport(s),
            lm_policy::HttpError::Status { code, body } => CalDavError::HttpStatus { code, body },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarCollection {
    pub url: String,
    pub display_name: String,
    pub colour: Option<String>,
    pub timezone: Option<String>,
    pub sync_token: Option<String>,
    pub ctag: Option<String>,
    pub read_only: bool,
    pub supports_vevent: bool,
    pub supports_vtodo: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SyncDelta {
    pub changed: Vec<(String, String)>,
    pub deleted: Vec<String>,
    pub next_sync_token: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteResource {
    pub href: String,
    pub etag: Option<String>,
    pub ical_data: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PutOutcome {
    Created {
        etag: Option<String>,
    },
    Updated {
        etag: Option<String>,
    },
    Conflict {
        server_ical: String,
        server_etag: Option<String>,
        material: bool,
    },
}
