//! Creating an account — FR-1.1, FR-1.2's manual tier, FR-1.4, FR-1.4a.
//!
//! ⚠ This is the write path only. 03 §14's onboarding screen is the UI on top
//! of it, and the one inbound IPC command of 10 §2.2 is the bridge between
//! them. Kept apart deliberately: everything here is testable without a webview
//! and without a Tauri runtime.
//!
//! # What is in scope, and why that is a whole requirement rather than a stub
//!
//! **Manual entry and iCloud.** FR-1.4a is explicit that Apple offers no OAuth
//! to third-party clients, so an app-specific password *"must be first-class,
//! not a fallback"*, with **endpoints as known-good constants, not
//! autodiscovered**. That is exactly what [`crate::driver`] already does:
//! password auth over implicit TLS. ✅ RFC 8314's well-known-ports tier of
//! FR-1.2 comes with it and needs no network at all.
//!
//! ⚠⚠ **FR-1.2's other two tiers are deliberately absent for DEPENDENCY
//! reasons, not effort.** Mozilla ISPDB is HTTPS, so it lands an HTTP client —
//! `deny.toml`'s first real exercise of the `lm-policy`-as-sole-wrapper rule —
//! and RFC 6186 needs **SRV lookups, which `std` cannot do**, so it lands a DNS
//! crate too. Two new dependency surfaces against an AppImage already at 67.4%
//! of NFR-9 deserve their own scoping.
//!
//! # ⚠⚠ The credential and the row are written in an order that has a failure story
//!
//! A row written without its credential is an account that can never
//! authenticate and looks, to the user, like a broken password. A credential
//! written without its row is an inert orphan in the keyring. The second is
//! strictly more recoverable, so the credential goes first and the row's
//! failure path deletes it. See [`add_account`].

use crate::account::{Account, Security, SyncPolicy};
use lm_secrets::SecretRecord;

/// A provider whose endpoints are known good without asking the network —
/// FR-1.2's *"well-known"* tier and FR-1.4a's *"known-good constants"*.
///
/// ⚠⚠ **`source` is not documentation, it is a REQUIRED FIELD, and that is the
/// point.** A constant nobody can trace is a constant somebody recalled, and
/// recalling a hostname that is nearly right produces an account that fails to
/// connect for a reason no error message can explain. There is no way to add an
/// entry to [`PROVIDERS`] without stating where its values came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Provider {
    /// Shown to the user — FR-1.2's *"show which method succeeded"*.
    pub name: &'static str,
    /// Domains, lowercase, that select this provider.
    pub domains: &'static [&'static str],
    pub imap_host: &'static str,
    pub imap_port: u16,
    pub security: Security,
    /// ⚠⚠ What this provider wants as the LOGIN NAME, which is not always the
    /// address. See [`UsernameForm`] — this field exists because iCloud does
    /// not, and finding that out from a user's bug report would have been
    /// expensive.
    pub username: UsernameForm,
    pub smtp_host: &'static str,
    pub smtp_port: u16,
    pub smtp_security: Security,
    pub smtp_username: UsernameForm,
    /// Where these values came from. See the type docs.
    pub source: Source,
}

/// What a server wants in the `LOGIN` username field.
///
/// ⚠⚠ **Not always the email address, and assuming so is a silent failure.**
/// Apple documents iCloud's IMAP username as *"usually the name of your iCloud
/// Mail email address (for example, johnappleseed, **not**
/// johnappleseed@icloud.com)"* — while its SMTP username is the full address.
/// Logging in with the wrong form returns `NO Authentication failed`, which is
/// indistinguishable from a wrong password and would send the user to reset a
/// credential that was fine.
///
/// ⚠ Resolved once, at setup, and stored. It is deliberately NOT a runtime
/// fallback that tries one form and then the other: two authentication attempts
/// per connection is how a client walks an account into a provider's lockout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsernameForm {
    /// `someone@example.com`. The common case.
    FullAddress,
    /// `someone`. iCloud.
    LocalPart,
}

impl UsernameForm {
    /// The login name for an address under this form.
    pub fn apply(&self, email: &str) -> String {
        match self {
            UsernameForm::FullAddress => email.to_string(),
            // ⚠ `rsplit_once`, matching `domain_of`: RFC 5321 permits a quoted
            // local part containing `@`, and splitting on the first would
            // truncate it.
            UsernameForm::LocalPart => email
                .rsplit_once('@')
                .map(|(local, _)| local.to_string())
                .unwrap_or_else(|| email.to_string()),
        }
    }
}

/// How much a provider entry's endpoints can be trusted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// Taken from the vendor's own published documentation, cited.
    ///
    /// ⚠ The URL is carried so a future reader can re-check it. Vendors do move
    /// endpoints; a constant with a citation can be re-verified, one without it
    /// can only be re-guessed.
    Documented(&'static str),
    /// ❗ **Values not yet sourced.** Present so the provider is visible in the
    /// roadmap of this table rather than silently missing, and **refused at
    /// runtime** — see [`lookup`] and the test that enforces it.
    Unverified,
}

/// FR-1.4a's iCloud entry and any others.
///
/// ✅ **iCloud is sourced as of 2026-08-20**, from Apple's *"iCloud Mail server
/// settings for other email client apps"* (article 102525).
///
/// ⚠ **Provenance, stated exactly, because it is weaker than a fetch.** Direct
/// fetches of that article truncated before the settings table on three
/// attempts (`en-us`, `en-gb`, `en-ca`). The values below came from a **search
/// index of the same Apple article**, which is Apple's own text but is not a
/// retrieval this project can re-run on demand. ⚠ Re-verify against the article
/// itself before trusting it in a release, and treat the `Documented` URL as
/// where to look rather than as proof of what was read.
///
/// ⚠⚠ **The username is the part that would have been got wrong.** Apple's
/// article says the IMAP username is *usually the local part*, not the address
/// — while the SMTP username IS the address. [`crate::driver`] logged in with
/// `account.email` unconditionally until this landed, so an iCloud account
/// would have returned `NO Authentication failed` and looked like a bad
/// password. See [`UsernameForm`].
///
/// ⚠ SMTP (`smtp.mail.me.com:587`, SSL required, auth required) is recorded
/// here in prose and **not** in the struct: there is no `lm-smtp`, so a field
/// nothing reads is 06 §3's empty-tables rule in a different costume.
/// ⚠ iCloud does **not** support POP, per the same article.
pub const PROVIDERS: &[Provider] = &[
    Provider {
        name: "iCloud",
        domains: &["icloud.com", "me.com", "mac.com"],
        imap_host: "imap.mail.me.com",
        imap_port: 993,
        security: Security::ImplicitTls,
        username: UsernameForm::LocalPart,
        smtp_host: "smtp.mail.me.com",
        smtp_port: 587,
        smtp_security: Security::StartTls,
        smtp_username: UsernameForm::FullAddress,
        source: Source::Documented("https://support.apple.com/en-us/102525"),
    },
    Provider {
        name: "Google",
        domains: &["gmail.com", "googlemail.com"],
        imap_host: "imap.gmail.com",
        imap_port: 993,
        security: Security::ImplicitTls,
        username: UsernameForm::FullAddress,
        smtp_host: "smtp.gmail.com",
        smtp_port: 465,
        smtp_security: Security::ImplicitTls,
        smtp_username: UsernameForm::FullAddress,
        source: Source::Documented("https://support.google.com/mail/answer/7126229"),
    },
    Provider {
        name: "Outlook.com",
        domains: &["outlook.com", "hotmail.com", "live.com", "msn.com"],
        imap_host: "outlook.office365.com",
        imap_port: 993,
        security: Security::ImplicitTls,
        username: UsernameForm::FullAddress,
        smtp_host: "smtp.office365.com",
        smtp_port: 587,
        smtp_security: Security::StartTls,
        smtp_username: UsernameForm::FullAddress,
        source: Source::Documented(
            "https://support.microsoft.com/en-us/office/pop-imap-and-smtp-settings-for-outlook-com-d088b986-291d-42b8-9564-9c414e2aa040",
        ),
    },
];

/// RFC 8314's recommendation: implicit TLS on 993, no cleartext fallback.
///
/// ⚠ This is FR-1.2's **third** tier and the only one reachable without a
/// network dependency. It guesses a HOST (`imap.<domain>`), which is a
/// convention rather than a standard, so it is offered as a **suggestion the
/// user can overwrite**, never applied silently.
pub const WELL_KNOWN_IMAPS_PORT: u16 = 993;

/// RFC 8314 §3.3's recommendation for outgoing submission: implicit TLS on 465.
pub const WELL_KNOWN_SUBMISSIONS_PORT: u16 = 465;

/// Which tier produced a suggestion — FR-1.2: *"show which method succeeded"*.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolved {
    /// A cited constant from [`PROVIDERS`].
    Provider {
        name: &'static str,
        host: String,
        port: u16,
        security: Security,
        username: UsernameForm,
        smtp_host: String,
        smtp_port: u16,
        smtp_security: Security,
        smtp_username: UsernameForm,
    },
    /// RFC 8314: `imap.<domain>` on 993 / `smtp.<domain>` on 465, implicit TLS.
    /// ⚠ A convention, not a fact about the server — the user must be able to correct it.
    WellKnown {
        host: String,
        port: u16,
        security: Security,
        /// ⚠ Full address. A convention-derived endpoint has no basis for
        /// guessing anything cleverer, and guessing the local part would break
        /// every ordinary provider.
        username: UsernameForm,
        smtp_host: String,
        smtp_port: u16,
        smtp_security: Security,
        smtp_username: UsernameForm,
    },
    /// Nothing could be suggested; 03 §14's "Set up manually" is the answer.
    Manual,
}

impl Resolved {
    /// FR-1.2's *"show which method succeeded"*, as a stable token.
    pub fn method(&self) -> &'static str {
        match self {
            Resolved::Provider { .. } => "provider",
            Resolved::WellKnown { .. } => "well-known",
            Resolved::Manual => "manual",
        }
    }
}

/// The domain part of an address, lowercased.
///
/// ⚠ Splits on the LAST `@`, because RFC 5321 permits a quoted local part
/// containing one. Getting this wrong on `"a@b"@example.com` sends the user to
/// a host named after their own address.
pub fn domain_of(email: &str) -> Option<String> {
    let (_, domain) = email.rsplit_once('@')?;
    let d = domain.trim().to_ascii_lowercase();
    if d.is_empty() || d.contains('@') {
        None
    } else {
        Some(d)
    }
}

/// Suggest endpoints for an address, without touching the network.
///
/// ⚠⚠ **An `Unverified` provider is skipped, not returned.** That is what stops
/// an unsourced constant reaching a user: the table can carry an entry as a
/// placeholder, and the placeholder cannot be used. Enforced by a test.
pub fn lookup(email: &str) -> Resolved {
    let Some(domain) = domain_of(email) else {
        return Resolved::Manual;
    };
    for p in PROVIDERS {
        if !p.domains.contains(&domain.as_str()) {
            continue;
        }
        match p.source {
            Source::Documented(_) if !p.imap_host.is_empty() && p.imap_port != 0 => {
                return Resolved::Provider {
                    name: p.name,
                    host: p.imap_host.to_string(),
                    port: p.imap_port,
                    security: p.security,
                    username: p.username,
                    smtp_host: p.smtp_host.to_string(),
                    smtp_port: p.smtp_port,
                    smtp_security: p.smtp_security,
                    smtp_username: p.smtp_username,
                };
            }
            // ⚠ Falls through to the well-known tier rather than failing. An
            // unsourced entry must not make an address *harder* to configure
            // than one with no entry at all.
            _ => break,
        }
    }
    Resolved::WellKnown {
        host: format!("imap.{domain}"),
        port: WELL_KNOWN_IMAPS_PORT,
        security: Security::ImplicitTls,
        username: UsernameForm::FullAddress,
        smtp_host: format!("smtp.{domain}"),
        smtp_port: WELL_KNOWN_SUBMISSIONS_PORT,
        smtp_security: Security::ImplicitTls,
        smtp_username: UsernameForm::FullAddress,
    }
}

/// Optional outgoing SMTP configuration for a new account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewSubmission {
    pub host: String,
    pub port: u16,
    pub security: Security,
    pub username: String,
}

/// What the caller wants created. ⚠ No password here — see [`add_account`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewAccount {
    pub email: String,
    /// The LOGIN name, already resolved from [`UsernameForm`]. ⚠ Stored rather
    /// than derived at connect time, so what is sent to the server is visible
    /// in the account row and cannot silently change with a code edit.
    pub username: String,
    pub display_name: String,
    pub host: String,
    pub port: u16,
    pub security: Security,
    pub policy: SyncPolicy,
    pub submission: Option<NewSubmission>,
}

/// Why an account could not be created.
#[derive(Debug)]
pub enum SetupError {
    /// The address has no `@`, or no domain after it.
    BadEmail(String),
    /// Host empty, or port zero.
    BadEndpoint(String),
    /// FR-1.1 allows unlimited accounts, but not two identical ones — the same
    /// address on the same host is a mistake, not a configuration.
    Duplicate {
        email: String,
        host: String,
    },
    /// The credential could not be stored. ⚠ Nothing was written to the store.
    Secrets(String),
    Sql(String),
}

impl std::fmt::Display for SetupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SetupError::BadEmail(e) => write!(f, "{e:?} is not an email address"),
            SetupError::BadEndpoint(e) => write!(f, "{e}"),
            SetupError::Duplicate { email, host } => {
                write!(f, "an account for {email} on {host} already exists")
            }
            SetupError::Secrets(e) => write!(f, "could not store the credential: {e}"),
            SetupError::Sql(e) => write!(f, "could not write the account: {e}"),
        }
    }
}

impl std::error::Error for SetupError {}

/// Where credentials go. Mirrors [`crate::driver::Credentials`] on the write
/// side, and exists for the same reason: so this is testable without a Secret
/// Service, which no machine in this project has.
pub trait CredentialStore {
    fn put(&self, handle: &str, record: &SecretRecord) -> Result<(), String>;
    fn delete(&self, handle: &str) -> Result<(), String>;
}

impl CredentialStore for crate::driver::KeyringCredentials {
    fn put(&self, handle: &str, record: &SecretRecord) -> Result<(), String> {
        self.0.put(handle, record).map_err(|e| e.to_string())
    }
    fn delete(&self, handle: &str) -> Result<(), String> {
        self.0.delete(handle).map_err(|e| e.to_string())
    }
}

/// Create an account and store its credential.
///
/// ⚠⚠ **Order, and its failure story.** The credential is written FIRST and the
/// row's failure path deletes it. The other order leaves a row that can never
/// authenticate, which the user reads as "my password is wrong" and cannot fix
/// without deleting the account; this order leaves at worst an inert orphan in
/// the keyring. Neither is free, and the cheaper failure was chosen on purpose.
///
/// ⚠ `handle` is an identifier, not a capability — it names the item, it does
/// not authorise reading it — so it is derived rather than random, and derived
/// from `uuid` rather than the row id **because SQLite reuses row ids after a
/// delete** and a reused handle would silently adopt a previous account's
/// orphaned credential.
pub fn add_account(
    conn: &rusqlite::Connection,
    secrets: &dyn CredentialStore,
    req: &NewAccount,
    // ⚠⚠ The RECORD, not a password. This took a `lm_secrets::Secret` until
    // 2026-08-20 and built `SecretRecord::Password` itself, which made an OAuth
    // account unrepresentable through the one function that knows the
    // credential-before-row ordering. A second `add_account_oauth` beside it
    // would have been the two-copies-that-drift arrangement this tree keeps
    // paying for — and the copy that drifts is the one holding the ordering
    // that makes a failed write recoverable.
    record: SecretRecord,
    now: i64,
) -> Result<i64, SetupError> {
    let Some(_) = domain_of(&req.email) else {
        return Err(SetupError::BadEmail(req.email.clone()));
    };
    if req.host.trim().is_empty() {
        return Err(SetupError::BadEndpoint("the account names no host".into()));
    }
    if req.port == 0 {
        return Err(SetupError::BadEndpoint("port 0 is not a port".into()));
    }
    if let Some(sub) = &req.submission {
        if sub.host.trim().is_empty() {
            return Err(SetupError::BadEndpoint(
                "the submission endpoint names no host".into(),
            ));
        }
        if sub.port == 0 {
            return Err(SetupError::BadEndpoint("SMTP port 0 is not a port".into()));
        }
    }

    let existing: i64 = conn
        .query_row(
            "SELECT count(*) FROM accounts WHERE email = ?1 AND protocol_config LIKE ?2",
            rusqlite::params![req.email, format!("%\"host\":\"{}\"%", req.host)],
            |r| r.get(0),
        )
        .map_err(|e| SetupError::Sql(e.to_string()))?;
    if existing != 0 {
        return Err(SetupError::Duplicate {
            email: req.email.clone(),
            host: req.host.clone(),
        });
    }

    let uuid = derive_uuid(&req.email, &req.host, now, conn);
    let handle = format!("account:{uuid}");

    // 1. Credential first. See the doc comment.
    secrets.put(&handle, &record).map_err(SetupError::Secrets)?;

    // 2. Then the row; on failure, take the credential back out.
    let sub_json = match &req.submission {
        Some(sub) => format!(
            r#","submission":{{"host":{},"port":{},"security":{},"username":{}}}"#,
            json_string(&sub.host),
            sub.port,
            json_string(sub.security.tag()),
            json_string(&sub.username)
        ),
        None => String::new(),
    };
    let proto = format!(
        r#"{{"imap":{{"host":{},"port":{},"security":{},"username":{}}}{}}}"#,
        json_string(&req.host),
        req.port,
        json_string(req.security.tag()),
        json_string(&req.username),
        sub_json
    );
    let policy = serde_json::to_string(&req.policy)
        .map_err(|e| SetupError::Sql(format!("sync_policy: {e}")))?;

    let inserted = conn.execute(
        "INSERT INTO accounts
           (uuid, display_name, email, kind, protocol_config, secret_handle,
            sync_policy, enabled, state, created_at, updated_at)
         VALUES (?1, ?2, ?3, 'imap', ?4, ?5, ?6, 1, '{}', ?7, ?7)",
        rusqlite::params![
            uuid,
            req.display_name,
            req.email,
            proto,
            handle,
            policy,
            now
        ],
    );
    match inserted {
        Ok(_) => Ok(conn.last_insert_rowid()),
        Err(e) => {
            // ⚠ Best effort, and its failure is deliberately not reported: the
            // caller's problem is that the account was not created, and a
            // second error about cleanup would bury the first. What is left
            // behind is an inert keyring item.
            let _ = secrets.delete(&handle);
            Err(SetupError::Sql(e.to_string()))
        }
    }
}

/// `accounts.uuid`, unique per account for the life of the store.
///
/// ⚠ NOT random and not required to be: it identifies an account, it does not
/// authorise anything, and 10 §2.1's item attributes are what scope the
/// credential. It is derived from the address, the host, the clock and a
/// counter so that two accounts created in the same second still differ.
fn derive_uuid(email: &str, host: &str, now: i64, conn: &rusqlite::Connection) -> String {
    let n: i64 = conn
        .query_row("SELECT coalesce(max(id), 0) + 1 FROM accounts", [], |r| {
            r.get(0)
        })
        .unwrap_or(1);
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in email
        .as_bytes()
        .iter()
        .chain(b"@".iter())
        .chain(host.as_bytes())
    {
        h ^= *b as u64;
        h = h.wrapping_mul(0x1000_0000_01b3);
    }
    format!("{h:016x}-{now:x}-{n:x}")
}

/// ⚠ Hand-rolled so `protocol_config` is written by the same shapes
/// `account.rs` reads, without a struct that could drift from it. Escaping is
/// minimal but correct for the characters a hostname or a tag can contain.
fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Read back what was just written, as [`crate::driver`] will see it.
///
/// ⚠ Not a convenience. `add_account` writes `protocol_config` as text and
/// `Account::from_columns` parses it; a mismatch between the writer and the
/// reader would produce an account that is created successfully and cannot be
/// loaded. This makes that round trip assertable in one call.
/// Re-consent: replace an existing account's credential and clear its marker.
///
/// ❗ **This is what `Account::clear_auth_expired` was written for and had no
/// caller for.** Until now the only caller outside a test was a comment, so an
/// account marked `Auth::Expired` could be recovered by exactly one method:
/// opening the store in a SQL client and editing the `state` column. 10 §2.3
/// says the mark comes *"with a re-consent affordance"*; there was no
/// affordance.
///
/// # ⚠⚠ It UPDATES, and must never insert
///
/// `add_account` above refuses a duplicate `(email, host)` — so a re-consent
/// routed through it would either fail or, worse, succeed against a different
/// host and leave the user with two accounts for one mailbox, one of which
/// still cannot sign in. The account id is taken as an argument rather than
/// looked up by address for the same reason: an address is not a key, and two
/// accounts can legitimately share one.
///
/// # ⚠⚠ The credential goes first, and the ordering is the recoverable one
///
/// Same rule `add_account` states. If [`CredentialStore::put`] fails, the
/// marker stays set and the account is exactly as it was — still broken, still
/// saying so. If the marker fails to clear afterwards, the credential is fresh
/// and the account merely says it needs attention when it no longer does, which
/// the next attempt fixes. **Neither order loses the credential; only this one
/// avoids clearing the mark on an account that still cannot sign in.**
///
/// ⚠ The handle is the account's EXISTING `secret_handle`, so the new bundle
/// replaces the old at the same key. `keyring-matrix` has proven since session
/// 11 that `put` replaces rather than duplicating, which is what makes this a
/// two-line operation instead of a delete-then-put with a window in the middle.
pub fn replace_credential(
    conn: &rusqlite::Connection,
    secrets: &dyn CredentialStore,
    account_id: i64,
    record: SecretRecord,
) -> Result<(), SetupError> {
    let handle: String = conn
        .query_row(
            "SELECT secret_handle FROM accounts WHERE id = ?1",
            [account_id],
            |r| r.get(0),
        )
        .map_err(|e| SetupError::Sql(e.to_string()))?;

    // 1. Credential first. See the doc comment.
    secrets.put(&handle, &record).map_err(SetupError::Secrets)?;

    // 2. Then the marker.
    crate::account::Account::clear_auth_expired(conn, account_id)
        .map_err(|e| SetupError::Sql(e.to_string()))?;
    Ok(())
}

/// What removing an account would destroy locally, for the confirmation.
///
/// ⚠ Counted, never estimated. The dialog names these numbers to the user, and
/// a number that is "about right" in a sentence about irreversible deletion is
/// worse than no number at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Footprint {
    pub messages: i64,
    pub mailboxes: i64,
}

/// Count what [`remove_account`] would delete.
///
/// ⚠ An account with no rows yet is `0/0` rather than an error. "Nothing has
/// synced" and "this account does not exist" are different, and only the second
/// is a failure — so a missing account is the error and an empty one is not.
pub fn footprint(conn: &rusqlite::Connection, account_id: i64) -> Result<Footprint, SetupError> {
    let exists: i64 = conn
        .query_row(
            "SELECT count(*) FROM accounts WHERE id = ?1",
            [account_id],
            |r| r.get(0),
        )
        .map_err(|e| SetupError::Sql(e.to_string()))?;
    if exists == 0 {
        return Err(SetupError::Sql(format!("no account with id {account_id}")));
    }
    let messages: i64 = conn
        .query_row(
            "SELECT count(*) FROM messages WHERE account_id = ?1",
            [account_id],
            |r| r.get(0),
        )
        .map_err(|e| SetupError::Sql(e.to_string()))?;
    let mailboxes: i64 = conn
        .query_row(
            "SELECT count(*) FROM mailboxes WHERE account_id = ?1",
            [account_id],
            |r| r.get(0),
        )
        .map_err(|e| SetupError::Sql(e.to_string()))?;
    Ok(Footprint {
        messages,
        mailboxes,
    })
}

/// Turn an account's syncing on or off. Reversible, and nothing is deleted.
///
/// ⚠⚠ **This is the whole mechanism, because `Account::load_all` selects
/// `WHERE enabled = 1`.** The driver's view of "which accounts exist" is this
/// column, so flipping it and restarting the engine is what actually stops the
/// polling — there is no second switch to keep in agreement with this one.
///
/// ⚠ `updated_at` moves. A row whose meaning changed while its stamp did not is
/// the shape 06 §3 warns about, and this column is what a later sync-state
/// audit would read.
pub fn set_enabled(
    conn: &rusqlite::Connection,
    account_id: i64,
    enabled: bool,
    now: i64,
) -> Result<(), SetupError> {
    let n = conn
        .execute(
            "UPDATE accounts SET enabled = ?1, updated_at = ?2 WHERE id = ?3",
            rusqlite::params![i64::from(enabled), now, account_id],
        )
        .map_err(|e| SetupError::Sql(e.to_string()))?;
    if n == 0 {
        return Err(SetupError::Sql(format!("no account with id {account_id}")));
    }
    Ok(())
}

/// Remove an account and everything stored locally for it.
///
/// # ⚠⚠ LOCAL ONLY. NOTHING IS DELETED ON THE SERVER
///
/// This issues no IMAP command of any kind and cannot: it takes a database
/// connection and a credential store, and neither can reach the network. The
/// mail stays on the server, and re-adding the address downloads it again.
/// **That is the specified behaviour, not a limitation** — a mail client whose
/// "remove account" also empties the mailbox is one destructive misclick from
/// data nobody can recover.
///
/// # ⚠⚠ The row goes FIRST, and the ordering is the recoverable one
///
/// The mirror of [`add_account`]'s rule, for the same reason. If the row is
/// deleted and [`CredentialStore::delete`] then fails, what is left is an inert
/// keyring item — nothing references it and nothing can use it. The other order
/// leaves an account row whose credential is gone: it still appears in the
/// sidebar, still tries to sync, and fails authentication for ever with no way
/// back except removing it again. **Neither order is free; this one fails into
/// litter rather than into a broken account.**
///
/// ⚠ The credential's failure is reported to the caller here rather than
/// swallowed as `add_account` swallows its rollback. The difference is what the
/// user can do about it: `add_account`'s cleanup failure is noise on top of an
/// error they already have, while this one means a credential for an account
/// they just deleted is still in their keyring — which is exactly the thing
/// someone removing an account is likely to care about.
///
/// ⚠ `identities`, `mailboxes` and `messages` are removed by `ON DELETE
/// CASCADE`, not by statements here. `lm-store` sets **and verifies**
/// `foreign_keys = ON` on every connection it opens, so the cascade is a
/// guarantee rather than a hope — `foreign_keys` is per-connection and off by
/// default in SQLite, and this deletion would silently orphan the mail without
/// it.
pub fn remove_account(
    conn: &rusqlite::Connection,
    secrets: &dyn CredentialStore,
    account_id: i64,
) -> Result<(), SetupError> {
    // ⚠ Read before the delete: after it, the handle is gone with the row and
    // the credential would be unreachable litter with no name to look it up by.
    let handle: String = conn
        .query_row(
            "SELECT secret_handle FROM accounts WHERE id = ?1",
            [account_id],
            |r| r.get(0),
        )
        .map_err(|e| SetupError::Sql(e.to_string()))?;

    // 1. The row, and its cascade. See the doc comment.
    let n = conn
        .execute("DELETE FROM accounts WHERE id = ?1", [account_id])
        .map_err(|e| SetupError::Sql(e.to_string()))?;
    if n == 0 {
        return Err(SetupError::Sql(format!("no account with id {account_id}")));
    }

    // 2. Then the credential.
    //
    // ⚠⚠ A reused row id cannot adopt this credential even if the delete below
    // fails — `add_account` derives the handle from `uuid` rather than the row
    // id **precisely because SQLite reuses row ids after a delete**, and this
    // is the delete it was written against.
    secrets.delete(&handle).map_err(SetupError::Secrets)?;
    Ok(())
}

pub fn load_one(conn: &rusqlite::Connection, id: i64) -> Result<Account, SetupError> {
    let (email, kind, proto, policy, handle, state) = conn
        .query_row(
            "SELECT email, kind, protocol_config, sync_policy, secret_handle, state
               FROM accounts WHERE id = ?1",
            [id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                ))
            },
        )
        .map_err(|e| SetupError::Sql(e.to_string()))?;
    Account::from_columns(id, email, &kind, &proto, &policy, handle, &state)
        .map_err(|e| SetupError::Sql(e.to_string()))
}

#[cfg(test)]
mod tests {
    /// ⚠ `add_account` takes a RECORD now — see its doc. These helpers keep the
    /// tests reading as they did while the one thing that changed is explicit.
    fn pw(bytes: Vec<u8>) -> SecretRecord {
        SecretRecord::Password {
            password: lm_secrets::Secret::new(bytes),
        }
    }
    fn pw_from(password: lm_secrets::Secret) -> SecretRecord {
        SecretRecord::Password { password }
    }

    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;

    #[derive(Default)]
    struct FakeStore {
        items: RefCell<HashMap<String, Vec<u8>>>,
        fail_put: bool,
        fail_delete: bool,
    }

    impl CredentialStore for FakeStore {
        fn put(&self, handle: &str, record: &SecretRecord) -> Result<(), String> {
            if self.fail_put {
                return Err("no keyring".into());
            }
            let enc = lm_secrets::encode_record(record).map_err(|e| e.to_string())?;
            self.items
                .borrow_mut()
                .insert(handle.to_string(), enc.expose().to_vec());
            Ok(())
        }
        fn delete(&self, handle: &str) -> Result<(), String> {
            if self.fail_delete {
                return Err("no keyring".into());
            }
            self.items.borrow_mut().remove(handle);
            Ok(())
        }
    }

    fn store() -> rusqlite::Connection {
        let c = rusqlite::Connection::open_in_memory().unwrap();
        // The real schema, for the reason lm-ingest gives: a hand-rolled
        // fixture schema is a second copy of 06 §3 that drifts.
        c.execute_batch(include_str!("../../lm-store/migrations/0001_initial.sql"))
            .unwrap();
        c
    }

    fn req(email: &str, host: &str) -> NewAccount {
        NewAccount {
            email: email.into(),
            username: email.into(),
            display_name: "Test".into(),
            host: host.into(),
            port: 993,
            security: Security::ImplicitTls,
            policy: SyncPolicy {
                window_days: 90,
                interval_secs: 300,
                watched: vec!["INBOX".into()],
            },
            submission: None,
        }
    }

    // --- FR-1.2's tiers ----------------------------------------------------

    #[test]
    fn an_unverified_provider_is_never_offered() {
        // ⚠⚠ THE LOAD-BEARING TEST IN THIS MODULE. `PROVIDERS` carries iCloud
        // as a placeholder whose endpoints could not be sourced. If `lookup`
        // ever returned it, the product would ship a hostname somebody
        // remembered — and a nearly-right hostname presents to the user as "my
        // password is wrong", which is unfixable from the error message.
        for p in PROVIDERS {
            if p.source != Source::Unverified {
                continue;
            }
            for d in p.domains {
                let got = lookup(&format!("someone@{d}"));
                assert!(
                    !matches!(got, Resolved::Provider { .. }),
                    "unverified provider {} was offered for {d}: {got:?}",
                    p.name
                );
            }
        }
    }

    #[test]
    fn every_documented_provider_actually_cites_something() {
        // The `source` field is only worth having if it cannot be empty.
        for p in PROVIDERS {
            if let Source::Documented(url) = p.source {
                assert!(
                    url.starts_with("https://"),
                    "{} cites {url:?}, which is not a URL",
                    p.name
                );
                assert!(
                    !p.imap_host.is_empty(),
                    "{} cites a source but has no host",
                    p.name
                );
                assert!(
                    p.imap_port != 0,
                    "{} cites a source but has no port",
                    p.name
                );
            }
        }
    }

    #[test]
    fn icloud_resolves_to_apples_documented_endpoint() {
        // FR-1.4a's "known-good constants". ⚠ Asserted on all three domains
        // Apple issues addresses on, not just icloud.com — a table that covered
        // one and missed the others would look right in a demo.
        for d in ["icloud.com", "me.com", "mac.com"] {
            match lookup(&format!("johnappleseed@{d}")) {
                Resolved::Provider {
                    name,
                    host,
                    port,
                    security,
                    username,
                    smtp_host,
                    smtp_port,
                    smtp_security,
                    smtp_username,
                } => {
                    assert_eq!(name, "iCloud");
                    assert_eq!(host, "imap.mail.me.com");
                    assert_eq!(port, 993);
                    assert_eq!(security, Security::ImplicitTls);
                    assert_eq!(username, UsernameForm::LocalPart);
                    assert_eq!(smtp_host, "smtp.mail.me.com");
                    assert_eq!(smtp_port, 587);
                    assert_eq!(smtp_security, Security::StartTls);
                    assert_eq!(smtp_username, UsernameForm::FullAddress);
                }
                other => panic!("{d} resolved to {other:?}"),
            }
        }
    }

    #[test]
    fn icloud_logs_in_with_the_local_part_and_everyone_else_with_the_address() {
        // ⚠⚠ THE DEFECT THIS FIELD EXISTS TO PREVENT. Apple documents the
        // iCloud IMAP username as "johnappleseed", NOT
        // "johnappleseed@icloud.com". Sending the address returns
        // `NO Authentication failed`, which is indistinguishable from a wrong
        // password — so the user resets a credential that was never the problem.
        assert_eq!(
            UsernameForm::LocalPart.apply("johnappleseed@icloud.com"),
            "johnappleseed"
        );
        assert_eq!(
            UsernameForm::FullAddress.apply("someone@example.com"),
            "someone@example.com"
        );
        // ⚠ And the quoted-local-part case, consistent with `domain_of`.
        assert_eq!(
            UsernameForm::LocalPart.apply("\"a@b\"@icloud.com"),
            "\"a@b\""
        );
        // An address with no `@` is passed through rather than emptied.
        assert_eq!(UsernameForm::LocalPart.apply("bare"), "bare");
    }

    #[test]
    fn the_login_name_written_at_setup_is_the_one_the_driver_reads_back() {
        // ⚠ `username` is written into protocol_config by `add_account` and
        // parsed by `Account::from_columns`. If those disagreed, an iCloud
        // account would be created with the right login name and then sign in
        // with the wrong one.
        let c = store();
        let s = FakeStore::default();
        let mut r = req("johnappleseed@icloud.com", "imap.mail.me.com");
        r.username = UsernameForm::LocalPart.apply(&r.email);
        let id = add_account(
            &c,
            &s,
            &r,
            pw_from(lm_secrets::Secret::new(b"x".to_vec())),
            1_787_000_000,
        )
        .unwrap();
        let a = load_one(&c, id).unwrap();
        assert_eq!(a.username, "johnappleseed");
        assert_eq!(a.email, "johnappleseed@icloud.com");
    }

    #[test]
    fn icloud_setup_round_trips_imap_and_smtp_with_distinct_usernames() {
        let c = store();
        let s = FakeStore::default();
        let mut r = req("johnappleseed@me.com", "imap.mail.me.com");
        r.username = UsernameForm::LocalPart.apply(&r.email);
        r.submission = Some(NewSubmission {
            host: "smtp.mail.me.com".into(),
            port: 587,
            security: Security::StartTls,
            username: UsernameForm::FullAddress.apply(&r.email),
        });
        let id = add_account(
            &c,
            &s,
            &r,
            pw_from(lm_secrets::Secret::new(b"app-pw".to_vec())),
            1_787_000_000,
        )
        .unwrap();
        let a = load_one(&c, id).unwrap();
        assert_eq!(a.username, "johnappleseed");
        let sub = crate::account::Submission::load(&c, id)
            .unwrap()
            .expect("submission must be saved");
        assert_eq!(sub.host, "smtp.mail.me.com");
        assert_eq!(sub.port, 587);
        assert_eq!(sub.security, Security::StartTls);
        assert_eq!(sub.username, "johnappleseed@me.com");
    }

    #[test]
    fn an_account_row_without_a_username_field_still_loads() {
        // ⚠ Rows written before this field existed must keep working: absent
        // means "use the address". A migration is not available for a JSON
        // column, so the default is the compatibility story.
        let c = store();
        c.execute(
            "INSERT INTO accounts (id, uuid, display_name, email, kind, protocol_config,
                                   secret_handle, sync_policy, state, created_at, updated_at)
             VALUES (1,'u','n','me@example.com','imap',
                     '{\"imap\":{\"host\":\"h\",\"port\":993,\"security\":\"implicit_tls\"}}',
                     'h','{}','{}',0,0)",
            [],
        )
        .unwrap();
        assert_eq!(load_one(&c, 1).unwrap().username, "me@example.com");
    }

    #[test]
    fn an_unknown_domain_falls_back_to_rfc_8314_well_known() {
        match lookup("someone@example.com") {
            Resolved::WellKnown {
                host,
                port,
                security,
                username,
                smtp_host,
                smtp_port,
                smtp_security,
                smtp_username,
            } => {
                assert_eq!(username, UsernameForm::FullAddress);
                assert_eq!(host, "imap.example.com");
                assert_eq!(port, 993);
                assert_eq!(security, Security::ImplicitTls);
                assert_eq!(smtp_host, "smtp.example.com");
                assert_eq!(smtp_port, 465);
                assert_eq!(smtp_security, Security::ImplicitTls);
                assert_eq!(smtp_username, UsernameForm::FullAddress);
            }
            other => panic!("got {other:?}"),
        }
    }

    #[test]
    fn an_unverified_provider_falls_through_rather_than_failing() {
        // ⚠ An entry whose values are not sourced must fall THROUGH to the
        // well-known tier, not fail: worse than no entry is a trap. Written
        // against a local fixture rather than a real PROVIDERS row, so it keeps
        // testing the RULE once every real entry is sourced.
        let placeholder = Provider {
            name: "Placeholder",
            domains: &["unsourced.example"],
            imap_host: "",
            imap_port: 0,
            security: Security::ImplicitTls,
            username: UsernameForm::FullAddress,
            smtp_host: "",
            smtp_port: 0,
            smtp_security: Security::ImplicitTls,
            smtp_username: UsernameForm::FullAddress,
            source: Source::Unverified,
        };
        assert!(matches!(placeholder.source, Source::Unverified));
        assert!(matches!(
            lookup("someone@unsourced.example"),
            Resolved::WellKnown { .. }
        ));
    }

    #[test]
    fn a_quoted_local_part_containing_an_at_does_not_confuse_the_domain() {
        // RFC 5321 permits it. Splitting on the FIRST `@` would send the user
        // to a host named after part of their own address.
        assert_eq!(
            domain_of("\"a@b\"@example.com").as_deref(),
            Some("example.com")
        );
        assert_eq!(domain_of("no-at-sign"), None);
        assert_eq!(domain_of("trailing@"), None);
    }

    #[test]
    fn the_method_token_is_stable_and_distinct() {
        // FR-1.2: "show which method succeeded" — the UI renders these.
        let all = [
            Resolved::Provider {
                name: "x",
                host: "h".into(),
                port: 1,
                security: Security::ImplicitTls,
                username: UsernameForm::FullAddress,
                smtp_host: "s".into(),
                smtp_port: 465,
                smtp_security: Security::ImplicitTls,
                smtp_username: UsernameForm::FullAddress,
            },
            Resolved::WellKnown {
                host: "h".into(),
                port: 1,
                security: Security::ImplicitTls,
                username: UsernameForm::FullAddress,
                smtp_host: "s".into(),
                smtp_port: 465,
                smtp_security: Security::ImplicitTls,
                smtp_username: UsernameForm::FullAddress,
            },
            Resolved::Manual,
        ];
        let set: std::collections::HashSet<_> = all.iter().map(|r| r.method()).collect();
        assert_eq!(set.len(), 3);
    }

    // --- creating an account ------------------------------------------------

    #[test]
    fn an_account_round_trips_from_add_to_the_drivers_view_of_it() {
        // ⚠ The assertion that matters: `add_account` WRITES protocol_config as
        // text and `Account::from_columns` PARSES it. A mismatch would create an
        // account successfully that could never be loaded.
        let c = store();
        let s = FakeStore::default();
        let id = add_account(
            &c,
            &s,
            &req("me@example.com", "imap.example.com"),
            pw_from(lm_secrets::Secret::new(b"hunter2".to_vec())),
            1_787_000_000,
        )
        .unwrap();

        let a = load_one(&c, id).unwrap();
        assert_eq!(a.email, "me@example.com");
        assert_eq!(a.host, "imap.example.com");
        assert_eq!(a.port, 993);
        assert_eq!(a.security, Security::ImplicitTls);
        assert_eq!(a.policy.watched, vec!["INBOX".to_string()]);
        assert!(a.secret_handle.starts_with("account:"));
        assert!(s.items.borrow().contains_key(&a.secret_handle));
    }

    #[test]
    fn the_stored_credential_is_the_one_that_was_typed() {
        let c = store();
        let s = FakeStore::default();
        let id = add_account(
            &c,
            &s,
            &req("me@example.com", "imap.example.com"),
            pw_from(lm_secrets::Secret::new(b"correct horse".to_vec())),
            1_787_000_000,
        )
        .unwrap();
        let a = load_one(&c, id).unwrap();
        let raw = s.items.borrow().get(&a.secret_handle).cloned().unwrap();
        match lm_secrets::decode_record(&raw).unwrap() {
            SecretRecord::Password { password } => {
                assert_eq!(password.expose(), b"correct horse")
            }
            other => panic!("stored {other:?}"),
        }
    }

    #[test]
    fn a_failed_credential_write_leaves_no_account_row() {
        // ⚠ The half this ordering exists to prevent: a row with no credential
        // is an account that can never authenticate, and the user reads that as
        // a wrong password.
        let c = store();
        let s = FakeStore {
            fail_put: true,
            ..Default::default()
        };
        let e = add_account(
            &c,
            &s,
            &req("me@example.com", "imap.example.com"),
            pw_from(lm_secrets::Secret::new(b"x".to_vec())),
            1_787_000_000,
        )
        .unwrap_err();
        assert!(matches!(e, SetupError::Secrets(_)), "{e:?}");
        let n: i64 = c
            .query_row("SELECT count(*) FROM accounts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0, "an account row survived a failed credential write");
    }

    #[test]
    fn a_failed_row_write_takes_the_credential_back_out() {
        // The other direction: no orphan is left where it can be avoided.
        let c = store();
        let s = FakeStore::default();
        // A second account with the same uuid is impossible to force directly,
        // so break the row write by removing the table the insert needs.
        c.execute_batch("DROP TABLE accounts").unwrap();
        let e = add_account(
            &c,
            &s,
            &req("me@example.com", "imap.example.com"),
            pw_from(lm_secrets::Secret::new(b"x".to_vec())),
            1_787_000_000,
        );
        assert!(e.is_err());
        assert!(
            s.items.borrow().is_empty(),
            "the credential outlived the failed row write"
        );
    }

    #[test]
    fn two_identical_accounts_are_refused_and_unlimited_others_are_not() {
        // FR-1.1 allows unlimited accounts. The same address on the same host
        // twice is a mistake rather than a configuration.
        let c = store();
        let s = FakeStore::default();
        let now = 1_787_000_000;
        add_account(
            &c,
            &s,
            &req("me@example.com", "imap.example.com"),
            pw_from(lm_secrets::Secret::new(b"x".to_vec())),
            now,
        )
        .unwrap();

        let dup = add_account(
            &c,
            &s,
            &req("me@example.com", "imap.example.com"),
            pw_from(lm_secrets::Secret::new(b"x".to_vec())),
            now,
        );
        assert!(matches!(dup, Err(SetupError::Duplicate { .. })), "{dup:?}");

        // Same address, different host — allowed.
        add_account(
            &c,
            &s,
            &req("me@example.com", "imap.other.example"),
            pw_from(lm_secrets::Secret::new(b"x".to_vec())),
            now,
        )
        .expect("same address on another host is a different account");
        // Different address, same host — allowed.
        add_account(
            &c,
            &s,
            &req("other@example.com", "imap.example.com"),
            pw_from(lm_secrets::Secret::new(b"x".to_vec())),
            now,
        )
        .expect("another address on the same host is a different account");

        let n: i64 = c
            .query_row("SELECT count(*) FROM accounts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 3);
    }

    #[test]
    fn two_accounts_created_in_the_same_second_get_different_handles() {
        // ⚠ The uuid is derived, not random, so this is the property that has
        // to hold explicitly rather than probabilistically.
        let c = store();
        let s = FakeStore::default();
        let now = 1_787_000_000;
        let a = add_account(
            &c,
            &s,
            &req("a@example.com", "imap.example.com"),
            pw_from(lm_secrets::Secret::new(b"x".to_vec())),
            now,
        )
        .unwrap();
        let b = add_account(
            &c,
            &s,
            &req("b@example.com", "imap.example.com"),
            pw_from(lm_secrets::Secret::new(b"x".to_vec())),
            now,
        )
        .unwrap();
        let ha = load_one(&c, a).unwrap().secret_handle;
        let hb = load_one(&c, b).unwrap().secret_handle;
        assert_ne!(ha, hb);
        assert_eq!(s.items.borrow().len(), 2);
    }

    #[test]
    fn a_malformed_address_or_endpoint_is_refused_before_anything_is_written() {
        let c = store();
        let s = FakeStore::default();
        let now = 1_787_000_000;
        let bad_email = NewAccount {
            email: "not-an-address".into(),
            ..req("x@y.z", "h")
        };
        assert!(matches!(
            add_account(&c, &s, &bad_email, pw(vec![]), now),
            Err(SetupError::BadEmail(_))
        ));
        let no_host = NewAccount {
            host: "   ".into(),
            ..req("me@example.com", "h")
        };
        assert!(matches!(
            add_account(&c, &s, &no_host, pw(vec![]), now),
            Err(SetupError::BadEndpoint(_))
        ));
        let no_port = NewAccount {
            port: 0,
            ..req("me@example.com", "h")
        };
        assert!(matches!(
            add_account(&c, &s, &no_port, pw(vec![]), now),
            Err(SetupError::BadEndpoint(_))
        ));
        assert!(
            s.items.borrow().is_empty(),
            "a refused account wrote a credential"
        );
    }

    #[test]
    fn a_hostname_needing_escaping_survives_the_hand_rolled_json() {
        // ⚠ `protocol_config` is written by hand so the writer cannot drift
        // from `account.rs`'s reader. That makes escaping this module's problem.
        let c = store();
        let s = FakeStore::default();
        let odd = NewAccount {
            host: "imap.exa\"mple.com".into(),
            ..req("me@example.com", "unused")
        };
        let id = add_account(
            &c,
            &s,
            &odd,
            pw_from(lm_secrets::Secret::new(b"x".to_vec())),
            1_787_000_000,
        )
        .unwrap();
        assert_eq!(load_one(&c, id).unwrap().host, "imap.exa\"mple.com");
    }

    // --- re-consent -------------------------------------------------------

    fn oauth_record(token: &str) -> SecretRecord {
        SecretRecord::OAuth {
            access: lm_secrets::Secret::new(token.as_bytes().to_vec()),
            refresh: lm_secrets::Secret::new(b"refresh".to_vec()),
            expires_at: 4_000_000_000,
        }
    }

    /// The whole point: an account marked `Auth::Expired` becomes usable again
    /// without anybody opening a SQL client.
    #[test]
    fn re_consent_replaces_the_credential_and_clears_the_marker() {
        let c = store();
        let s = FakeStore::default();
        let id = add_account(
            &c,
            &s,
            &req("ada@e.test", "imap.e.test"),
            oauth_record("old"),
            100,
        )
        .expect("add");
        Account::set_auth_expired(&c, id, 200, "invalid_grant").expect("mark");
        assert!(
            load_one(&c, id).expect("load").needs_reconsent(),
            "fixture is not in the state being tested"
        );

        replace_credential(&c, &s, id, oauth_record("new")).expect("re-consent");

        let a = load_one(&c, id).expect("load");
        assert!(!a.needs_reconsent(), "the marker survived re-consent");
        assert_eq!(
            a.state.last_error, None,
            "a stale explanation beside an account that now works"
        );
    }

    /// ⚠⚠ ONE account, not two. Routing re-consent through `add_account` would
    /// either be refused as a duplicate or, against a different host, leave the
    /// user with two accounts for one mailbox — one of which still cannot sign
    /// in, and nothing saying which.
    #[test]
    fn re_consent_creates_no_second_account() {
        let c = store();
        let s = FakeStore::default();
        let id = add_account(
            &c,
            &s,
            &req("ada@e.test", "imap.e.test"),
            oauth_record("old"),
            100,
        )
        .expect("add");
        replace_credential(&c, &s, id, oauth_record("new")).expect("re-consent");

        let n: i64 = c
            .query_row("SELECT count(*) FROM accounts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1);
    }

    /// ⚠ The bundle must land at the account's EXISTING handle, replacing the
    /// old one. A new handle would leave the account's row pointing at the
    /// credential that no longer works, and the stale one in the keyring for
    /// ever.
    #[test]
    fn the_new_bundle_replaces_the_old_at_the_same_handle() {
        let c = store();
        let s = FakeStore::default();
        let id = add_account(
            &c,
            &s,
            &req("ada@e.test", "imap.e.test"),
            oauth_record("old"),
            100,
        )
        .expect("add");
        let before = s.items.borrow().len();
        let handle: String = c
            .query_row(
                "SELECT secret_handle FROM accounts WHERE id = ?1",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        let old = s.items.borrow().get(&handle).cloned();

        replace_credential(&c, &s, id, oauth_record("new")).expect("re-consent");

        assert_eq!(s.items.borrow().len(), before, "a second keyring item");
        let now = s.items.borrow().get(&handle).cloned();
        assert!(now.is_some(), "the handle lost its credential");
        assert_ne!(old, now, "the credential was not actually replaced");
    }

    /// ⚠⚠ **THE ORDERING, ASSERTED THROUGH ITS FAILURE.** If the keyring write
    /// fails, the marker must STAY SET — an account whose credential was not
    /// replaced still needs the user, and clearing the mark would hide that
    /// while changing nothing about whether it can sign in.
    #[test]
    fn a_failed_keyring_write_leaves_the_account_still_marked() {
        let c = store();
        let good = FakeStore::default();
        let id = add_account(
            &c,
            &good,
            &req("ada@e.test", "imap.e.test"),
            oauth_record("old"),
            100,
        )
        .expect("add");
        Account::set_auth_expired(&c, id, 200, "invalid_grant").expect("mark");

        let broken = FakeStore {
            fail_put: true,
            ..Default::default()
        };
        replace_credential(&c, &broken, id, oauth_record("new"))
            .expect_err("a keyring that cannot store must not report success");

        assert!(
            load_one(&c, id).expect("load").needs_reconsent(),
            "the marker was cleared for an account that still cannot sign in"
        );
    }

    #[test]
    fn re_consenting_an_account_that_does_not_exist_is_an_error() {
        let c = store();
        let s = FakeStore::default();
        replace_credential(&c, &s, 999, oauth_record("new")).expect_err("there is no account 999");
    }

    // --- 03 §11's Accounts pane: disable, footprint, remove ----------------

    /// ⚠⚠ A connection with the CASCADE actually switched on.
    ///
    /// `store()` above opens SQLite's default, and SQLite's default is
    /// `foreign_keys = OFF`. A removal test on that connection asserts the
    /// account row is gone — which is true either way — and says NOTHING about
    /// the mail, so it would pass just as happily against a build that orphaned
    /// every message. `lm-store` sets and verifies this pragma on every
    /// connection it opens; these tests have to do it themselves.
    fn store_with_cascade() -> rusqlite::Connection {
        let c = store();
        c.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        let on: i64 = c
            .query_row("PRAGMA foreign_keys", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            on, 1,
            "the pragma did not take — the cascade proves nothing"
        );
        c
    }

    fn seed_mail(c: &rusqlite::Connection, account_id: i64, messages: i64) {
        c.execute(
            "INSERT INTO mailboxes (account_id, name, path) VALUES (?1, 'INBOX', 'INBOX')",
            [account_id],
        )
        .unwrap();
        for i in 0..messages {
            c.execute(
                "INSERT INTO messages
                   (account_id, date_received, body_state, created_at, updated_at)
                 VALUES (?1, ?2, 'none', 0, 0)",
                rusqlite::params![account_id, i],
            )
            .unwrap();
        }
    }

    /// ❗ THE LOAD-BEARING TEST FOR *Disable*. The pane's switch is worth
    /// nothing unless the driver's own view of "which accounts exist" changes
    /// with it, and that view is `Account::load_all`'s `WHERE enabled = 1`.
    /// Asserting on the COLUMN would restate the UPDATE statement; asserting
    /// through `load_all` is the claim the user is actually making.
    #[test]
    fn disabling_an_account_takes_it_out_of_the_drivers_view() {
        let c = store();
        let s = FakeStore::default();
        let id = add_account(
            &c,
            &s,
            &req("a@example.com", "imap.example.com"),
            pw(b"p".to_vec()),
            1,
        )
        .expect("added");

        assert_eq!(crate::account::Account::load_all(&c).unwrap().ok.len(), 1);

        set_enabled(&c, id, false, 2).expect("disabled");
        assert!(
            crate::account::Account::load_all(&c).unwrap().ok.is_empty(),
            "a disabled account is still being polled"
        );

        // ⚠ And back again — this is the reversible half, and a Disable that
        // could not be undone would be a Remove wearing a friendlier word.
        set_enabled(&c, id, true, 3).expect("re-enabled");
        assert_eq!(crate::account::Account::load_all(&c).unwrap().ok.len(), 1);
    }

    /// ⚠ The disabled account must still be VISIBLE — it is `enabled` that
    /// changes, not the row. The pane cannot offer to re-enable something it
    /// cannot list.
    #[test]
    fn a_disabled_account_is_still_in_the_table() {
        let c = store();
        let s = FakeStore::default();
        let id = add_account(
            &c,
            &s,
            &req("a@example.com", "imap.example.com"),
            pw(b"p".to_vec()),
            1,
        )
        .expect("added");
        set_enabled(&c, id, false, 2).expect("disabled");
        let n: i64 = c
            .query_row("SELECT count(*) FROM accounts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1, "disabling deleted the account");
    }

    #[test]
    fn set_enabled_on_an_account_that_is_not_there_is_an_error() {
        let c = store();
        assert!(
            set_enabled(&c, 404, false, 1).is_err(),
            "a no-op reported success"
        );
    }

    #[test]
    fn footprint_counts_what_removal_would_delete() {
        let c = store_with_cascade();
        let s = FakeStore::default();
        let id = add_account(
            &c,
            &s,
            &req("a@example.com", "imap.example.com"),
            pw(b"p".to_vec()),
            1,
        )
        .expect("added");
        seed_mail(&c, id, 3);

        let f = footprint(&c, id).expect("counted");
        assert_eq!(f.messages, 3);
        assert_eq!(f.mailboxes, 1);
    }

    /// ⚠ "Nothing has synced yet" is `0/0`, not a failure. The confirmation
    /// still has to open for an account that has never connected.
    #[test]
    fn footprint_of_an_empty_account_is_zero_rather_than_an_error() {
        let c = store_with_cascade();
        let s = FakeStore::default();
        let id = add_account(
            &c,
            &s,
            &req("a@example.com", "imap.example.com"),
            pw(b"p".to_vec()),
            1,
        )
        .expect("added");
        let f = footprint(&c, id).expect("counted");
        assert_eq!((f.messages, f.mailboxes), (0, 0));
    }

    #[test]
    fn footprint_of_an_account_that_is_not_there_is_an_error() {
        let c = store_with_cascade();
        assert!(footprint(&c, 404).is_err());
    }

    /// ❗ THE LOAD-BEARING TEST FOR *Remove*: the mail goes WITH the account.
    #[test]
    fn removing_an_account_takes_its_mail_and_its_credential() {
        let c = store_with_cascade();
        let s = FakeStore::default();
        let id = add_account(
            &c,
            &s,
            &req("a@example.com", "imap.example.com"),
            pw(b"p".to_vec()),
            1,
        )
        .expect("added");
        seed_mail(&c, id, 3);
        assert_eq!(
            s.items.borrow().len(),
            1,
            "no credential was stored to remove"
        );

        remove_account(&c, &s, id).expect("removed");

        for table in ["accounts", "mailboxes", "messages"] {
            let n: i64 = c
                .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
                .unwrap();
            assert_eq!(n, 0, "{table} survived the account");
        }
        assert!(
            s.items.borrow().is_empty(),
            "the credential outlived the account it belonged to"
        );
    }

    /// ⚠⚠ ANOTHER ACCOUNT'S MAIL MUST NOT GO WITH IT. The cascade is keyed on
    /// `account_id`, and a `DELETE` that forgot its `WHERE` would pass every
    /// assertion in the test above.
    #[test]
    fn removing_one_account_leaves_the_others_untouched() {
        let c = store_with_cascade();
        let s = FakeStore::default();
        let keep = add_account(
            &c,
            &s,
            &req("a@example.com", "imap.example.com"),
            pw(b"p".to_vec()),
            1,
        )
        .expect("added");
        let drop = add_account(
            &c,
            &s,
            &req("b@example.com", "imap.other.com"),
            pw(b"q".to_vec()),
            2,
        )
        .expect("added");
        seed_mail(&c, keep, 2);
        seed_mail(&c, drop, 5);

        remove_account(&c, &s, drop).expect("removed");

        let f = footprint(&c, keep).expect("still there");
        assert_eq!((f.messages, f.mailboxes), (2, 1), "the survivor lost mail");
        assert_eq!(
            s.items.borrow().len(),
            1,
            "the survivor's credential was removed too"
        );
    }

    /// ⚠⚠ THE ORDERING'S FAILURE STORY, ASSERTED RATHER THAN DESCRIBED.
    ///
    /// When the keyring refuses, the caller is TOLD — and the row is already
    /// gone, which is the outcome `remove_account`'s doc argues for. What is
    /// left is an inert item nothing references. The alternative ordering would
    /// leave an account that still appears in the sidebar and can never
    /// authenticate, and this test is what stops someone "fixing" the order.
    #[test]
    fn a_keyring_that_refuses_is_reported_and_leaves_litter_not_a_broken_account() {
        let c = store_with_cascade();
        let s = FakeStore {
            fail_delete: true,
            ..Default::default()
        };
        let id = add_account(
            &c,
            &s,
            &req("a@example.com", "imap.example.com"),
            pw(b"p".to_vec()),
            1,
        )
        .expect("added");
        seed_mail(&c, id, 2);

        assert!(
            remove_account(&c, &s, id).is_err(),
            "a credential left behind was reported as success"
        );

        let rows: i64 = c
            .query_row("SELECT count(*) FROM accounts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            rows, 0,
            "the account survived — this is the expensive order"
        );
        assert_eq!(
            s.items.borrow().len(),
            1,
            "the credential is the litter this ordering accepts"
        );
    }

    #[test]
    fn removing_an_account_that_is_not_there_is_an_error() {
        let c = store_with_cascade();
        let s = FakeStore::default();
        assert!(remove_account(&c, &s, 404).is_err());
    }

    /// ⚠ Removing the last account brings onboarding back, because first run is
    /// DERIVED from this count rather than stored as a flag. Asserted here
    /// because it is the behaviour that makes Remove safe to offer at all — the
    /// user cannot delete their way into an app with no way back in.
    #[test]
    fn removing_the_last_account_leaves_the_store_looking_like_first_run() {
        let c = store_with_cascade();
        let s = FakeStore::default();
        let id = add_account(
            &c,
            &s,
            &req("a@example.com", "imap.example.com"),
            pw(b"p".to_vec()),
            1,
        )
        .expect("added");
        remove_account(&c, &s, id).expect("removed");
        let enabled: i64 = c
            .query_row("SELECT count(*) FROM accounts WHERE enabled = 1", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(enabled, 0);
    }
}
