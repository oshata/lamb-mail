//! 03 §9 point 5's smart mailboxes — a saved search, re-run on open.
//!
//! ⚠⚠ `predicate` is the QUERY STRING, not 06 §3.7's JSON AST. Migration 0007
//! carries the full argument; the short form is that an AST is a second
//! representation of 04 §6.2's grammar, and this tree already pays for five
//! homes of one flag bitfield. The string re-parses through the same
//! `lm_search::parse` the search field uses, so there is one path from a saved
//! mailbox to SQL rather than two.

use rusqlite::{Connection, Result as SqlResult};

/// One saved search, as the sidebar needs it.
#[derive(serde::Serialize, Debug, Clone, PartialEq, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct SmartMailbox {
    pub id: i64,
    pub name: String,
    /// 04 §6.2 query text — what the user saw when they saved it.
    pub predicate: String,
    pub show_count: bool,
}

/// ⚠ 03 §215 puts Smart Mailboxes in their own sidebar section, so the order
/// is the section's order and `id` only breaks ties — two mailboxes saved with
/// the same `sort_order` must not swap places between two reads of the list.
pub fn list(conn: &Connection) -> SqlResult<Vec<SmartMailbox>> {
    let mut st = conn.prepare(
        "SELECT id, name, predicate, show_count FROM smart_mailboxes
          ORDER BY sort_order, id",
    )?;
    let rows = st.query_map([], |r| {
        Ok(SmartMailbox {
            id: r.get(0)?,
            name: r.get(1)?,
            predicate: r.get(2)?,
            show_count: r.get::<_, i64>(3)? != 0,
        })
    })?;
    rows.collect()
}

/// Saves `predicate` under `name`.
///
/// ⚠⚠ **AN EMPTY PREDICATE IS REFUSED.** `lm_search::parse("")` is a valid
/// query that matches EVERYTHING, so saving one produces a sidebar item named
/// "Unread from Alex" that shows the entire store. The search field can hold an
/// empty query harmlessly — it just lists mail — but a SAVED one is a lie with
/// a name on it.
///
/// ⚠ `now` is injected, as everything else with a clock in this tree is.
pub fn save(conn: &Connection, name: &str, predicate: &str, now: i64) -> Result<i64, String> {
    let name = name.trim();
    let predicate = predicate.trim();
    if name.is_empty() {
        return Err("a smart mailbox needs a name".into());
    }
    if predicate.is_empty() {
        return Err("an empty search matches every message — nothing to save".into());
    }
    // ⚠⚠ REFUSE A PREDICATE THE COMPILER WILL NOT USE. A query of only
    // unrecognised text parses to free text and works; but one whose every term
    // is dropped — `from:` with no value, say — compiles to a query matching
    // everything, which is the same lie as an empty one wearing a longer name.
    if lm_search::parse(predicate).terms.is_empty() {
        return Err("that search has no terms the index can use".into());
    }
    conn.execute(
        "INSERT INTO smart_mailboxes (name, predicate, sort_order, show_count, created_at)
         VALUES (?1, ?2, COALESCE((SELECT max(sort_order) + 1 FROM smart_mailboxes), 0), 1, ?3)",
        rusqlite::params![name, predicate, now],
    )
    .map_err(|e| {
        // ⚠ The UNIQUE index on `name` is a real user-facing case — "I already
        // have one called that" — not an internal failure, and it must not
        // reach the UI as a SQLite string.
        if e.to_string().contains("UNIQUE") {
            format!("a smart mailbox called \"{name}\" already exists")
        } else {
            e.to_string()
        }
    })?;
    Ok(conn.last_insert_rowid())
}

pub fn remove(conn: &Connection, id: i64) -> SqlResult<usize> {
    conn.execute("DELETE FROM smart_mailboxes WHERE id = ?1", [id])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::list::tests_support::store;

    const NOW: i64 = 1_787_270_400;

    #[test]
    fn a_saved_search_comes_back_as_the_text_that_was_saved() {
        let (_d, s) = store();
        let c = s.conn();
        save(c, "Unread from Alex", "from:alex is:unread", NOW).expect("save");
        let l = list(c).expect("list");
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].predicate, "from:alex is:unread");
        // ⚠ And it must still parse into terms — the whole reason a string is
        // stored instead of an AST is that this round trip is the guarantee.
        assert_eq!(lm_search::parse(&l[0].predicate).terms.len(), 2);
    }

    /// ⚠⚠ An empty search matches EVERYTHING. Saved under a name, it is a
    /// sidebar item that claims to be a filter and is not.
    #[test]
    fn an_empty_or_termless_search_is_refused() {
        let (_d, s) = store();
        let c = s.conn();
        // ⚠⚠ THE TWO REFUSALS SAY DIFFERENT THINGS, AND ASSERTING `is_err()`
        // COULD NOT TELL THEM APART. Measured 2026-08-26: with the
        // `predicate.is_empty()` branch replaced by `if false`, every assertion
        // in this test still passed — the termless check refuses `""` as well,
        // so the branch was live code that no control covered. What it uniquely
        // provides is the SENTENCE, and 03 §9 point 5's naming row renders that
        // sentence to the user verbatim. So the message is what gets asserted.
        let empty = save(c, "Everything", "", NOW).expect_err("empty must refuse");
        assert!(
            empty.contains("matches every message"),
            "an empty search must say so, not: {empty}"
        );
        let blank = save(c, "Everything", "   ", NOW).expect_err("blank must refuse");
        assert!(blank.contains("matches every message"), "{blank}");
        // `from:` with no value is DROPPED by the grammar, so this parses to
        // zero terms and would match the whole store.
        let termless = save(c, "Everything", "from:", NOW).expect_err("termless must refuse");
        assert!(
            termless.contains("no terms the index can use"),
            "a termless search must say so, not: {termless}"
        );
        assert!(save(c, "", "from:alex", NOW).is_err(), "a name is required");
        assert!(list(c).expect("list").is_empty());
    }

    /// ⚠ A duplicate name is a user-facing case, not a SQLite string.
    #[test]
    fn a_duplicate_name_is_reported_in_words_a_user_can_act_on() {
        let (_d, s) = store();
        let c = s.conn();
        save(c, "Alex", "from:alex", NOW).expect("first");
        let e = save(c, "Alex", "from:alexandra", NOW).expect_err("second must refuse");
        assert!(e.contains("already exists"), "{e}");
        assert!(
            !e.contains("UNIQUE"),
            "a SQLite constraint name reached the UI: {e}"
        );
    }

    /// ❗ The same search saved twice under two names is legitimate — a person
    /// does that — so `predicate` must NOT be unique.
    #[test]
    fn the_same_search_may_be_saved_under_two_names() {
        let (_d, s) = store();
        let c = s.conn();
        save(c, "Alex", "from:alex", NOW).expect("first");
        save(c, "Alex again", "from:alex", NOW).expect("second must be allowed");
        assert_eq!(list(c).expect("list").len(), 2);
    }

    /// ⚠ Order is `sort_order` then `id`, so two saved in the same breath do
    /// not swap between reads.
    #[test]
    fn the_list_order_is_stable() {
        let (_d, s) = store();
        let c = s.conn();
        for n in ["a", "b", "c"] {
            save(c, n, &format!("from:{n}"), NOW).expect("save");
        }
        let names = |l: Vec<SmartMailbox>| l.into_iter().map(|m| m.name).collect::<Vec<_>>();
        assert_eq!(names(list(c).expect("l")), vec!["a", "b", "c"]);
        assert_eq!(names(list(c).expect("l")), vec!["a", "b", "c"]);
    }

    #[test]
    fn removing_one_leaves_the_others() {
        let (_d, s) = store();
        let c = s.conn();
        let id = save(c, "a", "from:a", NOW).expect("save");
        save(c, "b", "from:b", NOW).expect("save");
        assert_eq!(remove(c, id).expect("remove"), 1);
        assert_eq!(list(c).expect("l").len(), 1);
    }
}
