//! Replay a recorded session against the client — 12 §3.1's other half.
//!
//! Slice 1 replayed the SERVER side of the Dovecot corpus into the parser. That
//! left the spec's actual wording half-discharged: *"replayed against the
//! client with byte-exact expectations"* means the client's commands are
//! expected too, and nothing asserted them because nothing generated them.
//!
//! # ⚠ What each half of this is worth
//!
//! - **Server bytes: real.** Dovecot 2.4.4 said them.
//! - **Client bytes: a golden file.** This client said them, at a moment when a
//!   live server accepted the whole conversation
//!   (`packaging/imap-live.sh`, 20 checks 0 wrong).
//!
//! Asserting the client side here is a **regression test**, not a validation —
//! calling it verification would be circular. What validates the commands is
//! the live run. This is what stops them changing unnoticed *between* live
//! runs, which matters because the live run needs a container and this does
//! not.

use lm_imap::{Divergence, FetchLimits, ReplayServer, Session, Transcript};
use std::path::{Path, PathBuf};

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/dialogues/live/sync-session.imap")
}

fn transcript() -> Transcript {
    Transcript::parse(&std::fs::read(fixture()).expect("recorded live session"))
}

/// Run one sync pass against the recording.
fn replay() -> (ReplayServer, lm_imap::SyncPass) {
    let t = transcript();
    let server = ReplayServer::new(&t);
    let (r, w) = server.split();
    let mut s = Session::connect(r, w).expect("greeting");
    s.login("test", "testpass").expect("login");
    s.enable(&["QRESYNC"]).expect("enable");
    let pass = s
        .sync_mailbox(
            "INBOX",
            None,
            FetchLimits::default(),
            lm_imap::DeletionCheck::Volunteered,
        )
        .expect("sync pass");
    s.logout();
    (server, pass)
}

#[test]
fn the_fixture_is_present_and_is_a_real_conversation() {
    // ⚠ A replay over an empty transcript diverges immediately rather than
    // passing vacuously — but it would fail with a confusing message. This is
    // the check that names the cause.
    let t = transcript();
    assert!(
        t.runs.len() >= 10,
        "expected a substantial recording, got {} runs",
        t.runs.len()
    );
    assert!(
        t.runs.iter().any(|r| r.direction == b'C'),
        "the recording has no client side, so there is nothing to assert"
    );
    assert!(
        t.server_bytes().len() > 1000,
        "the recording has almost no server bytes"
    );
}

#[test]
fn the_client_sends_exactly_what_it_sent_against_a_live_server() {
    // ⚠ THE REGRESSION TEST. If this fails, the sync engine's conversation has
    // changed. That is not automatically wrong — but it has to be re-validated
    // against a live server (`bash packaging/imap-live.sh`) and the fixture
    // re-recorded with RECORD_TO, deliberately, rather than the assertion
    // being relaxed.
    let (server, _) = replay();
    match server.divergence() {
        None => {}
        Some(Divergence::Command { at, expected, got }) => panic!(
            "the sync engine's commands changed.\n  at byte {at}\n  \
             recorded: {expected:?}\n  now sends: {got:?}\n\n\
             Re-validate with `bash packaging/imap-live.sh`, then re-record with \
             RECORD_TO=… if the change is intended."
        ),
        Some(other) => panic!("{other}"),
    }
    assert!(
        server.client_bytes_matched() > 100,
        "only {} client bytes matched — the replay barely ran",
        server.client_bytes_matched()
    );
}

#[test]
fn the_replay_reproduces_the_sync_pass_the_live_run_saw() {
    let (_, pass) = replay();

    // 04 §2.3 step 1: the three values the algorithm records.
    assert!(pass.select.uidvalidity > 0, "no UIDVALIDITY");
    assert!(pass.select.uidnext > 0, "no UIDNEXT");
    assert!(pass.select.highest_modseq.is_some(), "no HIGHESTMODSEQ");
    assert!(pass.select.read_write, "SELECT should be read-write");

    // Step 2: a first sync has no prior state, so everything local is invalid.
    assert!(pass.select.reset, "a first sync must be a reset");

    // §2.4: an envelope and a body for every message.
    assert_eq!(pass.summaries.len(), 4, "four seeded messages");
    assert_eq!(pass.bodies.len(), pass.summaries.len());
    assert!(
        pass.bodies.iter().all(|b| b.whole.is_some()),
        "all four are small, so all four fetch whole"
    );
    assert!(
        pass.summaries.iter().all(|m| m.uid.is_some()),
        "a summary with no UID cannot be stored"
    );
}

#[test]
fn the_recorded_structures_and_dates_survive_the_replay() {
    let (_, pass) = replay();

    // BODYSTRUCTURE, interpreted from what the server really sent.
    let mixed = pass
        .summaries
        .iter()
        .find_map(|m| m.structure.as_ref().filter(|b| b.subtype == "mixed"))
        .expect("no multipart/mixed in the recording");
    let leaves: Vec<String> = mixed
        .leaves()
        .iter()
        .map(|l| format!("{}:{}", l.path, l.full_type()))
        .collect();
    assert_eq!(leaves, vec!["1:text/plain", "2:application/pdf"]);

    // ⚠⚠ THE `multipart/related` THE CORPUS LACKED UNTIL 2026-08-19. Its
    // absence is what let a real defect through: `lmmail-cid:` had never been
    // exercised in a webview, because no recorded message carried an inline
    // image. This pins the shape so it cannot quietly disappear again — a
    // `related` part with an `image/png` leaf carrying a Content-ID.
    let related = pass
        .summaries
        .iter()
        .find_map(|m| m.structure.as_ref().filter(|b| b.subtype == "related"))
        .expect("no multipart/related in the recording — the cid: fixture is gone");
    let leaves: Vec<String> = related
        .leaves()
        .iter()
        .map(|l| format!("{}:{}", l.path, l.full_type()))
        .collect();
    assert_eq!(leaves, vec!["1:text/html", "2:image/png"]);
    // ⚠ The Content-ID is NOT asserted here, and that is a finding rather
    // than an omission: `BodyPart` has no `content_id` because this crate's
    // BODYSTRUCTURE parser does not read RFC 3501's `body-fld-id`. It does not
    // need to today — the Content-ID reaches the store from `lm-mime` parsing
    // the real headers, which is where `end_to_end.rs` asserts it. It WILL be
    // needed the day 04 §2.4's planner wants to fetch one inline part by cid.

    // ⚠ INTERNALDATE is the SERVER's clock, and that is why it is carried
    // rather than the Date: header — `lm_ingest::Delivery` requires it,
    // because taking the header for both would let a sender choose where their
    // mail sorts.
    assert!(
        pass.summaries.iter().all(|m| m.internal_date.is_some()),
        "every message needs the server's receive time"
    );

    // The encoded-word subject is NOT decoded here — that is lm-mime's.
    assert!(
        pass.summaries.iter().any(|m| m
            .envelope
            .as_ref()
            .and_then(|e| e.subject.as_deref())
            .is_some_and(|s| s.starts_with(b"=?UTF-8?Q?"))),
        "expected an undecoded encoded-word subject"
    );
}

#[test]
fn a_client_that_stops_early_does_not_replay_successfully() {
    // ⚠ THE CONTROL. Without it, a client that logs in and gives up replays
    // "with no divergence" against a fixture holding a whole sync — which is
    // exactly the vacuous pass this mechanism exists to prevent. The check is
    // that unconsumed server bytes are themselves a divergence.
    let t = transcript();
    let server = ReplayServer::new(&t);
    let (r, w) = server.split();
    let mut s = Session::connect(r, w).expect("greeting");
    s.login("test", "testpass").expect("login");
    // ...and stop.
    match server.divergence() {
        Some(Divergence::Unconsumed { remaining }) => {
            assert!(remaining > 0, "should have unread server bytes");
        }
        other => panic!("stopping early should be a divergence, got {other:?}"),
    }
}

#[test]
fn a_changed_command_is_caught() {
    // ⚠ The other direction of the control: prove the command comparison
    // actually compares. A client that sends a different mailbox name must
    // diverge, or the byte-exact claim is decoration.
    let t = transcript();
    let server = ReplayServer::new(&t);
    let (r, w) = server.split();
    let mut s = Session::connect(r, w).expect("greeting");
    s.login("test", "testpass").expect("login");
    s.enable(&["QRESYNC"]).expect("enable");
    let _ = s.sync_mailbox(
        "Archive",
        None,
        FetchLimits::default(),
        lm_imap::DeletionCheck::Volunteered,
    );
    match server.divergence() {
        Some(Divergence::Command { expected, got, .. }) => {
            // ⚠ AT the changed command, not merely somewhere afterwards.
            // Without the byte comparison a divergence is still eventually
            // raised — the run alignment breaks a few commands later and the
            // direction check catches it — so "a divergence happened" does not
            // show that the bytes were compared. Where it happens does.
            assert!(
                got.contains("Archive"),
                "the divergence should be AT the changed command, not later: {got:?}"
            );
            assert!(expected.contains("INBOX"), "recorded: {expected:?}");
        }
        other => panic!("a different mailbox must diverge, got {other:?}"),
    }
}
