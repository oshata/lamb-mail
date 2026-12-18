//! Drive the real sync engine against a real IMAP server.
//!
//! ⚠ **This needs no dependency and no runtime**, which is the point.
//! `std::net::TcpStream` implements [`Read`] and [`Write`], and that is exactly
//! the seam `lm-imap` was built against — so the whole of 04 §2.3 can be run
//! against a live Dovecot without deciding anything about tokio or rustls.
//!
//! Driven by `packaging/imap-live.sh`, which owns the container.
//!
//! ⚠ **Plaintext, to a container on loopback.** TLS is the transport slice.
//! What this proves is the protocol conversation; wrapping the same bytes in
//! rustls does not change any of it.
//!
//! Usage: `live-sync <host> <port> <user> <password>`

use lm_imap::{FetchLimits, MailboxState, Recorder, Session, Transcript, UidSet};
use std::io::Write as _;
use std::net::TcpStream;
use std::sync::{Arc, Mutex};

/// Checklist output, in the shape the other live harnesses use: every check is
/// named, and the run is only good if none is wrong.
struct Checks {
    ok: usize,
    wrong: usize,
}

impl Checks {
    fn new() -> Self {
        Checks { ok: 0, wrong: 0 }
    }
    fn check(&mut self, name: &str, pass: bool, detail: impl std::fmt::Display) {
        if pass {
            self.ok += 1;
            println!("  ok    {name}  ({detail})");
        } else {
            self.wrong += 1;
            println!("  WRONG {name}  ({detail})");
        }
    }
}

const SEED: &[(&str, &str)] = &[
    (
        "plain",
        "From: Alex Rivera <alex@example.com>\r\n\
         To: Test User <test@example.test>\r\n\
         Subject: Quarterly figures\r\n\
         Date: Mon, 03 Aug 2026 09:14:00 +0000\r\n\
         Message-ID: <live-a1@example.com>\r\n\
         MIME-Version: 1.0\r\n\
         Content-Type: text/plain; charset=us-ascii\r\n\
         \r\n\
         The figures are attached to the next one.\r\n",
    ),
    (
        "reply",
        "From: Bea Lindqvist <bea@example.com>\r\n\
         To: Test User <test@example.test>\r\n\
         Subject: Re: Quarterly figures\r\n\
         Date: Mon, 03 Aug 2026 10:02:00 +0000\r\n\
         Message-ID: <live-b2@example.com>\r\n\
         In-Reply-To: <live-a1@example.com>\r\n\
         References: <live-a1@example.com>\r\n\
         MIME-Version: 1.0\r\n\
         Content-Type: multipart/alternative; boundary=\"bnd-1\"\r\n\
         \r\n\
         --bnd-1\r\n\
         Content-Type: text/plain; charset=utf-8\r\n\
         \r\n\
         Thanks.\r\n\
         --bnd-1\r\n\
         Content-Type: text/html; charset=utf-8\r\n\
         \r\n\
         <p>Thanks.</p>\r\n\
         --bnd-1--\r\n",
    ),
    (
        "attachment",
        "From: Carol Nwosu <carol@example.com>\r\n\
         To: Test User <test@example.test>\r\n\
         Subject: =?UTF-8?Q?Rechnung_f=C3=BCr_Gr=C3=BC=C3=9Fe?=\r\n\
         Date: Tue, 04 Aug 2026 08:30:00 +0000\r\n\
         Message-ID: <live-c3@example.com>\r\n\
         MIME-Version: 1.0\r\n\
         Content-Type: multipart/mixed; boundary=\"bnd-2\"\r\n\
         \r\n\
         --bnd-2\r\n\
         Content-Type: text/plain; charset=utf-8\r\n\
         \r\n\
         See attached.\r\n\
         --bnd-2\r\n\
         Content-Type: application/pdf; name=\"invoice.pdf\"\r\n\
         Content-Disposition: attachment; filename=\"invoice.pdf\"\r\n\
         Content-Transfer-Encoding: base64\r\n\
         \r\n\
         JVBERi0xLjQKJSBub3QgYSByZWFsIHBkZgo=\r\n\
         --bnd-2--\r\n",
    ),
    // ⚠⚠ THE MESSAGE 10 §4 LAYER 5 NEEDED AND THE CORPUS DID NOT HAVE.
    //
    // Until this existed, `lmmail-cid:`, `lmmail-remote:` and the
    // blocked-images notice were unit-tested and had NEVER run in a webview —
    // and that gap hid a real defect: `lm-sanitize` kept the message id in the
    // URL's host, the one component wry rewrites per platform, so `CidRef`
    // would have refused every real request. The rig could not catch it because
    // no recorded message carried a `cid:` image. A perturbation harness did,
    // by accident.
    //
    // ⚠ `multipart/related`, not `mixed`: the inline image is PART OF the HTML
    // body rather than an attachment, and `Content-ID` is what the `cid:` URL
    // resolves against. A `mixed` part with a filename would exercise the
    // attachment path instead and prove nothing about layer 5.
    //
    // ⚠ The remote image is a real `https:` URL to a host that does not exist.
    // It must never be fetched — that is the entire point of the layer — so a
    // resolvable host would make a successful test indistinguishable from a
    // leak.
    (
        "inline-and-remote",
        "From: Dov Peled <dov@example.com>\r\n\
         To: Test User <test@example.test>\r\n\
         Subject: Newsletter with pictures\r\n\
         Date: Tue, 04 Aug 2026 11:15:00 +0000\r\n\
         Message-ID: <live-d4@example.com>\r\n\
         MIME-Version: 1.0\r\n\
         Content-Type: multipart/related; boundary=\"bnd-3\"; type=\"text/html\"\r\n\
         \r\n\
         --bnd-3\r\n\
         Content-Type: text/html; charset=utf-8\r\n\
         \r\n\
         <p>Inline logo below, and a tracking pixel that must never load.</p>\r\n\
         <p><img src=\"cid:logo-d4@example.com\" alt=\"logo\" width=\"102\"></p>\r\n\
         <p><img src=\"https://tracker.invalid/pixel.gif\" width=\"1\" height=\"1\"></p>\r\n\
         <p><a href=\"https://example.com/newsletter\">Read online</a></p>\r\n\
         --bnd-3\r\n\
         Content-Type: image/png\r\n\
         Content-ID: <logo-d4@example.com>\r\n\
         Content-Disposition: inline\r\n\
         Content-Transfer-Encoding: base64\r\n\
         \r\n\
         iVBORw0KGgoAAAANSUhEUgAAAGYAAAA2EAIAAADqo6eBAAAAIGNIUk0AAHomAACAhAAA+gAAAIDo\r\n\
         AAB1MAAA6mAAADqYAAAXcJy6UTwAAAAGYktHRP///////wlY99wAAAAHdElNRQfqCBQDGyV0dLjJ\r\n\
         AAAAJXRFWHRkYXRlOmNyZWF0ZQAyMDI2LTA4LTIwVDAzOjI3OjM3KzAwOjAw76JGKwAAACV0RVh0\r\n\
         ZGF0ZTptb2RpZnkAMjAyNi0wOC0yMFQwMzoyNzozNyswMDowMJ7//pcAAAAodEVYdGRhdGU6dGlt\r\n\
         ZXN0YW1wADIwMjYtMDgtMjBUMDM6Mjc6MzcrMDA6MDDJ6t9IAAABt0lEQVR42u3dsUoDURCF4Ykm\r\n\
         CCnEgGAlbCEiihDbvIU+0fYWtha2FrYWgpWFYCUYsLWwtU4IJODG9oSs3ODcYYn8X3e22uIwO3cT\r\n\
         klZRFMVgYECYjaZvAP8fJUO49vKl4bAsJ5Ombwzrqt8vy25Xr9SUbD6rRvPzpm8Va+1RQ13JppQM\r\n\
         TsmSzaqRUTJ47GlgkiHCiwZ2MkRIlmzK4xJOBxqYZIjwrqF+ko0pGVySJeN0Ca8zDZwukV/LPjWy\r\n\
         kyG/bbvSyCRDfiuUbPbNTgaPo8XIJEOEGw3sZIiwSsl4XCIfHpeIcKeBxyUiJEvGB+Tw2tLAJEOE\r\n\
         Bw3sZIiQLBmnS3jtamCSIcKzhvpJNp5fNH2XWGvJknG6hFehgdMlIrxpYCdDhGTJOF3C61QDkwwR\r\n\
         PjSwkyG/tl0uxiWcLuHUs4Xf7mSSIb+efWn85Tv+lAx/1rETu9YLLP7IrWOWLhmvMJAVkwwRbjWw\r\n\
         +CNCqmQVrzDgcWhmm3qBSYYI9xr4fTJESJaM0yW8djRwukSEJw3sZIiQLBmnS3jta2CSIcKrBnYy\r\n\
         REiWjNMlvI41tPh7aETjn3sRjpIh3A9adgiQotS0ngAAAABJRU5ErkJggg==\r\n\
         --bnd-3--\r\n",
    ),
];

fn open(host: &str, port: u16) -> std::io::Result<(TcpStream, TcpStream)> {
    let s = TcpStream::connect((host, port))?;
    // ⚠ A read timeout is the ONLY defence against a server that says nothing.
    // `lm-imap`'s bounds stop a server that talks forever; silence is a socket
    // concern, and this is the socket. Without it a stalled server hangs the
    // harness with no output, which reads as a crash.
    s.set_read_timeout(Some(std::time::Duration::from_secs(30)))?;
    let w = s.try_clone()?;
    Ok((s, w))
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 5 {
        eprintln!("usage: live-sync <host> <port> <user> <password>");
        std::process::exit(2);
    }
    let (host, port, user, pass) = (
        a[1].clone(),
        a[2].parse::<u16>().expect("port"),
        a[3].clone(),
        a[4].clone(),
    );
    // ⚠ Optional 5th argument: where to write the transcript. Recording is
    // opt-in because the file it produces is a COMMITTED fixture — a run that
    // rewrote it as a side effect would make every live run a source change.
    let record_to = a.get(5).cloned();
    let mut c = Checks::new();

    // -- seed, on its own connection. Arrangement, not the thing under test.
    {
        let (r, w) = open(&host, port).expect("connect (seed)");
        let mut s = Session::connect(r, w).expect("greeting");
        s.login(&user, &pass).expect("login (seed)");
        for (_, raw) in SEED {
            let payload = raw.as_bytes().to_vec();
            s.client_mut()
                .execute(lm_imap::Command::with_literal("APPEND \"INBOX\" ", payload))
                .expect("append")
                .into_ok()
                .expect("append ok");
        }
        s.logout();
    }

    // ⚠ The replay fixture is recorded on its OWN connection running exactly
    // one `sync_mailbox`, and BEFORE anything destructive below.
    //
    // ⚠⚠ The first version recorded at the END, and the fixture came out with
    // two messages instead of three — the checks below expunge one, and the
    // one they expunge is the multipart/mixed with the attachment. A fixture
    // that quietly lost the most structurally interesting message in it is a
    // fixture that cannot test what it was recorded for. The checks above
    // deliberately do more than a sync pass — expunges, a CONDSTORE probe, a
    // mailbox created and destroyed — and a fixture containing all of that
    // could only be replayed by a test that reproduced all of it. One pass is
    // what `lm-sync` performs and therefore what is worth pinning.
    if let Some(path) = record_to {
        let log2 = Arc::new(Mutex::new(Transcript::default()));
        let (r2, w2) = open(&host, port).expect("connect (record)");
        let r2 = Recorder::new(r2, b'S', Arc::clone(&log2));
        let w2 = Recorder::new(w2, b'C', Arc::clone(&log2));
        let mut s2 = Session::connect(r2, w2).expect("greeting (record)");
        s2.login(&user, &pass).expect("login (record)");
        s2.enable(&["QRESYNC"]).expect("enable (record)");
        let recorded_pass = s2
            .sync_mailbox(
                "INBOX",
                None,
                FetchLimits::default(),
                lm_imap::DeletionCheck::Volunteered,
            )
            .expect("sync pass (record)");
        s2.logout();
        c.check(
            "the recorded pass is a full first sync of the seeded mailbox",
            recorded_pass.select.reset
                && recorded_pass.summaries.len() == SEED.len()
                && recorded_pass.bodies.iter().all(|b| b.whole.is_some()),
            format!(
                "{} summaries for {} seeded messages, reset={}",
                recorded_pass.summaries.len(),
                SEED.len(),
                recorded_pass.select.reset
            ),
        );
        let t = log2.lock().expect("transcript");
        let header = "lm-mail IMAP dialogue capture -- 12 3.1\n\
             scenario: live sync session, driven by lm-imap's OWN sync engine\n\
             server:   Dovecot (see packaging/imap-live.sh)\n\
             content:  synthetic throughout; no real mail, no real account.\n\
             BOTH SIDES ARE REAL: the server bytes are what Dovecot answered,\n\
             the client bytes are what the sync engine actually sent and a live\n\
             server accepted. Replaying this asserts the CLIENT side too -- but\n\
             that half is a golden file, not a validation. What validates the\n\
             commands is packaging/imap-live.sh; this is the regression test\n\
             that stops them changing unnoticed between live runs.\n\
             NOT REPRODUCIBLE: UIDVALIDITY, session ids and the timings in OK\n\
             responses are server-chosen and move every run.";
        std::fs::write(&path, t.render(header)).expect("write transcript");
        println!("  recorded {} runs to {path}", t.runs.len());
    }

    println!("== live sync against {host}:{port} ==");
    let (r, w) = open(&host, port).expect("connect");
    // The tee costs one line here and nothing anywhere else, which is why the
    // recording is of the REAL session rather than of a session written to be
    // recorded.
    let log = Arc::new(Mutex::new(Transcript::default()));
    let r = Recorder::new(r, b'S', Arc::clone(&log));
    let w = Recorder::new(w, b'C', Arc::clone(&log));
    let mut s = Session::connect(r, w).expect("greeting");

    // 1 — 04 §2.1: the capability list changes across authentication.
    let pre_starttls = s.capabilities().has("STARTTLS");
    s.login(&user, &pass).expect("login");
    let post = s.capabilities();
    c.check(
        "capabilities are re-read after LOGIN",
        !post.has("STARTTLS") && post.has("QRESYNC"),
        format!(
            "pre had STARTTLS={pre_starttls}, post has QRESYNC={} STARTTLS={}",
            post.has("QRESYNC"),
            post.has("STARTTLS")
        ),
    );
    let has_condstore = s.capabilities().has("CONDSTORE");

    // 2 — ENABLE returns what the server confirmed, not what was asked.
    let enabled = s.enable(&["QRESYNC"]).expect("enable");
    c.check(
        "QRESYNC is enabled",
        enabled.iter().any(|e| e.eq_ignore_ascii_case("QRESYNC")),
        format!("{enabled:?}"),
    );

    // 3 — 04 §2.2 special-use, first source in the precedence order.
    let boxes = s.list().expect("list");
    let special: Vec<String> = boxes
        .iter()
        .filter_map(|b| b.special_use().map(|u| u.to_string()))
        .collect();
    c.check(
        "special-use attributes come from the server",
        ["\\Drafts", "\\Junk", "\\Sent", "\\Trash"]
            .iter()
            .all(|w| special.iter().any(|s| s.eq_ignore_ascii_case(w))),
        format!("{} mailboxes, special-use {special:?}", boxes.len()),
    );

    // 4 — checked below, from the sync pass's own SELECT result.

    // 5 — the envelope pass, 04 §2.4 verbatim, via the library's own sync pass
    // so that what runs here is what `lm-sync` will run.
    let sync1 = s
        .sync_mailbox(
            "INBOX",
            None,
            FetchLimits::default(),
            lm_imap::DeletionCheck::Volunteered,
        )
        .expect("sync pass");
    let first = sync1.select.clone();
    c.check(
        "a first sync is a reset",
        first.reset && first.uidvalidity > 0 && first.uidnext > 0,
        format!(
            "uidvalidity={} uidnext={} exists={}",
            first.uidvalidity, first.uidnext, first.exists
        ),
    );
    c.check(
        "the mailbox is selected read-write",
        first.read_write,
        format!("read_write={}", first.read_write),
    );
    c.check(
        "HIGHESTMODSEQ is reported",
        first.highest_modseq.is_some(),
        format!("{:?}", first.highest_modseq),
    );
    let uids: Vec<u32> = sync1.summaries.iter().filter_map(|m| m.uid).collect();
    let summaries = sync1.summaries.clone();
    c.check(
        "the sync pass fetched a body for every summary",
        sync1.bodies.len() == sync1.summaries.len()
            && sync1.bodies.iter().all(|b| b.whole.is_some()),
        format!(
            "{} summaries, {} bodies",
            sync1.summaries.len(),
            sync1.bodies.len()
        ),
    );
    c.check(
        "the pass proposes a next state that matches what it selected",
        sync1.next_state.uidvalidity == sync1.select.uidvalidity
            && sync1.next_state.known.expand(1000).unwrap_or_default() == uids,
        format!(
            "uidvalidity={} known={}",
            sync1.next_state.uidvalidity,
            sync1.next_state.known.to_imap()
        ),
    );
    c.check(
        "the envelope pass returns one summary per UID",
        summaries.len() == uids.len() && !uids.is_empty(),
        format!("{} uids, {} summaries", uids.len(), summaries.len()),
    );
    c.check(
        "every summary carries a UID, INTERNALDATE and a size",
        summaries
            .iter()
            .all(|m| m.uid.is_some() && m.internal_date.is_some() && m.size.is_some()),
        format!("{} summaries", summaries.len()),
    );
    c.check(
        "the encoded-word subject arrives undecoded",
        summaries.iter().any(|m| {
            m.envelope
                .as_ref()
                .and_then(|e| e.subject.as_deref())
                .is_some_and(|s| s.starts_with(b"=?UTF-8?Q?"))
        }),
        "lm-mime decodes it, not lm-imap",
    );

    // 6 — BODYSTRUCTURE interpreted from a real server.
    let mixed = summaries
        .iter()
        .find_map(|m| m.structure.as_ref().filter(|b| b.subtype == "mixed"));
    c.check(
        "multipart/mixed interprets, with the attachment at section 2",
        mixed.is_some_and(|b| {
            b.leaves()
                .iter()
                .any(|l| l.path == "2" && l.full_type() == "application/pdf")
        }),
        match mixed {
            Some(b) => format!(
                "{:?}",
                b.leaves()
                    .iter()
                    .map(|l| format!("{}:{}", l.path, l.full_type()))
                    .collect::<Vec<_>>()
            ),
            None => "no multipart/mixed found".into(),
        },
    );

    let whole_bytes: usize = sync1
        .bodies
        .iter()
        .filter_map(|b| b.whole.as_ref())
        .map(|w| w.len())
        .sum();
    c.check(
        "every message fetched whole and non-empty",
        whole_bytes > 0,
        format!("{} messages, {whole_bytes} bytes", sync1.bodies.len()),
    );

    // 8 — ⚠ PEEK: nothing we did may have marked mail read.
    let after = s.envelope_pass(&uids).expect("re-read flags");
    c.check(
        "no message was marked \\Seen by syncing",
        after
            .iter()
            .all(|m| !m.flags.iter().any(|f| f.eq_ignore_ascii_case("\\Seen"))),
        format!(
            "flags now {:?}",
            after.iter().map(|m| m.flags.clone()).collect::<Vec<_>>()
        ),
    );

    // 9 — second SELECT with prior state: same mailbox, so NOT a reset.
    let prior = MailboxState {
        uidvalidity: first.uidvalidity,
        uidnext: first.uidnext,
        highest_modseq: first.highest_modseq,
        known: UidSet::from_uids(&uids),
    };
    s.client_mut()
        .execute(lm_imap::Command::new("CLOSE"))
        .expect("close")
        .into_ok()
        .expect("close ok");
    let second = s.select("INBOX", Some(&prior)).expect("reselect");
    c.check(
        "a resync of the same mailbox is NOT a reset",
        !second.reset && second.uidvalidity == first.uidvalidity,
        format!(
            "uidvalidity {} -> {}, reset={}",
            first.uidvalidity, second.uidvalidity, second.reset
        ),
    );

    // 10 — expunge one, resync with QRESYNC, expect VANISHED (EARLIER).
    let victim = *uids.last().expect("a uid to expunge");
    s.client_mut()
        .execute(lm_imap::Command::new(format!(
            "UID STORE {victim} +FLAGS (\\Deleted)"
        )))
        .expect("store")
        .into_ok()
        .expect("store ok");
    s.client_mut()
        .execute(lm_imap::Command::new(format!("UID EXPUNGE {victim}")))
        .expect("expunge")
        .into_ok()
        .expect("expunge ok");
    s.client_mut()
        .execute(lm_imap::Command::new("CLOSE"))
        .expect("close")
        .into_ok()
        .expect("close ok");
    let third = s.select("INBOX", Some(&prior)).expect("qresync reselect");
    c.check(
        "QRESYNC reports the expunged UID as vanished",
        third.vanished.contains(victim),
        format!("vanished={} victim={victim}", third.vanished.to_imap()),
    );
    c.check(
        "the vanished set does not claim UIDs that still exist",
        uids.iter()
            .filter(|&&u| u != victim)
            .all(|&u| !third.vanished.contains(u)),
        format!("vanished={}", third.vanished.to_imap()),
    );

    // 11 — CONDSTORE flag deltas.
    if has_condstore {
        let base = third.highest_modseq.unwrap_or(1);
        let target = uids[0];
        s.client_mut()
            .execute(lm_imap::Command::new(format!(
                "UID STORE {target} +FLAGS (\\Flagged)"
            )))
            .expect("flag")
            .into_ok()
            .expect("flag ok");
        let deltas = s.flag_changes_since(base).expect("changedsince");
        c.check(
            "CHANGEDSINCE returns the flagged message and not the others",
            deltas.iter().any(|d| d.uid == Some(target))
                && deltas.iter().all(|d| d.uid != Some(victim)),
            format!(
                "{} deltas since modseq {base}: {:?}",
                deltas.len(),
                deltas.iter().map(|d| d.uid).collect::<Vec<_>>()
            ),
        );
    }

    // 12 — ⚠ THE CONTROL. Without this row every check above could pass
    // against a client that ignores UIDVALIDITY entirely: nothing so far ever
    // sees it change. A mailbox recreated server-side must come back as a
    // reset, and this is the only place the flag can be observed flipping.
    let name = "LiveEphemeral";
    fn raw<R: std::io::Read, W: std::io::Write>(s: &mut Session<R, W>, cmd: String) {
        let _ = s.client_mut().execute(lm_imap::Command::new(cmd));
    }
    raw(&mut s, format!("CREATE \"{name}\""));
    let e1 = s.select(name, None).expect("select ephemeral");
    let prior_e = MailboxState {
        uidvalidity: e1.uidvalidity,
        uidnext: e1.uidnext,
        highest_modseq: e1.highest_modseq,
        known: UidSet::default(),
    };
    let same = s.select(name, Some(&prior_e)).expect("reselect ephemeral");
    raw(&mut s, "CLOSE".into());
    raw(&mut s, format!("DELETE \"{name}\""));
    raw(&mut s, format!("CREATE \"{name}\""));
    let e2 = s.select(name, Some(&prior_e)).expect("select recreated");
    c.check(
        "a recreated mailbox reports a NEW uidvalidity and IS a reset",
        e2.reset && e2.uidvalidity != e1.uidvalidity && !same.reset,
        format!(
            "uidvalidity {} -> {} (unchanged reselect reset={})",
            e1.uidvalidity, e2.uidvalidity, same.reset
        ),
    );
    raw(&mut s, "CLOSE".into());
    raw(&mut s, format!("DELETE \"{name}\""));

    s.logout();

    println!();
    println!("{} checks, {} wrong", c.ok + c.wrong, c.wrong);
    std::io::stdout().flush().ok();
    if c.wrong > 0 {
        std::process::exit(1);
    }
}
