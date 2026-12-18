//! Drive [`lm_sync::driver::run_pass`] against a REAL IMAP server over TLS.
//!
//! # What this proves that nothing else does
//!
//! Everything under the driver has been proven separately for sessions:
//! `lm-imap` against a recorded Dovecot, `lm_imap::connect` against a live one
//! (`imap-tls-live.sh`, 5/5), `lm-sync::apply` against a real store. **The
//! joining had never run**, and joining is where session 8, 9 and 10 each found
//! their defects.
//!
//! This is one process doing: credential → `lm_imap::connect` (TLS, egress
//! policy first) → `login` → 04 §2.3's sync → `lm_sync::apply` → rows in a real
//! SQLite store → `MailboxState` persisted for the next pass.
//!
//! # ⚠ What it does NOT prove, named rather than implied
//!
//! - **The keyring.** Credentials come from a stub here, because a container
//!   cannot host a Secret Service with a usable default collection — measured,
//!   and `secret-tool` fails there identically. `packaging/keyring-matrix.sh`
//!   row 7 covers the store itself. What is genuinely uncovered is the seam
//!   between them: `KeyringCredentials::fetch`, which is four lines.
//! - **`lm-app`'s `--sync-once`.** Same reason — it uses the real keyring.
//! - **IDLE.** `imap-idle-live.sh` covers `idle_wait`; this covers the pass.
//!
//! Usage: `sync-live <host> <port> <user> <pass> <ca.der>`

use std::time::Duration;

use lm_secrets::{Secret, SecretRecord};
use lm_sync::account::{Account, AccountState, Security, SyncPolicy};
use lm_sync::driver::{self, Credentials};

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

/// ⚠ An atomic rather than a `static mut`: `lm-sync` forbids `unsafe`, and an
/// example that reached for it to count test failures would be the first
/// `unsafe` in the crate's directory, added for bookkeeping.
static WRONG: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

fn check(name: &str, ok: bool, detail: impl std::fmt::Display) {
    if ok {
        println!("  ok   {name} — {detail}");
    } else {
        println!("  WRONG {name} — {detail}");
        WRONG.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 6 {
        eprintln!("usage: sync-live <host> <port> <user> <pass> <ca.der> [condstore]");
        std::process::exit(2);
    }
    // ⚠⚠ WHICH OF FR-2.2's TIERS THIS SERVER IS EXPECTED TO OFFER. The code
    // under test is IDENTICAL in both modes — only the server differs, because
    // `packaging/sync-condstore-live.sh` starts Dovecot with QRESYNC taken out
    // of its advertised capabilities. Passing the expectation in is what makes
    // the run able to say the override did not take, rather than quietly
    // testing the QRESYNC path twice.
    let condstore_only = a.get(6).map(|s| s == "condstore").unwrap_or(false);
    let (host, port, user, pass, ca) = (
        a[1].clone(),
        a[2].parse::<u16>().expect("port"),
        a[3].clone(),
        a[4].clone(),
        a[5].clone(),
    );

    let dir = std::env::temp_dir().join(format!("lm-sync-live-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    let store_path = dir.join("store.db");
    let store = lm_store::Store::open(&store_path).expect("store");
    let conn = store.conn();
    let blobs = lm_blob::Blobs::open(dir.join("blobs")).expect("blobs");

    // The account row the driver will read. ⚠ `protocol_config` is written in
    // the real shape, so this also exercises `Account::from_columns` against
    // JSON that a human might type rather than against a struct literal.
    let proto =
        format!(r#"{{"imap":{{"host":"{host}","port":{port},"security":"implicit_tls"}}}}"#);
    let policy_json = r#"{"window_days":90,"interval_secs":300,"watched":["INBOX"]}"#;
    conn.execute(
        "INSERT INTO accounts (id, uuid, display_name, email, kind, protocol_config,
                               secret_handle, sync_policy, state, created_at, updated_at)
         VALUES (1, 'live-1', 'Live', ?1, 'imap', ?2, 'live:handle', ?3, '{}', 0, 0)",
        rusqlite::params![user, proto, policy_json],
    )
    .expect("account row");
    conn.execute(
        "INSERT INTO mailboxes (id, account_id, name, path, role, role_source, delimiter)
         VALUES (1, 1, 'INBOX', 'INBOX', 'inbox', 'special-use', '/')",
        [],
    )
    .expect("mailbox row");

    let loaded = Account::load_all(conn).expect("load accounts");
    check(
        "the account row round-trips through the JSON columns",
        loaded.ok.len() == 1 && loaded.bad.is_empty(),
        format!("{} ok, {} unusable", loaded.ok.len(), loaded.bad.len()),
    );
    let account = loaded.ok.into_iter().next().unwrap_or(Account {
        id: 1,
        email: user.clone(),
        username: user.clone(),
        host: host.clone(),
        port,
        security: Security::ImplicitTls,
        secret_handle: "live:handle".into(),
        policy: SyncPolicy {
            window_days: 90,
            interval_secs: 300,
            watched: vec!["INBOX".into()],
        },
        state: AccountState::default(),
    });

    let der = std::fs::read(&ca).expect("read CA");
    let seed_marker = "appended for the driver's live run";
    let extra = vec![lm_imap::rustls::pki_types::CertificateDer::from(der)];
    let tls = lm_imap::client_config(&extra).expect("tls config");

    // ⚠ Seed OVER TLS. This listener has no cleartext port, so the only way to
    // put mail in the box is through the connection under test — the APPEND and
    // its literal are themselves exercising the transport. `imap-tls-live.sh`
    // learned this the hard way: its first run synced an empty mailbox and
    // correctly reported "0 summaries, 0 bodies".
    {
        let stub = Stub(pass.clone());
        let cred = stub
            .fetch(&account, 1_787_000_000)
            .expect("stub credential");
        let mut c = driver::ImapConnection::open(
            &lm_policy::EgressPolicy::new(lm_policy::EgressMode::Configured)
                .with(&host, lm_policy::HostKind::MailOrCalendar)
                .expect("allow"),
            tls.clone(),
            &account,
            &cred,
            Duration::from_secs(10),
            1_787_000_000,
        )
        .expect("seed connection");
        check(
            "TLS negotiated at 1.2 or better",
            matches!(c.negotiated(), Some((ref v, _)) if v.contains("1_2") || v.contains("1_3")),
            format!("{:?}", c.negotiated()),
        );
        for i in 0..2 {
            // ⚠⚠ BUILT BY JOINING LINES, NOT AS ONE INDENTED LITERAL. The first
            // version of this used a Rust line-continuation literal whose
            // continuation lines kept their source indentation, so every header
            // after `From:` began with whitespace — which RFC 5322 says is a
            // FOLDED CONTINUATION of the previous header, not a new one. The
            // message therefore had one enormous `From:` and no Subject and no
            // Message-ID at all.
            //
            // ⚠ Nothing was broken except the fixture: Dovecot agreed
            // (`save: uid=1, msgid=`), and `lm-mime` did exactly the right
            // thing with it. The harness reported "0 of 2 with the expected
            // subject" and only said WHICH subjects were stored — `[<null>,
            // <null>]` — after the check was made to print what it got.
            let raw = [
                "From: Alex Rivera <alex@example.com>".to_string(),
                "To: Test User <test@example.test>".to_string(),
                format!("Subject: Driver live {i}"),
                format!("Date: Mon, 03 Aug 2026 09:1{i}:00 +0000"),
                format!("Message-ID: <driver-live-{i}@example.com>"),
                "MIME-Version: 1.0".to_string(),
                "Content-Type: text/plain; charset=us-ascii".to_string(),
                String::new(),
                format!("This message was {seed_marker}."),
                String::new(),
            ]
            .join("\r\n");
            c.session_mut()
                .client_mut()
                .execute(lm_imap::Command::with_literal(
                    "APPEND \"INBOX\" ",
                    raw.into_bytes(),
                ))
                .expect("append")
                .into_ok()
                .expect("append ok");
        }
        c.logout();
    }

    // ⚠⚠ FIRST, THE CONTROL: the same connection with the DEFAULT trust store
    // must FAIL. Without it the run cannot distinguish "verification works"
    // from "verification is off" — both would show a successful sync. This is
    // the row `imap-tls-live.sh` learned to require the hard way.
    let default_tls = lm_imap::client_config(&[]).expect("platform trust store");
    let policy = lm_policy::EgressPolicy::new(lm_policy::EgressMode::Configured)
        .with(&host, lm_policy::HostKind::MailOrCalendar)
        .expect("allow the test host");
    let stub = Stub(pass.clone());
    let refused = driver::run_pass(
        &policy,
        default_tls,
        &stub,
        &account,
        &driver::SingleConn(conn),
        &blobs,
        lm_imap::FetchLimits::default(),
        1_787_000_000,
        Duration::from_secs(10),
        &|| false,
    );
    check(
        "an UNTRUSTED CA is refused, so certificate validation is really on",
        refused.is_err(),
        match &refused {
            Err(e) => format!("{e}"),
            Ok(_) => "THE SYNC SUCCEEDED against an untrusted CA".into(),
        },
    );

    // ⚠⚠ AND THE SECOND CONTROL: a host the egress policy does not allow must
    // be refused BEFORE any socket. 10 §5 is enforced inside `connect`; this is
    // what proves the driver did not route around it.
    //
    // ⚠⚠ THE FIRST VERSION OF THIS ROW WAS WRONG AND THE HARNESS SAID SO. It
    // reused `account`, whose host is `127.0.0.1`, and reported "THE SYNC
    // SUCCEEDED against a denied host". The code was right and the row was
    // wrong: 10 §5 defines `local-only` as *"loopback and the configured mail
    // and calendar hosts"*, so `lm-policy` allows loopback in every mode that
    // allows anything, deliberately and with its own test. A denial row has to
    // name a host that is not loopback.
    //
    // ⚠ It must also be a host that would otherwise be REACHABLE-looking, and
    // the assertion is on `Denied` specifically — if this used a name that does
    // not resolve, a DNS failure would satisfy `is_err()` and the row would
    // pass while proving that the policy had never been consulted.
    let mut elsewhere = account.clone();
    elsewhere.host = "not-allowed.example.com".into();
    let empty = lm_policy::EgressPolicy::new(lm_policy::EgressMode::Configured);
    let denied = driver::run_pass(
        &empty,
        tls.clone(),
        &stub,
        &elsewhere,
        &driver::SingleConn(conn),
        &blobs,
        lm_imap::FetchLimits::default(),
        1_787_000_000,
        Duration::from_secs(10),
        &|| false,
    );
    check(
        "10 §5 refuses a host that is not on the allowlist",
        matches!(
            &denied,
            Err(driver::DriverError::Connect(lm_imap::ConnectError::Denied(
                _
            )))
        ),
        match &denied {
            Err(e) => format!("{e}"),
            Ok(_) => "THE SYNC SUCCEEDED against a denied host".into(),
        },
    );

    // ⚠⚠ SETUP'S VERIFICATION MUST DISCRIMINATE, and that needs BOTH rows.
    // `--add-account` verifies a credential before saving it, on the reasoning
    // that an account stored with a wrong password does not present as "wrong
    // password" — it presents as "sync is broken", days later, with nothing
    // pointing at setup. A verify that accepted anything would be worse than
    // none: it would put a reassuring tick next to a broken account.
    //
    // ⚠ This exercises `ImapConnection::open`, which IS what `verify()` calls —
    // testing the wrapper would only prove the wrapper.
    {
        let good = SecretRecord::Password {
            password: Secret::new(pass.clone().into_bytes()),
        };
        let ok = driver::ImapConnection::open(
            &policy,
            tls.clone(),
            &account,
            &good,
            Duration::from_secs(10),
            1_787_000_000,
        );
        check(
            "verification ACCEPTS the right password",
            ok.is_ok(),
            match &ok {
                Ok(_) => "signed in".to_string(),
                Err(e) => format!("{e}"),
            },
        );
        if let Ok(c) = ok {
            c.logout();
        }

        let bad = SecretRecord::Password {
            password: Secret::new(b"definitely-not-the-password".to_vec()),
        };
        let refused = driver::ImapConnection::open(
            &policy,
            tls.clone(),
            &account,
            &bad,
            Duration::from_secs(10),
            1_787_000_000,
        );
        // ⚠ Asserted on the IMAP variant, not on `is_err()`. A refused
        // connection or a DNS failure would satisfy the weaker form while
        // meaning the server never saw the password at all.
        check(
            "verification REJECTS a wrong password, at the IMAP layer",
            matches!(refused, Err(driver::DriverError::Imap(_))),
            match &refused {
                Ok(_) => "THE WRONG PASSWORD WAS ACCEPTED".to_string(),
                Err(e) => format!("{e}"),
            },
        );
    }

    // -----------------------------------------------------------------------
    // FR-1.4's AUTHENTICATE XOAUTH2, against a real server's SASL parser.
    //
    // ⚠⚠ WHAT THIS PROVES AND WHAT IT DOES NOT, stated before the rows because
    // the difference is the whole point. Dovecot here ADVERTISES xoauth2 and
    // cannot VALIDATE a token — that needs an oauth2 passdb with an
    // introspection endpoint or a signing key, which is a rig of its own. So
    // the SUCCESS path has no live coverage anywhere in this tree and is
    // covered by the dialogue tests in `lm-imap` only.
    //
    // ✅ What is covered here is the REJECTION path against a real SASL parser.
    // ⚠ Dovecot with `oauth2_introspection_mode = local` and no key refuses the
    // token OUTRIGHT, without the continuation Gmail sends — so the
    // continuation-completion rule is covered by `lm-imap`'s dialogue tests and
    // NOT by this run. Said plainly because the row below would otherwise read
    // as covering it.
    //
    // ⚠⚠ SKIPPED in `condstore` mode, and the GATE is what said so: that
    // harness overrides `imap_capability` to take QRESYNC away and does not
    // configure `auth_mechanisms`, so the server there advertises no XOAUTH2 at
    // all. The gate went red rather than the block quietly proving nothing —
    // which is the entire reason it is a row and not a comment.
    // -----------------------------------------------------------------------
    if !condstore_only {
        // ⚠⚠ THE GATE. Without it this block passes just as well against a
        // server that never heard of XOAUTH2 — the refusal would then be
        // "unknown mechanism" and would prove nothing about our formatting.
        // Read from the PRE-AUTHENTICATION capability list, which is where
        // `AUTH=` mechanisms live.
        let stream = lm_imap::connect(&policy, &host, port, tls.clone(), Duration::from_secs(10))
            .expect("probe connection");
        let duplex = lm_imap::TlsDuplex::new(stream);
        let probe = lm_imap::Session::connect(duplex.clone(), duplex).expect("greeting");
        let advertises = probe.capabilities().has("AUTH=XOAUTH2");
        check(
            "the server ADVERTISES XOAUTH2, so the rows below mean something",
            advertises,
            format!(
                "capabilities: {:?}",
                probe.capabilities().iter().collect::<Vec<_>>()
            ),
        );

        let token = SecretRecord::OAuth {
            access: Secret::new(b"not-a-real-token".to_vec()),
            refresh: Secret::new(b"refresh".to_vec()),
            expires_at: 1_787_000_000 + 3600,
        };
        let refused = driver::ImapConnection::open(
            &policy,
            tls.clone(),
            &account,
            &token,
            Duration::from_secs(10),
            1_787_000_000,
        );
        // ⚠ Asserted on the IMAP variant specifically. `is_err()` would be
        // satisfied by a timeout, a TLS failure or a parse error — every one of
        // which means the exchange was never completed, which is the defect
        // this row exists to detect.
        check(
            "a real server rejecting an XOAUTH2 token gives a clean IMAP refusal",
            matches!(refused, Err(driver::DriverError::Imap(_))),
            match &refused {
                Ok(_) => "THE BOGUS TOKEN WAS ACCEPTED".to_string(),
                Err(e) => format!("{e}"),
            },
        );
        if let Ok(c) = refused {
            c.logout();
        }

        // ⚠ And the account still works with its password afterwards, which is
        // the cheapest available check that the failed exchange did not leave
        // the SERVER's idea of the connection somewhere strange.
        let good = SecretRecord::Password {
            password: Secret::new(pass.clone().into_bytes()),
        };
        let after = driver::ImapConnection::open(
            &policy,
            tls.clone(),
            &account,
            &good,
            Duration::from_secs(10),
            1_787_000_000,
        );
        check(
            "a password sign-in still works after a rejected XOAUTH2 attempt",
            after.is_ok(),
            match &after {
                Ok(_) => "signed in".to_string(),
                Err(e) => format!("{e}"),
            },
        );
        if let Ok(c) = after {
            c.logout();
        }
    }

    // Now the real thing.
    let outcomes = match driver::run_pass(
        &policy,
        tls.clone(),
        &stub,
        &account,
        &driver::SingleConn(conn),
        &blobs,
        lm_imap::FetchLimits::default(),
        1_787_000_000,
        Duration::from_secs(10),
        &|| false,
    ) {
        Ok(p) => p,
        Err(e) => {
            check("the pass completes", false, format!("{e}"));
            finish(&dir);
            return;
        }
    };
    // ⚠⚠ THE ROW THAT WOULD HAVE CAUGHT THE WHOLE GAP. Until `lm_sync::mailbox`
    // existed, NOTHING in the product wrote a mailboxes row — `Session::list`
    // had only an example for a caller — so a real account resolved no watched
    // path, skipped every mailbox and stored nothing, with no error anywhere.
    // This harness could not see it because it INSERTed its own INBOX row in
    // the fixture, which is exactly the shape of "a test that supplies the
    // thing under test".
    check(
        "the server's own mailbox list was discovered and stored",
        outcomes.discovered.seen > 0 && outcomes.discovered.created > 0,
        format!(
            "{} seen, {} created, {} rejected",
            outcomes.discovered.seen,
            outcomes.discovered.created,
            outcomes.rejected.len()
        ),
    );
    let discovered_inbox: i64 = conn
        .query_row(
            "SELECT count(*) FROM mailboxes WHERE account_id = 1 AND role = 'inbox'",
            [],
            |r| r.get(0),
        )
        .expect("count inbox");
    check(
        "INBOX is stored with its role, from the server rather than the fixture",
        discovered_inbox == 1,
        format!("{discovered_inbox} row(s) with role='inbox'"),
    );
    let outcomes = outcomes.mailboxes;
    check(
        "the pass completes and covers the watched mailbox",
        outcomes.len() == 1,
        format!("{} outcome(s)", outcomes.len()),
    );

    let first = &outcomes[0];
    check(
        "a fresh mailbox is a FIRST SYNC, not a refused UIDVALIDITY change",
        first.status == driver::PassStatus::FirstSync,
        format!("{:?}", first.status),
    );

    // ⚠⚠ THE ROW THIS HARNESS WAS WRITTEN FOR. Everything under the driver was
    // already proven; this is the first assertion that mail crosses TLS and
    // lands in SQLite in one process.
    let n = first.applied.message_ids.len();
    check(
        "the first pass STORES the messages it fetched over TLS",
        n == 2,
        format!("{n} stored, {} skipped", first.applied.skipped.len()),
    );

    // ⚠ The SUBJECTS, not merely a row count. A count is satisfied by any two
    // rows; this requires the messages appended over TLS a moment ago to be the
    // ones that came back.
    let mut stmt = conn
        .prepare("SELECT coalesce(subject,'<null>') FROM messages ORDER BY id")
        .expect("prepare subjects");
    let got: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .expect("subjects")
        .filter_map(|r| r.ok())
        .collect();
    drop(stmt);
    let subjects = got.iter().filter(|s| s.starts_with("Driver live")).count();
    check(
        "the stored messages are the ones appended over TLS",
        subjects == 2,
        // ⚠ Prints what it actually got. A bare "0 of 2" sent the first run
        // looking at the SQL when the answer was in the data.
        format!("{subjects} of 2; stored subjects were {got:?}"),
    );

    let with_blob: i64 = conn
        .query_row(
            "SELECT count(*) FROM messages WHERE raw_blob IS NOT NULL",
            [],
            |r| r.get(0),
        )
        .expect("count blobs");
    check(
        "every stored message has its RFC822 source on disk",
        with_blob == 2,
        format!("{with_blob} of 2 with raw_blob"),
    );

    // 04 §2.3: the state has to survive, or every pass is a full pass.
    let saved: Option<i64> = conn
        .query_row("SELECT uid_next FROM mailboxes WHERE id = 1", [], |r| {
            r.get(0)
        })
        .expect("uid_next");
    check(
        "MailboxState is persisted, so the next pass is incremental",
        saved.unwrap_or(0) > 1,
        format!("uid_next={saved:?}"),
    );

    // ⚠⚠ AND THE SECOND PASS MUST NOT DUPLICATE. There is no upsert, so this is
    // the row that would catch a state that failed to persist: an incremental
    // pass that re-fetched from UID 1 would double every message silently.
    let again = driver::run_pass(
        &policy,
        tls.clone(),
        &stub,
        &account,
        &driver::SingleConn(conn),
        &blobs,
        lm_imap::FetchLimits::default(),
        1_787_000_000,
        Duration::from_secs(10),
        &|| false,
    )
    .expect("second pass")
    .mailboxes;
    check(
        "the second pass is INCREMENTAL and stores nothing new",
        again.first().map(|o| o.status) == Some(driver::PassStatus::Incremental)
            && again[0].applied.message_ids.is_empty(),
        format!(
            "{:?}, {} stored",
            again.first().map(|o| o.status),
            again
                .first()
                .map(|o| o.applied.message_ids.len())
                .unwrap_or(0)
        ),
    );
    let total: i64 = conn
        .query_row("SELECT count(*) FROM messages", [], |r| r.get(0))
        .expect("count");
    check(
        "no duplicates after a second pass",
        total == 2,
        format!("{total} rows in messages"),
    );

    // -----------------------------------------------------------------------
    // 04 §2.3's OTHER HALF, against the real server: flags and expunges on
    // mail the store ALREADY has.
    //
    // ⚠⚠ THESE ARE THE ONLY ROWS THAT PROVE `ENABLE QRESYNC` IN
    // `ImapConnection::open`. That line cannot have a unit test — `open` needs
    // a socket — and without it `select` never carries QRESYNC parameters, so
    // the server never sends `VANISHED` and never volunteers a flag change.
    // Every other row in this file passes exactly as well without it: the mail
    // still arrives, the pass still succeeds, and the mailbox silently stops
    // tracking the server. That is the state this whole harness existed in
    // until 2026-08-20.
    //
    // ⚠ The mutations are made from a SEPARATE connection, the way another
    // client would, so nothing the pass under test does can be the cause.
    // -----------------------------------------------------------------------
    let uids: Vec<i64> = {
        let mut stmt = conn
            .prepare("SELECT uid FROM message_remote_ids WHERE mailbox_id = 1 ORDER BY uid")
            .expect("prepare uids");
        let v = stmt
            .query_map([], |r| r.get(0))
            .expect("uids")
            .filter_map(|r| r.ok())
            .collect();
        v
    };
    check(
        "the store knows both UIDs, so the mutations below have targets",
        uids.len() == 2,
        format!("uids={uids:?}"),
    );

    if uids.len() == 2 {
        let (to_read, to_expunge) = (uids[0], uids[1]);
        {
            let cred = stub
                .fetch(&account, 1_787_000_000)
                .expect("stub credential");
            let mut c = driver::ImapConnection::open(
                &policy,
                tls.clone(),
                &account,
                &cred,
                Duration::from_secs(10),
                1_787_000_000,
            )
            .expect("mutating connection");
            let cl = c.session_mut().client_mut();
            cl.execute(lm_imap::Command::new("SELECT \"INBOX\""))
                .expect("select")
                .into_ok()
                .expect("select ok");
            cl.execute(lm_imap::Command::new(format!(
                "UID STORE {to_read} +FLAGS (\\Seen)"
            )))
            .expect("store seen")
            .into_ok()
            .expect("store seen ok");
            cl.execute(lm_imap::Command::new(format!(
                "UID STORE {to_expunge} +FLAGS (\\Deleted)"
            )))
            .expect("store deleted")
            .into_ok()
            .expect("store deleted ok");
            cl.execute(lm_imap::Command::new("EXPUNGE"))
                .expect("expunge")
                .into_ok()
                .expect("expunge ok");
            c.logout();
        }

        // ⚠⚠ THE CLOCK MOVES, AND IT HAS TO. Every pass above ran at
        // `1_787_000_000`, and the second of them already spent 04 §2.3's
        // `UID SEARCH ALL` and stamped `mailboxes.last_uid_scan_at`. A third
        // pass at the same instant is CORRECTLY rate-limited and reports
        // `UidScanDeferred` — which is how this harness first failed, with the
        // rate limit doing exactly its job and the harness asking the
        // impossible. Fifteen minutes later the sweep is due again.
        let later = 1_787_000_000 + lm_sync::driver::UID_SCAN_INTERVAL_SECS;
        let third = driver::run_pass(
            &policy,
            tls.clone(),
            &stub,
            &account,
            &driver::SingleConn(conn),
            &blobs,
            lm_imap::FetchLimits::default(),
            later,
            Duration::from_secs(10),
            &|| false,
        )
        .expect("reconciling pass")
        .mailboxes;
        let outcome = third.first();

        // ⚠⚠ THE TIER, ASSERTED BY NAME AND FIRST. `Unavailable` where a tier
        // was expected means the `ENABLE` in `ImapConnection::open` did not
        // take — measured by deleting that line, which turned this row and the
        // two below red and left every other row in the file green. Without
        // this row those two would fail for a reason that reads like a store
        // bug.
        let want = if condstore_only {
            // ⚠ `UidScan`, not `Unavailable`: 04 §2.3's fallback deletion check
            // works on any IMAP4rev1 server, and `last_uid_scan_at` is NULL on
            // a mailbox nothing has swept, which is due.
            (
                lm_imap::FlagSource::Condstore,
                lm_imap::VanishedSource::UidScan,
            )
        } else {
            (
                lm_imap::FlagSource::Qresync,
                lm_imap::VanishedSource::Qresync,
            )
        };
        check(
            "the pass used the tier this server actually offers",
            outcome.map(|o| (o.reconcile.flag_source, o.reconcile.vanished_source)) == Some(want),
            format!("wanted {want:?}, got {:?}", outcome.map(|o| o.reconcile)),
        );

        let seen: i64 = conn
            .query_row(
                "SELECT m.flags FROM messages m
                   JOIN message_remote_ids r ON r.message_id = m.id
                  WHERE r.mailbox_id = 1 AND r.uid = ?1",
                [to_read],
                |r| r.get(0),
            )
            .unwrap_or(-1);
        check(
            "a message marked read by another client is read here too",
            seen == lm_sync::flags::SEEN,
            format!(
                "flags={seen}, reconciled={:?}",
                outcome.map(|o| o.reconciled)
            ),
        );

        let still_filed: i64 = conn
            .query_row(
                "SELECT count(*) FROM message_remote_ids WHERE mailbox_id = 1 AND uid = ?1",
                [to_expunge],
                |r| r.get(0),
            )
            .unwrap_or(-1);
        let in_mailbox: i64 = conn
            .query_row(
                "SELECT count(*) FROM message_mailboxes WHERE mailbox_id = 1",
                [],
                |r| r.get(0),
            )
            .unwrap_or(-1);
        // ⚠ The SAME assertion in both modes, and that is the point: the
        // expunge must propagate whether the server volunteered `VANISHED` or
        // the client had to go and look. Only the ROUTE differs, and the tier
        // row above is what pins which one ran.
        check(
            "a message expunged by another client leaves this mailbox",
            still_filed == 0 && in_mailbox == 1,
            format!(
                "uid {to_expunge} rows={still_filed}, mailbox holds {in_mailbox}, \
                 reconciled={:?}",
                outcome.map(|o| o.reconciled)
            ),
        );

        // ⚠⚠ THE RATE LIMIT, OBSERVED RATHER THAN TRUSTED. 04 §2.3 allows the
        // scan once per 15 min per mailbox; this pass runs at the SAME clock as
        // the one above, so it must decline — and must say `UidScanDeferred`
        // ("nobody looked"), never `Unavailable` ("we looked and cannot trust
        // it"). ⚠ Only meaningful where a scan is the route at all: on a QRESYNC
        // server nothing is ever rate-limited, so this row would pass for the
        // reason that proves nothing.
        if condstore_only {
            let fourth = driver::run_pass(
                &policy,
                tls.clone(),
                &stub,
                &account,
                &driver::SingleConn(conn),
                &blobs,
                lm_imap::FetchLimits::default(),
                // ⚠ The SAME clock as the pass that just scanned — that is what
                // makes this a rate-limit observation rather than a second
                // scan.
                later,
                Duration::from_secs(10),
                &|| false,
            )
            .expect("rate-limit pass")
            .mailboxes;
            check(
                "the scan is rate-limited, and says nobody looked rather than nothing was found",
                fourth.first().map(|o| o.reconcile.vanished_source)
                    == Some(lm_imap::VanishedSource::UidScanDeferred),
                format!("{:?}", fourth.first().map(|o| o.reconcile)),
            );
        }

        // ⚠ The policy, live: unfiled is not deleted. See `lm_sync::reconcile`.
        // ⚠⚠ `in_mailbox == 1` is part of the assertion, not decoration: two
        // rows in `messages` is also what a pass that unfiled NOTHING leaves
        // behind, so without it this row would be satisfied by the work not
        // happening.
        let rows: i64 = conn
            .query_row("SELECT count(*) FROM messages", [], |r| r.get(0))
            .unwrap_or(-1);
        check(
            "the expunged message is UNFILED, not deleted from the store",
            rows == 2 && in_mailbox == 1,
            format!("{rows} rows in messages, {in_mailbox} filed"),
        );
    }

    // ⚠⚠ THE REFUSAL. Forge a UIDVALIDITY change with rows present and require
    // the driver to REFUSE rather than apply. Without this row, the FirstSync
    // shortcut above would be indistinguishable from applying every reset —
    // which is the corruption 04 §2.3 step 2 exists to prevent.
    conn.execute(
        "UPDATE mailboxes SET uid_validity = 999999 WHERE id = 1",
        [],
    )
    .expect("forge uidvalidity");
    let forged = driver::run_pass(
        &policy,
        tls,
        &stub,
        &account,
        &driver::SingleConn(conn),
        &blobs,
        lm_imap::FetchLimits::default(),
        1_787_000_000,
        Duration::from_secs(10),
        &|| false,
    )
    .expect("forged pass")
    .mailboxes;
    // ⚠⚠ THIS ROW ASSERTED A REFUSAL UNTIL 2026-08-20 and is the live proof that
    // 04 §2.3 step 2 is now CARRIED OUT rather than declined. The refusal was
    // correct while nothing could drop the rows safely — and it was returned on
    // every later pass, so an account that hit it stopped syncing that mailbox
    // for good.
    check(
        "a UIDVALIDITY change WITH local rows is RESET and re-synced, not refused",
        matches!(
            forged.first().map(|o| o.status),
            Some(driver::PassStatus::ResetAndResynced { .. })
        ),
        format!("{:?}", forged.first().map(|o| o.status)),
    );
    let after: i64 = conn
        .query_row("SELECT count(*) FROM messages", [], |r| r.get(0))
        .expect("count");
    // ⚠⚠ THE ROW THAT MATTERS MOST. The whole reason a reset was refused for
    // three sessions is that applying one would insert a SECOND COPY of every
    // message in the mailbox. This is against a real server that really
    // re-listed every UID, so a broken dedupe shows up here as 4 rows.
    check(
        "the reset did NOT duplicate the mailbox",
        after == 2,
        format!("{after} rows in messages, expected 2"),
    );
    let relinked: usize = forged
        .first()
        .map(|o| o.applied.relinked.len())
        .unwrap_or(0);
    // ⚠⚠ **ONE, NOT TWO, AND THE REASON IS EARLIER IN THIS FILE.** The XOAUTH2
    // and reconcile rows above EXPUNGE one of the two seeded messages, so by the
    // time the `UIDVALIDITY` is forged the server holds exactly one. This was
    // written as 2 and the run said 1 — **the harness was wrong, not the
    // code** — and the number is derived from the fixture rather than adjusted
    // until it passed.
    // ⚠ 04 §2.3 step 2's "to avoid re-downloading", asserted by NAME rather than
    // by the row count above, which a full re-download would also satisfy.
    check(
        "the re-sync re-linked the stored body instead of downloading it again",
        relinked == 1,
        format!(
            "{relinked} of 1 re-linked; dropped {:?}",
            forged.first().map(|o| o.dropped)
        ),
    );
    let filed: i64 = conn
        .query_row(
            "SELECT count(*) FROM message_mailboxes WHERE mailbox_id = 1",
            [],
            |r| r.get(0),
        )
        .expect("count");
    // ⚠ And the message expunged earlier stays unfiled: the reset re-files what
    // the SERVER still has, not what the store remembers.
    check(
        "the mailbox is filed again under the NEW uidvalidity, minus the expunged one",
        filed == 1,
        format!("{filed} of 1 filed"),
    );

    finish(&dir);
}

fn finish(dir: &std::path::Path) {
    let wrong = WRONG.load(std::sync::atomic::Ordering::Relaxed);
    let _ = std::fs::remove_dir_all(dir);
    println!();
    println!("sync-live checks wrong: {wrong}");
    if wrong != 0 {
        std::process::exit(1);
    }
}
