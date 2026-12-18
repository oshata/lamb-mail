//! Replay the recorded Dovecot dialogues — 12 §3.1.
//!
//! ⚠ These are RECORDINGS, not fixtures. Nobody chose what is in them beyond
//! the commands sent; the responses are whatever Dovecot 2.4.4 actually said.
//! That is the point: a fixture can only contain the forms its author already
//! knew about, and three of the assertions below are about forms this author
//! did not know about until the capture was read.
//!
//! ⚠ Byte-exact as recorded, NOT reproducible. UIDVALIDITY, session ids and the
//! `(0.001 + 0.000 secs)` timings move every run, so nothing here may assert on
//! them. Assert on shape and on the values the protocol fixes.

use lm_imap::{FetchItem, Limits, Reader, Response, Status, Untagged};
use std::path::{Path, PathBuf};

fn dialogue_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/dialogues/dovecot")
}

/// Rebuild the server's byte stream from a transcript.
///
/// The inverse of the recorder's renderer: strip the 3-byte direction prefix
/// from each physical line, keep only the server's, and drop the padding
/// newline a lower-case prefix marks.
fn server_stream(name: &str) -> Vec<u8> {
    let raw = std::fs::read(dialogue_dir().join(name))
        .unwrap_or_else(|e| panic!("cannot read dialogue {name}: {e}"));
    let mut out = Vec::new();
    for line in raw.split_inclusive(|&b| b == b'\n') {
        if line.starts_with(b"#") {
            continue;
        }
        let tag = line[0];
        if tag != b'S' && tag != b's' {
            continue;
        }
        let payload = &line[3..];
        if tag == b's' {
            out.extend_from_slice(payload.strip_suffix(b"\n").unwrap_or(payload));
        } else {
            out.extend_from_slice(payload);
        }
    }
    out
}

/// Every response in one recorded dialogue, parsed.
fn parse_all(name: &str) -> Vec<Response> {
    let stream = server_stream(name);
    let mut reader = Reader::new(std::io::Cursor::new(stream));
    let mut out = Vec::new();
    loop {
        match reader.read_line() {
            Ok(line) => {
                if line.is_empty() {
                    break;
                }
                out.push(
                    lm_imap::parse_response(&line, Limits::default())
                        .unwrap_or_else(|e| panic!("{name}: {e} in {:?}", line.to_lossy_string())),
                );
            }
            Err(lm_imap::Error::Eof) => break,
            Err(e) => panic!("{name}: reader failed: {e}"),
        }
    }
    out
}

fn all_dialogues() -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dialogue_dir())
        .expect("dialogue directory")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".imap"))
        .collect();
    names.sort();
    names
}

#[test]
fn the_corpus_is_present_and_was_not_silently_emptied() {
    // ⚠ A replay suite over an empty directory passes every other test in this
    // file. `perturb-imap.sh` deletes the corpus for exactly that reason, and
    // this is the check that goes red when it does.
    let names = all_dialogues();
    assert_eq!(
        names.len(),
        11,
        "expected 11 recorded dialogues, found {}: {names:?}",
        names.len()
    );
}

#[test]
fn every_recorded_response_parses() {
    for name in all_dialogues() {
        let responses = parse_all(&name);
        assert!(
            responses.len() > 3,
            "{name}: only {} responses parsed, which means the transcript was \
             not really replayed",
            responses.len()
        );
    }
}

#[test]
fn every_dialogue_ends_with_a_tagged_completion() {
    // If the reader stopped early — on a literal it mis-measured, say — the
    // last thing parsed would be some mid-dialogue untagged response rather
    // than the LOGOUT completion. This is what catches a reader that silently
    // truncates.
    for name in all_dialogues() {
        let responses = parse_all(&name);
        let last = responses.last().unwrap_or_else(|| panic!("{name}: empty"));
        assert!(
            matches!(last, Response::Tagged { .. }),
            "{name}: last response was {last:?}, not a tagged completion"
        );
    }
}

#[test]
fn the_capability_set_differs_across_login() {
    // 04 §2.1: the pre-authentication list is not the list that applies after,
    // which is why the post-STARTTLS list must be re-read rather than trusted
    // from the greeting.
    let responses = parse_all("01-greeting-capability-login.imap");
    let mut sets = Vec::new();
    for r in &responses {
        match r {
            Response::Untagged(Untagged::Capability(c)) => sets.push(c.clone()),
            Response::Untagged(Untagged::Status {
                code: Some(lm_imap::ResponseCode::Capability(c)),
                ..
            })
            | Response::Tagged {
                code: Some(lm_imap::ResponseCode::Capability(c)),
                ..
            } => sets.push(c.clone()),
            _ => {}
        }
    }
    assert!(
        sets.len() >= 3,
        "expected several capability lists, got {}",
        sets.len()
    );
    let pre = &sets[0];
    let post = sets.last().unwrap();
    assert!(
        pre.iter().any(|c| c.eq_ignore_ascii_case("STARTTLS")),
        "pre-login list should advertise STARTTLS: {pre:?}"
    );
    assert!(
        post.iter().any(|c| c.eq_ignore_ascii_case("QRESYNC")),
        "post-login list should advertise QRESYNC: {post:?}"
    );
    assert!(
        !post.iter().any(|c| c.eq_ignore_ascii_case("STARTTLS")),
        "post-login list should NOT still advertise STARTTLS: {post:?}"
    );
}

#[test]
fn special_use_attributes_are_read_from_the_server() {
    // 04 §2.2's first source in the precedence order.
    let responses = parse_all("02-list-special-use.imap");
    let mut found = Vec::new();
    for r in &responses {
        if let Response::Untagged(Untagged::List(item)) = r {
            if let Some(su) = item.special_use() {
                found.push((
                    String::from_utf8_lossy(&item.name).into_owned(),
                    su.to_string(),
                ));
            }
        }
    }
    for want in ["\\Drafts", "\\Junk", "\\Sent", "\\Trash"] {
        assert!(
            found.iter().any(|(_, su)| su.eq_ignore_ascii_case(want)),
            "no mailbox carried {want}: {found:?}"
        );
    }
    // INBOX has no special-use attribute and must not acquire one.
    assert!(
        !found.iter().any(|(name, _)| name == "INBOX"),
        "INBOX should carry no special-use attribute: {found:?}"
    );
}

#[test]
fn select_reports_the_three_values_the_sync_algorithm_stores() {
    // 04 §2.3 step 1.
    use lm_imap::ResponseCode::*;
    let responses = parse_all("03-enable-select-qresync.imap");
    let mut uidvalidity = None;
    let mut uidnext = None;
    let mut modseq = None;
    for r in &responses {
        if let Response::Untagged(Untagged::Status { code: Some(c), .. }) = r {
            match c {
                UidValidity(v) => uidvalidity = Some(*v),
                UidNext(v) => uidnext = Some(*v),
                HighestModSeq(v) => modseq = Some(*v),
                _ => {}
            }
        }
    }
    assert!(uidvalidity.is_some_and(|v| v > 0), "no UIDVALIDITY");
    assert!(uidnext.is_some_and(|v| v > 0), "no UIDNEXT");
    assert!(modseq.is_some_and(|v| v > 0), "no HIGHESTMODSEQ");
}

#[test]
fn the_envelope_pass_yields_uid_flags_size_envelope_and_structure() {
    // 04 §2.4's envelope pass, verbatim.
    let responses = parse_all("04-fetch-envelope-bodystructure.imap");
    let fetches: Vec<_> = responses
        .iter()
        .filter_map(|r| match r {
            Response::Untagged(Untagged::Fetch(f)) => Some(f),
            _ => None,
        })
        .collect();
    assert!(
        fetches.len() >= 5,
        "expected several FETCHes, got {}",
        fetches.len()
    );

    let first = fetches[0];
    assert_eq!(first.uid(), Some(1));
    let mut saw_size = false;
    let mut saw_internaldate = false;
    let mut saw_structure = false;
    let mut saw_envelope = false;
    for item in &first.items {
        match item {
            FetchItem::Rfc822Size(n) => {
                saw_size = true;
                assert!(*n > 0, "RFC822.SIZE should be positive");
            }
            FetchItem::InternalDate(d) => {
                saw_internaldate = true;
                assert!(!d.is_empty());
            }
            FetchItem::BodyStructure { extended, .. } => {
                saw_structure = true;
                assert!(*extended, "the envelope pass asks for BODYSTRUCTURE");
            }
            FetchItem::Envelope(e) => {
                saw_envelope = true;
                assert_eq!(
                    e.subject.as_deref(),
                    Some(&b"Quarterly figures"[..]),
                    "subject bytes should arrive undecoded and unchanged"
                );
                assert_eq!(e.from.len(), 1);
                assert_eq!(e.from[0].mailbox.as_deref(), Some(&b"alex"[..]));
                assert_eq!(e.from[0].host.as_deref(), Some(&b"example.com"[..]));
            }
            _ => {}
        }
    }
    assert!(saw_size && saw_internaldate && saw_structure && saw_envelope);
}

#[test]
fn envelope_headers_are_not_decoded_here() {
    // The boundary with lm-mime: an RFC 2047 encoded-word arrives verbatim.
    // Decoding it on this side would mean two implementations of 04 §4 rule 4
    // and, in time, two different subjects for one message.
    let responses = parse_all("04-fetch-envelope-bodystructure.imap");
    let subjects: Vec<Vec<u8>> = responses
        .iter()
        .filter_map(|r| match r {
            Response::Untagged(Untagged::Fetch(f)) => f.items.iter().find_map(|i| match i {
                FetchItem::Envelope(e) => e.subject.clone(),
                _ => None,
            }),
            _ => None,
        })
        .collect();
    assert!(
        subjects
            .iter()
            .any(|s| s.starts_with(b"=?UTF-8?Q?") && s.ends_with(b"?=")),
        "expected an undecoded encoded-word subject: {:?}",
        subjects
            .iter()
            .map(|s| String::from_utf8_lossy(s))
            .collect::<Vec<_>>()
    );
}

#[test]
fn a_literal_can_be_followed_by_more_of_the_same_response() {
    // ⚠ The form this author would not have written into a mock, found by
    // reading the capture:
    //
    //   * 2 FETCH (UID 2 BODY[1] {29}
    //   Thanks =E2=80=94 looks right. BODY[2] {34}
    //   <p>Thanks &mdash; looks right.</p>)
    //
    // A parser that treats a literal as ending the response returns one section
    // and silently drops the other.
    let responses = parse_all("05-fetch-body-peek.imap");
    let two = responses
        .iter()
        .find_map(|r| match r {
            Response::Untagged(Untagged::Fetch(f)) if f.uid() == Some(2) => Some(f),
            _ => None,
        })
        .expect("no FETCH for uid 2");
    let sections: Vec<&str> = two
        .items
        .iter()
        .filter_map(|i| match i {
            FetchItem::Body { section, .. } => Some(section.spec.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        sections,
        vec!["1", "2"],
        "both sections must survive the literal in the middle"
    );
    let bodies: Vec<&[u8]> = two
        .items
        .iter()
        .filter_map(|i| match i {
            FetchItem::Body { data, .. } => data.as_deref(),
            _ => None,
        })
        .collect();
    // ⚠ 29 bytes, with no trailing CRLF: the literal length is the length of
    // the SECTION, and the CRLF that follows on the wire belongs to the
    // response line, not to the payload. Getting this backwards appends two
    // stray bytes to every fetched part.
    assert_eq!(bodies[0], b"Thanks =E2=80=94 looks right.");
    assert_eq!(bodies[0].len(), 29);
    assert!(bodies[1].starts_with(b"<p>Thanks"));
}

#[test]
fn a_partial_fetch_echoes_the_origin_only() {
    // ⚠ Requested `BODY.PEEK[TEXT]<0.12>`, answered `BODY[TEXT]<0> {12}`.
    // Writing this fixture by hand, echoing `<0.12>` is the natural mistake.
    let responses = parse_all("05-fetch-body-peek.imap");
    let partial = responses
        .iter()
        .filter_map(|r| match r {
            Response::Untagged(Untagged::Fetch(f)) => f.items.iter().find_map(|i| match i {
                FetchItem::Body { section, data } if section.origin.is_some() => {
                    Some((section.clone(), data.clone()))
                }
                _ => None,
            }),
            _ => None,
        })
        .next()
        .expect("no partial fetch in the dialogue");
    assert_eq!(partial.0.spec, "TEXT");
    assert_eq!(partial.0.origin, Some(0));
    assert_eq!(partial.1.as_deref().map(|d| d.len()), Some(12));
}

#[test]
fn both_vanished_forms_appear_and_are_distinguished() {
    // `* VANISHED 5` from UID EXPUNGE, `* VANISHED (EARLIER) 5` from the
    // QRESYNC resync. 04 §2.3 treats them differently and a parser that
    // collapses them makes a catch-up look like a live deletion.
    let responses = parse_all("06-qresync-vanished.imap");
    let vanished: Vec<(bool, String)> = responses
        .iter()
        .filter_map(|r| match r {
            Response::Untagged(Untagged::Vanished { earlier, uids }) => {
                Some((*earlier, uids.clone()))
            }
            _ => None,
        })
        .collect();
    assert!(
        vanished.iter().any(|(e, _)| !*e),
        "expected a live VANISHED: {vanished:?}"
    );
    assert!(
        vanished.iter().any(|(e, _)| *e),
        "expected a VANISHED (EARLIER): {vanished:?}"
    );
    for (_, uids) in &vanished {
        assert!(!uids.is_empty(), "VANISHED with no uid set");
        assert!(!uids.contains("EARLIER"), "EARLIER leaked into the uid set");
    }
}

#[test]
fn fetch_items_are_matched_by_name_not_position() {
    // ⚠ Dovecot sends `UID … FLAGS … MODSEQ` for one message and
    // `UID … MODSEQ … FLAGS` for another in the same session. Anything
    // positional reads the modseq as flags.
    let responses = parse_all("07-condstore-flag-deltas.imap");
    let mut orders = std::collections::BTreeSet::new();
    let mut with_both = 0;
    for r in &responses {
        if let Response::Untagged(Untagged::Fetch(f)) = r {
            let names: Vec<&str> = f
                .items
                .iter()
                .map(|i| match i {
                    FetchItem::Uid(_) => "UID",
                    FetchItem::Flags(_) => "FLAGS",
                    FetchItem::ModSeq(_) => "MODSEQ",
                    _ => "other",
                })
                .collect();
            if names.contains(&"FLAGS") && names.contains(&"MODSEQ") {
                with_both += 1;
                orders.insert(names.join(" "));
            }
        }
    }
    assert!(
        with_both >= 2,
        "expected FETCHes carrying both FLAGS and MODSEQ"
    );
    assert!(
        orders.len() >= 2,
        "the recording was supposed to contain BOTH item orders; it has {orders:?}. \
         If Dovecot has become consistent this test no longer proves what it claims."
    );
}

#[test]
fn uidplus_copyuid_survives_a_move() {
    use lm_imap::ResponseCode;
    let responses = parse_all("08-move-uidplus.imap");
    let copyuids: Vec<_> = responses
        .iter()
        .filter_map(|r| match r {
            Response::Untagged(Untagged::Status {
                code:
                    Some(ResponseCode::CopyUid {
                        uidvalidity,
                        from,
                        to,
                    }),
                ..
            })
            | Response::Tagged {
                code:
                    Some(ResponseCode::CopyUid {
                        uidvalidity,
                        from,
                        to,
                    }),
                ..
            } => Some((*uidvalidity, from.clone(), to.clone())),
            _ => None,
        })
        .collect();
    assert!(!copyuids.is_empty(), "no COPYUID in a MOVE dialogue");
    for (uv, from, to) in &copyuids {
        assert!(*uv > 0);
        assert!(
            !from.is_empty() && !to.is_empty(),
            "COPYUID {uv} {from} {to}"
        );
    }
}

#[test]
fn utf8_mailbox_names_survive_as_bytes() {
    // RFC 6855. The name is raw because whether it is modified-UTF-7 or UTF-8
    // depends on whether UTF8=ACCEPT was enabled — session state this crate
    // does not hold.
    let responses = parse_all("09-utf8-literal-plus.imap");
    let names: Vec<Vec<u8>> = responses
        .iter()
        .filter_map(|r| match r {
            Response::Untagged(Untagged::List(item)) => Some(item.name.clone()),
            _ => None,
        })
        .collect();
    assert!(
        names.iter().any(|n| n == "Grüße/受信箱".as_bytes()),
        "the UTF-8 mailbox name did not survive: {:?}",
        names
            .iter()
            .map(|n| String::from_utf8_lossy(n))
            .collect::<Vec<_>>()
    );
    // The quoted and unquoted forms in the same response must both work:
    // Dovecot quotes only when it must.
    assert!(
        names.iter().any(|n| n == b"INBOX"),
        "unquoted INBOX missing"
    );
}

#[test]
fn a_recreated_mailbox_reports_a_new_uidvalidity() {
    // 04 §2.3 step 2: the signal to drop local UIDs and resync.
    use lm_imap::ResponseCode;
    let responses = parse_all("10-uidvalidity-bump.imap");
    let uidvalidities: Vec<u32> = responses
        .iter()
        .filter_map(|r| match r {
            Response::Untagged(Untagged::Status {
                code: Some(ResponseCode::UidValidity(v)),
                ..
            }) => Some(*v),
            _ => None,
        })
        .collect();
    assert!(
        uidvalidities.len() >= 2,
        "expected the mailbox to be selected twice: {uidvalidities:?}"
    );
    assert!(
        uidvalidities.windows(2).any(|w| w[0] != w[1]),
        "UIDVALIDITY never changed across a DELETE/CREATE: {uidvalidities:?}"
    );
}

#[test]
fn idle_delivers_unsolicited_responses_and_then_completes() {
    // 04 §2.5.
    let responses = parse_all("11-idle-exists.imap");
    let mut saw_continuation = false;
    let mut exists_after_continuation = 0;
    let mut fetch_after_continuation = 0;
    let mut completed = false;
    for r in &responses {
        match r {
            Response::Continuation { .. } => saw_continuation = true,
            Response::Untagged(Untagged::Exists(_)) if saw_continuation => {
                exists_after_continuation += 1
            }
            Response::Untagged(Untagged::Fetch(_)) if saw_continuation => {
                fetch_after_continuation += 1
            }
            Response::Tagged {
                status: Status::Ok, ..
            } if saw_continuation => completed = true,
            _ => {}
        }
    }
    assert!(saw_continuation, "IDLE never produced a continuation");
    assert!(
        exists_after_continuation >= 1,
        "no unsolicited EXISTS arrived during IDLE"
    );
    assert!(
        fetch_after_continuation >= 1,
        "no unsolicited FETCH (a flag change) arrived during IDLE"
    );
    assert!(completed, "IDLE never completed after DONE");
}
