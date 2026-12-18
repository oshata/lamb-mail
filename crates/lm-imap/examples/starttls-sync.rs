//! Prove the STARTTLS transport against a real server — 04 §2.1's fallback tier.
//!
//! ⚠ An EXAMPLE, not a test, for the same reason `tls-sync` is one: it needs a
//! Dovecot listening on a port, which `cargo test` must never require. The
//! harness is `packaging/imap-starttls-live.sh`.
//!
//! ⚠⚠ **THIS IS THE CHECK THAT DID NOT EXIST.** `negotiate_starttls` has unit
//! tests over generic `R`/`W` — including the pipelining refusal, which is the
//! attack the whole design is about — and the UI half is photographed. But
//! until this ran, **nothing in the estate had ever completed a STARTTLS
//! handshake with a real server.** `packaging/lib/dovecot-tls.sh` recorded that
//! gap in a comment saying the upgrade "needs a stream-swap seam this slice
//! does not have"; the seam landed 2026-09-02 and the comment outlived it.
//!
//! ⚠ The server's certificate is signed by a private CA which is ADDED TO THE
//! ROOT STORE, not by turning verification off. Same discipline as `tls-sync`,
//! and for the same reason: a run with verification disabled proves the bytes
//! flow and proves nothing about whether the client checks anything.

use std::time::Duration;

use lm_imap::{FetchLimits, Session, TlsDuplex};
use lm_policy::{EgressMode, EgressPolicy, HostKind};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 6 {
        eprintln!("usage: starttls-sync <host> <port> <user> <pass> <ca.der>");
        std::process::exit(2);
    }
    let (host, port, user, pass, ca_path) = (
        args[1].as_str(),
        args[2].parse::<u16>().expect("port"),
        args[3].as_str(),
        args[4].as_str(),
        args[5].as_str(),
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

    // ⚠⚠ FIRST, THE CONTROL: the SAME upgrade with the DEFAULT trust store must
    // FAIL. Without this row the run cannot tell "verification works on the
    // STARTTLS path" from "verification is off on the STARTTLS path", and both
    // would show a successful sync. ❗ It matters more here than on the implicit
    // path, because STARTTLS builds its `ClientConfig` at a different moment —
    // after a cleartext conversation — and a transport that quietly skipped
    // verification there would look identical from the outside.
    //
    // ⚠⚠ AND IT MUST FORCE I/O, WHICH THE FIRST VERSION OF THIS ROW DID NOT.
    // **The rustls handshake is LAZY**: `starttls_connect` returns as soon as
    // the server answers `OK` to the STARTTLS command, and the certificate is
    // not looked at until the first read. So this row FAILED on its first run
    // with "the handshake SUCCEEDED against an untrusted CA" — and the handshake
    // had not happened at all. ❗ A control that reports a pass because nothing
    // was checked yet is worse than no control; here it reported a FAILURE for
    // the same reason, which is the only thing that made it visible.
    // ⚠ `tls-sync` already carried this exact read, with the comment "the
    // handshake is lazy: it happens on first read", and this example was written
    // without it anyway.
    let default_cfg = lm_imap::client_config(&[]).expect("platform trust store");
    let refused =
        lm_imap::starttls_connect(&policy, host, port, default_cfg, Duration::from_secs(10))
            .and_then(|mut s| {
                use std::io::Read;
                let mut b = [0u8; 1];
                s.read(&mut b).map_err(lm_imap::ConnectError::Io)?;
                Ok(s)
            });
    // ⚠⚠ IT MUST FAIL FOR THE RIGHT REASON. `is_err()` alone is satisfied by
    // "connection refused" — which is exactly what happened in `tls-sync` when
    // the server failed to start, and the row went green while proving nothing.
    let msg = match &refused {
        Err(e) => format!("{e}").to_lowercase(),
        Ok(_) => String::new(),
    };
    let refused_by_tls = refused.is_err()
        && (msg.contains("certificate") || msg.contains("unknown") || msg.contains("invalid"));
    check(
        "an unknown CA is REJECTED after the upgrade, so verification is really on",
        refused_by_tls,
        match &refused {
            Err(e) => format!("{e}"),
            Ok(_) => "the handshake SUCCEEDED against an untrusted CA".into(),
        },
    );

    // Now with the CA trusted. ⚠ This port is CLEARTEXT until the command is
    // sent: the greeting is read in the clear and the socket is upgraded in
    // place. That is the difference from `tls-sync` and the point of the run.
    let cfg = lm_imap::client_config(&extra).expect("config");
    let stream = lm_imap::starttls_connect(&policy, host, port, cfg, Duration::from_secs(10))
        .expect("STARTTLS connect");

    let duplex = TlsDuplex::new(stream);
    // ⚠ `after_starttls`, never `connect`: a server does not re-issue a greeting
    // after STARTTLS, so `connect` would block until the read timeout waiting
    // for a line that never comes, and present as a hung server.
    let mut session =
        Session::after_starttls(duplex.clone(), duplex.clone()).expect("session after STARTTLS");

    // ⚠⚠ ASKED **AFTER** THE SESSION IS BUILT, and the ordering is the finding
    // rather than a detail. `negotiated()` reports what rustls agreed, and
    // before any I/O there is nothing agreed yet — so calling it on the stream
    // `starttls_connect` returns yields `None` **even on a perfectly good
    // connection**. The first version of this example did exactly that and
    // reported "the stream is still cleartext" about a stream that was about to
    // carry a successful authenticated sync.
    // ✅ `after_starttls` issues CAPABILITY, which is the I/O that completes the
    // handshake, so by here the answer is real.
    // ❗ A run that reached this point over a plain socket — an upgrade that
    // silently did not happen — still fails this row rather than sailing
    // through the sync below.
    let tls_facts = duplex.negotiated();
    check(
        "the socket really is TLS after the upgrade",
        tls_facts.is_some(),
        match &tls_facts {
            Some((v, c)) => format!("{v} / {c}"),
            None => "no TLS parameters — the stream is still cleartext".into(),
        },
    );

    // ❗❗ THE SECURITY PROPERTY, AND THE REASON THIS HARNESS IS WORTH ITS
    // RUNTIME. The pre-handshake capability list is delivered in CLEARTEXT and
    // is therefore attacker-choosable. `after_starttls` discards it entirely
    // and re-reads. Dovecot advertises `STARTTLS` before the upgrade and NOT
    // after — so a list still containing it is proof the cleartext one
    // survived, which is exactly the downgrade this design exists to prevent.
    // ⚠ Only a real server can produce this evidence: a mock returns whatever
    // the test author wrote, so the two lists differ only if someone remembered
    // to make them differ. Dovecot changes them on its own.
    let caps = session.capabilities();
    check(
        "the pre-handshake capability list was DISCARDED, not carried over",
        !caps.has("STARTTLS") && !caps.is_empty(),
        format!(
            "{} capabilities after the upgrade, STARTTLS advertised: {}",
            caps.len(),
            caps.has("STARTTLS")
        ),
    );
    // ⚠ The companion half: Dovecot advertises LOGINDISABLED on a cleartext
    // connection and withdraws it once TLS is up. Carrying the old list over
    // would leave the client believing it may not log in at all.
    check(
        "LOGINDISABLED is gone, so the list came from AFTER the handshake",
        !session.capabilities().has("LOGINDISABLED"),
        format!("{} capabilities", session.capabilities().len()),
    );

    session.login(user, pass).expect("login");

    // ⚠ Seeded THROUGH the upgraded connection, as `tls-sync` does: the APPEND
    // with its literal is itself exercising the transport, and a run against an
    // empty mailbox would report "0 summaries" rather than a false pass.
    const SEED: &[&str] = &["From: Alex Rivera <alex@example.com>\r\n\
         To: Test User <test@example.test>\r\n\
         Subject: Over STARTTLS\r\n\
         Date: Mon, 03 Aug 2026 09:14:00 +0000\r\n\
         Message-ID: <starttls-a1@example.com>\r\n\
         MIME-Version: 1.0\r\n\
         Content-Type: text/plain; charset=us-ascii\r\n\
         \r\n\
         This message was appended after an in-place STARTTLS upgrade.\r\n"];
    for raw in SEED {
        session
            .client_mut()
            .execute(lm_imap::Command::with_literal(
                "APPEND \"INBOX\" ",
                raw.as_bytes().to_vec(),
            ))
            .expect("append")
            .into_ok()
            .expect("append ok");
    }

    session.enable(&["QRESYNC"]).expect("enable");
    let pass_ = session
        .sync_mailbox(
            "INBOX",
            None,
            FetchLimits::default(),
            lm_imap::DeletionCheck::Volunteered,
        )
        .expect("sync");
    check(
        "a full sync runs over the upgraded connection",
        pass_.summaries.len() == pass_.bodies.len() && !pass_.summaries.is_empty(),
        format!(
            "{} summaries, {} bodies",
            pass_.summaries.len(),
            pass_.bodies.len()
        ),
    );
    // ⚠ The BYTES, not just the count — a sync returning the right number of
    // empty bodies would satisfy the row above.
    let body_ok = pass_.bodies.iter().any(|b| {
        b.whole.as_ref().is_some_and(|w| {
            String::from_utf8_lossy(w).contains("after an in-place STARTTLS upgrade")
        })
    });
    check(
        "the fetched body is the message that was appended",
        body_ok,
        format!("{} bodies", pass_.bodies.len()),
    );

    session.logout();

    if let Some((version, suite)) = tls_facts {
        println!("  info  negotiated {version} / {suite} — AFTER a cleartext greeting");
    }

    println!();
    println!("{} checks, {wrong} wrong", ok + wrong);
    if wrong > 0 {
        std::process::exit(1);
    }
}
