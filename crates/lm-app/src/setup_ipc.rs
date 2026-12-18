//! 03 §14's onboarding, on the Rust side — the one inbound secret in the app.
//!
//! # ⚠⚠ This is the command 10 §2.2 was amended for
//!
//! §2.2 read *"Secrets never cross the IPC boundary"* with no direction until
//! 2026-08-20, which is unsatisfiable: onboarding screen 1 is a webview, so a
//! typed password has to get to `lm-secrets` somehow. The rule is now
//! **directional**, and this module is the whole of the inbound half:
//!
//! - **Outbound — never.** [`SetupOutcome`] carries an enum and an account id.
//!   There is no field that could hold a credential, and there could not be:
//!   02 §5 makes every command return type `Serialize`, and `lm_secrets::Secret`
//!   deliberately implements none, so a secret in a return type is a **compile
//!   error** rather than something review has to catch.
//! - **Inbound — exactly once, here.** The password arrives as a `String`,
//!   moves straight into a `Secret`, and is stored. It is never read back.
//!
//! ⚠ The residual exposure, stated because the alternative is a reader
//! assuming it is wiped: the password is un-zeroized in the webview's JS heap,
//! in Tauri's IPC deserialisation buffer, and in the `String` before the move.
//! None of that is reachable from this code. It is the same category as the
//! D-Bus message body in 10 §2.1 and is bounded by 10 §1.2, which already
//! concedes that malware running as the user reads process memory. **Not zero.**
//!
//! # ⚠⚠ Why every line of the real work runs inside `spawn_blocking`
//!
//! A `#[tauri::command]` runs on tokio, and this operation does three things
//! that must not happen on a runtime worker:
//!
//! 1. **A blocking IMAP login** over `std::io` — it would occupy a worker for
//!    up to the connect timeout, starving every other command.
//! 2. **`BlockingSecretStore`**, which builds its own current-thread runtime and
//!    calls `block_on`. Inside a runtime worker that **panics**.
//! 3. **`Writer::write_blocking`**, which panics inside a runtime by design —
//!    `lm-store`'s own tests assert that panic happens rather than papering
//!    over it.
//!
//! ❗ All three are the hazard session 9 walked into with `read_blocking`,
//! which *"would panic in the packaged app on a user's machine rather than in a
//! test"*. `spawn_blocking` moves the whole closure onto a pool thread, which
//! is not a worker, so all three become correct rather than merely tolerated.

use serde::Serialize;

/// What the UI is told. ⚠ There is no variant and no field that carries a
/// credential. See the module docs.
#[derive(Serialize, Debug, Clone, PartialEq, Eq, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum SetupOutcome {
    /// The account exists and its credential is stored.
    Created {
        account_id: i64,
        /// The login name actually stored — not always the address. ⚠ Shown so
        /// a user whose provider wants a local part can SEE that, rather than
        /// discovering it from a failed sign-in.
        username: String,
        host: String,
        port: u16,
        /// FR-1.2's *"show which method succeeded"*.
        method: String,
        /// Whether the credential was checked against the server first.
        verified: bool,
    },
    /// The server refused the credential. ⚠ Its own variant, because it is the
    /// one failure the user can fix by retyping, and it must not be rendered
    /// with the same words as "the server is unreachable".
    SignInRejected { detail: String },
    /// Everything else — unreachable host, refused endpoint, no keyring.
    Failed { detail: String },
}

/// What screen 1 offers before anything is typed — FR-1.2's network-free tiers.
///
/// ⚠ A **suggestion**, and the UI must let the user overwrite every field.
/// The well-known tier guesses a hostname by convention (`imap.<domain>`),
/// which is exactly the kind of guess a user has to be able to correct.
#[derive(Serialize, Debug, Clone, PartialEq, Eq, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct Suggestion {
    pub host: String,
    pub port: u16,
    pub username: String,
    /// `implicit_tls` or `start_tls` — see [`lm_sync::account::Security`].
    ///
    /// ⚠⚠ THIS SAID *"`implicit_tls` — the only value this build can drive"*
    /// until 2026-09-02, and it became FALSE the moment session 32's STARTTLS
    /// transport compiled. Nothing re-read it; no test could have. Corrected
    /// here rather than deleted, because the stale-claim failure is the point —
    /// it is the same shape as the *"Google and Outlook.com accounts are not
    /// supported yet"* sentence that sat on screen for a build that had just
    /// gained the whole OAuth flow.
    ///
    /// ⚠ STILL TRUE, and worth keeping straight: **there is no cleartext
    /// option.** `Security` has two variants and neither of them is one.
    /// STARTTLS here means a MANDATORY handshake — if it cannot be reached the
    /// connection fails, and a server that pipelines bytes before it is refused
    /// rather than drained.
    ///
    /// ⚠ Taken from whatever [`lm_sync::setup::lookup`] resolved, never
    /// hardcoded — see the note in [`suggest`].
    pub security: String,
    /// `provider` | `well-known` | `manual`.
    pub method: String,
    /// Set when a cited provider matched, for FR-1.2's "show which method".
    pub provider: Option<String>,
    /// ⚠⚠ Whether this host signs in with OAuth rather than a password, so the
    /// UI can offer the right thing. 03 §14 wants *"OAuth in a system browser
    /// window"* and a password field beside it would be a field that cannot
    /// work: Gmail and Outlook.com accept neither a password nor an
    /// app-specific one over IMAP.
    /// ⚠ Answered from `lm_oauth::providers`' FIXED whole-host table — the same
    /// one the sign-in and refresh paths use — so the UI cannot disagree with
    /// the backend about which accounts are OAuth.
    pub oauth: bool,
    pub smtp_host: String,
    pub smtp_port: u16,
    pub smtp_username: String,
    pub smtp_security: String,
}

/// Resolve endpoints for an address without touching the network.
///
/// ⚠ Pure and instant, so the UI can call it on every keystroke without a
/// spinner and without a request leaving the machine while someone is still
/// typing their address.
pub fn suggest(email: &str) -> Suggestion {
    use lm_sync::setup::{Resolved, UsernameForm};
    let r = lm_sync::setup::lookup(email);
    let method = r.method().to_string();
    // ⚠ Filled in below from the resolved HOST, never from the address domain:
    // `@gmail.com` and a Google Workspace domain both resolve to
    // `imap.gmail.com`, and only the host is what the sign-in and refresh paths
    // will look up. Deciding it twice from two different inputs is how the UI
    // and the backend end up disagreeing about which accounts are OAuth.
    let is_oauth = |h: &str| lm_oauth::providers::for_imap_host(h).is_some();
    // ⚠⚠ NAMING IT WHEN WE KNOW IT. `lm_sync::setup::lookup` has no Gmail entry,
    // so `gmail.com` resolves through the WELL-KNOWN tier to `imap.gmail.com` —
    // correct, but it made the UI say "No settings are published for this
    // domain" and offer "Sign in with your provider" for the most recognisable
    // mail provider there is. ⚠ Observed on the rig, not in a test: `tsc` was
    // clean and the matrix was 74/74 with that on screen.
    // ⚠ Taken from the same fixed host table as the `oauth` flag, so the name
    // and the branch can never disagree.
    let named = |h: &str| {
        lm_oauth::providers::for_imap_host(h).map(|k| match k {
            lm_oauth::providers::Kind::Google => "Google".to_string(),
            lm_oauth::providers::Kind::Microsoft => "Outlook.com".to_string(),
        })
    };
    match r {
        // ⚠⚠ `security` USED TO BE DISCARDED HERE. This arm ended in `..` and
        // wrote the literal `"implicit_tls"`, as did the two below — while
        // `Resolved` has carried a real `Security` on both of its resolving
        // variants all along. It was a no-op in behaviour, because every row in
        // `PROVIDERS` is `ImplicitTls`, and that is exactly why nothing noticed.
        // ❗ It is the same defect the `oauth` flag's comment above exists to
        // prevent: the UI and the backend deciding ONE FACT TWICE from two
        // different inputs. The first `start_tls` row added to that table would
        // have made this screen disagree with the connection it describes.
        Resolved::Provider {
            name,
            host,
            port,
            username,
            security,
            smtp_host,
            smtp_port,
            smtp_username,
            smtp_security,
        } => Suggestion {
            username: username.apply(email),
            oauth: is_oauth(&host),
            host,
            port,
            security: security.tag().into(),
            method,
            provider: Some(name.to_string()),
            smtp_host,
            smtp_port,
            smtp_username: smtp_username.apply(email),
            smtp_security: smtp_security.tag().into(),
        },
        Resolved::WellKnown {
            host,
            port,
            username,
            security,
            smtp_host,
            smtp_port,
            smtp_username,
            smtp_security,
        } => Suggestion {
            username: username.apply(email),
            oauth: is_oauth(&host),
            // ⚠ A well-known host that IS a known OAuth provider is named; one
            // that is not stays `None` and the UI says so honestly.
            provider: named(&host),
            host,
            port,
            security: security.tag().into(),
            method,
            smtp_host,
            smtp_port,
            smtp_username: smtp_username.apply(email),
            smtp_security: smtp_security.tag().into(),
        },
        // ⚠ Manual is the one arm with nothing to read: `Resolved::Manual`
        // carries no endpoint at all, so this literal is a DEFAULT OFFER rather
        // than a discarded resolution. RFC 8314's recommendation is the right
        // thing to put in front of someone who has to type the rest themselves,
        // and the picker lets them change it.
        Resolved::Manual => Suggestion {
            host: String::new(),
            port: 993,
            username: UsernameForm::FullAddress.apply(email),
            security: lm_sync::account::Security::ImplicitTls.tag().into(),
            method,
            provider: None,
            // ⚠ An unresolved address is never OAuth: there is no host to look
            // up, and guessing from the domain is the disagreement above.
            oauth: false,
            smtp_host: String::new(),
            smtp_port: 465,
            smtp_username: UsernameForm::FullAddress.apply(email),
            smtp_security: lm_sync::account::Security::ImplicitTls.tag().into(),
        },
    }
}

/// Whether onboarding should be shown.
///
/// ⚠⚠ DERIVED, never stored. There is no "onboarding completed" flag on
/// purpose: a flag can disagree with reality, and a flag saying *done* beside a
/// store with no accounts is a state nothing recovers from. Deriving it means
/// deleting the last account brings onboarding back, which is the behaviour a
/// user would want anyway and which costs no extra code to get.
#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct SetupState {
    pub enabled_accounts: i64,
    /// `enabled_accounts == 0`. Carried so the UI does not re-derive the rule
    /// and get it subtly different.
    pub needs_onboarding: bool,
}

impl SetupState {
    pub fn from_count(n: i64) -> Self {
        SetupState {
            enabled_accounts: n,
            needs_onboarding: n == 0,
        }
    }
}

/// Everything the command needs except the password.
///
/// ⚠ Split from the password deliberately: this struct is `Debug`, and it is
/// safe to be only because there is no credential on it. If one is ever added,
/// the derive has to go.
#[derive(serde::Deserialize, Debug, Clone, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct SetupRequest {
    pub email: String,
    pub display_name: Option<String>,
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub mailbox: Option<String>,
    /// `implicit_tls` or `start_tls`.
    ///
    /// ⚠⚠ **Required, and NOT `Option<String>`.** Absent is not "assume the
    /// strongest transport" — `lm_sync::account`'s module docs already settled
    /// this for the stored config and the same reasoning applies to the wire:
    /// *"defaulting to plaintext would be catastrophic; defaulting to TLS would
    /// be silently wrong, which is worse than refusing because it looks like it
    /// worked. Same for a missing field: absent is not empty."* A `serde`
    /// `Deserialize` on a non-`Option` field is what makes absence a refusal
    /// instead of a guess, so the type is doing the work here, not a check.
    ///
    /// ⚠ An unrecognised VALUE refuses too — see [`create_blocking`].
    pub security: String,
    #[serde(default)]
    pub smtp_host: Option<String>,
    #[serde(default)]
    pub smtp_port: Option<u16>,
    #[serde(default)]
    pub smtp_username: Option<String>,
    #[serde(default)]
    pub smtp_security: Option<String>,
}

/// Parse optional outgoing SMTP submission settings from [`SetupRequest`].
///
/// An absent or blank `smtp_host` yields `Ok(None)`; if a host is supplied, its
/// `smtp_security` must parse strictly (`implicit_tls` or `start_tls`) rather
/// than guessing a transport.
pub(crate) fn parse_submission(
    req: &SetupRequest,
) -> Result<Option<lm_sync::setup::NewSubmission>, SetupOutcome> {
    let Some(raw_host) = &req.smtp_host else {
        return Ok(None);
    };
    let host = raw_host.trim().to_string();
    if host.is_empty() {
        return Ok(None);
    }
    let raw_sec = req.smtp_security.as_deref().unwrap_or("");
    let security =
        lm_sync::account::Security::parse(raw_sec).ok_or_else(|| SetupOutcome::Failed {
            detail: format!(
                "unknown SMTP connection security {raw_sec:?} — expected implicit_tls or start_tls"
            ),
        })?;
    let port = match req.smtp_port {
        Some(0) => {
            return Err(SetupOutcome::Failed {
                detail: "SMTP port 0 is not a port".into(),
            })
        }
        Some(p) => p,
        None => security.default_submission_port(),
    };
    let username = req
        .smtp_username
        .clone()
        .filter(|u| !u.trim().is_empty())
        .unwrap_or_else(|| req.email.clone());
    Ok(Some(lm_sync::setup::NewSubmission {
        host,
        port,
        security,
        username,
    }))
}

/// The blocking half. Runs on a `spawn_blocking` thread — see the module docs
/// for the three separate reasons it must not be a runtime worker.
///
/// ⚠ Takes the password as a `Secret` already, so the only `String` form lives
/// in the command wrapper and dies there.
pub fn create_blocking(
    writer: &lm_store::Writer,
    req: &SetupRequest,
    password: lm_secrets::Secret,
    now: i64,
) -> SetupOutcome {
    // ⚠⚠ PARSED AND REFUSED BEFORE ANYTHING ELSE HAPPENS. Not defaulted — see
    // the field's docs and `lm_sync::account`'s module docs, which both say the
    // same thing: a security value that silently becomes something else is
    // worse than one that fails, because it looks like it worked.
    // ❗ This is the wire-level twin of the refusal `negotiate_starttls` makes
    // on the socket. Both exist so that "I asked for a transport and got a
    // different one" is impossible rather than merely unlikely.
    let security = match lm_sync::account::Security::parse(&req.security) {
        Some(s) => s,
        None => {
            return SetupOutcome::Failed {
                detail: format!(
                    "unknown connection security {:?} — expected implicit_tls or start_tls",
                    req.security
                ),
            };
        }
    };

    let form = lm_sync::setup::UsernameForm::FullAddress;
    let username = req
        .username
        .clone()
        .filter(|u| !u.trim().is_empty())
        .unwrap_or_else(|| form.apply(&req.email));

    let submission = match parse_submission(req) {
        Ok(s) => s,
        Err(outcome) => return outcome,
    };

    let new = lm_sync::setup::NewAccount {
        email: req.email.clone(),
        username,
        display_name: req
            .display_name
            .clone()
            .filter(|d| !d.trim().is_empty())
            .unwrap_or_else(|| req.email.clone()),
        host: req.host.clone(),
        port: req.port,
        security,
        policy: lm_sync::account::SyncPolicy {
            window_days: 90,
            interval_secs: 300,
            watched: vec![req
                .mailbox
                .clone()
                .filter(|m| !m.trim().is_empty())
                .unwrap_or_else(|| "INBOX".into())],
        },
        submission,
    };

    // ⚠⚠ VERIFY BEFORE WRITING. An account saved with a wrong password does not
    // present as "wrong password" — it presents as "sync is broken", days
    // later, with nothing pointing back at setup.
    if let Err(e) = verify(&new, &password) {
        return e;
    }

    let secrets = match lm_sync::driver::KeyringCredentials::open() {
        Ok(s) => s,
        Err(e) => {
            return SetupOutcome::Failed {
                // 10 §2.1: with no Secret Service and no vault, an account
                // cannot be configured and the app says so.
                detail: format!("no place to store the credential: {e}"),
            };
        }
    };

    // ⚠ `write_blocking`, not `write`: this thread is not a runtime worker, and
    // the credential/row ordering inside `add_account` has to stay inside one
    // call so its failure path can still take the credential back out.
    let written = writer.write_blocking(move |conn| {
        Ok(lm_sync::setup::add_account(
            conn,
            &secrets,
            &new,
            lm_secrets::SecretRecord::Password { password },
            now,
        ))
    });

    match written {
        Ok(Ok(id)) => {
            // Re-read rather than echo the request, so what the UI is told is
            // what the driver will see.
            match writer.write_blocking(move |conn| Ok(lm_sync::setup::load_one(conn, id))) {
                Ok(Ok(a)) => SetupOutcome::Created {
                    account_id: a.id,
                    username: a.username,
                    host: a.host,
                    port: a.port,
                    method: "manual".into(),
                    verified: true,
                },
                _ => SetupOutcome::Failed {
                    detail: "the account was created but could not be read back".into(),
                },
            }
        }
        Ok(Err(e)) => SetupOutcome::Failed {
            detail: e.to_string(),
        },
        Err(e) => SetupOutcome::Failed {
            detail: e.to_string(),
        },
    }
}

/// Sign in and hang up, writing nothing.
fn verify(
    new: &lm_sync::setup::NewAccount,
    password: &lm_secrets::Secret,
) -> Result<(), SetupOutcome> {
    let policy = lm_policy::EgressPolicy::new(lm_policy::EgressMode::Configured)
        .with(&new.host, lm_policy::HostKind::MailOrCalendar)
        .map_err(|e| SetupOutcome::Failed {
            detail: format!("host {:?} is unusable: {e}", new.host),
        })?;
    let tls = lm_imap::client_config(&[]).map_err(|e| SetupOutcome::Failed {
        detail: format!("TLS setup: {e}"),
    })?;
    let account = lm_sync::account::Account {
        id: 0,
        email: new.email.clone(),
        username: new.username.clone(),
        host: new.host.clone(),
        port: new.port,
        security: new.security,
        secret_handle: String::new(),
        policy: new.policy.clone(),
        state: Default::default(),
    };
    let record = lm_secrets::SecretRecord::Password {
        password: password.clone(),
    };
    match lm_sync::driver::ImapConnection::open(
        &policy,
        tls,
        &account,
        &record,
        std::time::Duration::from_secs(30),
        // ⚠ Verification only ever runs against a password here — setup has no
        // OAuth branch yet — so the clock is used by nothing on this path. It is
        // passed honestly rather than as a zero, which would become a token that
        // is always expired the day setup grows one.
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0),
    ) {
        Ok(c) => {
            c.logout();
            Ok(())
        }
        // ⚠⚠ An IMAP-level failure is the credential being REFUSED; anything
        // else is the connection never getting that far. The UI renders them
        // differently — one is "retype your password", the other is "check the
        // server" — and collapsing them sends people to fix the wrong thing.
        Err(lm_sync::driver::DriverError::Imap(e)) => Err(SetupOutcome::SignInRejected {
            detail: e.to_string(),
        }),
        Err(e) => Err(SetupOutcome::Failed {
            detail: e.to_string(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn onboarding_is_needed_exactly_when_there_are_no_accounts() {
        // ⚠ The rule lives here and not in the UI, so the two cannot drift.
        assert!(SetupState::from_count(0).needs_onboarding);
        assert!(!SetupState::from_count(1).needs_onboarding);
        assert!(!SetupState::from_count(7).needs_onboarding);
    }

    #[test]
    fn the_outcome_type_cannot_carry_a_credential() {
        // ⚠⚠ 10 §2.2's outbound half. This is a claim about something NOT
        // existing, which no runtime assertion can make — it is held by
        // `Secret` having no `Serialize` and by every command return type
        // needing one, so a secret in `SetupOutcome` is a compile error.
        //
        // What CAN be checked is that the rendered JSON of every variant
        // contains nothing that looks like a secret field.
        let created = SetupOutcome::Created {
            account_id: 1,
            username: "johnappleseed".into(),
            host: "imap.mail.me.com".into(),
            port: 993,
            method: "provider".into(),
            verified: true,
        };
        let j = serde_json::to_string(&created).unwrap();
        for forbidden in ["password", "secret", "token", "credential"] {
            assert!(!j.contains(forbidden), "{forbidden} appeared in {j}");
        }
    }

    #[test]
    fn a_refused_sign_in_is_its_own_outcome() {
        // The one failure a user can fix by retyping. Rendering it with the
        // same words as "the server is unreachable" sends them to check their
        // network instead of their password.
        let a = SetupOutcome::SignInRejected {
            detail: "NO Authentication failed".into(),
        };
        let b = SetupOutcome::Failed {
            detail: "connection refused".into(),
        };
        assert_ne!(
            serde_json::to_value(&a).unwrap()["kind"],
            serde_json::to_value(&b).unwrap()["kind"]
        );
    }

    #[test]
    fn icloud_is_suggested_with_apples_login_name_not_the_address() {
        // ⚠ The UI shows this before anything is typed into the password box,
        // so it is also where a user first sees that iCloud wants the local
        // part — rather than discovering it from a failed sign-in.
        let s = suggest("johnappleseed@icloud.com");
        assert_eq!(s.host, "imap.mail.me.com");
        assert_eq!(s.port, 993);
        assert_eq!(s.username, "johnappleseed");
        assert_eq!(s.method, "provider");
        assert_eq!(s.provider.as_deref(), Some("iCloud"));
        assert_eq!(s.smtp_host, "smtp.mail.me.com");
        assert_eq!(s.smtp_port, 587);
        assert_eq!(s.smtp_security, "start_tls");
        assert_eq!(s.smtp_username, "johnappleseed@icloud.com");
    }

    #[test]
    fn an_ordinary_domain_is_suggested_with_the_full_address() {
        let s = suggest("someone@example.com");
        assert_eq!(s.host, "imap.example.com");
        assert_eq!(s.username, "someone@example.com");
        assert_eq!(s.method, "well-known");
        assert_eq!(s.provider, None);
        assert_eq!(s.smtp_host, "smtp.example.com");
        assert_eq!(s.smtp_port, 465);
        assert_eq!(s.smtp_security, "implicit_tls");
        assert_eq!(s.smtp_username, "someone@example.com");
    }

    #[test]
    fn a_suggestion_never_offers_cleartext() {
        // 10 §3 has no cleartext path and `Security` has no variant for one.
        // This asserts the string the UI renders cannot say otherwise.
        //
        // ⚠⚠ REWRITTEN 2026-09-02, NOT DELETED, and the reason is the whole
        // point. It used to read `assert_eq!(suggest(e).security,
        // "implicit_tls")` — which was a correct assertion of the wrong thing.
        // It still PASSES today, because every row in `PROVIDERS` is
        // `ImplicitTls`; but the day someone adds a `start_tls` provider it
        // would fail, and the failure would be the test DEMANDING the very
        // hardcoding this batch removed. A test that pins a literal in place of
        // a property becomes a guard against fixing the code.
        // ❗ Same shape as session 32's driver test asserting the STARTTLS
        // refusal, and the window-CSP test asserting `lmmail-link:` must not
        // appear. Rewritten to check the PROPERTY: whatever is offered must be
        // a transport this build can actually drive, and none of them is
        // cleartext.
        for e in ["a@icloud.com", "a@example.com", "not-an-address"] {
            let offered = suggest(e).security;
            assert!(
                lm_sync::account::Security::parse(&offered).is_some(),
                "{e} was offered {offered:?}, which no `Security` variant names"
            );
        }
    }

    /// ⚠⚠ The regression guard for the defect this batch removed. `suggest`
    /// used to destructure `Resolved` with `..` and write a LITERAL, so it
    /// could not have disagreed with `lookup` — and equally could not have
    /// agreed with it. This asserts the two are the same answer.
    ///
    /// ❗ It is deliberately written against `lookup` rather than against the
    /// string `"implicit_tls"`. Pinning the literal is what the test above was
    /// doing wrong; this one stays true when the table changes.
    #[test]
    fn a_suggestion_reports_the_security_that_was_actually_resolved() {
        use lm_sync::setup::Resolved;
        for e in ["a@icloud.com", "a@example.com"] {
            let expected = match lm_sync::setup::lookup(e) {
                Resolved::Provider { security, .. } | Resolved::WellKnown { security, .. } => {
                    security.tag()
                }
                Resolved::Manual => continue,
            };
            assert_eq!(suggest(e).security, expected, "for {e}");
        }
    }

    /// ❗❗ THE SECURITY PROPERTY OF THIS BATCH, and it is testable because the
    /// parse happens before anything else in `create_blocking` — no keyring, no
    /// socket, no store write. That ordering is not incidental; it is what
    /// makes the check reachable from a unit test at all, the same lesson
    /// `negotiate_starttls` produced when it was extracted over generic R/W.
    ///
    /// ⚠ A request naming a transport this build does not understand must FAIL
    /// BY NAME. The alternative — quietly choosing implicit TLS — is the
    /// failure mode `lm_sync::account`'s module docs call *"silently wrong,
    /// which is worse than refusing because it looks like it worked."*
    #[test]
    fn an_unknown_security_token_is_refused_by_name() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = lm_store::Store::open(dir.path().join("s.db")).expect("store");
        let task = store.into_writer(8);
        let w = task.handle();

        for bogus in [
            "",
            "tls",
            "ssl",
            "none",
            "cleartext",
            "plaintext",
            "STARTTLS",
        ] {
            let req = SetupRequest {
                email: "someone@example.test".into(),
                display_name: None,
                host: "imap.example.test".into(),
                port: 143,
                username: None,
                mailbox: None,
                security: bogus.into(),
                smtp_host: None,
                smtp_port: None,
                smtp_username: None,
                smtp_security: None,
            };
            let out = create_blocking(&w, &req, lm_secrets::Secret::new(b"pw".to_vec()), 0);
            match out {
                SetupOutcome::Failed { detail } => assert!(
                    detail.contains("unknown connection security"),
                    "{bogus:?} refused, but with the wrong message: {detail}"
                ),
                other => panic!("{bogus:?} was not refused: {other:?}"),
            }
        }

        // ⚠ THE CONTROL. Without it this test passes just as well against a
        // `create_blocking` that refuses EVERYTHING, which would be a guard
        // that cannot be switched off — session 32's *"a guard that passes is
        // not a guard that works"*, one layer in. Both accepted tokens must get
        // PAST the parse; they then fail later, on the network or the keyring,
        // and that later failure is what tells us the parse let them through.
        for good in ["implicit_tls", "start_tls"] {
            let req = SetupRequest {
                email: "someone@example.test".into(),
                display_name: None,
                host: "imap.example.test".into(),
                port: 143,
                username: None,
                mailbox: None,
                security: good.into(),
                smtp_host: None,
                smtp_port: None,
                smtp_username: None,
                smtp_security: None,
            };
            let out = create_blocking(&w, &req, lm_secrets::Secret::new(b"pw".to_vec()), 0);
            if let SetupOutcome::Failed { detail } = &out {
                assert!(
                    !detail.contains("unknown connection security"),
                    "{good:?} should have parsed, but the parse refused it: {detail}"
                );
            }
        }
    }

    #[test]
    fn an_unknown_smtp_security_token_is_refused_by_name() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = lm_store::Store::open(dir.path().join("s.db")).expect("store");
        let task = store.into_writer(8);
        let w = task.handle();
        let req = SetupRequest {
            email: "someone@me.com".into(),
            display_name: None,
            host: "imap.mail.me.com".into(),
            port: 993,
            username: Some("someone".into()),
            mailbox: None,
            security: "implicit_tls".into(),
            smtp_host: Some("smtp.mail.me.com".into()),
            smtp_port: Some(587),
            smtp_username: Some("someone@me.com".into()),
            smtp_security: Some("cleartext".into()),
        };
        let out = create_blocking(&w, &req, lm_secrets::Secret::new(b"pw".to_vec()), 0);
        match out {
            SetupOutcome::Failed { detail } => assert!(
                detail.contains("unknown SMTP connection security"),
                "wrong error message: {detail}"
            ),
            other => panic!("expected refusal, got {other:?}"),
        }
    }

    #[test]
    fn an_unparseable_address_still_returns_a_usable_starting_point() {
        // ⚠ The UI calls this on every keystroke, so it sees half-typed
        // addresses constantly. It must never fail — it returns the manual
        // tier with an empty host for the user to fill in.
        let s = suggest("not-an-address");
        assert_eq!(s.method, "manual");
        assert!(s.host.is_empty());
        assert_eq!(s.port, 993);
    }
}
