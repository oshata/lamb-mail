//! 04 §2.1's reactive connection limit, against a REAL server that imposes one.
//!
//! # Why this exists
//!
//! The spec sentence — *"servers advertising a connection limit lower than the
//! configured pool get the lower value"* — describes a mechanism IMAP does not
//! have: no capability carries a connection count. The only real signal is a
//! FAILURE. `docs/spike/dovecot-limit-2026-08-29-s24.log` measured what that
//! failure looks like: Dovecot answers `NO [LIMIT] Maximum number of
//! connections from user+IP exceeded`.
//!
//! ⚠⚠ **UNIT TESTS CANNOT REACH THE PART THAT COULD BE WRONG.** They build
//! `ResponseCode::Other { name: "LIMIT" }` BY HAND, so they would pass
//! unchanged even if `lm-imap`'s parser turned the real bytes into something
//! else entirely. Only a real server closes that gap — and it closes it
//! implicitly, because `DriverError::ConnectionLimit` is reachable ONLY via
//! `is_connection_limit`, which matches nothing else.
//!
//! ⚠ `packaging/conn-limit-live.sh` starts Dovecot with
//! `mail_max_userip_connections = 1`, so the SECOND connection is the one
//! under test.
//!
//! Usage: conn-limit-live <host> <port> <user> <pass> <ca.der>

use lm_secrets::{Secret, SecretRecord};
use lm_sync::account::Account;
use lm_sync::driver::{self, Credentials, DriverError};
use lm_sync::pool::{Pool, Use};
use std::sync::Arc;
use std::time::Duration;

struct Stub(String);
impl Credentials for Stub {
    fn fetch(
        &self,
        _account: &Account,
        _now: i64,
    ) -> Result<SecretRecord, driver::CredentialError> {
        Ok(SecretRecord::Password {
            password: Secret::new(self.0.clone().into_bytes()),
        })
    }
}

static WRONG: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

fn check(name: &str, ok: bool, detail: impl std::fmt::Display) {
    if ok {
        println!("  ok    {name} — {detail}");
    } else {
        println!("  WRONG {name} — {detail}");
        WRONG.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 6 {
        eprintln!("usage: conn-limit-live <host> <port> <user> <pass> <ca.der>");
        std::process::exit(2);
    }
    let (host, port, user, pass, ca) = (
        a[1].clone(),
        a[2].parse::<u16>().expect("port"),
        a[3].clone(),
        a[4].clone(),
        a[5].clone(),
    );
    let now = 1_787_000_000i64;

    let dir = std::env::temp_dir().join(format!("lm-conn-limit-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    let store = lm_store::Store::open(dir.join("store.db")).expect("store");
    let blobs = lm_blob::Blobs::open(dir.join("blobs")).expect("blobs");
    let conn = store.conn();
    let proto =
        format!(r#"{{"imap":{{"host":"{host}","port":{port},"security":"implicit_tls"}}}}"#);
    conn.execute(
        "INSERT INTO accounts (id, uuid, display_name, email, kind, protocol_config,
                               secret_handle, sync_policy, state, created_at, updated_at)
         VALUES (1, 'limit-1', 'Limit', ?1, 'imap', ?2, 'live:handle',
                 '{\"window_days\":90,\"interval_secs\":300,\"watched\":[\"INBOX\"]}', '{}', 0, 0)",
        rusqlite::params![user, proto],
    )
    .expect("account row");
    conn.execute(
        "INSERT INTO mailboxes (id, account_id, name, path, role, role_source, delimiter)
         VALUES (1, 1, 'INBOX', 'INBOX', 'inbox', 'special-use', '/')",
        [],
    )
    .expect("mailbox row");
    let account = Account::load_all(conn)
        .expect("load")
        .ok
        .into_iter()
        .next()
        .expect("one account");

    let der = std::fs::read(&ca).expect("read CA");
    let tls = lm_imap::client_config(&[lm_imap::rustls::pki_types::CertificateDer::from(der)])
        .expect("tls config");
    let policy = lm_policy::EgressPolicy::new(lm_policy::EgressMode::Configured)
        .with(&host, lm_policy::HostKind::MailOrCalendar)
        .expect("allow the test host");
    let stub = Stub(pass.clone());
    let record = stub.fetch(&account, now).expect("stub credential");

    // ⚠ Deliberately does NOT state the server's limit: this process cannot
    // see it, and the harness printed it a moment ago. An earlier version
    // hard-coded "allows ONE connection" and printed that during the CONTROL
    // run, where the limit was ten — a log asserting something it had not
    // checked, in the evidence for a harness about exactly that mistake.
    println!("== driving the pool against the server the harness configured ==");

    // ⚠⚠ HELD FOR THE REST OF THE RUN, and that is the whole fixture. The limit
    // counts CONCURRENT connections, so nothing is proven unless this one is
    // still open when the pool tries to open its own.
    let held = driver::ImapConnection::open(
        &policy,
        Arc::clone(&tls),
        &account,
        &record,
        Duration::from_secs(20),
        now,
    );
    check(
        "the first connection is accepted",
        held.is_ok(),
        match &held {
            Ok(_) => "logged in".to_string(),
            Err(e) => format!("{e}"),
        },
    );
    let _held = match held {
        Ok(c) => c,
        Err(_) => {
            println!(
                "\nWRONG: the fixture never got its first connection; nothing below is a test"
            );
            std::process::exit(1);
        }
    };

    // ── the real path: run_pass_pooled must LEARN from the refusal ──────────
    let mut pool = Pool::<driver::ImapConnection>::new(4);
    check(
        "the pool starts at 04 §2.1's configured ceiling",
        pool.max() == 4 && pool.server_limit().is_none(),
        format!("max={} server_limit={:?}", pool.max(), pool.server_limit()),
    );

    let outcome = driver::run_pass_pooled(
        &mut pool,
        Use::Background,
        &policy,
        Arc::clone(&tls),
        &stub,
        &account,
        &driver::SingleConn(conn),
        &blobs,
        lm_imap::FetchLimits::default(),
        now,
        Duration::from_secs(20),
        &|| false,
        // ⚠ `None` — the whole watched set. This harness is about the pool's
        //   reaction to NO [LIMIT], not about mailbox scoping.
        None,
        // ⚠ No outbound drain. This rig is about the pool's reaction to
        //   NO [LIMIT]; draining a queue it has not seeded would add a second
        //   reason for the connection to be closed and blur the row under test.
        //   `true` = the wire is still trustworthy, which is the honest answer
        //   when nothing was written to it.
        &mut |_| true,
    );

    // ⚠⚠ THE ROW THAT CLOSES THE PARSE GAP. `ConnectionLimit` is reachable only
    // through `is_connection_limit`, which matches only
    // `ResponseCode::Other { name: "LIMIT" }`. So this passing means the real
    // server's bytes really did parse into that code — the one link in the
    // chain the unit tests construct by hand and therefore cannot check.
    let err = match outcome {
        Ok(_) => {
            check(
                "a second connection is refused",
                false,
                "the pass SUCCEEDED — the server did not enforce its limit, so \
                 nothing below tests anything",
            );
            println!(
                "\n{} wrong",
                WRONG.load(std::sync::atomic::Ordering::Relaxed)
            );
            std::process::exit(1);
        }
        Err(e) => e,
    };
    check(
        "a real NO [LIMIT] arrives as DriverError::ConnectionLimit",
        matches!(err, DriverError::ConnectionLimit(_)),
        format!("{err}"),
    );

    // ⚠ The breaker must NOT open: the account is healthy and the credential is
    // correct. Backing it off for a quarter of an hour would be the system
    // making itself slower for being popular.
    check(
        "a connection limit is not a server fault",
        !err.is_server_fault(),
        format!("is_server_fault={}", err.is_server_fault()),
    );

    // ⚠ The point of the whole change: the pool LEARNED.
    check(
        "the pool ceiling dropped by exactly one",
        pool.max() == 3,
        format!("max={} (expected 3)", pool.max()),
    );
    check(
        "and it is recorded as a SERVER limit, not a configured one",
        pool.server_limit() == Some(3),
        format!("server_limit={:?}", pool.server_limit()),
    );

    // ⚠⚠ THE REGRESSION THIS DESIGN EXISTS TO PREVENT. `sync_engine` calls
    // `set_max(ceiling)` on EVERY pass. A reactive limit kept in the same field
    // would be overwritten on the next tick — a caller that provably alters
    // nothing while making the rule look implemented.
    pool.set_max(4);
    check(
        "the per-pass set_max does NOT undo what the server said",
        pool.max() == 3,
        format!("max={} after set_max(4)", pool.max()),
    );

    let wrong = WRONG.load(std::sync::atomic::Ordering::Relaxed);
    println!();
    if wrong == 0 {
        println!("**all rows passed**");
    } else {
        println!("**{wrong} row(s) WRONG**");
    }
    std::process::exit(if wrong == 0 { 0 } else { 1 });
}
