//! `BODYSTRUCTURE`, interpreted — and the fetch planner it exists for
//! ([04 §2.4](../../../docs/04-mail-engine.md#24-fetch-planning)).
//!
//! Slice 1 kept `BODYSTRUCTURE` as an [`SExp`] and said why: every field of it
//! exists to answer *which parts do I fetch?*, and typing it before the planner
//! existed would have meant guessing the shape the planner wanted. The planner
//! exists now, so this is that interpretation — written against the shape the
//! planner actually needs rather than against the RFC's field list.
//!
//! # The section path is the whole point
//!
//! A `BODY.PEEK[…]` request names a part by an RFC 3501 section path — `1`,
//! `2.1`, `TEXT` — and those paths are **positional in the tree**, not stored
//! anywhere in the response. Getting them wrong does not fail: it fetches a
//! different part of the same message, and the user sees the wrong body with no
//! error anywhere.
//!
//! ⚠ The numbering has a rule that is easy to miss and impossible to notice
//! afterwards: **a message whose top level is not `multipart` has ONE part, and
//! its section is `1`** — while a `multipart` top level is not itself a
//! fetchable part at all, only its children are. So the root of this tree is
//! sometimes a part and sometimes only a container, and `path` is empty for the
//! second case.

use crate::response::SExp;

/// One node of an interpreted `BODYSTRUCTURE`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BodyPart {
    /// RFC 3501 section path: `"1"`, `"2.1"`. Empty for a `multipart`
    /// container, which is not fetchable.
    pub path: String,
    /// Lower-cased, e.g. `"text"`. Empty when the server sent something
    /// unparseable rather than a type.
    pub media_type: String,
    /// Lower-cased, e.g. `"plain"`.
    pub subtype: String,
    pub params: Vec<(String, String)>,
    pub encoding: Option<String>,
    /// Octets as the server counts them — the ENCODED size, not the decoded
    /// one. ⚠ A base64 part is ~4/3 of what it becomes.
    pub size: Option<u64>,
    pub disposition: Option<String>,
    pub filename: Option<String>,
    pub children: Vec<BodyPart>,
}

impl BodyPart {
    pub fn is_multipart(&self) -> bool {
        self.media_type == "multipart"
    }

    /// `"text/plain"`.
    pub fn full_type(&self) -> String {
        format!("{}/{}", self.media_type, self.subtype)
    }

    pub fn param(&self, name: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// Every node, container and leaf, in depth-first order.
    pub fn walk(&self) -> Vec<&BodyPart> {
        let mut out = vec![self];
        for c in &self.children {
            out.extend(c.walk());
        }
        out
    }

    /// Fetchable parts only — containers dropped.
    pub fn leaves(&self) -> Vec<&BodyPart> {
        self.walk()
            .into_iter()
            .filter(|p| !p.is_multipart() && !p.path.is_empty())
            .collect()
    }
}

fn text_of(v: Option<&SExp>) -> Option<String> {
    v.and_then(|x| x.as_bytes())
        .map(|b| String::from_utf8_lossy(b).into_owned())
}

fn params_of(v: Option<&SExp>) -> Vec<(String, String)> {
    let Some(SExp::List(items)) = v else {
        return Vec::new();
    };
    items
        .chunks(2)
        .filter_map(|c| match c {
            [k, val] => Some((text_of(Some(k))?.to_ascii_lowercase(), text_of(Some(val))?)),
            _ => None,
        })
        .collect()
}

/// Interpret a `BODYSTRUCTURE` value.
///
/// Returns `None` only when the value is not a list at all. Everything else
/// degrades: a server that omits fields yields a part with `None` in them.
/// ⚠ Refusing a malformed `BODYSTRUCTURE` would cost the whole message, and a
/// message we cannot plan a fetch for can still be fetched whole.
pub fn parse(v: &SExp) -> Option<BodyPart> {
    let SExp::List(_) = v else { return None };
    Some(node(v, "", true))
}

fn node(v: &SExp, prefix: &str, root: bool) -> BodyPart {
    let SExp::List(f) = v else {
        return BodyPart::default();
    };

    // ⚠ THE DISCRIMINATOR: a multipart body-structure begins with nested
    // lists (its children); a single part begins with the type string. There
    // is no tag distinguishing them — the shape is the tag.
    let multipart = matches!(f.first(), Some(SExp::List(_)));

    if multipart {
        let kids: Vec<&SExp> = f
            .iter()
            .take_while(|x| matches!(x, SExp::List(_)))
            .collect();
        let after = &f[kids.len()..];
        let subtype = text_of(after.first())
            .unwrap_or_default()
            .to_ascii_lowercase();

        // ⚠ The root multipart is a CONTAINER, not a fetchable part, so it
        // takes no path. A nested one keeps the path it was reached by, which
        // is what makes its children `2.1`, `2.2` rather than `1`, `2`.
        let path = if root {
            String::new()
        } else {
            prefix.to_string()
        };
        let child_prefix = if root {
            String::new()
        } else {
            format!("{prefix}.")
        };

        let children = kids
            .iter()
            .enumerate()
            .map(|(i, k)| node(k, &format!("{child_prefix}{}", i + 1), false))
            .collect();

        return BodyPart {
            path,
            media_type: "multipart".into(),
            subtype,
            params: params_of(after.get(1)),
            disposition: disposition_of(after.get(2)),
            children,
            ..Default::default()
        };
    }

    // Single part:
    //   type subtype params id description encoding size [lines] …
    let media_type = text_of(f.first()).unwrap_or_default().to_ascii_lowercase();
    let subtype = text_of(f.get(1)).unwrap_or_default().to_ascii_lowercase();
    let params = params_of(f.get(2));
    let encoding = text_of(f.get(5)).map(|e| e.to_ascii_lowercase());
    let size = f.get(6).and_then(|x| x.as_number());

    // The extension fields sit at different offsets for text, message/rfc822
    // and everything else, because `lines` and the nested envelope occupy
    // slots. Only `disposition` is wanted here, so it is FOUND rather than
    // indexed: scanned for as the first list whose head is a disposition word.
    let (disposition, filename) = find_disposition(&f[7.min(f.len())..]);

    let mut part = BodyPart {
        path: if prefix.is_empty() {
            // ⚠ A non-multipart top level is ONE part and its section is `1`.
            "1".to_string()
        } else {
            prefix.to_string()
        },
        media_type,
        subtype,
        params,
        encoding,
        size,
        disposition,
        filename,
        children: Vec::new(),
    };
    if part.filename.is_none() {
        part.filename = part.param("name").map(str::to_string);
    }
    part
}

fn disposition_of(v: Option<&SExp>) -> Option<String> {
    let SExp::List(d) = v? else { return None };
    text_of(d.first()).map(|s| s.to_ascii_lowercase())
}

/// Scan the extension fields for the disposition list.
///
/// ⚠ Positional indexing does not work here. RFC 3501 puts `lines` after
/// `size` for `text/*` and an envelope plus `lines` for `message/rfc822`, so
/// the disposition sits at a different offset per media type — and a server
/// may omit trailing extension fields entirely.
fn find_disposition(tail: &[SExp]) -> (Option<String>, Option<String>) {
    for item in tail {
        let SExp::List(d) = item else { continue };
        let Some(kind) = text_of(d.first()) else {
            continue;
        };
        let kind = kind.to_ascii_lowercase();
        if kind == "attachment" || kind == "inline" {
            let filename = params_of(d.get(1))
                .into_iter()
                .find(|(k, _)| k == "filename")
                .map(|(_, v)| v);
            return (Some(kind), filename);
        }
    }
    (None, None)
}

// ---------------------------------------------------------------------------
// The planner
// ---------------------------------------------------------------------------

/// 04 §2.4's thresholds.
#[derive(Debug, Clone, Copy)]
pub struct FetchLimits {
    /// Largest whole message fetched in one `BODY.PEEK[]`.
    pub whole_message_max: u64,
    /// Largest text part fetched inline.
    pub inline_part_max: u64,
}

impl Default for FetchLimits {
    fn default() -> Self {
        FetchLimits {
            whole_message_max: 256 * 1024,
            inline_part_max: 256 * 1024,
        }
    }
}

/// Why a part was left out, so that a partial message can say what it is
/// missing rather than merely being short.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skipped {
    pub path: String,
    pub media_type: String,
    pub size: Option<u64>,
    pub reason: SkipReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    /// Not text — 04 §2.4 defers `application/*` to the attachment pass.
    NotInlineType,
    /// Text, but over `inline_part_max`.
    TooLarge,
}

/// What to ask the server for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchPlan {
    /// When true, fetch `BODY.PEEK[]` and nothing else.
    ///
    /// ⚠ THE COMMON CASE, AND IT IS NOT AN OPTIMISATION — see the note on
    /// [`plan`]. The store's ingest path needs the whole RFC822 message.
    pub whole_message: bool,
    /// Section specs for `BODY.PEEK[<spec>]`, when `whole_message` is false.
    pub sections: Vec<String>,
    pub skipped: Vec<Skipped>,
}

impl FetchPlan {
    /// The FETCH item list this plan asks for, PEEKed throughout.
    ///
    /// ⚠ `BODY.PEEK`, never `BODY`. 04 §2.4: read state is set by explicit user
    /// action or by a rule, never as a side effect of syncing. A single `BODY[`
    /// here silently marks mail read as it arrives.
    pub fn items(&self) -> String {
        if self.whole_message {
            return "BODY.PEEK[]".to_string();
        }
        let mut parts = vec!["BODY.PEEK[HEADER]".to_string()];
        parts.extend(self.sections.iter().map(|s| format!("BODY.PEEK[{s}]")));
        parts.join(" ")
    }
}

/// Decide what to fetch for one message.
///
/// ⚠⚠ **04 §2.4's selective fetch and `lm_ingest::from_mime` are in tension,
/// and this is where it is resolved.** The spec says to fetch chosen parts and
/// skip `application/*`; `from_mime` takes the **whole RFC822 message** as
/// `raw`, because a MIME parse is of a document, not of a part list. Fetching
/// only some parts leaves nothing coherent to hand it.
///
/// So: under `whole_message_max` — which is the overwhelming majority of mail —
/// the whole message is fetched in one round trip and the tension does not
/// arise. Over it, the header plus the selected text parts are fetched and the
/// message is **explicitly partial**, with [`FetchPlan::skipped`] naming what
/// was left behind so `body_state` can say `partial` for a reason rather than
/// by accident.
///
/// This is a real limit of the current pipeline, recorded rather than hidden:
/// a 300 KB message with a 1 KB text part costs the whole 300 KB today.
pub fn plan(
    structure: Option<&BodyPart>,
    rfc822_size: Option<u64>,
    limits: FetchLimits,
) -> FetchPlan {
    let small_enough = rfc822_size.is_some_and(|s| s <= limits.whole_message_max);

    // ⚠ No structure means no plan can be made — and the right answer then is
    // the whole message, not nothing. A server that sends an unparseable
    // BODYSTRUCTURE must not cost the user the mail.
    let Some(root) = structure else {
        return FetchPlan {
            whole_message: true,
            sections: Vec::new(),
            skipped: Vec::new(),
        };
    };

    if small_enough {
        return FetchPlan {
            whole_message: true,
            sections: Vec::new(),
            skipped: Vec::new(),
        };
    }

    let mut sections = Vec::new();
    let mut skipped = Vec::new();
    for leaf in root.leaves() {
        let inline_type = leaf.media_type == "text";
        let too_big = leaf.size.is_some_and(|s| s > limits.inline_part_max);
        if !inline_type {
            skipped.push(Skipped {
                path: leaf.path.clone(),
                media_type: leaf.full_type(),
                size: leaf.size,
                reason: SkipReason::NotInlineType,
            });
        } else if too_big {
            skipped.push(Skipped {
                path: leaf.path.clone(),
                media_type: leaf.full_type(),
                size: leaf.size,
                reason: SkipReason::TooLarge,
            });
        } else {
            sections.push(leaf.path.clone());
        }
    }

    FetchPlan {
        whole_message: false,
        sections,
        skipped,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reader::{Limits, Reader};
    use crate::response::{FetchItem, Response, Untagged};
    use std::io::Cursor;

    /// Pull the BODYSTRUCTURE out of a canned FETCH response.
    fn bs(line: &str) -> BodyPart {
        let mut r = Reader::new(Cursor::new(line.as_bytes().to_vec()));
        let l = r.read_line().expect("reads");
        let Response::Untagged(Untagged::Fetch(f)) =
            crate::parse_response(&l, Limits::default()).expect("parses")
        else {
            panic!("expected FETCH")
        };
        let v = f
            .items
            .iter()
            .find_map(|i| match i {
                FetchItem::BodyStructure { value, .. } => Some(value),
                _ => None,
            })
            .expect("no BODYSTRUCTURE");
        parse(v).expect("interprets")
    }

    #[test]
    fn a_single_part_message_is_section_one() {
        // ⚠ Not the empty path. A non-multipart top level IS a fetchable part
        // and its section is `1`; asking for `BODY[]` instead would work but
        // asking for `BODY[0]` or the empty spec would not.
        let p = bs(
            "* 1 FETCH (BODYSTRUCTURE (\"TEXT\" \"PLAIN\" (\"CHARSET\" \"us-ascii\") \
             NIL NIL \"7BIT\" 2279 48))\r\n",
        );
        assert_eq!(p.path, "1");
        assert_eq!(p.full_type(), "text/plain");
        assert_eq!(p.param("charset"), Some("us-ascii"));
        assert_eq!(p.encoding.as_deref(), Some("7bit"));
        assert_eq!(p.size, Some(2279));
        assert!(!p.is_multipart());
        assert_eq!(p.leaves().len(), 1);
    }

    #[test]
    fn a_multipart_root_is_a_container_not_a_part() {
        let p = bs(
            "* 1 FETCH (BODYSTRUCTURE ((\"TEXT\" \"PLAIN\" NIL NIL NIL \"7BIT\" 10 1)\
             (\"TEXT\" \"HTML\" NIL NIL NIL \"7BIT\" 20 1) \"ALTERNATIVE\"))\r\n",
        );
        assert!(p.is_multipart());
        assert_eq!(p.subtype, "alternative");
        // ⚠ Empty, because `BODY[]` on a multipart root is the whole message,
        // not "the multipart part" — there is no such thing to fetch.
        assert_eq!(p.path, "");
        let leaves = p.leaves();
        assert_eq!(leaves.len(), 2);
        assert_eq!(leaves[0].path, "1");
        assert_eq!(leaves[1].path, "2");
    }

    #[test]
    fn nested_multiparts_number_from_their_parent() {
        // ⚠ The rule that is easy to get wrong: a nested multipart's children
        // are `2.1`, `2.2`, not `1`, `2`. Getting it wrong fetches a real part
        // of the same message, so nothing errors and the user sees the wrong
        // body.
        let p = bs(
            "* 1 FETCH (BODYSTRUCTURE ((\"TEXT\" \"PLAIN\" NIL NIL NIL \"7BIT\" 10 1)\
             ((\"TEXT\" \"PLAIN\" NIL NIL NIL \"7BIT\" 11 1)\
             (\"TEXT\" \"HTML\" NIL NIL NIL \"7BIT\" 12 1) \"ALTERNATIVE\") \"MIXED\"))\r\n",
        );
        let paths: Vec<&str> = p.leaves().iter().map(|l| l.path.as_str()).collect();
        assert_eq!(paths, vec!["1", "2.1", "2.2"]);
    }

    #[test]
    fn a_disposition_is_found_rather_than_indexed() {
        // ⚠ RFC 3501 puts `lines` after `size` for text/* and an envelope plus
        // `lines` for message/rfc822, so the disposition sits at a different
        // offset per media type. A positional read finds it for one and misses
        // it for the other.
        let p = bs(
            "* 1 FETCH (BODYSTRUCTURE ((\"TEXT\" \"PLAIN\" NIL NIL NIL \"7BIT\" 10 1)\
             (\"APPLICATION\" \"PDF\" (\"NAME\" \"invoice.pdf\") NIL NIL \"BASE64\" 400 \
             NIL (\"ATTACHMENT\" (\"FILENAME\" \"invoice.pdf\")) NIL NIL) \"MIXED\"))\r\n",
        );
        let leaves = p.leaves();
        assert_eq!(leaves[1].full_type(), "application/pdf");
        assert_eq!(leaves[1].disposition.as_deref(), Some("attachment"));
        assert_eq!(leaves[1].filename.as_deref(), Some("invoice.pdf"));
    }

    #[test]
    fn a_filename_falls_back_to_the_name_parameter() {
        // Old mailers put it in Content-Type; the disposition may be absent.
        let p = bs(
            "* 1 FETCH (BODYSTRUCTURE (\"APPLICATION\" \"PDF\" (\"NAME\" \"x.pdf\") \
             NIL NIL \"BASE64\" 400))\r\n",
        );
        assert_eq!(p.filename.as_deref(), Some("x.pdf"));
        assert_eq!(p.disposition, None);
    }

    #[test]
    fn an_unparseable_structure_is_none_rather_than_a_panic() {
        assert!(parse(&SExp::Nil).is_none());
        assert!(parse(&SExp::Atom("NIL".into())).is_none());
        // A list of nonsense still yields a part, with empty fields.
        let p = parse(&SExp::List(vec![SExp::Nil, SExp::Nil])).expect("degrades");
        assert_eq!(p.media_type, "");
    }

    // -- the planner -----------------------------------------------------

    #[test]
    fn a_small_message_is_fetched_whole() {
        // ⚠ The common case, and it is what makes the pipeline work at all:
        // `lm_ingest::from_mime` parses a whole RFC822 document.
        let p = bs("* 1 FETCH (BODYSTRUCTURE (\"TEXT\" \"PLAIN\" NIL NIL NIL \"7BIT\" 10 1))\r\n");
        let plan = plan(Some(&p), Some(4096), FetchLimits::default());
        assert!(plan.whole_message);
        assert_eq!(plan.items(), "BODY.PEEK[]");
        assert!(plan.skipped.is_empty());
    }

    #[test]
    fn a_large_message_fetches_text_and_names_what_it_skipped() {
        let p = bs(
            "* 1 FETCH (BODYSTRUCTURE ((\"TEXT\" \"PLAIN\" NIL NIL NIL \"7BIT\" 900 5)\
             (\"APPLICATION\" \"PDF\" NIL NIL NIL \"BASE64\" 9000000) \"MIXED\"))\r\n",
        );
        let plan = plan(Some(&p), Some(9_000_000), FetchLimits::default());
        assert!(!plan.whole_message);
        assert_eq!(plan.sections, vec!["1"]);
        assert_eq!(plan.skipped.len(), 1);
        assert_eq!(plan.skipped[0].path, "2");
        assert_eq!(plan.skipped[0].reason, SkipReason::NotInlineType);
        // ⚠ The header is always fetched: without it there is nothing to
        // parse, thread or display.
        assert_eq!(plan.items(), "BODY.PEEK[HEADER] BODY.PEEK[1]");
    }

    #[test]
    fn an_oversized_text_part_is_skipped_with_a_different_reason() {
        // The two reasons are distinguished so a partial message can say
        // whether the missing piece was an attachment or a body too big to
        // inline — those need different remedies.
        let p = bs(
            "* 1 FETCH (BODYSTRUCTURE ((\"TEXT\" \"PLAIN\" NIL NIL NIL \"7BIT\" 900 5)\
             (\"TEXT\" \"HTML\" NIL NIL NIL \"7BIT\" 9000000 5) \"ALTERNATIVE\"))\r\n",
        );
        let plan = plan(Some(&p), Some(9_000_000), FetchLimits::default());
        assert_eq!(plan.sections, vec!["1"]);
        assert_eq!(plan.skipped[0].reason, SkipReason::TooLarge);
    }

    #[test]
    fn no_structure_means_fetch_the_whole_thing() {
        // ⚠ A server that sends an unparseable BODYSTRUCTURE must not cost the
        // user the message.
        let plan = plan(None, Some(9_000_000), FetchLimits::default());
        assert!(plan.whole_message);
    }

    #[test]
    fn an_unknown_size_is_not_treated_as_small() {
        // `rfc822_size` absent means we cannot say it is under the threshold.
        // ⚠ Erring the other way would fetch an unbounded message whole.
        let p = bs(
            "* 1 FETCH (BODYSTRUCTURE ((\"TEXT\" \"PLAIN\" NIL NIL NIL \"7BIT\" 900 5)\
             (\"APPLICATION\" \"PDF\" NIL NIL NIL \"BASE64\" 90) \"MIXED\"))\r\n",
        );
        let plan = plan(Some(&p), None, FetchLimits::default());
        assert!(!plan.whole_message);
    }

    #[test]
    fn every_fetch_the_planner_asks_for_is_peeked() {
        // ⚠ 04 §2.4: read state is set by explicit user action or by a rule,
        // never as a side effect of syncing. One `BODY[` here marks mail read
        // as it arrives, and nothing reports it.
        let p = bs(
            "* 1 FETCH (BODYSTRUCTURE ((\"TEXT\" \"PLAIN\" NIL NIL NIL \"7BIT\" 900 5)\
             (\"TEXT\" \"HTML\" NIL NIL NIL \"7BIT\" 900 5) \"ALTERNATIVE\"))\r\n",
        );
        for size in [Some(10u64), Some(9_000_000), None] {
            let items = plan(Some(&p), size, FetchLimits::default()).items();
            assert!(
                !items.contains("BODY[") || items.contains("BODY.PEEK["),
                "unpeeked fetch: {items}"
            );
            for token in items.split_whitespace() {
                assert!(token.starts_with("BODY.PEEK["), "unpeeked: {token}");
            }
        }
    }

    #[test]
    fn the_recorded_dovecot_structures_interpret() {
        // Against the real capture rather than hand-written S-expressions:
        // Dovecot's actual BODYSTRUCTURE for a multipart/alternative and a
        // multipart/mixed with a PDF.
        let raw = std::fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/dialogues/dovecot/04-fetch-envelope-bodystructure.imap"),
        )
        .expect("corpus");
        let mut server = Vec::new();
        for line in raw.split_inclusive(|&b| b == b'\n') {
            if line.starts_with(b"#") {
                continue;
            }
            if line[0] == b'S' {
                server.extend_from_slice(&line[3..]);
            } else if line[0] == b's' {
                let p = &line[3..];
                server.extend_from_slice(p.strip_suffix(b"\n").unwrap_or(p));
            }
        }
        let mut r = Reader::new(Cursor::new(server));
        let mut found = Vec::new();
        while let Ok(line) = r.read_line() {
            if line.is_empty() {
                break;
            }
            let Ok(Response::Untagged(Untagged::Fetch(f))) =
                crate::parse_response(&line, Limits::default())
            else {
                continue;
            };
            for item in &f.items {
                if let FetchItem::BodyStructure { value, .. } = item {
                    if let Some(p) = parse(value) {
                        found.push(p);
                    }
                }
            }
        }
        assert!(
            found.len() >= 5,
            "expected several structures, got {}",
            found.len()
        );

        let alternative = found
            .iter()
            .find(|p| p.subtype == "alternative")
            .expect("no multipart/alternative in the recording");
        assert_eq!(
            alternative
                .leaves()
                .iter()
                .map(|l| l.full_type())
                .collect::<Vec<_>>(),
            vec!["text/plain", "text/html"]
        );

        let mixed = found
            .iter()
            .find(|p| p.subtype == "mixed")
            .expect("no multipart/mixed in the recording");
        let pdf = mixed
            .leaves()
            .into_iter()
            .find(|l| l.full_type() == "application/pdf")
            .expect("no pdf leaf");
        assert_eq!(pdf.path, "2");
        assert_eq!(pdf.filename.as_deref(), Some("invoice.pdf"));
        assert_eq!(pdf.disposition.as_deref(), Some("attachment"));
    }
}
