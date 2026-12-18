//! Prove the submission path against a real Postfix — 04 §7.
//!
//! ⚠ An EXAMPLE, not a test, for the same reason `lm-imap`'s `tls-sync` is one:
//! it needs a server listening on a port, which `cargo test` must never
//! require. The harness is `packaging/smtp-live.sh`.
//!
//! ❗❗ THE ROW A MOCK CANNOT PRODUCE is the capability comparison. Postfix is
//! configured with `smtpd_tls_auth_only = yes`, so it advertises **no AUTH at
//! all before STARTTLS** and offers it afterwards — *on its own*, without
//! anyone writing two lists. A client that carried the cleartext list across
//! the handshake fails visibly. In a mock both lists are whatever the test
//! author typed, and they differ only if someone remembered to make them
//! differ.

use std::time::Duration;

use lm_policy::{EgressMode, EgressPolicy, HostKind};
use lm_smtp::{Credential, Session, Transport};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 6 {
        eprintln!("usage: submit <host> <port> <user> <pass> <ca.der>");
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
    let ehlo = "[127.0.0.1]";

    // ── 1. THE CONTROL: the same upgrade with the PLATFORM trust store must
    // fail. Without this row a passing submission cannot distinguish
    // "verification works" from "verification is off".
    //
    // ⚠⚠ AND IT MUST FORCE I/O. The rustls handshake is LAZY —
    // `starttls_connect` returns as soon as `upgrade` wraps the socket, and the
    // certificate is not looked at until the first read. The IMAP half of this
    // lesson cost two wrong rows on 2026-09-02; building a session here is what
    // makes the handshake actually happen, because `after_starttls` issues
    // EHLO.
    let default_cfg = lm_tls::client_config(&[]).expect("platform trust store");
    let refused = lm_smtp::starttls_connect(
        &policy,
        host,
        port,
        default_cfg,
        Duration::from_secs(10),
        ehlo,
    )
    .map_err(|e| format!("{e}"))
    .and_then(|stream| {
        let duplex = lm_tls::TlsDuplex::new(stream);
        Session::after_starttls(duplex.clone(), duplex, ehlo).map_err(|e| format!("{e}"))
    });
    let msg = match &refused {
        Err(e) => e.to_lowercase(),
        Ok(_) => String::new(),
    };
    check(
        "an unknown CA is REJECTED after the upgrade, so verification is really on",
        refused.is_err()
            && (msg.contains("certificate") || msg.contains("unknown") || msg.contains("invalid")),
        match &refused {
            Err(e) => e.clone(),
            Ok(_) => "the handshake SUCCEEDED against an untrusted CA".into(),
        },
    );

    // ── 2. The capability lists on either side of the handshake, taken the long
    // way round so BOTH are observable. `starttls_connect` hides the cleartext
    // session by design; this is the one place that needs to see it.
    let cfg = lm_tls::client_config(&extra).expect("config");
    let sock = lm_tls::connect_plaintext(&policy, host, port, Duration::from_secs(10))
        .expect("plaintext connect");
    let before = {
        let r = sock.try_clone().expect("clone");
        let w = sock.try_clone().expect("clone");
        let mut plain = Session::connect(r, w, Transport::Cleartext, ehlo).expect("greeting");
        let caps: Vec<String> = plain.capabilities().iter().map(|c| c.to_string()).collect();
        lm_smtp::negotiate_starttls(&mut plain, host, port).expect("starttls");
        caps
    };
    let stream = lm_tls::upgrade(sock, host, cfg.clone()).expect("upgrade");
    let duplex = lm_tls::TlsDuplex::new(stream);
    let mut session =
        Session::after_starttls(duplex.clone(), duplex.clone(), ehlo).expect("after starttls");

    // ⚠⚠ ASKED **AFTER** THE SESSION IS BUILT, AND THIS WAS WRONG FIRST TIME —
    // for the second day running. The rustls handshake is LAZY: `upgrade`
    // returns a wrapper and nothing is negotiated until the first read, so
    // `negotiated()` on the stream it returns is `None` **on a perfectly good
    // connection**. The first run of this example reported "no TLS parameters"
    // about a socket that went on to authenticate and submit a message.
    // ❗ The control row four lines above carries a comment warning about
    // exactly this, written the same day, and the mistake was made anyway.
    // ✅ `after_starttls` issues EHLO, which is the I/O that completes the
    // handshake, so by here the answer is real.
    let tls_facts = duplex.negotiated();

    check(
        "the socket really is TLS after the upgrade",
        tls_facts.is_some(),
        match &tls_facts {
            Some((v, c)) => format!("{v} / {c}"),
            None => "no TLS parameters".into(),
        },
    );

    let auth_before = before.iter().any(|c| c.starts_with("AUTH"));
    let auth_after = !session.capabilities().auth_mechanisms().is_empty();
    // ❗❗ THE ROW A MOCK CANNOT PRODUCE.
    check(
        "the capability list CHANGED across the handshake, so the cleartext one was discarded",
        !auth_before && auth_after,
        format!(
            "AUTH before: {auth_before}, after: {:?}",
            session.capabilities().auth_mechanisms()
        ),
    );
    check(
        "STARTTLS is no longer advertised once TLS is up",
        !session.capabilities().has("STARTTLS"),
        format!("{} capabilities after", session.capabilities().len()),
    );

    // ── 3. Authenticate and submit.
    session
        .authenticate(&Credential::Password {
            user,
            password: pass,
        })
        .expect("authenticate");
    let body = b"From: Test <test@example.test>\r\n\
                 To: Someone <someone@example.test>\r\n\
                 Subject: Over STARTTLS\r\n\
                 \r\n\
                 body line\r\n\
                 .dot-stuffed line\r\n\
                 last\r\n";
    let sent = session.send("test@example.test", &["someone@example.test"], body);
    check(
        "a message is submitted over the upgraded connection",
        sent.is_ok(),
        match &sent {
            Ok(()) => "250 queued".into(),
            Err(e) => format!("{e}"),
        },
    );
    session.quit();

    // ── 4. A REAL PERMANENT REJECTION, classified. Postfix is configured
    // `permit_sasl_authenticated, reject`, so an UNAUTHENTICATED relay attempt
    // is refused 554 — a genuine 5xx from a real server rather than a fixture.
    // ⚠ 04 §7: never silently retry a 5xx, so the split has to be right.
    let stream2 =
        lm_smtp::starttls_connect(&policy, host, port, cfg, Duration::from_secs(10), ehlo)
            .expect("second starttls connect");
    let duplex2 = lm_tls::TlsDuplex::new(stream2);
    let mut anon =
        Session::after_starttls(duplex2.clone(), duplex2, ehlo).expect("after starttls 2");
    let relay = anon.send("test@example.test", &["nobody@elsewhere.invalid"], b"x\r\n");
    match &relay {
        Err(lm_smtp::Error::Rejected {
            code,
            permanent,
            text,
        }) => {
            check(
                "an unauthenticated relay is rejected and classified PERMANENT",
                *permanent && *code >= 500,
                format!("{code} {text}"),
            );
        }
        other => check(
            "an unauthenticated relay is rejected and classified PERMANENT",
            false,
            format!("{other:?}"),
        ),
    }
    anon.quit();

    if let Some((version, suite)) = tls_facts {
        println!("  info  negotiated {version} / {suite} — AFTER a cleartext greeting");
    }
    println!("  info  cleartext EHLO offered: {}", before.join(", "));

    println!();
    println!("{} checks, {wrong} wrong", ok + wrong);
    if wrong > 0 {
        std::process::exit(1);
    }
}
