//! `--add-account` — creating an account without a UI.
//!
//! # ⚠⚠ The password is read from STDIN, never from `argv`
//!
//! An argument is visible in `/proc/<pid>/cmdline` to every process the user
//! owns, and it lands in shell history. `--seed-from` set the precedent for a
//! developer affordance that writes to the store and exits; this one carries a
//! credential, so it also has to not leak it in the process table.
//!
//! ⚠ This is **not** 03 §14's onboarding screen and does not replace it. It is
//! the write path made reachable so slice A can be run and verified before the
//! UI exists — the same reason `--sync-once` exists.
//!
//! # What it does
//!
//! FR-1.2's tiers that need no network: a cited provider constant if there is
//! one, else RFC 8314's `imap.<domain>:993` implicit TLS, else manual. It
//! **prints which tier answered**, which FR-1.2 requires in as many words.
//!
//! ⚠ `--host` and `--port` override the suggestion, because 03 §14 puts manual
//! entry behind "Set up manually" and a suggestion the user cannot overrule is
//! not a suggestion. The well-known tier guesses a *hostname* by convention,
//! which is exactly the kind of guess a user must be able to correct.

use std::io::Read;

/// ⚠ `Debug` is derived and safe here BECAUSE there is no password field —
/// the credential is read from stdin inside `run` and never stored on this
/// struct. If one is ever added, this derive has to go: 10 §2.2's guarantee is
/// that a secret cannot reach a log line, and a derived `Debug` is exactly how
/// it would.
#[derive(Debug)]
pub struct Args {
    pub email: String,
    pub display_name: Option<String>,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub mailbox: String,
    pub username: Option<String>,
    pub verify: bool,
    pub smtp_host: Option<String>,
    pub smtp_port: Option<u16>,
    pub smtp_security: Option<String>,
    pub smtp_username: Option<String>,
    /// 06 §3.1's `sync_policy.interval_secs`.
    ///
    /// ⚠ A flag because `packaging/engine-live.sh` has to observe a SECOND,
    /// unattended poll: the default 300 s would make that run five minutes, and
    /// `lm_sync::engine` floors the interval at 30 s anyway, so anything below
    /// that is clamped rather than honoured.
    pub interval_secs: u64,
}

/// Parse the flags this subcommand understands.
///
/// ⚠ Returns an error rather than ignoring an unknown flag. A typo'd
/// `--porta 993` that was silently dropped would create an account on the
/// wrong port and read as a server problem.
pub fn parse(args: &[String]) -> Result<Args, String> {
    let mut out = Args {
        email: String::new(),
        display_name: None,
        host: None,
        port: None,
        mailbox: "INBOX".into(),
        username: None,
        verify: true,
        smtp_host: None,
        smtp_port: None,
        smtp_security: None,
        smtp_username: None,
        interval_secs: 300,
    };
    let i = args
        .iter()
        .position(|a| a == "--add-account")
        .ok_or("no --add-account")?;
    out.email = args
        .get(i + 1)
        .cloned()
        .ok_or("--add-account needs an email address")?;
    if out.email.starts_with("--") {
        return Err("--add-account needs an email address".into());
    }
    let mut j = i + 2;
    while j < args.len() {
        match args[j].as_str() {
            "--host" => {
                out.host = Some(args.get(j + 1).cloned().ok_or("--host needs a value")?);
                j += 2;
            }
            "--port" => {
                let v = args.get(j + 1).ok_or("--port needs a value")?;
                out.port = Some(v.parse().map_err(|_| format!("{v:?} is not a port"))?);
                j += 2;
            }
            "--name" => {
                out.display_name = Some(args.get(j + 1).cloned().ok_or("--name needs a value")?);
                j += 2;
            }
            "--username" => {
                out.username = Some(args.get(j + 1).cloned().ok_or("--username needs a value")?);
                j += 2;
            }
            "--smtp-host" => {
                out.smtp_host = Some(
                    args.get(j + 1)
                        .cloned()
                        .ok_or("--smtp-host needs a value")?,
                );
                j += 2;
            }
            "--smtp-port" => {
                let v = args.get(j + 1).ok_or("--smtp-port needs a value")?;
                out.smtp_port = Some(
                    v.parse()
                        .map_err(|_| format!("{v:?} is not an SMTP port"))?,
                );
                j += 2;
            }
            "--smtp-security" => {
                out.smtp_security = Some(
                    args.get(j + 1)
                        .cloned()
                        .ok_or("--smtp-security needs a value")?,
                );
                j += 2;
            }
            "--smtp-username" => {
                out.smtp_username = Some(
                    args.get(j + 1)
                        .cloned()
                        .ok_or("--smtp-username needs a value")?,
                );
                j += 2;
            }
            "--mailbox" => {
                out.mailbox = args.get(j + 1).cloned().ok_or("--mailbox needs a value")?;
                j += 2;
            }
            "--interval" => {
                let v = args.get(j + 1).ok_or("--interval needs a value")?;
                out.interval_secs = v
                    .parse()
                    .map_err(|_| format!("{v:?} is not a number of seconds"))?;
                j += 2;
            }
            // ⚠ An opt-out, not an opt-in. See `run`.
            "--no-verify" => {
                out.verify = false;
                j += 1;
            }
            // ⚠⚠ Refused explicitly. A password on the command line is visible
            // in the process table to every process this user owns and lands in
            // shell history, and someone WILL try this.
            "--password" | "--pass" => {
                return Err(
                    "the password is read from stdin, never from the command line — \
                            pipe it in, e.g. `printf %s \"$PW\" | lm-mail --add-account …`"
                        .into(),
                )
            }
            other => return Err(format!("unknown option {other:?}")),
        }
    }
    Ok(out)
}

/// Create the account. Returns the line to print.
pub fn run(args: &Args, store_path: &std::path::Path, now: i64) -> Result<String, String> {
    let resolved = lm_sync::setup::lookup(&args.email);
    let (mut host, mut port, security, form, sub_host, sub_port, sub_security, sub_form) =
        match &resolved {
            lm_sync::setup::Resolved::Provider {
                host,
                port,
                security,
                username,
                smtp_host,
                smtp_port,
                smtp_security,
                smtp_username,
                ..
            }
            | lm_sync::setup::Resolved::WellKnown {
                host,
                port,
                security,
                username,
                smtp_host,
                smtp_port,
                smtp_security,
                smtp_username,
            } => (
                host.clone(),
                *port,
                *security,
                *username,
                smtp_host.clone(),
                *smtp_port,
                *smtp_security,
                *smtp_username,
            ),
            lm_sync::setup::Resolved::Manual => (
                String::new(),
                0,
                lm_sync::account::Security::ImplicitTls,
                lm_sync::setup::UsernameForm::FullAddress,
                String::new(),
                465,
                lm_sync::account::Security::ImplicitTls,
                lm_sync::setup::UsernameForm::FullAddress,
            ),
        };
    if let Some(h) = &args.host {
        host = h.clone();
    }
    if let Some(p) = args.port {
        port = p;
    }
    if host.is_empty() {
        return Err(format!(
            "nothing could be suggested for {:?} and no --host was given",
            args.email
        ));
    }

    // ⚠ Read BEFORE anything is written, so a caller who pipes nothing in gets
    // told so rather than creating an account with an empty password.
    let password = read_password_from_stdin()?;
    if password.is_empty() {
        return Err("no password on stdin — nothing was created".into());
    }

    // ⚠⚠ The login name comes from the resolved tier, not from the address.
    // iCloud wants the local part; getting this wrong returns
    // `NO Authentication failed`, which reads as a wrong password.
    // ⚠ `--username` overrides it, because a self-hosted server can want
    // anything and a suggestion the user cannot overrule is not a suggestion.
    let username = args
        .username
        .clone()
        .unwrap_or_else(|| form.apply(&args.email));

    let effective_smtp_host = args
        .smtp_host
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(sub_host);
    let submission = if effective_smtp_host.trim().is_empty() {
        None
    } else {
        let smtp_sec = match &args.smtp_security {
            Some(raw) => lm_sync::account::Security::parse(raw)
                .ok_or_else(|| format!("unknown --smtp-security {raw:?}"))?,
            None => sub_security,
        };
        let smtp_port = args.smtp_port.unwrap_or(sub_port);
        if smtp_port == 0 {
            return Err("SMTP port 0 is not a port".into());
        }
        let smtp_user = args
            .smtp_username
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| sub_form.apply(&args.email));
        Some(lm_sync::setup::NewSubmission {
            host: effective_smtp_host,
            port: smtp_port,
            security: smtp_sec,
            username: smtp_user,
        })
    };

    let req = lm_sync::setup::NewAccount {
        email: args.email.clone(),
        username: username.clone(),
        display_name: args
            .display_name
            .clone()
            .unwrap_or_else(|| args.email.clone()),
        host: host.clone(),
        port,
        security,
        policy: lm_sync::account::SyncPolicy {
            window_days: 90,
            interval_secs: args.interval_secs,
            watched: vec![args.mailbox.clone()],
        },
        submission,
    };

    // ⚠⚠ VERIFY BEFORE WRITING, and this is a decision rather than a default.
    // An account saved with a wrong password does not present as "wrong
    // password" — it presents as "sync is broken", days later, with nothing
    // pointing at setup. Verifying costs one login attempt; the alternative
    // costs a support question nobody can answer from the symptom.
    // ⚠ `--no-verify` exists for the offline case (a server that is not
    // reachable right now), and it says what it is giving up.
    if args.verify {
        verify(&req, &password)?;
    }

    let store = lm_store::Store::open(store_path).map_err(|e| format!("store: {e}"))?;
    let secrets =
        lm_sync::driver::KeyringCredentials::open().map_err(|e| format!("secret store: {e}"))?;
    let id = lm_sync::setup::add_account(
        store.conn(),
        &secrets,
        &req,
        lm_secrets::SecretRecord::Password { password },
        now,
    )
    .map_err(|e| e.to_string())?;

    Ok(format!(
        "account {id} created for {} (login as {}) on {}:{} ({}, endpoints from: {})\n\
         note: mailbox rows are discovered on the first sync (LIST), not here",
        req.email,
        req.username,
        req.host,
        req.port,
        if args.verify {
            "credential verified"
        } else {
            "NOT verified — --no-verify was given"
        },
        resolved.method()
    ))
}

/// Connect and authenticate, then hang up, without writing anything.
fn verify(req: &lm_sync::setup::NewAccount, password: &lm_secrets::Secret) -> Result<(), String> {
    // ⚠ The allowlist is built from the endpoint being configured and nothing
    // else, exactly as `--sync-once` does. 10 §5's check runs inside `connect`,
    // before the socket.
    let policy = lm_policy::EgressPolicy::new(lm_policy::EgressMode::Configured)
        .with(&req.host, lm_policy::HostKind::MailOrCalendar)
        .map_err(|e| format!("host {:?} is unusable: {e}", req.host))?;
    let tls = lm_imap::client_config(&[]).map_err(|e| format!("TLS setup: {e}"))?;

    let account = lm_sync::account::Account {
        id: 0,
        email: req.email.clone(),
        username: req.username.clone(),
        host: req.host.clone(),
        port: req.port,
        security: req.security,
        secret_handle: String::new(),
        policy: req.policy.clone(),
        state: Default::default(),
    };
    let record = lm_secrets::SecretRecord::Password {
        password: password.clone(),
    };
    let conn = lm_sync::driver::ImapConnection::open(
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
    )
    .map_err(|e| format!("could not sign in: {e}"))?;
    conn.logout();
    Ok(())
}

/// ⚠ Reads to EOF and strips ONE trailing newline, because `printf %s` and
/// `echo` differ by exactly that and a password with a stray `\n` fails
/// authentication in a way that looks like a wrong password.
/// ⚠ Interior whitespace is kept: a password may legitimately contain spaces,
/// and Apple's app-specific passwords are hyphenated groups that people paste
/// with surrounding spaces — so only a trailing newline goes, nothing else.
fn read_password_from_stdin() -> Result<lm_secrets::Secret, String> {
    let mut buf = Vec::new();
    std::io::stdin()
        .read_to_end(&mut buf)
        .map_err(|e| format!("reading the password from stdin: {e}"))?;
    if buf.last() == Some(&b'\n') {
        buf.pop();
        if buf.last() == Some(&b'\r') {
            buf.pop();
        }
    }
    Ok(lm_secrets::Secret::new(buf))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_password_on_the_command_line_is_refused_by_name() {
        // ⚠⚠ The point of this test is that somebody WILL try it. Silently
        // ignoring `--password` would be worse than failing, and accepting it
        // would put the credential in the process table.
        let e = parse(&args(&[
            "lm-mail",
            "--add-account",
            "me@x.com",
            "--password",
            "hunter2",
        ]))
        .unwrap_err();
        assert!(e.contains("stdin"), "{e}");
        let e = parse(&args(&[
            "lm-mail",
            "--add-account",
            "me@x.com",
            "--pass",
            "h",
        ]))
        .unwrap_err();
        assert!(e.contains("stdin"), "{e}");
    }

    #[test]
    fn an_unknown_option_is_refused_rather_than_ignored() {
        // A dropped `--porta 993` would create an account on the wrong port and
        // read as a server problem.
        let e = parse(&args(&[
            "lm-mail",
            "--add-account",
            "me@x.com",
            "--porta",
            "993",
        ]))
        .unwrap_err();
        assert!(e.contains("porta"), "{e}");
    }

    #[test]
    fn a_missing_email_is_refused_and_a_following_flag_is_not_mistaken_for_one() {
        assert!(parse(&args(&["lm-mail", "--add-account"])).is_err());
        let e = parse(&args(&["lm-mail", "--add-account", "--host", "h"])).unwrap_err();
        assert!(e.contains("email"), "{e}");
    }

    #[test]
    fn overrides_are_parsed_and_verification_is_on_by_default() {
        let a = parse(&args(&[
            "lm-mail",
            "--add-account",
            "me@example.com",
            "--host",
            "imap.example.com",
            "--port",
            "993",
            "--mailbox",
            "Archive",
        ]))
        .unwrap();
        assert_eq!(a.email, "me@example.com");
        assert_eq!(a.host.as_deref(), Some("imap.example.com"));
        assert_eq!(a.port, Some(993));
        assert_eq!(a.mailbox, "Archive");
        assert!(a.verify, "verification must be opt-OUT, not opt-in");
        let a = parse(&args(&[
            "lm-mail",
            "--add-account",
            "me@x.com",
            "--no-verify",
        ]))
        .unwrap();
        assert!(!a.verify);
    }

    #[test]
    fn a_non_numeric_port_is_refused() {
        let e = parse(&args(&[
            "lm-mail",
            "--add-account",
            "me@x.com",
            "--port",
            "imaps",
        ]))
        .unwrap_err();
        assert!(e.contains("imaps"), "{e}");
    }
}
