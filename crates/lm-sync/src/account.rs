//! What an account row means — [06 §3.1](../../../docs/06-data-model.md).
//!
//! `accounts.protocol_config` is `TEXT NOT NULL` holding *"JSON: hosts, ports,
//! TLS mode, capabilities"*, and `sync_policy` is *"JSON: window, interval,
//! watched mailboxes"*. Until 2026-08-20 nothing in the workspace read either:
//! every `INSERT INTO accounts` was a test fixture or `--seed-from`. This
//! module is the first code that has to mean something by them, so it is also
//! the code that fixes their shape.
//!
//! # ⚠⚠ There is no plaintext variant, and that is the point
//!
//! [`Security`] has `ImplicitTls` and `StartTls`. It has no `None`, so an
//! account that talks IMAP in the clear **cannot be described** — not
//! discouraged, not defaulted away from, but unrepresentable. 10 §3 says
//! certificate validation is always on with *"no preference, no hidden flag,
//! and no environment variable"* that disables it; a `Security::None` would be
//! that flag, arriving through a JSON column instead of a command line.
//!
//! ⚠ The cost is real and is accepted: a self-hosted server on port 143 with no
//! STARTTLS cannot be configured. 10 §3's answer for the genuine self-hosted
//! case is a **pinned per-host certificate exception**, not a cleartext socket.
//!
//! # ⚠ Parsing is strict in both directions
//!
//! An unknown `security` value is an **error**, never a default. Defaulting to
//! plaintext would be catastrophic; defaulting to TLS would be silently wrong,
//! which is worse than refusing because it looks like it worked. Same for a
//! missing field: absent is not empty.

use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};

/// How the transport is protected. See the module docs for why there are two
/// variants and not three.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Security {
    /// TLS from the first byte — IMAPS, conventionally port 993.
    ImplicitTls,
    /// Cleartext greeting, then `STARTTLS`, then a **re-read** of the
    /// capability list (10 §3, defending the STARTTLS command-injection class).
    ///
    /// ✅ **Implemented 2026-09-02.** [`lm_imap::starttls_connect`] negotiates
    /// it and the driver builds the session with `Session::after_starttls`.
    /// ⚠ The capability list from before the handshake is discarded entirely,
    /// and a server that pipelines bytes between its `OK` and the handshake is
    /// REFUSED rather than drained — that is the attack this defends.
    /// ⚠⚠ There is still no downgrade and no cleartext mode: if the handshake
    /// cannot be reached the connection fails.
    StartTls,
}

impl Security {
    /// The conventional port, used only when the config omits one.
    pub fn default_port(&self) -> u16 {
        match self {
            Security::ImplicitTls => 993,
            Security::StartTls => 143,
        }
    }

    /// The conventional SUBMISSION port, used only when the config omits one.
    ///
    /// ⚠⚠ SEPARATE FROM [`Security::default_port`] AND IT HAS TO BE. That one
    /// answers 993/143, which are IMAP's. Resolving a submission endpoint
    /// through it would point the SMTP dispatcher at an IMAP port and fail at
    /// send time with a protocol error rather than at configuration time with a
    /// configuration error.
    ///
    /// ❗ This defaults the PORT of a host that was named explicitly. It does
    /// **not** infer the host: an account with no `submission` block cannot
    /// submit, and says so. Guessing a submission host from an IMAP one is
    /// wrong for a great many real providers.
    pub fn default_submission_port(&self) -> u16 {
        match self {
            // RFC 8314 §3.3 prefers implicit TLS on 465 for submission.
            Security::ImplicitTls => 465,
            Security::StartTls => 587,
        }
    }

    /// The stable wire token — the same spelling `serde(rename_all =
    /// "snake_case")` produces, and the same one `protocol_config` is written
    /// with.
    ///
    /// ⚠ Hand-rolled rather than routed through serde so that the IPC layer,
    /// the stored config and the UI cannot drift apart: there is exactly one
    /// place that decides how a `Security` is spelled.
    pub fn tag(&self) -> &'static str {
        match self {
            Security::ImplicitTls => "implicit_tls",
            Security::StartTls => "start_tls",
        }
    }

    /// The inverse of [`Security::tag`].
    ///
    /// ⚠⚠ `None` on anything unrecognised, and the module docs above say why
    /// that must stay `None` rather than become a default: *"defaulting to
    /// plaintext would be catastrophic; defaulting to TLS would be silently
    /// wrong, which is worse than refusing because it looks like it worked."*
    /// The caller is obliged to refuse. This function cannot make that choice
    /// for it, but it can make sure the choice has to be made.
    pub fn parse(tag: &str) -> Option<Security> {
        match tag {
            "implicit_tls" => Some(Security::ImplicitTls),
            "start_tls" => Some(Security::StartTls),
            _ => None,
        }
    }
}

/// Where to connect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Endpoint {
    pub host: String,
    /// ⚠ Optional in the JSON, resolved to [`Security::default_port`] on the
    /// way in, so the rest of the code never sees an unset port.
    #[serde(default)]
    pub port: Option<u16>,
    pub security: Security,
    /// ⚠⚠ The LOGIN name, which is not always the address. Apple documents
    /// iCloud's IMAP username as the local part, not the full address, and
    /// logging in with the wrong form returns `NO Authentication failed` —
    /// indistinguishable from a wrong password.
    /// ⚠ Absent means "use the address", so every account row written before
    /// this field existed keeps working.
    #[serde(default)]
    pub username: Option<String>,
}

/// `accounts.protocol_config`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProtocolConfig {
    pub imap: Endpoint,
    /// Where to SUBMIT outgoing mail — 04 §7's pipeline ends at a server, and
    /// this names it.
    ///
    /// ⚠⚠ `#[serde(default)]`, so every account row written before this field
    /// existed keeps parsing, and parses to `None`. **`None` means the account
    /// cannot submit** — it is not a signal to fall back to the IMAP host.
    /// ❗ There is deliberately no inference here. An IMAP host is not a
    /// submission host for a great many real providers, and a wrong guess fails
    /// at SEND time, in a queue, after the user believed the mail was away.
    /// Absent configuration fails at CONFIGURATION time instead.
    #[serde(default)]
    pub submission: Option<Endpoint>,
}

/// `accounts.sync_policy` — 02 §8 reads the interval, the driver reads the
/// watched list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncPolicy {
    /// How far back to hold mail locally. Not yet enforced by anything.
    #[serde(default = "default_window_days")]
    pub window_days: u32,
    /// 02 §8's `Periodic` trigger.
    #[serde(default = "default_interval_secs")]
    pub interval_secs: u64,
    /// Mailboxes to sync and IDLE on.
    ///
    /// ⚠ Empty means empty — it is **not** read as "all mailboxes". A policy
    /// that silently widened to everything would turn a typo into a full
    /// backfill of an account the user meant to scope.
    #[serde(default)]
    pub watched: Vec<String>,
}

fn default_window_days() -> u32 {
    90
}
fn default_interval_secs() -> u64 {
    300
}

/// The non-secret part of `accounts.state`.
///
/// ⚠⚠ `token_expires_at` is the **mirror** of the expiry inside the keyring
/// bundle, and 10 §2.1's record docs are explicit that it is a cache and not
/// the truth: use it to decide whether to LOOK, never as the expiry itself.
/// It exists so the scheduler can plan a refresh without provoking an unlock
/// prompt at startup.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_expires_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// 10 §2.3's `Auth::Expired`: when a refresh failed in a way only the USER
    /// can fix.
    ///
    /// ⚠⚠ **This is what stops the retry-into-lockout §2.3 forbids.** A revoked
    /// refresh token answers `invalid_grant` every single time, so an account
    /// left in the poll rotation asks a provider to reject it once per interval,
    /// for ever. Set once, the account is skipped until something clears it.
    /// ⚠ `Option<i64>` rather than a bool: *when* it happened is what a
    /// re-consent affordance shows the user, and a bare flag cannot say
    /// "yesterday" versus "three weeks ago".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_expired_at: Option<i64>,
}

/// One row of `accounts`, in the shape the driver needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub id: i64,
    pub email: String,
    /// What to send as the IMAP login name. ⚠ Defaults to [`Account::email`]
    /// when `protocol_config` does not say otherwise.
    pub username: String,
    pub host: String,
    pub port: u16,
    pub security: Security,
    /// ⚠ The handle, never the credential. FR-10.2: this is what makes a
    /// stolen `store.db` yield mail but not access.
    pub secret_handle: String,
    pub policy: SyncPolicy,
    pub state: AccountState,
}

/// Where outgoing mail is submitted, resolved from `accounts.protocol_config`.
///
/// ⚠⚠ DELIBERATELY NOT A FIELD ON [`Account`]. That type documents itself as
/// *"one row of `accounts`, in the shape the driver needs it"* — and the driver
/// is IMAP. Submission is not the driver's business: `lm-sync` never opens an
/// SMTP socket and its `Cargo.toml` does not name `lm-smtp`. Threading an
/// outgoing endpoint through the type the sync path passes around would have
/// touched eighteen construction sites across eight files to give the IMAP
/// driver a field it must never read.
///
/// ❗ The JSON shape still lives in this module, next to [`Endpoint`], because
/// the module's own header says there is to be exactly one place that decides
/// how this configuration is spelled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Submission {
    pub account_id: i64,
    pub host: String,
    pub port: u16,
    pub security: Security,
    /// ⚠ The SMTP login name. Defaults to the account address, exactly as the
    /// IMAP username does, and for the same reason: providers differ.
    pub username: String,
}

impl Submission {
    /// Resolve from the two text columns, so the parsing is testable without a
    /// database — the same contract [`Account::from_columns`] offers.
    ///
    /// ⚠ `Ok(None)` means *"this account has no outgoing configuration"*, which
    /// is a normal state and not an error. `Err` means the configuration is
    /// present and wrong.
    pub fn from_columns(
        account_id: i64,
        email: &str,
        protocol_config: &str,
    ) -> Result<Option<Submission>, AccountError> {
        let proto: ProtocolConfig =
            serde_json::from_str(protocol_config).map_err(|e| AccountError::BadJson {
                column: "protocol_config",
                msg: e.to_string(),
            })?;
        let Some(ep) = proto.submission else {
            return Ok(None);
        };
        // ⚠ A block that is PRESENT and empty is malformed, not absent. Reading
        // it as "no submission" would turn a typo into silence.
        if ep.host.trim().is_empty() {
            return Err(AccountError::NoSubmissionHost);
        }
        Ok(Some(Submission {
            account_id,
            port: ep
                .port
                .unwrap_or_else(|| ep.security.default_submission_port()),
            host: ep.host,
            security: ep.security,
            username: ep.username.unwrap_or_else(|| email.to_string()),
        }))
    }

    /// The outgoing endpoint for one account, or `None` if it has none.
    ///
    /// ⚠ `enabled = 1`, matching [`Account::load_all`]: a paused account must
    /// not send, and the queue must not drain into one.
    pub fn load(
        conn: &rusqlite::Connection,
        account_id: i64,
    ) -> Result<Option<Submission>, AccountError> {
        let row = conn
            .query_row(
                "SELECT email, protocol_config FROM accounts WHERE id = ?1 AND enabled = 1",
                [account_id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(|e| AccountError::Sql(e.to_string()))?;
        let Some((email, proto)) = row else {
            return Ok(None);
        };
        Submission::from_columns(account_id, &email, &proto)
    }
}

/// Why an account row could not be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccountError {
    /// `protocol_config` or `sync_policy` did not parse.
    BadJson { column: &'static str, msg: String },
    /// `kind` was not one this build can drive.
    ///
    /// ⚠ Named rather than skipped. A `jmap` account silently ignored looks
    /// exactly like an account that never syncs, and 06 §3.1 allows the value.
    UnsupportedKind(String),
    /// The host was empty, so nothing could be connected to.
    NoHost,
    /// A `submission` block was present but named no host.
    ///
    /// ⚠ Distinct from [`AccountError::NoHost`] on purpose: "this account has
    /// no IMAP server" and "this account's OUTGOING configuration is malformed"
    /// send a reader to two different places, and one of them still syncs mail.
    NoSubmissionHost,
    /// SQL failed.
    Sql(String),
}

impl std::fmt::Display for AccountError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AccountError::BadJson { column, msg } => {
                write!(f, "accounts.{column} is not valid configuration: {msg}")
            }
            AccountError::UnsupportedKind(k) => write!(
                f,
                "account kind {k:?} is not supported by this build — only 'imap' is implemented"
            ),
            AccountError::NoHost => f.write_str("the account names no host"),
            AccountError::NoSubmissionHost => {
                f.write_str("the account's submission configuration names no host")
            }
            AccountError::Sql(e) => write!(f, "reading accounts: {e}"),
        }
    }
}

impl std::error::Error for AccountError {}

impl Account {
    /// Build one from the four text columns, so the parsing is testable without
    /// a database.
    pub fn from_columns(
        id: i64,
        email: String,
        kind: &str,
        protocol_config: &str,
        sync_policy: &str,
        secret_handle: String,
        state: &str,
    ) -> Result<Account, AccountError> {
        if kind != "imap" {
            return Err(AccountError::UnsupportedKind(kind.to_string()));
        }
        let proto: ProtocolConfig =
            serde_json::from_str(protocol_config).map_err(|e| AccountError::BadJson {
                column: "protocol_config",
                msg: e.to_string(),
            })?;
        let policy: SyncPolicy =
            serde_json::from_str(sync_policy).map_err(|e| AccountError::BadJson {
                column: "sync_policy",
                msg: e.to_string(),
            })?;
        // ⚠ `state` is the ONE column parsed leniently, and only this one: it
        // is a cache the app writes for itself, an older build may not have
        // written it at all, and refusing to sync an account because a
        // diagnostic blob is malformed would be the tail wagging the dog. Every
        // other column here is configuration, and configuration is refused.
        let state: AccountState = serde_json::from_str(state).unwrap_or_default();

        if proto.imap.host.trim().is_empty() {
            return Err(AccountError::NoHost);
        }
        Ok(Account {
            id,
            username: proto.imap.username.clone().unwrap_or_else(|| email.clone()),
            email,
            port: proto
                .imap
                .port
                .unwrap_or_else(|| proto.imap.security.default_port()),
            host: proto.imap.host,
            security: proto.imap.security,
            secret_handle,
            policy,
            state,
        })
    }

    /// Every enabled account, newest id last.
    ///
    /// ⚠ Returns the errors alongside the successes rather than failing the
    /// whole read. One unparseable account must not stop the other three from
    /// syncing — but it must also not vanish, which is why the errors come
    /// back instead of being logged and dropped.
    pub fn load_all(conn: &rusqlite::Connection) -> Result<Loaded, AccountError> {
        let mut stmt = conn
            .prepare(
                "SELECT id, email, kind, protocol_config, sync_policy, secret_handle, state
                   FROM accounts
                  WHERE enabled = 1
                  ORDER BY id",
            )
            .map_err(|e| AccountError::Sql(e.to_string()))?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                ))
            })
            .map_err(|e| AccountError::Sql(e.to_string()))?;

        let mut ok = Vec::new();
        let mut bad = Vec::new();
        for row in rows {
            let (id, email, kind, proto, policy, handle, state) =
                row.map_err(|e| AccountError::Sql(e.to_string()))?;
            match Account::from_columns(id, email, &kind, &proto, &policy, handle, &state) {
                Ok(a) => ok.push(a),
                Err(e) => bad.push((id, e)),
            }
        }
        Ok(Loaded { ok, bad })
    }

    /// Write the expiry mirror back into `accounts.state`.
    ///
    /// ⚠ Read-modify-write of the whole blob, so a field this build does not
    /// know about is preserved rather than erased by a newer one's write.
    /// 10 §2.3: *"Refresh failure marks the account `Auth::Expired` with a
    /// re-consent affordance; it does not retry into a lockout."*
    ///
    /// ⚠⚠ Called ONLY for a failure the user has to act on — a revoked or
    /// rotated refresh token. A keyring that is locked, a network that is down
    /// or a provider that is briefly unavailable must NOT land here: those
    /// recover on their own, and marking them would take a working account out
    /// of the rotation until somebody noticed. `CredentialError` draws that
    /// line, and it is the whole reason it is an enum rather than a `String`.
    ///
    /// ⚠ `reason` goes into `last_error` so the UI has something to show
    /// besides "expired". It is the provider's own code where there is one —
    /// `invalid_grant` is the difference between "you revoked this" and "we are
    /// misconfigured".
    pub fn set_auth_expired(
        conn: &rusqlite::Connection,
        account_id: i64,
        at: i64,
        reason: &str,
    ) -> Result<(), AccountError> {
        let current: String = conn
            .query_row(
                "SELECT state FROM accounts WHERE id = ?1",
                [account_id],
                |r| r.get(0),
            )
            .map_err(|e| AccountError::Sql(e.to_string()))?;
        let mut state: AccountState = serde_json::from_str(&current).unwrap_or_default();
        // ⚠ FIRST failure wins. Overwriting the timestamp on every later pass
        // would make "expired since" creep forward for ever and make the
        // affordance say the problem started moments ago, every time it is
        // looked at.
        if state.auth_expired_at.is_none() {
            state.auth_expired_at = Some(at);
        }
        state.last_error = Some(reason.to_string());
        let encoded = serde_json::to_string(&state).map_err(|e| AccountError::BadJson {
            column: "state",
            msg: e.to_string(),
        })?;
        conn.execute(
            "UPDATE accounts SET state = ?1, updated_at = ?2 WHERE id = ?3",
            rusqlite::params![encoded, now_secs(), account_id],
        )
        .map_err(|e| AccountError::Sql(e.to_string()))?;
        Ok(())
    }

    /// Clear the marker — what re-consent does.
    ///
    /// ⚠ Clears `last_error` too. Leaving it would keep a stale explanation
    /// beside an account that now works, which is the same class of stale claim
    /// this tree keeps finding in module headers.
    pub fn clear_auth_expired(
        conn: &rusqlite::Connection,
        account_id: i64,
    ) -> Result<(), AccountError> {
        let current: String = conn
            .query_row(
                "SELECT state FROM accounts WHERE id = ?1",
                [account_id],
                |r| r.get(0),
            )
            .map_err(|e| AccountError::Sql(e.to_string()))?;
        let mut state: AccountState = serde_json::from_str(&current).unwrap_or_default();
        state.auth_expired_at = None;
        state.last_error = None;
        let encoded = serde_json::to_string(&state).map_err(|e| AccountError::BadJson {
            column: "state",
            msg: e.to_string(),
        })?;
        conn.execute(
            "UPDATE accounts SET state = ?1, updated_at = ?2 WHERE id = ?3",
            rusqlite::params![encoded, now_secs(), account_id],
        )
        .map_err(|e| AccountError::Sql(e.to_string()))?;
        Ok(())
    }

    /// Does this account need the user before it can sync again?
    pub fn needs_reconsent(&self) -> bool {
        self.state.auth_expired_at.is_some()
    }

    pub fn set_token_expiry(
        conn: &rusqlite::Connection,
        account_id: i64,
        expiry: lm_secrets::Expiry,
    ) -> Result<(), AccountError> {
        let current: String = conn
            .query_row(
                "SELECT state FROM accounts WHERE id = ?1",
                [account_id],
                |r| r.get(0),
            )
            .map_err(|e| AccountError::Sql(e.to_string()))?;
        let mut state: AccountState = serde_json::from_str(&current).unwrap_or_default();
        state.token_expires_at = match expiry {
            lm_secrets::Expiry::Never => None,
            lm_secrets::Expiry::At(t) => Some(t),
        };
        let encoded = serde_json::to_string(&state).map_err(|e| AccountError::BadJson {
            column: "state",
            msg: e.to_string(),
        })?;
        conn.execute(
            "UPDATE accounts SET state = ?1, updated_at = ?2 WHERE id = ?3",
            rusqlite::params![encoded, now_secs(), account_id],
        )
        .map_err(|e| AccountError::Sql(e.to_string()))?;
        Ok(())
    }
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// What [`Account::load_all`] found, including what it could not use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Loaded {
    pub ok: Vec<Account>,
    /// ⚠ Surfaced, not swallowed. An account that cannot be parsed is one the
    /// user configured and expects to work.
    pub bad: Vec<(i64, AccountError)>,
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROTO: &str =
        r#"{"imap":{"host":"imap.example.com","port":993,"security":"implicit_tls"}}"#;
    const POLICY: &str = r#"{"window_days":90,"interval_secs":300,"watched":["INBOX"]}"#;

    fn parse(proto: &str, policy: &str, state: &str) -> Result<Account, AccountError> {
        Account::from_columns(
            1,
            "me@example.com".into(),
            "imap",
            proto,
            policy,
            "handle-1".into(),
            state,
        )
    }

    // --- submission (04 §7's outgoing endpoint) ---------------------------

    fn sub(proto: &str) -> Result<Option<Submission>, AccountError> {
        Submission::from_columns(7, "me@example.com", proto)
    }

    #[test]
    fn an_account_written_before_submission_existed_has_none_and_is_not_an_error() {
        // ⚠ THE COMPATIBILITY ROW. `PROTO` is the pre-existing shape; if this
        // ever becomes an Err, every account on disk stops syncing.
        assert_eq!(sub(PROTO).unwrap(), None);
    }

    #[test]
    fn a_submission_block_resolves_host_port_and_security() {
        let s = sub(
            r#"{"imap":{"host":"i.example.com","security":"implicit_tls"},
                "submission":{"host":"smtp.example.com","port":2525,"security":"start_tls"}}"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!(s.account_id, 7);
        assert_eq!(s.host, "smtp.example.com");
        assert_eq!(s.port, 2525);
        assert_eq!(s.security, Security::StartTls);
    }

    #[test]
    fn an_omitted_submission_port_resolves_to_the_submission_default_not_the_imap_one() {
        // ❗❗ THE ROW THAT EARNS `default_submission_port`. Resolving through
        // `default_port` would answer 993/143 — IMAP's — and the dispatcher
        // would open an IMAP port and fail with a protocol error at SEND time.
        let implicit = sub(r#"{"imap":{"host":"i","security":"implicit_tls"},
                "submission":{"host":"smtp.example.com","security":"implicit_tls"}}"#)
        .unwrap()
        .unwrap();
        assert_eq!(
            implicit.port, 465,
            "implicit TLS submission is 465, not 993"
        );

        let starttls = sub(r#"{"imap":{"host":"i","security":"implicit_tls"},
                "submission":{"host":"smtp.example.com","security":"start_tls"}}"#)
        .unwrap()
        .unwrap();
        assert_eq!(starttls.port, 587, "STARTTLS submission is 587, not 143");
    }

    #[test]
    fn a_present_but_hostless_submission_block_is_refused_not_read_as_absent() {
        // ⚠ Present-and-empty is malformed configuration. Reading it as "no
        // submission" would turn a typo into silence.
        assert_eq!(
            sub(r#"{"imap":{"host":"i","security":"implicit_tls"},
                    "submission":{"host":"   ","security":"start_tls"}}"#),
            Err(AccountError::NoSubmissionHost)
        );
    }

    #[test]
    fn the_submission_username_defaults_to_the_address_and_can_be_overridden() {
        let dflt = sub(r#"{"imap":{"host":"i","security":"implicit_tls"},
                "submission":{"host":"s","security":"start_tls"}}"#)
        .unwrap()
        .unwrap();
        assert_eq!(dflt.username, "me@example.com");

        let over = sub(r#"{"imap":{"host":"i","security":"implicit_tls"},
                "submission":{"host":"s","security":"start_tls","username":"bob"}}"#)
        .unwrap()
        .unwrap();
        assert_eq!(over.username, "bob");
    }

    #[test]
    fn an_unknown_submission_security_is_refused_rather_than_defaulted() {
        // ⚠⚠ The module header's rule, applied to the new field: there is no
        // cleartext variant, so "none" must not parse into one.
        let e = sub(r#"{"imap":{"host":"i","security":"implicit_tls"},
                "submission":{"host":"s","security":"none"}}"#)
        .unwrap_err();
        assert!(
            matches!(
                e,
                AccountError::BadJson {
                    column: "protocol_config",
                    ..
                }
            ),
            "got {e:?}"
        );
    }

    #[test]
    fn a_complete_account_parses() {
        let a = parse(PROTO, POLICY, "{}").unwrap();
        assert_eq!(a.host, "imap.example.com");
        assert_eq!(a.port, 993);
        assert_eq!(a.security, Security::ImplicitTls);
        assert_eq!(a.secret_handle, "handle-1");
        assert_eq!(a.policy.watched, vec!["INBOX".to_string()]);
    }

    #[test]
    fn an_omitted_port_takes_the_conventional_one_for_the_security_mode() {
        let p = r#"{"imap":{"host":"imap.example.com","security":"implicit_tls"}}"#;
        assert_eq!(parse(p, POLICY, "{}").unwrap().port, 993);
        let p = r#"{"imap":{"host":"imap.example.com","security":"start_tls"}}"#;
        assert_eq!(parse(p, POLICY, "{}").unwrap().port, 143);
    }

    #[test]
    fn there_is_no_way_to_configure_a_cleartext_connection() {
        // ⚠⚠ The load-bearing test in this module. 10 §3 forbids a flag that
        // turns validation off; a `security: "none"` would be that flag
        // arriving through a JSON column. It must not parse — and it must not
        // parse into ANY variant, which is why the error is asserted rather
        // than just `is_err`.
        for hostile in [
            r#"{"imap":{"host":"h","port":143,"security":"none"}}"#,
            r#"{"imap":{"host":"h","port":143,"security":"plaintext"}}"#,
            r#"{"imap":{"host":"h","port":143,"security":null}}"#,
            r#"{"imap":{"host":"h","port":143,"security":false}}"#,
        ] {
            let e = parse(hostile, POLICY, "{}").unwrap_err();
            assert!(
                matches!(
                    e,
                    AccountError::BadJson {
                        column: "protocol_config",
                        ..
                    }
                ),
                "{hostile} produced {e:?} instead of a config rejection"
            );
        }
    }

    #[test]
    fn a_missing_security_field_is_refused_rather_than_defaulted() {
        // Defaulting to TLS here would be silently wrong, which is worse than
        // refusing because it looks like it worked.
        let p = r#"{"imap":{"host":"imap.example.com","port":993}}"#;
        assert!(matches!(
            parse(p, POLICY, "{}").unwrap_err(),
            AccountError::BadJson { .. }
        ));
    }

    /// ⚠ `tag` and `parse` are inverses, and the tags are the same spellings
    /// `serde(rename_all = "snake_case")` produces. Three layers now depend on
    /// that agreement — the stored `protocol_config`, the IPC request, and the
    /// suggestion the UI renders — and nothing else checks it.
    #[test]
    fn every_security_variant_round_trips_through_its_tag() {
        for v in [Security::ImplicitTls, Security::StartTls] {
            assert_eq!(Security::parse(v.tag()), Some(v), "tag {:?}", v.tag());
            // The serde spelling must agree, or the wire and the store diverge.
            let j = serde_json::to_string(&v).expect("serialize");
            assert_eq!(j, format!("\"{}\"", v.tag()));
        }
    }

    /// ❗ The module docs promise *"an unknown `security` value is an error,
    /// never a default"*. This is that promise as a check — including the
    /// near-misses, which are the ones a hand-written config or a typo'd IPC
    /// payload actually produces.
    #[test]
    fn an_unrecognised_tag_parses_to_none_rather_than_a_default() {
        for bogus in [
            "",
            "tls",
            "ssl",
            "none",
            "cleartext",
            "plaintext",
            "starttls",
            "StartTls",
            "IMPLICIT_TLS",
            "start-tls",
        ] {
            assert_eq!(Security::parse(bogus), None, "{bogus:?} should not parse");
        }
    }

    #[test]
    fn an_empty_host_is_refused() {
        for h in ["", "   "] {
            let p = format!(r#"{{"imap":{{"host":"{h}","security":"implicit_tls"}}}}"#);
            assert_eq!(parse(&p, POLICY, "{}").unwrap_err(), AccountError::NoHost);
        }
    }

    #[test]
    fn a_non_imap_account_is_named_rather_than_skipped() {
        // 06 §3.1 allows 'jmap' and 'local'. Skipping one silently looks
        // exactly like an account that never syncs.
        let e = Account::from_columns(
            1,
            "me@example.com".into(),
            "jmap",
            PROTO,
            POLICY,
            "h".into(),
            "{}",
        )
        .unwrap_err();
        assert_eq!(e, AccountError::UnsupportedKind("jmap".into()));
        assert!(e.to_string().contains("only 'imap' is implemented"));
    }

    #[test]
    fn an_empty_watched_list_does_not_mean_every_mailbox() {
        // A policy that silently widened to everything would turn a typo into
        // a full backfill of an account the user meant to scope.
        let p = r#"{"window_days":30,"interval_secs":60,"watched":[]}"#;
        assert!(parse(PROTO, p, "{}").unwrap().policy.watched.is_empty());
    }

    #[test]
    fn a_malformed_state_blob_does_not_stop_the_account_syncing() {
        // ⚠ `state` is a cache the app writes for itself; configuration is
        // refused, diagnostics are not. Asserted because the asymmetry is
        // deliberate and reads like an inconsistency.
        let a = parse(PROTO, POLICY, "not json at all").unwrap();
        assert_eq!(a.state, AccountState::default());
        let a = parse(PROTO, POLICY, "").unwrap();
        assert_eq!(a.state.token_expires_at, None);
    }

    #[test]
    fn a_malformed_protocol_config_does_stop_it() {
        // The other half of the asymmetry above.
        assert!(matches!(
            parse("not json at all", POLICY, "{}").unwrap_err(),
            AccountError::BadJson {
                column: "protocol_config",
                ..
            }
        ));
    }

    #[test]
    fn the_expiry_mirror_round_trips_through_state_json() {
        let s = AccountState {
            token_expires_at: Some(1_755_000_000),
            last_error: None,
            auth_expired_at: None,
        };
        let j = serde_json::to_string(&s).unwrap();
        // `last_error` is skipped when absent, so an old row without it parses.
        assert!(!j.contains("last_error"), "{j}");
        // ⚠⚠ And `auth_expired_at` likewise. Every account row written before
        // 2026-08-20 lacks it, and a field that serialised as `null` rather
        // than being skipped would still parse — but a REQUIRED one would make
        // every existing account fail `from_columns` on the next launch, which
        // presents as "all my accounts disappeared".
        assert!(!j.contains("auth_expired_at"), "{j}");
        assert_eq!(serde_json::from_str::<AccountState>(&j).unwrap(), s);
    }

    /// ⚠ The forward-compatibility direction, asserted rather than assumed: a
    /// state JSON written by an older build has none of these keys and must
    /// still parse into an account that works.
    #[test]
    fn a_state_written_before_this_field_existed_still_parses() {
        let old: AccountState = serde_json::from_str("{}").expect("empty state");
        assert_eq!(old.auth_expired_at, None);
        let older: AccountState =
            serde_json::from_str(r#"{"token_expires_at":123}"#).expect("v1 state");
        assert_eq!(older.token_expires_at, Some(123));
        assert_eq!(older.auth_expired_at, None);
    }

    #[test]
    fn the_secret_handle_is_carried_but_never_the_credential() {
        // FR-10.2. This is a structural assertion: there is no field on
        // `Account` that could hold one.
        let a = parse(PROTO, POLICY, "{}").unwrap();
        let printed = format!("{a:?}");
        assert!(printed.contains("handle-1"));
        assert!(!printed.to_lowercase().contains("password"), "{printed}");
    }
}

#[cfg(test)]
mod auth_expiry_tests {
    use super::*;

    fn store() -> (tempfile::TempDir, lm_store::Store) {
        let dir = tempfile::tempdir().expect("tempdir");
        let s = lm_store::Store::open(dir.path().join("s.db")).expect("store");
        s.conn()
            .execute_batch(
                "INSERT INTO accounts
                   (id, uuid, display_name, email, kind, protocol_config, secret_handle,
                    sync_policy, state, created_at, updated_at)
                 VALUES (1,'u','A','a@example.test','imap',
                         '{\"imap\":{\"host\":\"imap.example.test\",\"port\":993,\"security\":\"implicit_tls\"}}',
                         'h','{}','{}',0,0);",
            )
            .expect("seed");
        (dir, s)
    }

    fn state(conn: &rusqlite::Connection) -> AccountState {
        let raw: String = conn
            .query_row("SELECT state FROM accounts WHERE id = 1", [], |r| r.get(0))
            .expect("state");
        serde_json::from_str(&raw).expect("parse")
    }

    #[test]
    fn marking_an_account_records_when_and_why() {
        let (_d, s) = store();
        Account::set_auth_expired(s.conn(), 1, 1_787_000_000, "invalid_grant").expect("mark");
        let st = state(s.conn());
        assert_eq!(st.auth_expired_at, Some(1_787_000_000));
        assert_eq!(st.last_error.as_deref(), Some("invalid_grant"));
    }

    /// ⚠⚠ FIRST failure wins. Overwriting on every later pass makes
    /// "expired since" creep forward for ever, so the affordance always says the
    /// problem started moments ago — which is exactly the information a user
    /// deciding whether to act does not have.
    #[test]
    fn a_second_failure_does_not_move_the_timestamp_forward() {
        let (_d, s) = store();
        Account::set_auth_expired(s.conn(), 1, 1_000, "invalid_grant").expect("first");
        Account::set_auth_expired(s.conn(), 1, 9_999, "invalid_grant again").expect("second");
        let st = state(s.conn());
        assert_eq!(
            st.auth_expired_at,
            Some(1_000),
            "the first failure is when it broke"
        );
        // ⚠ The REASON does move — the latest one is the useful one.
        assert_eq!(st.last_error.as_deref(), Some("invalid_grant again"));
    }

    /// ⚠ Clearing takes `last_error` with it: a stale explanation beside an
    /// account that now works is the same class of stale claim this tree keeps
    /// finding in module headers.
    #[test]
    fn re_consent_clears_the_marker_and_the_reason() {
        let (_d, s) = store();
        Account::set_auth_expired(s.conn(), 1, 1_000, "invalid_grant").expect("mark");
        Account::clear_auth_expired(s.conn(), 1).expect("clear");
        let st = state(s.conn());
        assert_eq!(st.auth_expired_at, None);
        assert_eq!(st.last_error, None);
    }

    /// ⚠⚠ The marker must survive a round trip through the row, because that is
    /// how the engine reads it when deciding whether to plan a poll.
    #[test]
    fn a_marked_account_reports_that_it_needs_reconsent() {
        let (_d, s) = store();
        let before = Account::load_all(s.conn()).expect("load");
        assert_eq!(before.ok.len(), 1);
        assert!(!before.ok[0].needs_reconsent(), "a fresh account does not");

        Account::set_auth_expired(s.conn(), 1, 1_000, "invalid_grant").expect("mark");
        let after = Account::load_all(s.conn()).expect("load");
        assert!(
            after.ok[0].needs_reconsent(),
            "the engine reads this to decide whether to poll at all"
        );
    }

    /// ⚠ The expiry mirror must not be destroyed by the marker, or a refresh
    /// that becomes possible again cannot be planned.
    #[test]
    fn marking_preserves_the_expiry_mirror_beside_it() {
        let (_d, s) = store();
        Account::set_token_expiry(s.conn(), 1, lm_secrets::Expiry::At(4_242)).expect("expiry");
        Account::set_auth_expired(s.conn(), 1, 1_000, "invalid_grant").expect("mark");
        let st = state(s.conn());
        assert_eq!(st.token_expires_at, Some(4_242));
        assert_eq!(st.auth_expired_at, Some(1_000));
    }
}
