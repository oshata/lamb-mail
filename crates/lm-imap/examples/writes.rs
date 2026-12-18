//! Prove slice 2b's write senders against a real Dovecot — 04 §8.
//!
//! ⚠ An EXAMPLE, not a test, for the reason every live rig here is one: it needs
//! a server listening on a port, which `cargo test` must never require. The
//! harness is `packaging/imap-writes-live.sh`.
//!
//! # ❗❗ THE ROWS A MOCK CANNOT PRODUCE
//!
//! 1. **A non-ASCII mailbox name, echoed back by the server.** `CREATE` is the
//!    one command whose name is user-supplied rather than copied from a `LIST`,
//!    so it is the only place modified UTF-7 is being asserted against a peer
//!    that actually decodes it. In a mock the name comes back because the mock
//!    was told to send it back.
//! 2. **`APPENDUID`'s `uidvalidity` is the SERVER's.** A mock returns whatever
//!    the author typed, and the queue's idempotency story rests on that number
//!    being real.
//! 3. **The capability list is the server's.** Which branch of `uid_move` runs
//!    is decided by what Dovecot advertises, and this rig is run three times
//!    against three different advertised lists.
//!
//! ⚠⚠ AND IT ASSERTS THE OVERRIDE TOOK. `lib/dovecot-tls.sh` warns in its own
//! header that `imap_capability` REPLACES the list and has no syntax for
//! removing one name, so it is "brittle — and is why the harness that sets it
//! ASSERTS the tier it expected rather than assuming the override took". The
//! first row here is that assertion.

use std::time::Duration;

use lm_imap::{Session, StoreMode, TlsDuplex};
use lm_policy::{EgressMode, EgressPolicy, HostKind};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 7 {
        eprintln!("usage: writes <host> <port> <user> <pass> <ca.der> <atomic|fallback|refuse>");
        std::process::exit(2);
    }
    let (host, port, user, pass, ca_path, mode) = (
        args[1].as_str(),
        args[2].parse::<u16>().expect("port"),
        args[3].as_str(),
        args[4].as_str(),
        args[5].as_str(),
        args[6].as_str(),
    );

    let mut ok = 0usize;
    let mut wrong = 0usize;
    let mut check = |name: &str, pass: bool, detail: String| {
        if pass {
            ok += 1;
            println!("  ok    {name}  ({detail})");
        } else {
            wrong += 1;
            println!("  WRONG {name}  ({detail})");
        }
    };

    let der = std::fs::read(ca_path).expect("read CA");
    let extra = vec![rustls::pki_types::CertificateDer::from(der)];
    let policy = EgressPolicy::new(EgressMode::Configured)
        .with(host, HostKind::MailOrCalendar)
        .expect("allow the test host");
    let cfg = lm_imap::client_config(&extra).expect("config");
    let stream =
        lm_imap::connect(&policy, host, port, cfg, Duration::from_secs(10)).expect("TLS connect");
    let shared = TlsDuplex::new(stream);
    let mut s = Session::connect(shared.clone(), shared).expect("greeting");
    s.login(user, pass).expect("login");

    // ── 1. THE OVERRIDE TOOK. Everything below branches on these two names, so
    // a config that silently did not apply would make every later row test the
    // wrong path and still look green.
    let has_move = s.capabilities().has("MOVE");
    let has_uidplus = s.capabilities().has("UIDPLUS");
    let (want_move, want_uidplus) = match mode {
        "atomic" => (true, true),
        "fallback" => (false, true),
        "refuse" => (false, false),
        other => {
            eprintln!("unknown mode {other:?}");
            std::process::exit(2);
        }
    };
    check(
        "the advertised capability list is the one this run is about",
        has_move == want_move && has_uidplus == want_uidplus,
        format!("mode={mode} MOVE={has_move} UIDPLUS={has_uidplus}"),
    );

    // ── 2. A NON-ASCII MAILBOX, CREATED AND READ BACK. This is modified UTF-7
    // meeting a server that really decodes it.
    let unique = std::process::id();
    let src = format!("lmw-caf\u{e9}-{unique}");
    let dst = format!("lmw-arch\u{ef}ve-{unique}");
    s.create_mailbox(&src).expect("create src");
    s.create_mailbox(&dst).expect("create dst");

    let listed = s.list().expect("list");
    let decoded: Vec<String> = listed
        .iter()
        .filter_map(|i| lm_imap::decode_name(&i.name, false).ok())
        .collect();
    check(
        "a non-ASCII mailbox name survives CREATE and comes back from LIST",
        decoded.iter().any(|n| n == &src) && decoded.iter().any(|n| n == &dst),
        format!(
            "looking for {src:?}; server returned {} mailboxes",
            decoded.len()
        ),
    );
    // ❗ The raw bytes must be the ENCODED form, not UTF-8. Without this the row
    // above would also pass on a server in UTF8=ACCEPT mode, which is a
    // different encoding this client does not enable.
    let raw_is_encoded = listed.iter().any(|i| {
        let raw = String::from_utf8_lossy(&i.name);
        raw.contains("caf&AOk-") && !raw.contains('\u{e9}')
    });
    check(
        "and it is on the wire as modified UTF-7, not raw UTF-8",
        raw_is_encoded,
        format!(
            "raw names: {:?}",
            listed
                .iter()
                .map(|i| String::from_utf8_lossy(&i.name).into_owned())
                .filter(|n| n.contains("lmw-"))
                .collect::<Vec<_>>()
        ),
    );

    // ── 3. APPEND, and the server's own APPENDUID.
    let msg = b"From: Test <test@example.test>\r\n\
                To: Someone <someone@example.test>\r\n\
                Subject: slice 2b\r\n\
                \r\n\
                queued, dispatched, delivered\r\n"
        .to_vec();
    let appended = s.append(&src, &["\\Draft"], msg).expect("append");
    // ⚠⚠ THIS ROW ASSERTED THE WRONG THING ON ITS FIRST RUN, AND THE RIG SAID SO.
    // It required `None` when UIDPLUS was unadvertised — and Dovecot sent
    // `APPENDUID` anyway, because `imap_capability` narrows the ADVERTISEMENT
    // and not the server's behaviour. This harness's own header says that in as
    // many words, and the assertion contradicted it.
    // ❗ The client is right and the expectation was wrong: a UID the server
    // volunteers is real information, and refusing to use it because a
    // capability name was absent from a list would discard the very thing the
    // queue's idempotency needs.
    // ⚠ SO THIS RIG CANNOT PRODUCE A SERVER THAT WITHHOLDS `APPENDUID`, and the
    // `None` arm is therefore UNEXERCISED here. Recorded rather than papered
    // over — it is covered by a unit test with a canned server instead.
    check(
        "APPEND lands, and any APPENDUID carries the server's own uidvalidity",
        match &appended {
            // `uidvalidity != 0` is the real assertion: a number only the
            // server can have chosen.
            Some(a) => a.uidvalidity != 0 && !a.uids.is_empty(),
            // Acceptable only from a server that really does not do UIDPLUS.
            None => !has_uidplus,
        },
        match &appended {
            Some(a) => format!("APPENDUID {} {}", a.uidvalidity, a.uids),
            None => "no APPENDUID (server has no UIDPLUS)".into(),
        },
    );

    let sel = s.select(&src, None).expect("select src");
    check(
        "the appended message is there",
        sel.uidnext > 1,
        format!("uidnext={} uidvalidity={}", sel.uidnext, sel.uidvalidity),
    );
    let uid = appended
        .as_ref()
        .and_then(|a| a.uids.split(':').next().and_then(|u| u.parse::<u32>().ok()))
        .unwrap_or(1);

    // ── 4. A flag change on a real message.
    s.uid_store_flags(&[uid], &["\\Seen"], StoreMode::Add, None)
        .expect("store +Seen");
    let reselect = s.select(&src, None).expect("reselect");
    check(
        "UID STORE is accepted by a real server",
        reselect.uidvalidity == sel.uidvalidity,
        format!("uid={uid} still uidvalidity={}", reselect.uidvalidity),
    );

    // ── 5. THE BRANCH THIS RUN EXISTS FOR.
    let moved = s.uid_move(&[uid], &dst);
    match mode {
        "refuse" => {
            // ❗ With neither MOVE nor UIDPLUS a message cannot be moved safely
            // at all, and the client must say so rather than expunge a mailbox.
            check(
                "a move with neither MOVE nor UIDPLUS is REFUSED, not improvised",
                matches!(&moved, Err(lm_imap::Error::Unsupported { .. })),
                match &moved {
                    Err(e) => format!("{e}"),
                    Ok(_) => "the move SUCCEEDED on a server that cannot do it safely".into(),
                },
            );
        }
        _ => {
            check(
                "the move lands, on whichever branch this server's capabilities choose",
                moved.is_ok(),
                match &moved {
                    Ok(Some(c)) => format!("COPYUID {} {} -> {}", c.uidvalidity, c.from, c.to),
                    Ok(None) => "moved, no COPYUID".into(),
                    Err(e) => format!("{e}"),
                },
            );
            // ⚠ The destination really holds it now. `uid_move`'s fallback is
            // three commands and a crash between them leaves a duplicate — this
            // is the row that says the whole sequence completed.
            let after = s.select(&dst, None).expect("select dst");
            check(
                "and the destination mailbox really has a message",
                after.uidnext > 1,
                format!("dst uidnext={}", after.uidnext),
            );
        }
    }

    // ── 6. Targeted expunge, gated.
    s.select(&src, None).expect("reselect src");
    let expunged = s.uid_expunge(&[uid]);
    check(
        "UID EXPUNGE runs only where UIDPLUS makes it safe",
        if has_uidplus {
            expunged.is_ok()
        } else {
            matches!(&expunged, Err(lm_imap::Error::Unsupported { .. }))
        },
        match &expunged {
            Ok(()) => "expunged".into(),
            Err(e) => format!("{e}"),
        },
    );

    println!();
    println!("{ok} checks, {wrong} wrong");
    if wrong > 0 {
        std::process::exit(1);
    }
}
