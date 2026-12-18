//! 04 §6.2's compiler: an AST to SQL over 06 §3.2's schema.
//!
//! # The join, and why it is not `content='messages'`
//!
//! 04 §6.1 still describes `content='messages', content_rowid='id'`. **The
//! schema that shipped is `content=''`** with an explicit
//! `fts_map(rowid → message_id)` — 06 §3.3, *"external content managed
//! manually; we control insert timing"* — and 06 is the one that is true. So a
//! hit is resolved `messages_fts.rowid → fts_map.message_id → messages.id`
//! rather than by rowid identity.
//!
//! ⚠ That indirection is load-bearing elsewhere too: 06 §5 notes the FTS row
//! does **not** cascade when a message is deleted, which is why migration 0005
//! needed `contentless_delete=1`.

use crate::{Field, Query, Term};

/// 04 §6.1's BM25 column weights: subject ×4, sender ×3, recipients ×2,
/// body ×1, attachment_text ×0.5.
///
/// ⚠ The order is the column order of `messages_fts`, and `bm25()` takes them
/// positionally — so a column added to the virtual table without a weight added
/// here silently reweights everything after it.
/// ❗ That is not hypothetical any more. Migration 0006 split `recipients` into
/// `to_addrs` and `cc_addrs`, and this line is the second half of that change:
/// left at five weights, `body` would have been scored with the To weight,
/// `attachment_text` with the body weight, and attachment text would have had
/// no weight at all — a ranking that is wrong everywhere and wrong nowhere
/// visibly.
///
/// ⚠ **To and Cc get the SAME weight, and that is deliberate.** 04 §6.1 gives
/// `recipients` one number; splitting the column is a change to what `to:` and
/// `cc:` MATCH, not to how results rank. Scoring a Cc lower is a defensible
/// idea and it is not one the spec has taken, so it is not smuggled in here.
const BM25_WEIGHTS: &str = "4.0, 3.0, 2.0, 2.0, 1.0, 0.5";

/// A compiled query: SQL selecting `messages.id`, plus its parameters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Compiled {
    pub sql: String,
    pub params: Vec<String>,
    /// False when the query never touches `messages_fts`.
    ///
    /// ⚠⚠ Callers should surface this. A structured-only query works on every
    /// store; a full-text one returns nothing on any store older than
    /// 2026-08-21, because migration 0005 emptied the index. The difference is
    /// invisible in the result set — both are simply "no rows".
    pub uses_index: bool,
}

/// Compile a parsed query.
///
/// ⚠⚠ **`now` IS INJECTED, NOT READ HERE**, and `date:today` is why. 06 §5's
/// `Housekeeping` takes its clock the same way, for the same reason: a function
/// that reads `SystemTime::now()` inline is unobservable, so *"today"* could
/// only be tested by waiting for tomorrow. It is also the rule `sync_once`
/// follows — the wall clock is read at the edge and passed down, so nothing
/// underneath keeps a clock of its own.
pub fn compile(q: &Query, now: i64) -> Compiled {
    let mut params: Vec<String> = Vec::new();
    let mut wheres: Vec<String> = Vec::new();

    // --- the full-text half ------------------------------------------------
    let match_expr = fts_match_expression(q);
    let uses_index = match_expr.is_some();
    let from = if let Some(expr) = match_expr {
        params.push(expr);
        // ⚠ INNER JOIN: a message with no FTS row cannot match a text query,
        // and a LEFT JOIN would silently return it with a NULL rank.
        "messages m \
         JOIN fts_map fm ON fm.message_id = m.id \
         JOIN messages_fts f ON f.rowid = fm.rowid"
            .to_string()
    } else {
        "messages m".to_string()
    };
    if uses_index {
        wheres.push("messages_fts MATCH ?".into());
    }

    // --- the structured half -----------------------------------------------
    for (negated, term) in &q.terms {
        let Term::Field { field, value } = term else {
            continue;
        };
        if field.is_full_text() {
            continue;
        }
        if let Some(clause) = structured(*field, value, now, &mut params) {
            wheres.push(if *negated {
                format!("NOT ({clause})")
            } else {
                clause
            });
        }
    }

    let where_sql = if wheres.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", wheres.join(" AND "))
    };

    // ⚠⚠ `bm25()` in SQLite returns a NEGATIVE score and a SMALLER value is a
    // better match, so ASC is best-first. Sorting DESC here would put the worst
    // hits on top and look like a ranking that simply does not work.
    let order = if uses_index {
        format!(" ORDER BY bm25(messages_fts, {BM25_WEIGHTS})")
    } else {
        // 03 §4's list order, so a structured-only search reads like a mailbox.
        " ORDER BY m.date_received DESC".to_string()
    };

    Compiled {
        sql: format!("SELECT m.id FROM {from}{where_sql}{order}"),
        params,
        uses_index,
    }
}

/// Build the FTS5 MATCH expression, or `None` when nothing needs the index.
fn fts_match_expression(q: &Query) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    for (negated, term) in q.full_text_terms() {
        let piece = match term {
            Term::Text(v) => quote_fts(v),
            Term::Field { field, value } => {
                let col = fts_column(*field)?;
                format!("{col} : {}", quote_fts(value))
            }
        };
        if negated {
            // ⚠ FTS5 has no unary NOT; `NOT x` is only valid as a binary
            // operator. A leading negation is therefore expressed against
            // everything matched so far, which needs a left operand — so a
            // query that is ONLY negations cannot be a MATCH at all and falls
            // back to the structured path.
            if parts.is_empty() {
                continue;
            }
            parts.push(format!("NOT {piece}"));
        } else {
            parts.push(piece);
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join(" AND "))
}

/// Which `messages_fts` column a field searches.
///
/// ⚠ `to:` and `cc:` shared the `recipients` column until migration 0006, so
/// `cc:alex` matched a message where Alex was only in To. They are separate
/// columns now and this is where the two fields stop being one.
/// ⚠⚠ Changing this mapping without changing [`BM25_WEIGHTS`] is the failure
/// mode: `bm25()` takes its weights POSITIONALLY, so the column count here and
/// the weight count there have to move together.
fn fts_column(f: Field) -> Option<&'static str> {
    Some(match f {
        Field::From => "sender",
        Field::To => "to_addrs",
        Field::Cc => "cc_addrs",
        Field::Subject => "subject",
        Field::Body => "body",
        _ => return None,
    })
}

/// Quote a user term so FTS5 reads it as text rather than as syntax, and make
/// it a PREFIX match.
///
/// ⚠⚠ **WITHOUT THE QUOTING, A USER TYPING `AND`, `*` OR `"` REWRITES THEIR OWN
/// QUERY** — and a stray quote makes the whole expression a syntax error, so
/// the search returns an error rather than results. FTS5's escape for a double
/// quote inside a quoted string is to double it.
///
/// ⚠⚠ **AND WITHOUT THE TRAILING `*`, SEARCH DOES NOT WORK WHILE YOU TYPE.**
/// A quoted term is an exact phrase, so `Newslet` does not match `newsletter`
/// and every keystroke before the last one reports *"No results"*. 03 §9
/// describes a field that responds as the user types, and 06 §3.3 configures
/// the index with `prefix='2 3 4'` for exactly this — the prefix index existed
/// and nothing asked for a prefix.
/// ❗ Found on the rig, not by a test: typing `Newslet` against a store that
/// visibly contained *Newsletter with pictures* returned nothing. The unit
/// tests all passed, because they only ever searched for whole words.
fn quote_fts(v: &str) -> String {
    format!("\"{}\"*", v.replace('"', "\"\""))
}

/// A structured predicate over `messages`, appending any parameters.
fn structured(field: Field, value: &str, now: i64, params: &mut Vec<String>) -> Option<String> {
    let v = value.to_ascii_lowercase();
    Some(match field {
        // ⚠⚠ THE FIFTH HOME FOR 06 §3.2's BITFIELD. `SEEN` is bit 0 — the same
        // bit `idx_msg_unread` pins with `WHERE (flags & 1) = 0`. A wrong bit
        // here does not error: it returns a plausible list of the wrong
        // messages. `perturb-search` S1–S3 are the control HANDOFF says a fifth
        // home must come with.
        Field::Is => match v.as_str() {
            "unread" => "(m.flags & 1) = 0".into(),
            "read" => "(m.flags & 1) != 0".into(),
            "replied" => "(m.flags & 2) != 0".into(),
            "flagged" => "(m.flags & 4) != 0".into(),
            "draft" => "(m.flags & 8) != 0".into(),
            "forwarded" => "(m.flags & 32) != 0".into(),
            "vip" => "m.is_vip = 1".into(),
            "attachment" => "m.has_attachments = 1".into(),
            // ⚠ An unknown `is:` value matches NOTHING rather than everything.
            // Ignoring it would widen the result set past what the user asked
            // for, which is the direction that leaks mail into a view.
            _ => "0".into(),
        },
        Field::Has => match v.as_str() {
            "attachment" | "attachments" => "m.has_attachments = 1".into(),
            _ => "0".into(),
        },
        // 03 §9's Attachments group. ⚠ A SUBQUERY, like `mailbox:` above and
        // unlike every full-text field — filenames are rows in
        // `message_parts`, not a column of the index.
        Field::Filename => {
            // ⚠⚠ LIKE METACHARACTERS ESCAPED, AND THE VALUE IS ATTACKER-CHOSEN
            // TEXT OUT OF A MIME HEADER. Without this a `%` in a filename turns
            // the term into a wildcard over every message with any attachment,
            // and `_` matches any character. `suggest.rs` escapes for exactly
            // this reason and `perturb-app` C7 is its control.
            // ⚠ The pattern is BOUND either way, so this is not injection; it
            // is the metacharacter class, which binding does not neutralise.
            params.push(format!("%{}%", like_escape(value)));
            "m.id IN (SELECT mp.message_id FROM message_parts mp \
              WHERE mp.filename LIKE ? ESCAPE '\\')"
                .into()
        }
        Field::Mailbox => {
            params.push(value.to_string());
            "m.id IN (SELECT mm.message_id FROM message_mailboxes mm \
              JOIN mailboxes mb ON mb.id = mm.mailbox_id WHERE mb.name = ?)"
                .into()
        }
        Field::Account => {
            // ⚠⚠ **TWO ANONYMOUS `?`, BOUND TWICE — NEVER `?` MIXED WITH `?1`.**
            // SQLite numbers anonymous parameters sequentially, so a `?1` here
            // refers to the FIRST parameter of the whole statement — which is
            // the FTS match expression whenever the query also has text. The
            // display-name arm then compared an account name against
            // `"figures"*` and could only ever match by email.
            // ❗ Found on the rig: scoping a search to Current Account returned
            // nothing while the mail was plainly in that account. Every unit
            // test passed, because none of them combined `account:` with a text
            // term — which is exactly what a scope chip does.
            params.push(value.to_string());
            params.push(value.to_string());
            "m.account_id IN (SELECT a.id FROM accounts a WHERE a.email = ? OR a.display_name = ?)"
                .into()
        }
        // ⚠ `date_received`, not `date_sent`: 04 §2.3 makes INTERNALDATE the
        // ordering key precisely because a sender chooses `Date:`, and a search
        // that disagreed with the list's order would look broken.
        Field::Before => {
            params.push(value.to_string());
            "m.date_received < CAST(? AS INTEGER)".into()
        }
        Field::After => {
            params.push(value.to_string());
            "m.date_received > CAST(? AS INTEGER)".into()
        }
        Field::Larger => {
            params.push(value.to_string());
            "m.size_bytes > CAST(? AS INTEGER)".into()
        }
        Field::Smaller => {
            params.push(value.to_string());
            "m.size_bytes < CAST(? AS INTEGER)".into()
        }
        // ⚠⚠ **SQLite DOES THE CALENDAR ARITHMETIC, DELIBERATELY.** Computing
        // day boundaries in Rust would mean a second copy of civil-date
        // arithmetic — `lm-sync` already has one, `perturb-sync` S3 and S4
        // guard its century correction and month table, and this crate must not
        // depend on that one. `date(?, 'unixepoch')` and `'start of day'` are
        // exact, already tested by SQLite, and cost no duplication.
        // ⚠ Days are **UTC**, because `date_received` is epoch seconds and
        // nothing here knows the user's zone. Near midnight `date:today` can
        // therefore disagree with the user's calendar by one day. Named rather
        // than hidden; a zone needs the configuration layer that 10 §5's egress
        // mode is also waiting on.
        Field::Date => match date_range(&v, now) {
            Some(r) => {
                params.push(r.from_value);
                params.push(r.to_value);
                // ⚠⚠ The MODIFIERS are literal SQL and the VALUES are bound.
                // SQLite takes each modifier as its own argument — passing them
                // concatenated into one string silently yields NULL, every
                // comparison fails, and the search returns nothing. Caught by a
                // test that RAN the query; the string-shaped version looked
                // perfectly correct.
                // ⚠ The modifiers come from a fixed vocabulary in `date_range`,
                // never from user text, so there is nothing here to inject.
                format!(
                    "m.date_received >= CAST(strftime('%s', ?{}) AS INTEGER) \
                     AND m.date_received < CAST(strftime('%s', ?{}) AS INTEGER)",
                    r.from_mods, r.to_mods
                )
            }
            // ⚠ An unparseable date matches NOTHING, never everything — the
            // same direction as an unknown `is:` value, for the same reason.
            None => "0".into(),
        },
        _ => return None,
    })
}

/// A resolved date bound: a value to bind, and the SQLite modifiers that turn
/// it into a day boundary.
#[derive(Debug, PartialEq, Eq)]
struct DateRange {
    from_value: String,
    from_mods: String,
    to_value: String,
    to_mods: String,
}

/// Resolve 04 §6.2's date vocabulary to a half-open `[from, to)` pair.
///
/// ⚠ Half-open on purpose: `date:2026-01-01` must match everything on that day
/// and nothing on the next, and a closed upper bound would either miss the last
/// second or include the first of the following day depending on how the
/// comparison was written.
/// Escapes LIKE's metacharacters so a filename matches itself.
///
/// ⚠⚠ A FILENAME IS ATTACKER-CONTROLLED TEXT OUT OF A MIME HEADER. Unescaped,
/// `filename:%` stops meaning "files whose name contains a percent sign" and
/// starts meaning "every message with any attachment" — a term matching vastly
/// more than it says, which is the direction that leaks mail into a view.
/// ⚠ The pattern is BOUND either way, so this is not injection; it is the
/// metacharacter class, which binding does not neutralise.
/// ⚠ A named function rather than an inline chain, because `perturb-search`
/// S13 has to be able to neuter it in ONE line — a three-call chain expressed
/// through perl and two layers of shell quoting is a mutation that silently
/// fails to apply, and this tree has already scored the unperturbed crate that
/// way more than once.
fn like_escape(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    for c in v.chars() {
        if matches!(c, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn date_range(v: &str, now: i64) -> Option<DateRange> {
    let rel = |from: &str, to: &str| {
        Some(DateRange {
            from_value: now.to_string(),
            from_mods: format!(", 'unixepoch', {from}"),
            to_value: now.to_string(),
            to_mods: format!(", 'unixepoch', {to}"),
        })
    };
    match v {
        "today" => rel("'start of day'", "'start of day', '+1 day'"),
        "yesterday" => rel("'start of day', '-1 day'", "'start of day'"),
        // ⚠ "last week" is the seven days ENDING TODAY, not the previous
        // calendar week. Both readings are defensible; this is what a mail user
        // means by "I saw it last week", and the other needs a locale to know
        // which day a week starts on.
        "last week" | "last-week" => rel("'start of day', '-7 days'", "'start of day', '+1 day'"),
        "this month" | "this-month" => rel("'start of month'", "'start of month', '+1 month'"),
        _ => {
            let day = |d: &str, extra: &str| DateRange {
                from_value: format!("{d} 00:00:00"),
                from_mods: String::new(),
                to_value: format!("{d} 00:00:00"),
                to_mods: extra.to_string(),
            };
            if let Some((a, b)) = v.split_once("..") {
                if is_iso_date(a) && is_iso_date(b) {
                    // ⚠ The upper bound is the day AFTER `b`, so a range is
                    // inclusive of its last day — what a user typing two dates
                    // means.
                    let mut r = day(b, ", '+1 day'");
                    r.from_value = format!("{a} 00:00:00");
                    return Some(r);
                }
                return None;
            }
            if is_iso_date(v) {
                return Some(day(v, ", '+1 day'"));
            }
            None
        }
    }
}

/// ⚠ Shape only. SQLite rejects an impossible date itself and yields NULL,
/// which fails the comparison and returns nothing — so a second calendar
/// validator here would be a duplicate of the one already being relied on.
fn is_iso_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{parse, Query, Term};

    /// ⚠ A FIXED clock. `date:today` must be testable without waiting for
    /// tomorrow — the whole reason `compile` takes `now` rather than reading it.
    /// 2026-08-21T00:00:00Z.
    const NOW: i64 = 1_787_270_400;

    /// The shape the generated SQL is checked against.
    ///
    /// ⚠ A HAND COPY of the real schema, and it can drift from the migrations.
    /// That is caught one crate up: `lm-app`'s search tests run the same
    /// compiler against a store built by `lm-store`'s own migrations, so a
    /// column that exists here and nowhere real fails there.
    const FIXTURE_SCHEMA: &str =
        "CREATE TABLE accounts (id INTEGER PRIMARY KEY, email TEXT, display_name TEXT);
         CREATE TABLE mailboxes (id INTEGER PRIMARY KEY, name TEXT);
         CREATE TABLE messages (
           id INTEGER PRIMARY KEY, account_id INTEGER, date_received INTEGER,
           size_bytes INTEGER, flags INTEGER, is_vip INTEGER, has_attachments INTEGER);
         CREATE TABLE message_mailboxes (message_id INTEGER, mailbox_id INTEGER);
         CREATE TABLE fts_map (rowid INTEGER PRIMARY KEY, message_id INTEGER);
         CREATE VIRTUAL TABLE messages_fts USING fts5(
           subject, sender, to_addrs, cc_addrs, body, attachment_text,
           content='');";

    fn compile_at(q: &Query) -> Compiled {
        compile(q, NOW)
    }

    #[test]
    fn a_structured_only_query_never_mentions_the_index() {
        let c = compile_at(&parse("is:unread"));
        assert!(!c.uses_index);
        assert!(!c.sql.contains("messages_fts"), "{}", c.sql);
        assert!(c.sql.contains("(m.flags & 1) = 0"), "{}", c.sql);
    }

    /// ⚠⚠ Bit 0 is `SEEN`, the same bit `idx_msg_unread` pins with
    /// `WHERE (flags & 1) = 0`. A wrong bit here returns a plausible list of
    /// the WRONG messages, with nothing to indicate it.
    #[test]
    fn the_flag_bits_are_06_3_2s() {
        for (q, want) in [
            ("is:unread", "(m.flags & 1) = 0"),
            ("is:read", "(m.flags & 1) != 0"),
            ("is:replied", "(m.flags & 2) != 0"),
            ("is:flagged", "(m.flags & 4) != 0"),
            ("is:draft", "(m.flags & 8) != 0"),
            ("is:forwarded", "(m.flags & 32) != 0"),
        ] {
            let c = compile_at(&parse(q));
            assert!(c.sql.contains(want), "{q} -> {} (want {want})", c.sql);
        }
    }

    #[test]
    fn a_text_query_joins_through_fts_map() {
        let c = compile_at(&parse("quarterly"));
        assert!(c.uses_index);
        assert!(c.sql.contains("fts_map"), "{}", c.sql);
        assert!(c.sql.contains("messages_fts MATCH ?"), "{}", c.sql);
        assert_eq!(c.params, vec!["\"quarterly\"*".to_string()]);
    }

    /// ⚠⚠ 04 §6.1's weights, positionally. A column added to the virtual table
    /// without a weight added here silently reweights everything after it.
    /// ❗ This test is what failed when 0006 added `cc_addrs` — the literal
    /// below is spelled out rather than built from `BM25_WEIGHTS` precisely so
    /// that a column change cannot be absorbed silently by the check meant to
    /// catch it. `there_is_one_bm25_weight_per_indexed_column` is the arithmetic
    /// half; this is the "and these are the numbers" half.
    /// 03 §9's Attachments group — the field added 2026-08-26.
    ///
    /// ⚠⚠ IT MUST NOT ROUTE THROUGH FTS. `filename:` matches rows in
    /// `message_parts`, and sending it to the index would return nothing on
    /// every store older than 2026-08-21 — a search that silently finds less
    /// and looks like a bug in the mail rather than in the query.
    #[test]
    fn filename_is_a_subquery_and_never_a_full_text_match() {
        let c = compile_at(&parse("filename:report"));
        assert!(
            c.sql.contains("message_parts"),
            "filename: did not become a parts subquery: {}",
            c.sql
        );
        assert!(
            !c.sql.contains("messages_fts MATCH"),
            "filename: was routed through FTS: {}",
            c.sql
        );
        assert!(
            !Field::Filename.is_full_text(),
            "filename: claims to be FTS"
        );
    }

    /// ⚠⚠ A `%` IN A FILENAME IS A CHARACTER, NOT A WILDCARD. Filenames come
    /// out of a MIME header and are chosen by the sender, so an unescaped `%`
    /// would turn `filename:%` into "every message with any attachment" — a
    /// term that silently matches far more than it says.
    #[test]
    fn like_metacharacters_in_a_filename_are_escaped() {
        let c = compile_at(&parse("filename:50%25"));
        assert!(c.sql.contains("ESCAPE"), "no ESCAPE clause: {}", c.sql);
        let bound = c.params.iter().find(|p| p.contains('%') && p.len() > 2);
        assert!(
            bound.is_some_and(|p| p.contains("\\%")),
            "the literal % was not escaped in {:?}",
            c.params
        );
    }

    #[test]
    fn ranking_uses_04_6_1s_weights_and_sorts_best_first() {
        let c = compile_at(&parse("quarterly"));
        assert!(
            c.sql
                .contains("bm25(messages_fts, 4.0, 3.0, 2.0, 2.0, 1.0, 0.5)"),
            "{}",
            c.sql
        );
        // bm25() is negative and smaller is better, so ASC is best-first.
        //
        // ⚠⚠ **THIS CHECK NAMED THE WEIGHTS AND THAT MADE IT VACUOUS.** It read
        // `!contains("bm25(messages_fts, 4.0, 3.0, 2.0, 1.0, 0.5) DESC")`, so
        // the moment 0006 added a sixth weight the literal could never match
        // anything — a negative assertion over a string that no longer exists
        // passes whatever the code does. The DESC control went GREEN.
        // ❗ 839 unit tests passed. `perturb-search` S5 is what caught it, which
        // is the argument for the harness in one line: the test that guards a
        // property can break in a way only a deliberate defect will reveal.
        // ⚠ Now anchored on the clause rather than on its contents.
        let order = c.sql.rfind("ORDER BY").map(|i| &c.sql[i..]).unwrap_or("");
        assert!(
            order.starts_with("ORDER BY bm25(messages_fts"),
            "ranking must be by bm25: {}",
            c.sql
        );
        assert!(!order.contains("DESC"), "bm25 is best-first ASC: {}", c.sql);
    }

    /// ⚠⚠ **WITHOUT QUOTING, A USER TYPING FTS5 SYNTAX REWRITES THEIR OWN
    /// QUERY** — and a stray double quote makes the expression a syntax error,
    /// so the search reports a failure instead of results.
    #[test]
    fn fts_syntax_typed_by_a_user_is_text_not_operators() {
        let c = compile_at(&parse("AND"));
        assert_eq!(c.params, vec!["\"AND\"*".to_string()]);
        let c = compile_at(&parse("wild*"));
        assert_eq!(
            c.params,
            vec!["\"wild*\"*".to_string()],
            "a typed * stays inside the quotes, as text"
        );
    }

    /// ⚠ In a typed query a `\"` is a DELIMITER, so `a\"b` is the term `ab` and
    /// an embedded quote never reaches the compiler by that route. Asserted
    /// because it is surprising, and because the escaping below would otherwise
    /// look untested.
    #[test]
    fn a_typed_quote_delimits_rather_than_embeds() {
        assert_eq!(parse("a\"b").terms, vec![(false, Term::Text("ab".into()))]);
    }

    /// ⚠⚠ `compile` is public and takes a `Query`, which a caller can build by
    /// hand — from a saved search, or 03 §9's pills. So the doubling rule has to
    /// hold for a value the parser could never have produced. A single stray
    /// quote reaching FTS5 unescaped is a syntax error, and the search reports a
    /// failure rather than results.
    #[test]
    fn an_embedded_quote_is_doubled_however_the_query_was_built() {
        let q = Query {
            terms: vec![(false, Term::Text("a\"b".into()))],
        };
        assert_eq!(compile_at(&q).params, vec!["\"a\"\"b\"*".to_string()]);
    }

    #[test]
    fn a_field_term_is_scoped_to_its_fts_column() {
        let c = compile_at(&parse("subject:quarterly"));
        assert_eq!(c.params, vec!["subject : \"quarterly\"*".to_string()]);
        let c = compile_at(&parse("from:alex"));
        assert_eq!(c.params, vec!["sender : \"alex\"*".to_string()]);
    }

    /// ⚠ `to:` and `cc:` shared one column until 0006, so `cc:alex` matched a
    /// message where Alex was only in To. They are separate columns now, and
    /// this asserts the two fields reach DIFFERENT ones — the previous version
    /// of this test asserted they reached the same one, which is why it is
    /// worth naming what changed rather than quietly editing a string.
    #[test]
    fn to_and_cc_reach_different_columns() {
        let to = compile_at(&parse("to:a")).params;
        let cc = compile_at(&parse("cc:a")).params;
        // ⚠ The PROPERTY first, the literals second. Ordered the other way the
        // two `assert_eq!`s fire before the one that says what is wrong, and
        // `perturb-search` S11 scored RED-WRONG-REASON: the control fired, but
        // on a message that named neither field.
        assert_ne!(to, cc, "a field that means what it says");
        assert_eq!(to, vec!["to_addrs : \"a\"*".to_string()]);
        assert_eq!(cc, vec!["cc_addrs : \"a\"*".to_string()]);
    }

    /// ⚠⚠ `bm25()` takes its weights POSITIONALLY. A column added to
    /// `messages_fts` without a weight added beside it does not fail — it
    /// shifts every weight after it onto the wrong column, and the only symptom
    /// is a result order nobody can prove wrong by looking at it.
    #[test]
    fn there_is_one_bm25_weight_per_indexed_column() {
        let conn = rusqlite::Connection::open_in_memory().expect("db");
        conn.execute_batch(FIXTURE_SCHEMA).expect("schema");
        let columns: i64 = conn
            .query_row(
                "SELECT count(*) FROM pragma_table_info('messages_fts')",
                [],
                |r| r.get(0),
            )
            .expect("table_info");
        assert_eq!(
            BM25_WEIGHTS.split(',').count() as i64,
            columns,
            "every messages_fts column needs its own weight, in column order"
        );
    }

    /// ⚠ An unknown `is:` value matches NOTHING, never everything. Widening the
    /// result set past what was asked for is the direction that leaks mail into
    /// a view the user did not request.
    #[test]
    fn an_unknown_is_value_matches_nothing_not_everything() {
        let c = compile_at(&parse("is:banana"));
        assert!(c.sql.contains("WHERE 0"), "{}", c.sql);
    }

    #[test]
    fn negation_wraps_a_structured_clause() {
        let c = compile_at(&parse("-is:unread"));
        assert!(c.sql.contains("NOT ((m.flags & 1) = 0)"), "{}", c.sql);
    }

    /// ⚠⚠ **THE ROW THE RIG COST.** Every other test here searches for a whole
    /// word, so all of them passed while typing a partial one found nothing —
    /// and the empty state then blamed an unindexed store that was in fact
    /// fully indexed. A prefix query is what 06 §3.3's `prefix='2 3 4'` exists
    /// for, and nothing was asking for one.
    #[test]
    fn a_partial_word_is_a_prefix_query_so_search_works_while_typing() {
        let c = compile_at(&parse("Newslet"));
        assert_eq!(
            c.params,
            vec!["\"Newslet\"*".to_string()],
            "a term must be a PREFIX match or incremental search finds nothing"
        );
    }

    /// ⚠⚠ **THE DAY BOUNDARIES ARE COMPUTED BY SQLite AND CHECKED AGAINST IT.**
    /// Asserting on the generated string would only prove the string; these run
    /// the comparison against a fixture whose timestamps straddle midnight,
    /// which is the only thing that can catch an off-by-one day — the same
    /// class of bug `perturb-sync` S3 and S4 guard in lm-sync's own civil-date
    /// arithmetic, and the reason that arithmetic was not copied here.
    #[test]
    fn date_today_selects_exactly_the_days_mail() {
        let c = rusqlite::Connection::open_in_memory().expect("db");
        c.execute_batch(
            "CREATE TABLE messages (
               id INTEGER PRIMARY KEY, account_id INTEGER, date_received INTEGER,
               size_bytes INTEGER, flags INTEGER, is_vip INTEGER, has_attachments INTEGER);",
        )
        .expect("schema");
        // NOW is 2026-08-21T00:00:00Z. One second before the day starts, the
        // first second of it, the last second of it, and the first of the next.
        for (id, ts) in [(1, NOW - 1), (2, NOW), (3, NOW + 86_399), (4, NOW + 86_400)] {
            c.execute(
                "INSERT INTO messages VALUES (?1,1,?2,0,0,0,0)",
                rusqlite::params![id, ts],
            )
            .expect("insert");
        }
        let compiled = compile(&parse("date:today"), NOW);
        let params: Vec<&dyn rusqlite::ToSql> = compiled
            .params
            .iter()
            .map(|p| p as &dyn rusqlite::ToSql)
            .collect();
        let got: Vec<i64> = c
            .prepare(&compiled.sql)
            .expect("prepare")
            .query_map(params.as_slice(), |r| r.get(0))
            .expect("query")
            .map(|r| r.expect("row"))
            .collect();
        assert_eq!(
            got,
            vec![3, 2],
            "today must be half-open: the second before and the day after are excluded"
        );
    }

    /// ⚠ A range is inclusive of its LAST day, because that is what a user
    /// typing two dates means — which requires the upper bound to be the day
    /// after `b`.
    #[test]
    fn an_iso_range_includes_its_final_day() {
        let r = date_range("2026-01-01..2026-06-30", NOW).expect("range");
        assert_eq!(r.from_value, "2026-01-01 00:00:00");
        assert_eq!(r.to_value, "2026-06-30 00:00:00");
        assert_eq!(r.to_mods, ", '+1 day'");
    }

    #[test]
    fn a_single_iso_date_is_that_day_only() {
        let r = date_range("2026-03-04", NOW).expect("date");
        assert_eq!(r.from_value, "2026-03-04 00:00:00");
        assert_eq!(r.to_mods, ", '+1 day'");
    }

    /// ⚠⚠ An unparseable date matches NOTHING, never everything — the same
    /// direction as an unknown `is:` value, and for the same reason: widening
    /// past what was asked is what leaks mail into a view.
    #[test]
    fn an_unparseable_date_matches_nothing() {
        assert_eq!(date_range("banana", NOW), None);
        assert_eq!(date_range("2026-13-99x", NOW), None);
        let c = compile(&parse("date:banana"), NOW);
        assert!(c.sql.contains("WHERE 0"), "{}", c.sql);
    }

    /// ⚠ `date:` is structured, so it must not drag a query onto the index —
    /// which is empty on every store older than 2026-08-21.
    #[test]
    fn a_date_query_alone_does_not_touch_the_index() {
        assert!(!compile(&parse("date:today"), NOW).uses_index);
    }

    /// ⚠⚠ **THE ROW THE SCOPE CHIPS COST.** `account:` combined with a text
    /// term is what a scope chip produces, and no test did that until this one.
    /// With `?1` in the subquery the display-name arm silently compared against
    /// the FTS expression, so an account scope matched nothing unless the user
    /// had typed the account's email address.
    #[test]
    fn account_matches_by_display_name_even_alongside_a_text_term() {
        let c = rusqlite::Connection::open_in_memory().expect("db");
        c.execute_batch(
            "CREATE TABLE accounts (id INTEGER PRIMARY KEY, email TEXT, display_name TEXT);
             CREATE TABLE messages (
               id INTEGER PRIMARY KEY, account_id INTEGER, date_received INTEGER,
               size_bytes INTEGER, flags INTEGER, is_vip INTEGER, has_attachments INTEGER);
             INSERT INTO accounts VALUES (1, 'test@example.test', 'Recorded');
             INSERT INTO messages VALUES (1,1,10,0,0,0,0);",
        )
        .expect("fixture");
        // No FTS tables here: `account:` alone must stay structured.
        let compiled = compile(&parse("account:Recorded"), NOW);
        assert!(!compiled.uses_index);
        let params: Vec<&dyn rusqlite::ToSql> = compiled
            .params
            .iter()
            .map(|p| p as &dyn rusqlite::ToSql)
            .collect();
        let got: Vec<i64> = c
            .prepare(&compiled.sql)
            .expect("prepare")
            .query_map(params.as_slice(), |r| r.get(0))
            .expect("query")
            .map(|r| r.expect("row"))
            .collect();
        assert_eq!(
            got,
            vec![1],
            "an account must be findable by its display name"
        );
    }

    /// ⚠⚠ **THE SQL MUST ACTUALLY RUN.** Everything above asserts on strings,
    /// and a string that looks like SQL is exactly the thing SQLite rejects at
    /// runtime. This prepares each generated statement against the REAL schema,
    /// which is the only check that can tell a typo from a query.
    #[test]
    fn every_generated_statement_prepares_against_the_real_schema() {
        let c = rusqlite::Connection::open_in_memory().expect("memory db");
        c.execute_batch(FIXTURE_SCHEMA).expect("schema");

        for q in [
            "quarterly",
            "from:alex",
            "subject:\"quarterly figures\"",
            "is:unread",
            "is:flagged mailbox:Inbox",
            "account:a@b.test",
            "before:100 after:1",
            "larger:10 smaller:20",
            "has:attachment",
            "-is:unread",
            "from:alex quarterly is:unread",
            "to:ada cc:bob",
            "",
        ] {
            let compiled = compile_at(&parse(q));
            c.prepare(&compiled.sql).unwrap_or_else(|e| {
                panic!("query {q:?} produced invalid SQL: {e}\n{}", compiled.sql)
            });
        }
    }

    /// ⚠ And it must return the right rows, not merely parse. A store with one
    /// read and one unread message is the smallest fixture that can tell a
    /// working predicate from an inverted one.
    #[test]
    fn is_unread_selects_the_unread_message() {
        let c = rusqlite::Connection::open_in_memory().expect("memory db");
        // Message 1 has flags=0 (unread); message 2 has flags=1 (SEEN set).
        c.execute_batch(
            "CREATE TABLE messages (
               id INTEGER PRIMARY KEY, account_id INTEGER, date_received INTEGER,
               size_bytes INTEGER, flags INTEGER, is_vip INTEGER, has_attachments INTEGER);
             INSERT INTO messages VALUES (1,1,10,0,0,0,0);
             INSERT INTO messages VALUES (2,1,20,0,1,0,0);",
        )
        .expect("fixture");
        let compiled = compile_at(&parse("is:unread"));
        let got: Vec<i64> = c
            .prepare(&compiled.sql)
            .expect("prepare")
            .query_map([], |r| r.get(0))
            .expect("query")
            .map(|r| r.expect("row"))
            .collect();
        assert_eq!(
            got,
            vec![1],
            "is:unread must select the message with bit 0 clear"
        );
    }
}
