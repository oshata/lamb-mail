//! `--sync-once` — the first path from the shipped binary to a real socket.
//!
//! # ❗ Why this exists, and what it is not
//!
//! Since session 10 the product has contained a TLS transport that **nothing
//! could reach**. `lm_imap::connect` and `lm_imap::idle_wait` were proven live
//! against Dovecot 2.4.4 and had no caller anywhere in the workspace, so with
//! `lto = true` and `strip = true` the whole rustls subtree was dead-stripped:
//! `strings` on the shipped binary found **zero** rustls symbols and the
//! AppImage did not grow by one byte when TLS was added.
//!
//! This module is a caller. It is a **developer affordance on the same terms as
//! `--seed-from`** — explicit flag, writes to the store, prints a report, exits
//! without starting a window — and it is emphatically *not* the sync engine 02
//! §3 describes.
//!
//! ⚠⚠ **Being reachable is a compile-time property; being exercised is not.**
//! Linking the driver is what makes rustls survive `strip`, and that alone
//! would be satisfied by a call site nobody ever runs. So this is written to be
//! *run*, against a real server, by `packaging/sync-live.sh`. A call site that
//! only exists to defeat the linker would be the "check that cannot execute"
//! failure one level up.
//!
//! # ⚠ What it deliberately does NOT do
//!
//! - **No account setup.** It syncs accounts that are already in the store and
//!   refuses helpfully when there are none. Creating an account means asking a
//!   user for a password, which is a UI, and a CLI that took one on `argv`
//!   would put a credential in the process table and the shell history.
//! - **No loop, no scheduler tick, no IDLE.** One pass per account, then exit.
//!   [`lm_sync::schedule`] decides *when*; deciding when is only meaningful
//!   inside a running application, which is 02 §3's engine and not this.
//! - **No reconnect and no backoff.** A failure is reported and the exit code
//!   says so.

use std::time::Duration;

/// What one invocation did, for the caller to print.
pub struct Report {
    pub lines: Vec<String>,
    /// ⚠ Counted separately from "accounts tried" so a run that connected to
    /// three servers and stored nothing cannot report itself as a success.
    pub messages: usize,
    pub failures: usize,
}

/// Sync every enabled account once.
///
/// ⚠ `now` is a parameter for the reason [`lm_sync::schedule`] gives: nothing
/// below here reads a clock of its own, so what gets stamped on a row is the
/// caller's decision and is testable.
pub fn run(store_path: &std::path::Path, now: i64) -> Result<Report, String> {
    let store = lm_store::Store::open(store_path).map_err(|e| format!("store: {e}"))?;
    let conn = store.conn();
    let blobs = lm_blob::Blobs::open(
        store_path
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."))
            .join("blobs"),
    )
    .map_err(|e| format!("blob store: {e}"))?;

    let loaded = lm_sync::Account::load_all(conn).map_err(|e| e.to_string())?;
    if loaded.ok.is_empty() && loaded.bad.is_empty() {
        // ⚠ An error, not an empty success. "Synced 0 accounts" printed on a
        // store with no accounts is indistinguishable from a transport that
        // silently did nothing, which is the failure this whole module exists
        // to make impossible to claim.
        return Err(
            "there are no enabled accounts in the store — nothing to sync. \
             (This build has no account setup; see docs/13-roadmap.md.)"
                .into(),
        );
    }

    let mut report = Report {
        lines: Vec::new(),
        messages: 0,
        failures: 0,
    };

    for (id, e) in &loaded.bad {
        // Surfaced, never swallowed: the user configured this account and
        // expects it to work.
        report.lines.push(format!("account {id}: UNUSABLE — {e}"));
        report.failures += 1;
    }

    // ⚠⚠ 10 §5's egress policy is built from the accounts themselves and
    // nowhere else. `Configured` mode with exactly the configured mail hosts is
    // what `local-only` means for a mail connection — an allowlist derived from
    // what the user set up, not a mode that trusts whatever it is handed.
    //
    // ⚠ `lm_imap::connect` asks it before the socket and there is no
    // `connect_unchecked`, so this is the only place permissiveness is decided.
    let mut policy = lm_policy::EgressPolicy::new(lm_policy::EgressMode::Configured);
    for a in &loaded.ok {
        policy = policy
            .with(&a.host, lm_policy::HostKind::MailOrCalendar)
            .map_err(|e| format!("account {}: host {:?} is unusable: {e}", a.id, a.host))?;
    }

    let tls = lm_imap::client_config(&[]).map_err(|e| format!("TLS setup: {e}"))?;
    let creds =
        lm_sync::driver::KeyringCredentials::open().map_err(|e| format!("secret store: {e}"))?;
    let never_cancelled = || false;

    for account in &loaded.ok {
        match lm_sync::driver::run_pass(
            &policy,
            tls.clone(),
            &creds,
            account,
            &lm_sync::driver::SingleConn(conn),
            &blobs,
            lm_imap::FetchLimits::default(),
            now,
            Duration::from_secs(30),
            &never_cancelled,
        ) {
            Ok(pass) => {
                // ⚠ Discovery is reported, not silent. Before `lm_sync::mailbox`
                // existed a real account had no mailbox rows at all, and the
                // symptom was this function printing "connected, but no watched
                // mailbox exists" forever.
                report.lines.push(format!(
                    "account {}: {} mailbox(es) discovered, {} new{}",
                    account.id,
                    pass.discovered.seen,
                    pass.discovered.created,
                    if pass.rejected.is_empty() {
                        String::new()
                    } else {
                        format!(", {} not stored", pass.rejected.len())
                    }
                ));
                for r in &pass.rejected {
                    // Named individually: "3 not stored" cannot be acted on.
                    report.lines.push(format!(
                        "  skipped {:?}: {:?}",
                        String::from_utf8_lossy(&r.raw),
                        r.why
                    ));
                }
                let outcomes = pass.mailboxes;
                if outcomes.is_empty() {
                    // ⚠ Named. An account whose `watched` list names no mailbox
                    // that exists in the store produces exactly this, and
                    // "account 1: ok" would hide a configuration typo.
                    report.lines.push(format!(
                        "account {} ({}): connected and discovered mailboxes, but \
                         sync_policy.watched names none of them",
                        account.id, account.email
                    ));
                }
                for o in outcomes {
                    if let lm_sync::driver::PassStatus::ResetAndResynced { dropped_rows } = o.status
                    {
                        // ⚠ 04 §2.3 step 2, and NOT a failure any more. This
                        // branch reported "REFUSED … and nothing does that yet"
                        // until 2026-08-20, and counted it as a failure — which
                        // was accurate then and would now report a successful
                        // recovery as a fault.
                        report.lines.push(format!(
                            "account {} {}: UIDVALIDITY changed — dropped {dropped_rows} local \
                             UID(s) and re-synced; {} message(s) re-linked without downloading",
                            account.id,
                            o.mailbox,
                            o.applied.relinked.len()
                        ));
                    }
                    report.messages += o.applied.message_ids.len();
                    report.lines.push(format!(
                        "account {} {}: {} stored, {} skipped, {} threads ({:?})",
                        account.id,
                        o.mailbox,
                        o.applied.message_ids.len(),
                        o.applied.skipped.len(),
                        o.applied.threads_written,
                        o.status
                    ));
                }
            }
            Err(e) => {
                report
                    .lines
                    .push(format!("account {} ({}): {e}", account.id, account.email));
                report.failures += 1;
            }
        }
    }

    Ok(report)
}
