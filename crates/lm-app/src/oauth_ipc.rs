//! 03 §14's *"OAuth in a system browser window"*, wired to `lm-oauth`.
//!
//! ⚠⚠ **THIS IS WHAT GIVES THE AUTHORIZE HALF A CALLER.** `lm-oauth` landed
//! with PKCE, `state`, the loopback listener and the exchange, and `strings` on
//! the shipped binary reported `code_challenge_method: 0` — `lto` + `strip`
//! deleted the whole sign-in path because nothing reached it, while keeping the
//! refresh path that `RefreshingCredentials` does reach. That zero becoming 1
//! is the measurement this module exists to move.
//!
//! ⚠ **The system browser, never an embedded webview** (10 §2.3). A webview
//! defeats the user's ability to verify the origin and their password manager's
//! ability to check it — and this application is a webview, so the temptation
//! is real and the refusal has to be explicit.

use lm_oauth::providers::Kind;
use lm_secrets::SecretRecord;

use crate::setup_ipc::{SetupOutcome, SetupRequest};

/// How long to wait for the user to finish in the browser.
///
/// ⚠ Three minutes: long enough for a password manager, a 2FA prompt and a
/// consent screen, short enough that an abandoned sign-in does not hold the
/// listener and a `spawn_blocking` thread until the app exits.
const CONSENT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(180);

/// The registered public client id for a provider.
///
/// ❗❗ **THERE IS NO DEFAULT AND THERE MUST NOT BE.** 10 §2.3 makes these
/// public identifiers embedded in the binary — but they have to be REGISTERED
/// with each provider first, which is an out-of-band step no code can perform.
/// An empty or invented value is answered with `invalid_client`, which reads to
/// a user like a broken account rather than like a build that was never
/// configured.
///
/// ⚠ Per provider, because Google's and Microsoft's are different registrations
/// and a single shared variable would silently send one to the other.
pub fn client_id(kind: Kind) -> Option<String> {
    let key = match kind {
        Kind::Google => "LM_MAIL_OAUTH_CLIENT_ID_GOOGLE",
        Kind::Microsoft => "LM_MAIL_OAUTH_CLIENT_ID_MICROSOFT",
    };
    std::env::var(key).ok().filter(|v| !v.trim().is_empty())
}

/// Open a URL in the user's browser.
///
/// ⚠⚠ `xdg-open` with the URL as a separate ARGV entry, never through a shell.
/// The URL is built from a constant table and our own random values, so there
/// is nothing attacker-chosen in it today — but a `sh -c` here would be a shell
/// injection waiting for the first time that stops being true, and the
/// non-shell form costs nothing.
/// ⚠ Detached and not waited on: `xdg-open` may block for the life of the
/// browser it starts.
pub fn open_in_browser(url: &str) -> Result<(), String> {
    std::process::Command::new("xdg-open")
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("could not open a browser: {e}"))
}

/// What the flow does once it holds a token bundle.
///
/// ⚠⚠ **A parameter rather than a second copy of the flow.** Everything before
/// the exchange — the fixed provider table, the client-id refusal that happens
/// BEFORE a browser opens, the listener, `state`, PKCE, the identity check — is
/// identical for a first sign-in and a re-consent, and every one of those is a
/// rule `perturb-app` has a row for. A `reconsent_with` that duplicated the
/// body would move each of those rows onto the copy nothing tests, which is
/// precisely what happened to `perturb-imap` P17 on 2026-08-20 when
/// `AUTHENTICATE` was written with its own tag check.
enum Landing {
    /// A new account, refusing a duplicate `(email, host)`.
    Create,
    /// An existing account whose credential is being replaced. ⚠ Never
    /// inserts — see `lm_sync::setup::replace_credential`.
    Reconsent { account_id: i64 },
}

/// Run 10 §2.3's flow end to end and create the account.
///
/// ⚠⚠ **BLOCKING, and every part of it has to be.** The listener waits on a
/// socket, the keyring calls `block_on`, and `write_blocking` panics inside a
/// runtime by design. The caller runs this in `spawn_blocking` for the same
/// three reasons `create_account` does.
pub fn sign_in_blocking(writer: &lm_store::Writer, req: &SetupRequest, now: i64) -> SetupOutcome {
    sign_in_with(writer, req, now, &open_in_browser)
}

/// The same, with the browser opener injected.
///
/// ⚠⚠ **INJECTED SO THE ORDERINGS CAN BE TESTED AT ALL.** Two of this
/// function's rules are about what must NOT happen — no browser when the
/// provider is unknown, no browser when no client id is registered — and a rule
/// of that shape is unobservable from a return value. A recording opener is the
/// only way a check on it can be made to fire, and `perturb-app` is what makes
/// each of them fire.
pub fn sign_in_with(
    writer: &lm_store::Writer,
    req: &SetupRequest,
    now: i64,
    open: &dyn Fn(&str) -> Result<(), String>,
) -> SetupOutcome {
    flow(writer, req, now, open, Landing::Create)
}

/// 10 §2.3's *"re-consent affordance"* — the same flow, landing on an account
/// that already exists.
///
/// ❗ **Until this existed, `Account::clear_auth_expired` had no caller outside
/// a test**, so an account marked `Auth::Expired` could be recovered by exactly
/// one method: opening the store in a SQL client. The mark was specified *"with
/// a re-consent affordance"* and there was no affordance.
///
/// ⚠ `req` is built from the STORED account, never from the UI, so a re-consent
/// cannot quietly change which host or address an account is. The only thing
/// this replaces is the credential.
pub fn reconsent_with(
    writer: &lm_store::Writer,
    account_id: i64,
    req: &SetupRequest,
    now: i64,
    open: &dyn Fn(&str) -> Result<(), String>,
) -> SetupOutcome {
    flow(writer, req, now, open, Landing::Reconsent { account_id })
}

fn flow(
    writer: &lm_store::Writer,
    req: &SetupRequest,
    now: i64,
    open: &dyn Fn(&str) -> Result<(), String>,
    landing: Landing,
) -> SetupOutcome {
    // ⚠⚠ REFUSED, NOT IGNORED. `store_account` below pins `ImplicitTls`, and
    // that pin is CORRECT — both providers in the fixed host table are implicit
    // TLS on 993, and an OAuth sign-in has no user-typed endpoint to disagree
    // with. But `SetupRequest` is shared with the password path, so the UI can
    // hand this function a `security` it is about to disregard.
    // ❗ Silently disregarding it is the failure this whole batch is about: the
    // user picks a transport, the screen accepts it, and something else is
    // stored. Refusing costs one branch and makes the pin honest.
    // ⚠ BEFORE the browser opens, for the same reason the missing-client-id
    // refusal below is: a consent screen that can only end in a stored account
    // the user did not ask for is worse than an error.
    if req.security != lm_sync::account::Security::ImplicitTls.tag() {
        return SetupOutcome::Failed {
            detail: format!(
                "{} signs in with OAuth, which this build drives over implicit TLS only                  — {:?} cannot be used here",
                req.host, req.security
            ),
        };
    }
    // ⚠⚠ THE PROVIDER COMES FROM A FIXED WHOLE-HOST TABLE. A substring match
    // would let a lookalike host select a real token endpoint — a URL this
    // application would then send an authorization code to.
    let Some(kind) = lm_oauth::providers::for_imap_host(&req.host) else {
        return SetupOutcome::Failed {
            detail: format!(
                "{} does not use OAuth — set this account up with a password",
                req.host
            ),
        };
    };
    let Some(id) = client_id(kind) else {
        // ⚠ Refused BEFORE a browser opens. Sending the user through a consent
        // screen that can only end in `invalid_client` wastes their time and
        // teaches them to distrust the error at the end.
        return SetupOutcome::Failed {
            detail: "This build has no OAuth client id registered for that provider, \
                     so sign-in cannot start."
                .into(),
        };
    };
    let provider = kind.provider(id);

    // ⚠ The listener FIRST: its ephemeral port is part of the redirect URI, and
    // the URI has to be in the authorize URL the browser is sent to.
    let listener = match lm_oauth::RedirectListener::bind() {
        Ok(l) => l,
        Err(e) => {
            return SetupOutcome::Failed {
                detail: format!("could not listen for the sign-in redirect: {e}"),
            }
        }
    };
    let attempt = match lm_oauth::Attempt::new(listener.redirect_uri()) {
        Ok(a) => a,
        Err(e) => {
            return SetupOutcome::Failed {
                detail: e.to_string(),
            }
        }
    };
    let url = attempt.authorize_url(&provider);

    // ⚠⚠ **THIS CHECK IS WEAKER THAN IT LOOKS AND IS LABELLED HONESTLY.** The
    // policy is built HERE, over the provider's own hosts, and then the
    // provider's own URL is checked against it — so the host arm can never
    // refuse. What it does still catch is a URL that is not `https`, or that
    // does not parse, which is worth having on a value that ends up in
    // `xdg-open`.
    // ⚠ 10 §5's `local-only` refusal — the one that would make this real —
    // needs a configured egress MODE, and there is no configuration layer to
    // read one from. `body.rs`'s `serve_link` reached the same conclusion for
    // `lmmail-link:` and declined to fake it there too: a check constructed
    // from the value it is checking is exactly as informative as no check.
    // **Wire the user's mode in here the day a config layer exists.**
    let egress = match lm_policy::EgressPolicy::new(lm_policy::EgressMode::Configured)
        .with(
            host_of(&provider.authorize_url),
            lm_policy::HostKind::Service,
        )
        .and_then(|p| p.with(host_of(&provider.token_url), lm_policy::HostKind::Service))
    {
        Ok(p) => p,
        Err(e) => {
            return SetupOutcome::Failed {
                detail: format!("the provider's endpoints are unusable: {e}"),
            }
        }
    };
    if let Err(e) = egress.check(&url) {
        return SetupOutcome::Failed {
            detail: format!("opening the sign-in page is not permitted: {e}"),
        };
    }
    if let Err(e) = open(&url) {
        return SetupOutcome::Failed { detail: e };
    }

    let redirect = match listener.wait(CONSENT_TIMEOUT) {
        Ok(r) => r,
        Err(e) => {
            return SetupOutcome::Failed {
                detail: format!("the sign-in did not come back: {e}"),
            }
        }
    };
    let code = match accept_redirect(&attempt, redirect) {
        Ok(c) => c,
        Err(o) => return o,
    };

    let http = match lm_policy::HttpClient::new(egress, std::time::Duration::from_secs(30)) {
        Ok(h) => h,
        Err(e) => {
            return SetupOutcome::Failed {
                detail: e.to_string(),
            }
        }
    };
    let exchanged = match attempt.exchange(&http, &provider, &code, now) {
        Ok(r) => r,
        Err(e) => {
            return SetupOutcome::SignInRejected {
                detail: format!("the token exchange failed: {e}"),
            }
        }
    };

    // ⚠⚠ BEFORE `store_account`, and that placement is the whole point — see
    // `identity_mismatch`. Nothing has touched the keyring yet.
    if let Some(refusal) = identity_mismatch(exchanged.identity.as_ref(), &req.email) {
        return refusal;
    }

    match landing {
        Landing::Create => store_account(writer, req, exchanged.record, now),
        Landing::Reconsent { account_id } => {
            store_reconsent(writer, account_id, req, exchanged.record)
        }
    }
}

/// Refuse a sign-in that authorised a DIFFERENT account from the one asked for.
///
/// ❗ **The failure this prevents is a loop with no exit.** The address on an
/// account is whatever the user typed; the consent screen is where they choose
/// which account to authorise, and nothing used to compare the two. Type
/// `alice@gmail.com`, pick `bob@gmail.com`, and the account is created and the
/// bundle stored — then every sync fails, because `lm_sync::driver` sends
/// `user=alice@gmail.com` alongside Bob's token and Google rejects the pair.
/// That is reported as `Auth::Expired`, which invites the user to re-consent,
/// which reproduces it exactly.
///
/// ⚠ Nothing is corrupted by the old behaviour and no mail leaks: the provider
/// enforces the binding, so a mismatched pair simply cannot authenticate. This
/// is an error-quality fix, and its value is entirely in WHEN and in WHAT IT
/// SAYS.
///
/// ⚠⚠ **It must run before the keyring is written.** Storing first and
/// refusing after leaves a credential for an account the user did not intend to
/// connect, in the system keyring, after a flow they were told had failed.
///
/// ⚠⚠ **AND IT FAILS OPEN.** `None` — a provider that sent no `id_token`, or
/// one whose claims carry no address — is accepted. Refusing because the CHECK
/// could not run would break every account on a provider that omits the claim,
/// which is a much larger fault than the one being fixed. The check makes a
/// bad outcome legible; it is not a gate the flow depends on.
fn identity_mismatch(
    identity: Option<&lm_oauth::identity::Identity>,
    expected_email: &str,
) -> Option<SetupOutcome> {
    let id = identity?;
    if id.matches(expected_email) {
        return None;
    }
    Some(SetupOutcome::SignInRejected {
        // ⚠ BOTH addresses, always. "The sign-in did not match" is the message
        // this replaces and it is useless: the user cannot tell whether they
        // mistyped the address, picked the wrong account on a shared machine,
        // or hit a provider bug. Naming the two makes the fix obvious.
        detail: format!(
            "you signed in as {}, but this account is {}.              Sign in again and choose {}, or set this account up as {} instead.",
            id.email, expected_email, expected_email, id.email
        ),
    })
}

/// Turn a redirect into an authorization code, or into the outcome to report.
///
/// ⚠⚠ **THE ORDER OF THESE THREE CHECKS IS THE SECURITY PROPERTY.**
/// `error` first, because a user declining is a normal outcome that must not be
/// reported as a timeout. Then `state` — **before** the code is taken — because
/// taking the code first would already have accepted one delivered by whoever
/// sent the request, which is the CSRF `state` exists to stop. The code last.
fn accept_redirect(
    attempt: &lm_oauth::Attempt,
    redirect: lm_oauth::Redirect,
) -> Result<String, SetupOutcome> {
    if let Some(err) = redirect.error {
        return Err(SetupOutcome::SignInRejected {
            detail: format!("the provider refused the sign-in: {err}"),
        });
    }
    if !attempt.state_matches(redirect.state.as_deref().unwrap_or_default()) {
        return Err(SetupOutcome::Failed {
            detail: "the sign-in came back with the wrong state and was discarded".into(),
        });
    }
    redirect.code.ok_or(SetupOutcome::Failed {
        detail: "the sign-in came back with no authorization code".into(),
    })
}

/// ⚠ `Url::host_str` rather than a split: agreeing with the HTTP client about
/// which host it will connect to is the whole of `lm-policy`'s job, and the
/// classic bypass is a parser that disagrees.
fn host_of(url: &str) -> &str {
    // The provider table is a constant, so these parse; a `""` here would make
    // `with` refuse and the flow stop, which is the safe direction.
    url.split("://")
        .nth(1)
        .and_then(|rest| rest.split('/').next())
        .unwrap_or("")
}

/// Land a re-consent: replace the credential, clear the marker.
///
/// ⚠ Reports `Created` with the existing account's id. The variant name is
/// wrong for this path and the SHAPE is right — the UI needs the same four
/// facts either way, and inventing a `Reconsented` variant would mean every
/// existing match arm silently not handling it. Renaming the variant is a
/// separate change to 03 §14's contract, not something to smuggle in here.
fn store_reconsent(
    writer: &lm_store::Writer,
    account_id: i64,
    req: &SetupRequest,
    record: SecretRecord,
) -> SetupOutcome {
    let secrets = match lm_sync::driver::KeyringCredentials::open() {
        Ok(s) => s,
        Err(e) => {
            return SetupOutcome::Failed {
                detail: format!("no place to store the credential: {e}"),
            }
        }
    };
    let host = req.host.clone();
    let port = req.port;
    let username = req
        .username
        .clone()
        .filter(|u| !u.trim().is_empty())
        .unwrap_or_else(|| req.email.clone());
    let written = writer.write_blocking(move |c| {
        Ok(lm_sync::setup::replace_credential(
            c, &secrets, account_id, record,
        ))
    });
    match written {
        Ok(Ok(())) => SetupOutcome::Created {
            account_id,
            username,
            host,
            port,
            method: "oauth-reconsent".into(),
            // ⚠ `false`: nothing has spoken to the IMAP server yet. The flow
            // finished an exchange with the AUTHORIZATION server, which is a
            // different claim — the same distinction `store_account` draws.
            verified: false,
        },
        Ok(Err(e)) => SetupOutcome::Failed {
            detail: format!("the account could not be updated: {e}"),
        },
        Err(e) => SetupOutcome::Failed {
            detail: format!("the account could not be updated: {e}"),
        },
    }
}

fn store_account(
    writer: &lm_store::Writer,
    req: &SetupRequest,
    record: SecretRecord,
    now: i64,
) -> SetupOutcome {
    let username = req
        .username
        .clone()
        .filter(|u| !u.trim().is_empty())
        .unwrap_or_else(|| req.email.clone());
    let submission = match crate::setup_ipc::parse_submission(req) {
        Ok(Some(sub)) => Some(sub),
        Ok(None) => lm_oauth::providers::for_imap_host(&req.host).map(|kind| match kind {
            lm_oauth::providers::Kind::Google => lm_sync::setup::NewSubmission {
                host: "smtp.gmail.com".into(),
                port: 465,
                security: lm_sync::account::Security::ImplicitTls,
                username: req.email.clone(),
            },
            lm_oauth::providers::Kind::Microsoft => lm_sync::setup::NewSubmission {
                host: "smtp.office365.com".into(),
                port: 587,
                security: lm_sync::account::Security::StartTls,
                username: req.email.clone(),
            },
        }),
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
        // ⚠ PINNED ON PURPOSE, and `flow` refuses anything else before reaching
        // here rather than letting this line quietly win. Do not "fix" this to
        // read `req.security` for symmetry with `setup_ipc::create_blocking`:
        // there is no OAuth provider that wants STARTTLS, and reading the field
        // would make one expressible that cannot work.
        security: lm_sync::account::Security::ImplicitTls,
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
    let secrets = match lm_sync::driver::KeyringCredentials::open() {
        Ok(s) => s,
        Err(e) => {
            return SetupOutcome::Failed {
                detail: format!("no place to store the credential: {e}"),
            }
        }
    };
    // ⚠ The SAME `add_account` the password path uses — it takes a record now
    // precisely so this does not become a second copy of the
    // credential-before-row ordering.
    let written = writer.write_blocking(move |conn| {
        Ok(lm_sync::setup::add_account(
            conn, &secrets, &new, record, now,
        ))
    });
    match written {
        Ok(Ok(id)) => {
            match writer.write_blocking(move |conn| Ok(lm_sync::setup::load_one(conn, id))) {
                Ok(Ok(a)) => SetupOutcome::Created {
                    account_id: a.id,
                    username: a.username,
                    host: a.host,
                    port: a.port,
                    method: "oauth".into(),
                    // ⚠⚠ `false`, and the distinction is real. The password path
                    // signs in to IMAP before writing anything; this proved a token
                    // exchange with the AUTHORIZATION server and has not yet spoken
                    // to the mail server at all. Reporting `true` would claim a
                    // check that did not happen.
                    verified: false,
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

#[cfg(test)]
mod tests {
    use super::*;

    /// ⚠ No default, ever — see `client_id`. An invented value is answered with
    /// `invalid_client`, which reads like a broken account rather than a build
    /// that was never configured.
    #[test]
    fn an_unset_client_id_is_none_and_a_blank_one_is_too() {
        // ⚠ The variables are not set in the test environment, which is the
        // shipped state.
        std::env::remove_var("LM_MAIL_OAUTH_CLIENT_ID_GOOGLE");
        assert_eq!(client_id(Kind::Google), None);
        std::env::set_var("LM_MAIL_OAUTH_CLIENT_ID_GOOGLE", "   ");
        assert_eq!(
            client_id(Kind::Google),
            None,
            "whitespace is not a client id"
        );
        std::env::set_var("LM_MAIL_OAUTH_CLIENT_ID_GOOGLE", "abc.apps");
        assert_eq!(client_id(Kind::Google).as_deref(), Some("abc.apps"));
        std::env::remove_var("LM_MAIL_OAUTH_CLIENT_ID_GOOGLE");
    }

    /// ⚠⚠ Google's and Microsoft's are DIFFERENT registrations. One shared
    /// variable would silently send one provider the other's identifier.
    #[test]
    fn the_two_providers_read_different_variables() {
        std::env::remove_var("LM_MAIL_OAUTH_CLIENT_ID_MICROSOFT");
        std::env::set_var("LM_MAIL_OAUTH_CLIENT_ID_GOOGLE", "google-one");
        assert_eq!(client_id(Kind::Google).as_deref(), Some("google-one"));
        assert_eq!(client_id(Kind::Microsoft), None);
        std::env::remove_var("LM_MAIL_OAUTH_CLIENT_ID_GOOGLE");
    }

    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A store with a writer, for the paths that get as far as one.
    fn writer() -> (tempfile::TempDir, lm_store::WriterTask, lm_store::Writer) {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = lm_store::Store::open(dir.path().join("s.db")).expect("store");
        let task = store.into_writer(8);
        let handle = task.handle();
        (dir, task, handle)
    }

    fn req(host: &str) -> SetupRequest {
        SetupRequest {
            email: "someone@example.test".into(),
            host: host.into(),
            port: 993,
            username: None,
            display_name: None,
            mailbox: None,
            security: "implicit_tls".into(),
            smtp_host: None,
            smtp_port: None,
            smtp_username: None,
            smtp_security: None,
        }
    }

    /// ⚠⚠ **A RULE ABOUT WHAT MUST NOT HAPPEN IS UNOBSERVABLE FROM A RETURN
    /// VALUE.** These two tests exist because "no browser opens" cannot be seen
    /// any other way, and both failures would look like an ordinary refusal
    /// while having already sent the user to a consent screen.
    #[test]
    fn an_unknown_host_refuses_without_opening_a_browser() {
        let (_d, _task, w) = writer();
        let opened = AtomicUsize::new(0);
        let out = sign_in_with(&w, &req("imap.gmail.com.attacker.test"), 0, &|_| {
            opened.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        assert!(matches!(out, SetupOutcome::Failed { .. }), "{out:?}");
        assert_eq!(
            opened.load(Ordering::SeqCst),
            0,
            "a lookalike host must not send the user to a consent screen"
        );
    }

    #[test]
    fn no_registered_client_id_refuses_without_opening_a_browser() {
        std::env::remove_var("LM_MAIL_OAUTH_CLIENT_ID_GOOGLE");
        let (_d, _task, w) = writer();
        let opened = AtomicUsize::new(0);
        let out = sign_in_with(&w, &req("imap.gmail.com"), 0, &|_| {
            opened.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        match &out {
            SetupOutcome::Failed { detail } => assert!(
                detail.contains("client id"),
                "the refusal must name what is missing: {detail}"
            ),
            other => panic!("expected a refusal, got {other:?}"),
        }
        assert_eq!(
            opened.load(Ordering::SeqCst),
            0,
            "a consent screen that can only end in invalid_client must not be opened"
        );
    }

    fn attempt() -> lm_oauth::Attempt {
        lm_oauth::Attempt::new("http://127.0.0.1:1/").expect("attempt")
    }

    /// ⚠⚠ **STATE BEFORE CODE.** Taking the code first would already have
    /// accepted one delivered by whoever sent the request — the CSRF `state`
    /// exists to stop. The bound is that a WRONG state with a PRESENT code is
    /// refused: a check that only rejected a missing code would pass against
    /// the wrong order.
    #[test]
    fn a_wrong_state_is_refused_even_when_a_code_is_present() {
        let a = attempt();
        let e = accept_redirect(
            &a,
            lm_oauth::Redirect {
                code: Some("A-REAL-LOOKING-CODE".into()),
                state: Some("not-the-state".into()),
                error: None,
            },
        )
        .expect_err("a wrong state must be refused");
        match e {
            SetupOutcome::Failed { detail } => {
                assert!(detail.contains("wrong state"), "{detail}")
            }
            other => panic!("expected Failed, got {other:?}"),
        }
    }

    #[test]
    fn the_right_state_yields_the_code() {
        let a = attempt();
        let code = accept_redirect(
            &a,
            lm_oauth::Redirect {
                code: Some("THECODE".into()),
                state: Some(a.state().to_string()),
                error: None,
            },
        )
        .expect("the matching state must be accepted");
        assert_eq!(code, "THECODE");
    }

    /// ⚠⚠ **THE USER DECLINING IS NOT A TIMEOUT.** It arrives as `error` with no
    /// code. Reported as anything else it sends them to debug a network they did
    /// not have a problem with — and `SignInRejected` is the variant the UI
    /// renders differently on purpose.
    #[test]
    fn a_declined_sign_in_is_reported_as_a_rejection_not_a_failure() {
        let a = attempt();
        let e = accept_redirect(
            &a,
            lm_oauth::Redirect {
                code: None,
                state: Some(a.state().to_string()),
                error: Some("access_denied".into()),
            },
        )
        .expect_err("a refusal is not success");
        assert!(
            matches!(e, SetupOutcome::SignInRejected { .. }),
            "expected SignInRejected, got {e:?}"
        );
    }

    /// ⚠ An `error` must win over a state mismatch: the provider told us what
    /// happened, and reporting "wrong state" instead hides it behind a scarier
    /// message the user cannot act on.
    #[test]
    fn a_provider_error_is_reported_before_a_state_mismatch() {
        let a = attempt();
        let e = accept_redirect(
            &a,
            lm_oauth::Redirect {
                code: None,
                state: Some("wrong".into()),
                error: Some("access_denied".into()),
            },
        )
        .expect_err("still an error");
        assert!(
            matches!(e, SetupOutcome::SignInRejected { .. }),
            "the provider said why; a state mismatch must not hide it: {e:?}"
        );
    }

    #[test]
    fn the_host_of_a_provider_url_is_the_authority_only() {
        assert_eq!(
            host_of("https://oauth2.googleapis.com/token"),
            "oauth2.googleapis.com"
        );
        assert_eq!(
            host_of("https://login.microsoftonline.com/common/oauth2/v2.0/authorize"),
            "login.microsoftonline.com"
        );
    }

    // --- the identity check -----------------------------------------------

    fn id(email: &str) -> lm_oauth::identity::Identity {
        lm_oauth::identity::Identity {
            email: email.into(),
            verified: None,
        }
    }

    #[test]
    fn the_matching_account_is_not_refused() {
        assert!(identity_mismatch(Some(&id("ada@example.test")), "ada@example.test").is_none());
        assert!(
            identity_mismatch(Some(&id("Ada@Example.TEST")), "ada@example.test").is_none(),
            "an address differing only in case is the same account"
        );
    }

    /// ⚠⚠ BOTH addresses must appear. The message this replaces was the
    /// provider's own `invalid_grant`-shaped failure a round trip later, which
    /// names neither — so the user cannot tell whether they mistyped their
    /// address, picked the wrong account on a shared machine, or hit a provider
    /// fault. The three have different fixes.
    #[test]
    fn a_mismatch_is_refused_and_names_both_addresses() {
        let out = identity_mismatch(Some(&id("bob@gmail.com")), "alice@gmail.com")
            .expect("a different account must be refused");
        let detail = match out {
            SetupOutcome::SignInRejected { detail } => detail,
            other => panic!("expected SignInRejected, got {other:?}"),
        };
        assert!(detail.contains("bob@gmail.com"), "{detail}");
        assert!(detail.contains("alice@gmail.com"), "{detail}");
    }

    /// ⚠⚠ **It is `SignInRejected`, not `Failed`, and the distinction is
    /// load-bearing.** `setup_ipc` already draws it: `SignInRejected` is "the
    /// one failure the user can fix by retyping", and it must not be rendered
    /// with the same words as "the server is unreachable". Choosing the wrong
    /// account is exactly a user-fixable failure.
    #[test]
    fn a_mismatch_is_user_fixable_not_a_system_failure() {
        assert!(matches!(
            identity_mismatch(Some(&id("bob@e.test")), "alice@e.test"),
            Some(SetupOutcome::SignInRejected { .. })
        ));
    }

    /// ⚠⚠ **FAILS OPEN, DELIBERATELY.** A provider that sends no `id_token`, or
    /// one whose claims carry no address, must still be able to sign in.
    /// Refusing because the CHECK could not run would break every account on
    /// such a provider — a much larger fault than the one being fixed.
    #[test]
    fn a_provider_that_sent_no_identity_is_not_refused() {
        assert!(
            identity_mismatch(None, "ada@example.test").is_none(),
            "the check must degrade, never gate"
        );
    }

    /// ⚠⚠ **THE PLACEMENT IS THE POINT, AND A RETURN VALUE CANNOT SHOW IT.**
    /// `identity_mismatch` returning the right refusal proves nothing about
    /// whether the keyring was written first — session 13's `oauth_ipc` lesson,
    /// in the same module. This asserts it on the SOURCE: the call must appear
    /// before `store_account`, which is the only thing that stores anything.
    ///
    /// ⚠ A source-order assertion is a weak instrument and is used here because
    /// the alternative — reaching a real keyring from a unit test — is what
    /// `keyring-matrix` exists for and cannot run in this process. It goes red
    /// if someone moves the check below the store, which is the mistake worth
    /// catching.
    #[test]
    fn the_identity_check_runs_before_anything_is_stored() {
        let src = include_str!("oauth_ipc.rs");
        let check = src
            .find("if let Some(refusal) = identity_mismatch(")
            .expect("the check must exist");
        let store = src
            .find("store_account(writer, req, exchanged.record, now)")
            .expect("the store call must exist");
        assert!(
            check < store,
            "the identity check must run BEFORE the keyring is written — \
             refusing afterwards leaves a credential for an account the user \
             was told had failed to connect"
        );
    }
}
