//! 03 §9 point 2's grouped suggestion list — People, Subjects, Mailboxes,
//! Attachments, Dates.
//!
//! # ⚠⚠ Every suggestion must convert to a token the compiler can actually run
//!
//! §9 point 3: selecting a suggestion turns it into a token pill. A pill is a
//! `field:value` term, so a suggestion that has no field to convert into is a
//! suggestion that cannot be selected — and one that converts to a field whose
//! column is not indexed is worse, because it produces a pill that looks
//! correct and matches nothing.
//!
//! That constraint is what shapes the five groups below, and it is why the
//! **Attachments** group offers only `has:attachment`.
//!
//! ⚠⚠ **HALF OF THAT REASON EXPIRED ON 2026-08-26 AND THE OTHER HALF DID NOT.**
//! This paragraph used to read *"04 §6.2's grammar has no `filename:` field and
//! attachment-text extraction is not built"*. Extraction IS built now — 04
//! §172, `lm-extract` plus the queue in `attach_text` — and filenames are
//! indexed into `attachment_text`, so typing a filename as FREE TEXT finds the
//! mail carrying it.
//!
//! ❗ **What still blocks a filename SUGGESTION is the other half: there is no
//! `filename:` field.** §9 point 3 turns every suggestion into a `field:value`
//! pill, and `SearchSuggestion` has no shape for "insert this as free text" —
//! so offering a filename here would need a grammar field to convert into, and
//! that field would have to compile against `message_parts.filename` rather
//! than the FTS index, which is a different kind of term from every other one
//! the compiler emits. Named rather than half-built, exactly as before; the
//! blocker has moved, not gone.
//!
//! # ⚠ People come from three columns, and the field says which
//!
//! Migration 0006 split `to_addrs` from `cc_addrs`, which is what makes this
//! group honest: before it, a suggestion offered as `cc:` would have matched
//! messages where the person was only in To. A person found as the sender
//! suggests `from:`, in To suggests `to:`, in Cc suggests `cc:`.

use rusqlite::{Connection, Result as SqlResult};

/// One selectable suggestion.
///
/// ⚠⚠ **`SearchSuggestion`, not `Suggestion`, AND THE NAME IS THE POINT.**
/// `setup_ipc::Suggestion` already exists — 03 §14's account autoconfiguration
/// — and ts-rs exports every type into ONE directory by filename. A second
/// `Suggestion` overwrites the first: `Suggestion.ts` is rewritten, whichever
/// test runs last wins, and nothing in Rust complains because the two types
/// never meet.
/// ✅ `tsc` caught it, with fifteen errors in `Onboarding.tsx` — but only
/// because that file READS the fields. A collision between two types with
/// compatible shapes would have compiled, and the wrong one would have been
/// live on whichever side lost the race.
#[derive(serde::Serialize, Debug, Clone, PartialEq, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct SearchSuggestion {
    /// The token field this becomes when selected — `from`, `to`, `cc`,
    /// `subject`, `mailbox`, `has`, `date`.
    pub field: String,
    /// The token value. ⚠ What the COMPILER gets, which is not always what the
    /// user reads: a person shows their display name and searches by it,
    /// because 0006 indexes both the display form and the address.
    pub value: String,
    /// What the row reads as.
    pub label: String,
    /// Secondary text — an address, a count. Never the thing searched for.
    pub detail: Option<String>,
}

/// One §9 group, in the order §9 lists them.
#[derive(serde::Serialize, Debug, Clone, PartialEq, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct SearchSuggestionGroup {
    pub kind: String,
    pub items: Vec<SearchSuggestion>,
}

/// ⚠ Per group, not overall. A prefix matching two hundred senders must not
/// push Mailboxes and Dates off the list — §9's grouping is the point, and a
/// global cap would silently turn it into a People list.
const PER_GROUP: usize = 5;

/// ⚠⚠ A prefix shorter than this returns NOTHING rather than everything.
/// Suggesting on an empty field would offer an arbitrary five senders out of
/// the whole store, which reads as a ranking nobody chose.
const MIN_PREFIX: usize = 2;

/// Grouped suggestions for `prefix`.
///
/// ⚠ `now` is injected for the same reason `lm_search::compile` takes it: the
/// Dates group offers `date:today`, and a function reading `SystemTime::now()`
/// inline cannot be tested without waiting for tomorrow.
pub fn suggest(conn: &Connection, prefix: &str, now: i64) -> SqlResult<Vec<SearchSuggestionGroup>> {
    let p = prefix.trim();
    if p.chars().count() < MIN_PREFIX {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    push(&mut out, "People", people(conn, p)?);
    push(&mut out, "Subjects", subjects(conn, p)?);
    push(&mut out, "Mailboxes", mailboxes(conn, p)?);
    push(&mut out, "Attachments", attachments(conn, p)?);
    push(&mut out, "Dates", dates(p, now));
    Ok(out)
}

/// ⚠ An empty group is DROPPED, not rendered empty. §9 groups the list; a
/// heading with nothing under it is a group that looks like it failed.
fn push(out: &mut Vec<SearchSuggestionGroup>, kind: &str, items: Vec<SearchSuggestion>) {
    if !items.is_empty() {
        out.push(SearchSuggestionGroup {
            kind: kind.to_string(),
            items,
        });
    }
}

/// ⚠⚠ `LIKE ? || '%'` with the pattern BOUND, never formatted in. A display
/// name is attacker-controlled text out of a mail header, and `%` or `_` inside
/// it would otherwise turn one person's name into a wildcard over the store.
/// Escaping is via `ESCAPE '\'` so a literal `%` in a name matches itself.
fn like(prefix: &str) -> String {
    let mut s = String::with_capacity(prefix.len() + 4);
    for c in prefix.chars() {
        if matches!(c, '%' | '_' | '\\') {
            s.push('\\');
        }
        s.push(c);
    }
    s.push('%');
    s
}

fn people(conn: &Connection, prefix: &str) -> SqlResult<Vec<SearchSuggestion>> {
    let pat = like(prefix);
    let mut items: Vec<SearchSuggestion> = Vec::new();

    // Senders. `sender_display` is 06 §3's collapse and is NOT NULL.
    let mut st = conn.prepare(
        "SELECT DISTINCT sender_display, sender_addr
           FROM messages
          WHERE sender_display LIKE ?1 ESCAPE '\\' OR sender_addr LIKE ?1 ESCAPE '\\'
          ORDER BY sender_display
          LIMIT ?2",
    )?;
    for r in st.query_map(rusqlite::params![pat, PER_GROUP as i64], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
    })? {
        let (display, addr) = r?;
        items.push(person("from", &display, addr.as_deref()));
    }

    // Recipients, out of the JSON 06 §3.2 stores.
    //
    // ⚠ `json_each` over a column that may be NULL or malformed: SQLite raises
    // on a non-JSON value, so the WHERE clause filters to rows that parse
    // before the join can see them. A single bad header must not make the whole
    // suggestion list an error.
    for (col, field) in [("to_addrs", "to"), ("cc_addrs", "cc")] {
        let sql = format!(
            "SELECT DISTINCT json_extract(j.value,'$.name'), json_extract(j.value,'$.addr')
               FROM messages m, json_each(m.{col}) j
              WHERE m.{col} IS NOT NULL AND json_valid(m.{col})
                AND (json_extract(j.value,'$.name') LIKE ?1 ESCAPE '\\'
                     OR json_extract(j.value,'$.addr') LIKE ?1 ESCAPE '\\')
              LIMIT ?2"
        );
        let mut st = conn.prepare(&sql)?;
        for r in st.query_map(rusqlite::params![pat, PER_GROUP as i64], |r| {
            Ok((
                r.get::<_, Option<String>>(0)?,
                r.get::<_, Option<String>>(1)?,
            ))
        })? {
            let (name, addr) = r?;
            let display = name
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .or(addr.as_deref())
                .unwrap_or_default()
                .to_string();
            if display.is_empty() {
                continue;
            }
            items.push(person(field, &display, addr.as_deref()));
        }
    }

    // ⚠ Dedup by (field, value) AFTER collecting: the same person is routinely
    // both a sender and a recipient, and `from:` and `to:` for one person are
    // two different searches, not a duplicate.
    items.dedup_by(|a, b| a.field == b.field && a.value == b.value);
    items.truncate(PER_GROUP * 3);
    Ok(items)
}

fn person(field: &str, display: &str, addr: Option<&str>) -> SearchSuggestion {
    SearchSuggestion {
        field: field.to_string(),
        // ⚠ The DISPLAY NAME is what gets searched, not the address. 0006
        // indexes both, and a pill reading `from: alex@corp.example` when the
        // user picked "Alex Rivera" shows something they did not choose.
        value: display.to_string(),
        label: display.to_string(),
        detail: addr
            .filter(|a| !a.is_empty() && *a != display)
            .map(str::to_string),
    }
}

fn subjects(conn: &Connection, prefix: &str) -> SqlResult<Vec<SearchSuggestion>> {
    // ⚠ `base_subject` — RFC 5256 normalised — so a thread suggests once
    // instead of once per "Re:" depth.
    let mut st = conn.prepare(
        "SELECT base_subject, count(*)
           FROM messages
          WHERE base_subject IS NOT NULL AND base_subject <> ''
            AND base_subject LIKE ?1 ESCAPE '\\'
          GROUP BY base_subject
          ORDER BY count(*) DESC, base_subject
          LIMIT ?2",
    )?;
    let rows = st.query_map(rusqlite::params![like(prefix), PER_GROUP as i64], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
    })?;
    let mut items = Vec::new();
    for r in rows {
        let (subject, n) = r?;
        items.push(SearchSuggestion {
            field: "subject".into(),
            value: subject.clone(),
            label: subject,
            detail: (n > 1).then(|| format!("{n} messages")),
        });
    }
    Ok(items)
}

fn mailboxes(conn: &Connection, prefix: &str) -> SqlResult<Vec<SearchSuggestion>> {
    let mut st = conn.prepare(
        "SELECT name FROM mailboxes WHERE name LIKE ?1 ESCAPE '\\' ORDER BY name LIMIT ?2",
    )?;
    let rows = st.query_map(rusqlite::params![like(prefix), PER_GROUP as i64], |r| {
        r.get::<_, String>(0)
    })?;
    let mut items = Vec::new();
    for r in rows {
        let name = r?;
        items.push(SearchSuggestion {
            field: "mailbox".into(),
            value: name.clone(),
            label: name,
            detail: None,
        });
    }
    Ok(items)
}

/// ⚠⚠ ONE SUGGESTION, AND IT IS NOT A FILENAME. See the module docs: 04 §6.2
/// has no `filename:` field, so an offered filename would convert to a pill
/// that searches something else or nothing at all.
fn attachments(conn: &Connection, prefix: &str) -> SqlResult<Vec<SearchSuggestion>> {
    let p = prefix.to_ascii_lowercase();
    let mut items = Vec::new();
    if "attachment".starts_with(&p) || "has attachment".contains(&p) {
        items.push(SearchSuggestion {
            field: "has".into(),
            value: "attachment".into(),
            label: "Has an attachment".into(),
            detail: None,
        });
    }

    // ⚠⚠ REAL FILENAMES, ADDED 2026-08-26 WITH `filename:`. This group offered
    // only `has:attachment` for as long as there was no field for a filename to
    // convert INTO — §9 point 3 turns every suggestion into a `field:value`
    // pill, and a suggestion with no field is one that cannot be selected.
    // ⚠ An empty prefix suggests nothing here. Listing every filename in the
    // store the moment the field is focused is a list, not a suggestion, and
    // People/Subjects take the same position.
    if p.is_empty() {
        return Ok(items);
    }
    // ⚠ `like()` escapes AND appends a trailing `%` for a prefix match; a
    // filename wants a SUBSTRING match, because "report" should find
    // "q3-report-final.pdf". Prepending the second `%` is the whole difference.
    let pat = format!("%{}", like(&p));
    let mut st = conn.prepare(
        // ⚠ DISTINCT: the same attachment on twenty messages is one suggestion.
        // ⚠ `disposition` is not filtered on — an inline image still has a name
        // the user may remember, and 04 §172 indexes those filenames too.
        "SELECT DISTINCT filename FROM message_parts
          WHERE filename IS NOT NULL AND filename <> ''
            AND lower(filename) LIKE ?1 ESCAPE '\\'
          ORDER BY filename
          LIMIT ?2",
    )?;
    let rows = st.query_map(rusqlite::params![pat, PER_GROUP as i64], |r| {
        r.get::<_, String>(0)
    })?;
    for name in rows {
        let name = name?;
        items.push(SearchSuggestion {
            field: "filename".into(),
            value: name.clone(),
            label: name,
            detail: None,
        });
    }
    Ok(items)
}

/// 04 §6.2's relative terms, plus the ISO date the user is part-way through
/// typing.
fn dates(prefix: &str, now: i64) -> Vec<SearchSuggestion> {
    let p = prefix.to_ascii_lowercase();
    let mut items = Vec::new();
    for (value, label) in [
        ("today", "Today"),
        ("yesterday", "Yesterday"),
        ("last week", "Last week"),
        ("this month", "This month"),
    ] {
        if value.starts_with(&p) || label.to_ascii_lowercase().starts_with(&p) {
            items.push(SearchSuggestion {
                field: "date".into(),
                value: value.into(),
                label: label.into(),
                detail: None,
            });
        }
    }
    // ⚠ A prefix that looks like the start of an ISO date offers it back. The
    // compiler validates the calendar itself — SQLite yields NULL for an
    // impossible date and the comparison fails — so this checks SHAPE only and
    // does not become a second calendar validator.
    if p.len() >= 4 && p.chars().take(4).all(|c| c.is_ascii_digit()) {
        let _ = now;
        items.push(SearchSuggestion {
            field: "date".into(),
            value: p.clone(),
            label: format!("On {p}"),
            detail: Some("exact date".into()),
        });
    }
    items.truncate(PER_GROUP);
    items
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::list::tests_support::store;

    /// ⚠ A FIXED clock, for the reason `suggest` takes one: `date:today` must be
    /// testable without waiting for tomorrow. 2026-08-21T00:00:00Z.
    const NOW: i64 = 1_787_270_400;

    fn seed(conn: &Connection, to: Option<&str>, cc: Option<&str>, subject: &str, sender: &str) {
        let ing = lm_ingest::Ingestor::from_store(conn).expect("ingestor");
        let ids = ing
            .ingest(
                conn,
                &[lm_ingest::IngestMessage {
                    account_id: 1,
                    sender_name: Some(sender.to_string()),
                    sender_addr: Some(format!("{}@example.test", sender.to_lowercase())),
                    subject: Some(subject.to_string()),
                    base_subject: Some(subject.to_string()),
                    to_addrs: to.map(str::to_string),
                    cc_addrs: cc.map(str::to_string),
                    date_received: 100,
                    ..Default::default()
                }],
                0,
            )
            .expect("ingest");
        for id in ids {
            ing.add_to_mailbox(conn, id, 1).expect("file");
        }
    }

    fn group<'a>(gs: &'a [SearchSuggestionGroup], kind: &str) -> Option<&'a SearchSuggestionGroup> {
        gs.iter().find(|g| g.kind == kind)
    }

    /// ⚠⚠ **WHAT MIGRATION 0006 MADE HONEST.** Before it, To and Cc shared one
    /// indexed column, so a suggestion offered as `cc:` would have produced a
    /// pill matching people who were only in To — a suggestion that lies about
    /// what selecting it will do.
    #[test]
    fn a_person_suggests_the_field_they_were_actually_in() {
        let (_d, s) = store();
        let c = s.conn();
        seed(
            c,
            Some(r#"[{"name":"Ada Lovelace","addr":"ada@example.test"}]"#),
            Some(r#"[{"name":"Bob Stone","addr":"bob@example.test"}]"#),
            "quarterly figures",
            "Alex",
        );

        let ada = suggest(c, "Ada", NOW).expect("suggest");
        let p = group(&ada, "People").expect("a People group");
        assert_eq!(p.items.len(), 1, "{:?}", p.items);
        assert_eq!(p.items[0].field, "to", "Ada was in To, not Cc");
        assert_eq!(p.items[0].value, "Ada Lovelace");

        let bob = suggest(c, "Bob", NOW).expect("suggest");
        let p = group(&bob, "People").expect("a People group");
        assert_eq!(p.items[0].field, "cc", "Bob was in Cc, not To");

        let alex = suggest(c, "Ale", NOW).expect("suggest");
        let p = group(&alex, "People").expect("a People group");
        assert_eq!(p.items[0].field, "from", "Alex sent it");
    }

    /// ⚠⚠ A display name is attacker-controlled text out of a mail header. A
    /// `%` in it must match itself, not every person in the store.
    #[test]
    fn a_percent_in_a_name_is_a_character_not_a_wildcard() {
        let (_d, s) = store();
        let c = s.conn();
        seed(c, None, None, "one", "Alex");
        seed(c, None, None, "two", "Bea");

        // ⚠⚠ `"%%"`, NOT `"%"`. A single `%` is one character, so `MIN_PREFIX`
        // returns an empty list before the escaping is ever reached — the
        // assertion passed whatever `like` did. `perturb-app` C7 is what
        // exposed it: the row went red on the SECOND assertion, never the
        // first, which is only possible if the first cannot fail.
        let all = suggest(c, "%%", NOW).expect("suggest");
        assert!(
            group(&all, "People").is_none(),
            "LIKE metacharacter leaked — a bare %% matched people: {all:?}"
        );
        let two = suggest(c, "A%", NOW).expect("suggest");
        assert!(
            group(&two, "People").is_none(),
            "LIKE metacharacter leaked — A% behaved as a wildcard: {two:?}"
        );
    }

    /// ⚠⚠ `json_each` RAISES on a value that is not JSON, and one bad header
    /// must not make the whole suggestion list an error. `messages.to_addrs` is
    /// written by `lm-ingest` today, but it is a TEXT column and nothing in the
    /// schema forces it.
    #[test]
    fn a_malformed_address_column_does_not_break_the_list() {
        let (_d, s) = store();
        let c = s.conn();
        seed(c, None, None, "quarterly figures", "Alex");
        c.execute(
            "UPDATE messages SET to_addrs = 'not json at all' WHERE id = 1",
            [],
        )
        .expect("corrupt");

        let g = suggest(c, "quar", NOW).expect("a bad row must not fail the query");
        assert!(group(&g, "Subjects").is_some(), "{g:?}");
    }

    /// ⚠ Suggesting on an empty field offers an arbitrary five senders out of
    /// the whole store, which reads as a ranking nobody chose.
    #[test]
    fn a_prefix_too_short_to_mean_anything_suggests_nothing() {
        let (_d, s) = store();
        let c = s.conn();
        seed(c, None, None, "quarterly", "Alex");
        assert!(suggest(c, "", NOW).expect("s").is_empty());
        assert!(suggest(c, "A", NOW).expect("s").is_empty());
        assert!(!suggest(c, "Al", NOW).expect("s").is_empty());
    }

    /// ⚠ An empty group is dropped rather than rendered as a heading with
    /// nothing under it, which reads as a group that failed.
    #[test]
    fn groups_with_nothing_in_them_are_not_returned() {
        let (_d, s) = store();
        let c = s.conn();
        seed(c, None, None, "quarterly figures", "Alex");
        let g = suggest(c, "quarterly", NOW).expect("s");
        assert!(g.iter().all(|x| !x.items.is_empty()), "{g:?}");
        assert!(group(&g, "People").is_none(), "no person matches: {g:?}");
        assert!(group(&g, "Subjects").is_some());
    }

    /// ~~04 §6.2 HAS NO `filename:` FIELD~~ — **it does, since 2026-08-26.**
    ///
    /// The old form of this test asserted the group could offer exactly one
    /// thing, and its reason was that a filename suggestion would convert to a
    /// pill searching text the index had never seen. Both halves of that are
    /// gone: `filename:` compiles to a `message_parts` subquery, and 04 §172
    /// indexes filenames as well.
    #[test]
    fn the_attachments_group_offers_has_attachment_and_real_filenames() {
        let (_d, st) = store();
        let c = st.conn();
        seed_parts(c, &["q3-report-final.pdf", "holiday.jpg"]);

        let items = attachments(c, "attach").expect("attach");
        assert_eq!(items[0].field, "has");
        assert_eq!(items[0].value, "attachment");

        // ⚠ A SUBSTRING, not a prefix: "report" must find
        // "q3-report-final.pdf", because that is how anyone remembers a file.
        let items = attachments(c, "report").expect("report");
        let names: Vec<&str> = items.iter().map(|i| i.value.as_str()).collect();
        assert!(names.contains(&"q3-report-final.pdf"), "{names:?}");
        assert!(
            items
                .iter()
                .all(|i| i.field == "has" || i.field == "filename"),
            "a suggestion with a field the grammar cannot compile: {items:?}"
        );

        // ⚠⚠ AN EMPTY PREFIX SUGGESTS NO FILENAMES. Listing every attachment in
        // the store the moment the field is focused is a directory listing, not
        // a suggestion.
        let items = attachments(c, "").expect("empty");
        assert!(
            items.iter().all(|i| i.field == "has"),
            "an empty prefix listed filenames: {items:?}"
        );

        assert!(attachments(c, "zzzz").expect("zzzz").is_empty());
    }

    /// ⚠⚠ A `%` IN A FILENAME IS A CHARACTER. Filenames come out of a MIME
    /// header and are sender-chosen, so an unescaped one would make the
    /// suggestion list every attachment in the store — `perturb-app` C7 makes
    /// the same argument for a display name.
    #[test]
    fn a_percent_in_a_filename_prefix_is_not_a_wildcard() {
        let (_d, st) = store();
        let c = st.conn();
        seed_parts(c, &["invoice.pdf", "100%-done.txt"]);
        let items = attachments(c, "%").expect("pct");
        let names: Vec<&str> = items.iter().map(|i| i.value.as_str()).collect();
        assert!(
            !names.contains(&"invoice.pdf"),
            "a literal % matched everything: {names:?}"
        );
        assert!(names.contains(&"100%-done.txt"), "{names:?}");
    }

    /// One message carrying the named attachment parts.
    fn seed_parts(c: &Connection, names: &[&str]) {
        c.execute_batch(
            "INSERT OR IGNORE INTO accounts
               (id, uuid, display_name, email, kind, protocol_config, secret_handle,
                sync_policy, state, created_at, updated_at)
             VALUES (1,'u','A','a@e.test','imap','{}','h','{}','{}',0,0);
             INSERT OR IGNORE INTO messages
               (id, account_id, sender_display, date_received, body_state,
                has_attachments, created_at, updated_at)
             VALUES (1,1,'Alex <a@e.test>',100,'full',1,0,0);",
        )
        .expect("seed message");
        for (i, n) in names.iter().enumerate() {
            c.execute(
                "INSERT INTO message_parts
                   (message_id, part_path, mime_type, filename, size_bytes)
                 VALUES (1, ?1, 'application/octet-stream', ?2, 1)",
                rusqlite::params![format!("{}", i + 2), n],
            )
            .expect("seed part");
        }
    }

    /// ⚠ Every value here must be one `lm_search` actually compiles. A term it
    /// does not know becomes free text, so the pill would read `date: today`
    /// and search for the word "today".
    #[test]
    fn every_date_suggestion_is_a_term_the_compiler_knows() {
        let items = dates("", NOW);
        assert!(!items.is_empty());
        for i in &items {
            let q = lm_search::parse(&format!("date:\"{}\"", i.value));
            let c = lm_search::compile(&q, NOW);
            assert!(
                !c.sql.contains(" 0 "),
                "`date:{}` compiled to a false predicate: {}",
                i.value,
                c.sql
            );
        }
        assert!(dates("yest", NOW).iter().any(|i| i.value == "yesterday"));
        assert!(dates("2026-08", NOW).iter().any(|i| i.value == "2026-08"));
    }

    /// ⚠ A suggestion that cannot become a token is a suggestion that cannot be
    /// selected. Every field emitted here has to be one 04 §6.2 parses.
    #[test]
    fn every_suggested_field_is_one_the_grammar_parses() {
        let (_d, s) = store();
        let c = s.conn();
        seed(
            c,
            Some(r#"[{"name":"Ada","addr":"ada@example.test"}]"#),
            Some(r#"[{"name":"Adam","addr":"adam@example.test"}]"#),
            "Ada's report",
            "Adair",
        );
        let groups = suggest(c, "Ad", NOW).expect("s");
        assert!(!groups.is_empty());
        for g in &groups {
            for i in &g.items {
                let q = lm_search::parse(&format!("{}:\"{}\"", i.field, i.value));
                assert_eq!(
                    q.terms.len(),
                    1,
                    "`{}:{}` did not parse as one term",
                    i.field,
                    i.value
                );
                let (negated, term) = &q.terms[0];
                assert!(
                    matches!(term, lm_search::Term::Field { .. }),
                    "`{}:{}` fell through to free text — the pill would search for its own label",
                    i.field,
                    i.value
                );
                // ⚠ And it must not arrive NEGATED. Only a leading `-` negates,
                // so a value beginning with one would turn a suggestion the user
                // picked into its own opposite.
                assert!(
                    !negated,
                    "`{}:{}` parsed as a NEGATED term",
                    i.field, i.value
                );
            }
        }
    }
}

/// ⚠⚠ **NO TWO `#[ts(export)]` TYPES IN THIS CRATE MAY SHARE A NAME.**
///
/// ts-rs writes every exported type into ONE directory as `<TypeName>.ts`, so
/// two types called `Suggestion` produce one file and the loser is silently
/// gone. Rust never complains — the types live in different modules and never
/// meet — and the binding that survives depends on which test ran last.
///
/// ❗ This happened on 2026-08-21: `suggest::Suggestion` overwrote
/// `setup_ipc::Suggestion`, which 03 §14's onboarding reads. `tsc` caught it
/// with fifteen errors, but ONLY because `Onboarding.tsx` dereferences the
/// fields. Two colliding types with compatible shapes would have compiled
/// cleanly and shipped the wrong one.
#[cfg(test)]
mod ts_export_names {
    /// ⚠ Scans SOURCE rather than the generated directory. Counting files in
    /// `ipc/` cannot see a collision: the collision is exactly what makes the
    /// count come out one short, and nothing says what the expected count was.
    #[test]
    fn every_exported_type_name_is_unique_across_the_crate() {
        let mut seen: std::collections::BTreeMap<String, Vec<String>> = Default::default();
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut stack = vec![dir];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).expect("read_dir").flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                    continue;
                }
                if p.extension().and_then(|s| s.to_str()) != Some("rs") {
                    continue;
                }
                let src = std::fs::read_to_string(&p).expect("read");
                let lines: Vec<&str> = src.lines().collect();
                for (i, l) in lines.iter().enumerate() {
                    if !l.contains("#[ts(export") {
                        continue;
                    }
                    // The type declaration is the next line that declares one.
                    for l2 in lines.iter().skip(i + 1).take(8) {
                        let t = l2.trim_start();
                        for kw in ["pub struct ", "pub enum ", "struct ", "enum "] {
                            if let Some(rest) = t.strip_prefix(kw) {
                                let name: String = rest
                                    .chars()
                                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                                    .collect();
                                if !name.is_empty() {
                                    seen.entry(name)
                                        .or_default()
                                        .push(p.file_name().unwrap().to_string_lossy().into());
                                }
                                break;
                            }
                        }
                        if ["pub struct ", "pub enum ", "struct ", "enum "]
                            .iter()
                            .any(|k| t.starts_with(k))
                        {
                            break;
                        }
                    }
                }
            }
        }
        assert!(
            !seen.is_empty(),
            "scanned no exported types at all — the scan is broken, not the crate"
        );
        let clashes: Vec<_> = seen.iter().filter(|(_, v)| v.len() > 1).collect();
        assert!(
            clashes.is_empty(),
            "two #[ts(export)] types share a name and one overwrites the other's \
             binding: {clashes:?}"
        );
    }
}
