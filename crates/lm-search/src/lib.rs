//! 04 §6.2's query grammar — the token language, and nothing else.
//!
//! # What this crate is for
//!
//! `field:value quoted -negated free text` is what 03 §9's search field emits
//! and what FR-4.7 specifies. Turning that string into an AST is a pure
//! function: no store, no SQLite, no clock, no network. Keeping it in its own
//! dependency-free crate is what makes every rule below a microsecond unit test
//! instead of a fixture.
//!
//! ⚠ **The SQL compiler is deliberately NOT here.** It needs `rusqlite` and the
//! schema, and it belongs beside the store. What crosses that boundary is this
//! AST, which is plain data.
//!
//! # ⚠⚠ What a caller must know before showing results to anyone
//!
//! **Migration 0005 rebuilt `messages_fts` and could not do so without emptying
//! it.** `content=''` means the index holds the only copy of the tokens, and
//! `messages` has no column they come from, so every store that existed before
//! 2026-08-21 has its mail and **no index**. New mail is indexed normally.
//! A search UI shipped on top of that returns nothing for old mail and looks
//! like a broken query rather than a missing backfill. See 06 §4 and
//! `migration_0005_leaves_the_existing_index_empty`, which goes red the day a
//! backfill lands.

#![forbid(unsafe_code)]

mod compile;
pub use compile::{compile, Compiled};

/// Which column or attribute a term is scoped to — 04 §6.2's `field`.
///
/// ⚠ An unknown field is NOT an error and NOT silently dropped: `foo:bar`
/// becomes free text `foo:bar`. A search box that refuses to search because the
/// user typed a colon is worse than one that looks for the literal string, and
/// silently dropping the term would return results that contradict what is on
/// screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    From,
    To,
    Cc,
    Subject,
    Body,
    Mailbox,
    Account,
    /// `has:attachment` and friends.
    Has,
    /// `is:unread`, `is:flagged`, …
    Is,
    /// `filename:report` — 03 §9's Attachments group.
    ///
    /// ⚠⚠ THE ONLY FIELD THAT QUERIES A TABLE OTHER THAN `messages` OR THE
    /// INDEX. It matches `message_parts.filename`, because that is where a
    /// filename lives: 04 §172 indexes attachment TEXT into `attachment_text`
    /// and the queue also folds filenames in, but that is a full-text match on
    /// tokenised words — `filename:q3-results` should find `q3-results.xlsx`
    /// as a NAME, not as a word that happens to appear somewhere.
    /// ⚠ Deliberately NOT `is_full_text`: routing it through FTS would return
    /// nothing on every store older than 2026-08-21, whose index is empty.
    Filename,
    Date,
    Before,
    After,
    Larger,
    Smaller,
}

impl Field {
    /// ⚠ ASCII-case-insensitive: `From:` and `from:` are the same field, which
    /// is what a user who capitalised the start of the box expects.
    fn parse(s: &str) -> Option<Field> {
        Some(match s.to_ascii_lowercase().as_str() {
            "from" => Field::From,
            "to" => Field::To,
            "cc" => Field::Cc,
            "subject" => Field::Subject,
            "body" => Field::Body,
            "mailbox" => Field::Mailbox,
            "account" => Field::Account,
            "has" => Field::Has,
            "is" => Field::Is,
            // ⚠ `filename` and `file`, because both are what people type. Not
            // `name`, which reads as a person's.
            "filename" | "file" => Field::Filename,
            "date" => Field::Date,
            "before" => Field::Before,
            "after" => Field::After,
            "larger" => Field::Larger,
            "smaller" => Field::Smaller,
            _ => return None,
        })
    }

    /// Whether this field is matched through FTS5 or through a column on
    /// `messages`.
    ///
    /// ⚠⚠ This is the split 04 §6.2 relies on for *"structured-only queries
    /// skip FTS entirely and use covering indices"*. A query of `is:unread`
    /// alone must never touch the index — not as an optimisation, but because
    /// **the index is empty on every store older than 2026-08-21**, so routing
    /// a structured query through it would return nothing and look like a bug.
    pub fn is_full_text(self) -> bool {
        matches!(
            self,
            Field::From | Field::To | Field::Cc | Field::Subject | Field::Body
        )
    }
}

/// One term of a query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Term {
    /// Free text, matched across the indexed columns.
    Text(String),
    /// `field:value`.
    Field { field: Field, value: String },
}

/// A parsed query — 04 §6.2's `query := term*`.
///
/// ⚠ Terms are conjunctive. FR-4.7 gives no `OR`, and inventing one would make
/// the pill UI in 03 §9 ambiguous: a row of chips reads as "all of these".
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Query {
    pub terms: Vec<(bool, Term)>,
}

impl Query {
    /// True when nothing in this query needs the full-text index.
    ///
    /// ⚠ An EMPTY query answers `true`: it selects everything and must not be
    /// sent to `MATCH`, which would refuse an empty pattern.
    pub fn is_structured_only(&self) -> bool {
        self.terms.iter().all(|(_, t)| match t {
            Term::Text(_) => false,
            Term::Field { field, .. } => !field.is_full_text(),
        })
    }

    /// The terms that need FTS, in order.
    pub fn full_text_terms(&self) -> impl Iterator<Item = (bool, &Term)> {
        self.terms.iter().filter_map(|(neg, t)| match t {
            Term::Text(_) => Some((*neg, t)),
            Term::Field { field, .. } if field.is_full_text() => Some((*neg, t)),
            _ => None,
        })
    }
}

/// Parse 04 §6.2's grammar.
///
/// ⚠⚠ **This never fails.** Every byte a user can type is a valid query,
/// because the alternative is a search box that refuses to search. A malformed
/// `from:` with no value is dropped rather than treated as free text `from:` —
/// see `a_field_with_no_value_is_dropped_not_searched_for`.
pub fn parse(input: &str) -> Query {
    let mut terms = Vec::new();
    for (negated, raw) in split_terms(input) {
        if raw.is_empty() {
            continue;
        }
        match split_field(&raw) {
            // ⚠ A quoted value keeps its spaces: `subject:"quarterly figures"`
            // is one term, not two.
            Some((field, value)) if !value.is_empty() => {
                terms.push((negated, Term::Field { field, value }))
            }
            // `from:` with nothing after it. Dropping it is the honest reading:
            // the user is mid-typing, and searching for the literal "from:"
            // would return nothing and look like a failure.
            Some((_, _)) => {}
            None => terms.push((negated, Term::Text(raw))),
        }
    }
    Query { terms }
}

/// Split on whitespace, honouring double quotes and a leading `-`.
fn split_terms(input: &str) -> Vec<(bool, String)> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut negated = false;
    let mut fresh = true;

    for c in input.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                fresh = false;
            }
            // ⚠ Only a `-` at the START of a term negates. `well-known` and
            // `from:a-b@c` keep their hyphens, which is the overwhelmingly
            // common case in mail.
            '-' if fresh && !quoted => {
                negated = true;
                fresh = false;
            }
            c if c.is_whitespace() && !quoted => {
                if !cur.is_empty() {
                    out.push((negated, std::mem::take(&mut cur)));
                }
                negated = false;
                fresh = true;
            }
            c => {
                cur.push(c);
                fresh = false;
            }
        }
    }
    if !cur.is_empty() {
        out.push((negated, cur));
    }
    out
}

/// `field:value` → `(Field, value)`, or `None` when the prefix is not a known
/// field.
fn split_field(raw: &str) -> Option<(Field, String)> {
    let (name, rest) = raw.split_once(':')?;
    let field = Field::parse(name)?;
    Some((field, rest.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(field: Field, v: &str) -> (bool, Term) {
        (
            false,
            Term::Field {
                field,
                value: v.into(),
            },
        )
    }
    fn t(v: &str) -> (bool, Term) {
        (false, Term::Text(v.into()))
    }

    #[test]
    fn free_text_is_free_text() {
        assert_eq!(
            parse("quarterly figures").terms,
            vec![t("quarterly"), t("figures")]
        );
    }

    #[test]
    fn a_field_becomes_a_field_term() {
        assert_eq!(parse("from:alex").terms, vec![f(Field::From, "alex")]);
    }

    #[test]
    fn fields_are_case_insensitive() {
        assert_eq!(parse("From:alex").terms, vec![f(Field::From, "alex")]);
        assert_eq!(parse("SUBJECT:x").terms, vec![f(Field::Subject, "x")]);
    }

    /// ⚠⚠ A search box that refuses to search is worse than one that looks for
    /// the literal string. `foo:bar` is not a field, so it is free text — NOT
    /// an error and NOT silently dropped, which would return results that
    /// contradict what the user can see they typed.
    #[test]
    fn an_unknown_field_is_free_text_not_an_error() {
        assert_eq!(parse("foo:bar").terms, vec![t("foo:bar")]);
    }

    /// ⚠ Mid-typing. Searching for the literal "from:" would return nothing and
    /// read as a failed search rather than an unfinished one.
    #[test]
    fn a_field_with_no_value_is_dropped_not_searched_for() {
        assert_eq!(parse("from:").terms, vec![]);
        assert_eq!(parse("from: alex").terms, vec![t("alex")]);
    }

    #[test]
    fn a_quoted_value_keeps_its_spaces() {
        assert_eq!(
            parse("subject:\"quarterly figures\"").terms,
            vec![f(Field::Subject, "quarterly figures")]
        );
    }

    #[test]
    fn quoted_free_text_is_one_term() {
        assert_eq!(
            parse("\"quarterly figures\"").terms,
            vec![t("quarterly figures")]
        );
    }

    #[test]
    fn a_leading_minus_negates() {
        assert_eq!(
            parse("-from:alex").terms,
            vec![(
                true,
                Term::Field {
                    field: Field::From,
                    value: "alex".into()
                }
            )]
        );
        assert_eq!(
            parse("-spam").terms,
            vec![(true, Term::Text("spam".into()))]
        );
    }

    /// ⚠⚠ **ONLY A LEADING `-` NEGATES.** Hyphens are everywhere in mail —
    /// `well-known`, `mailing-list`, and every address of the form `a-b@c`. A
    /// parser that treated any `-` as negation would quietly invert the most
    /// ordinary searches there are.
    #[test]
    fn an_interior_hyphen_is_not_negation() {
        assert_eq!(parse("well-known").terms, vec![t("well-known")]);
        assert_eq!(
            parse("from:a-b@c.test").terms,
            vec![f(Field::From, "a-b@c.test")]
        );
    }

    #[test]
    fn fields_and_free_text_mix() {
        assert_eq!(
            parse("from:alex quarterly is:unread").terms,
            vec![
                f(Field::From, "alex"),
                t("quarterly"),
                f(Field::Is, "unread")
            ]
        );
    }

    /// ⚠⚠ **THE SPLIT THAT KEEPS AN EMPTY INDEX FROM LOOKING LIKE A BUG.**
    /// 04 §6.2 says structured-only queries skip FTS and use covering indices.
    /// That is not merely an optimisation here: `messages_fts` is EMPTY on
    /// every store older than 2026-08-21, so routing `is:unread` through
    /// `MATCH` would return nothing at all.
    #[test]
    fn a_structured_only_query_does_not_need_the_index() {
        assert!(parse("is:unread mailbox:Inbox").is_structured_only());
        assert!(parse("has:attachment").is_structured_only());
        assert!(!parse("quarterly").is_structured_only());
        assert!(!parse("subject:quarterly").is_structured_only());
        assert!(!parse("is:unread quarterly").is_structured_only());
    }

    /// ⚠ An EMPTY query selects everything and must not reach `MATCH`, which
    /// refuses an empty pattern.
    #[test]
    fn an_empty_query_is_structured_only() {
        assert!(parse("").is_structured_only());
        assert!(parse("   ").is_structured_only());
        assert_eq!(parse("").terms, vec![]);
    }

    #[test]
    fn full_text_terms_are_the_ones_the_index_sees() {
        let q = parse("from:alex is:unread quarterly");
        let got: Vec<_> = q.full_text_terms().map(|(_, t)| t.clone()).collect();
        assert_eq!(
            got,
            vec![
                Term::Field {
                    field: Field::From,
                    value: "alex".into()
                },
                Term::Text("quarterly".into())
            ],
            "is:unread is structured and must not reach the index"
        );
    }

    /// ⚠ Whitespace of every kind, and repeated. A search field pastes tabs and
    /// newlines more often than anyone expects.
    #[test]
    fn runs_of_whitespace_do_not_produce_empty_terms() {
        assert_eq!(parse("  a \t\n b  ").terms, vec![t("a"), t("b")]);
    }
}
