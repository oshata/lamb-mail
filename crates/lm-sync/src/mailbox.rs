//! Mailbox discovery — `LIST` into 06 §3.1's `mailboxes` table.
//!
//! # ❗ What this closes
//!
//! `lm_imap::Session::list()` has existed and been proven since session 8, and
//! until 2026-08-20 its **only caller was an example**. Nothing in the product
//! wrote a `mailboxes` row: every `INSERT INTO mailboxes` in the tree was a
//! test, an example, or the `ingest_health_at` scratch probe.
//!
//! That made the whole sync path unreachable for a real account, quietly.
//! [`crate::driver::plan_mailbox`] resolves a watched path to a row id and
//! **skips** the mailbox when there is none — so an account created through
//! onboarding connected successfully, matched nothing, stored nothing, and
//! reported no error. ⚠ `add_account` told the user to *"run `--sync-once` to
//! populate them"*, which could never work: `--sync-once` calls `run_pass`,
//! and `run_pass` is the code doing the skipping.
//!
//! # The two halves, split like a pass
//!
//! [`plan`] is pure — `ListItem`s in, rows out, no store and no I/O — and
//! [`apply`] is the write. Same reason [`crate::driver`] splits: the
//! classification rules are where the quiet mistakes live and they should be
//! testable without a server or a database.
//!
//! # ⚠⚠ The upsert must not undo two things
//!
//! 1. **The user's role assignment.** 04 §2.2: *"The user's assignment always
//!    wins and is never overwritten by a later detection pass."* A rediscovery
//!    that re-derives `role` from the server would silently move the user's
//!    Sent folder back every time the app started.
//! 2. **The mailbox's sync state.** `uid_validity`, `uid_next` and
//!    `highest_modseq` live on this row, and discovery knows nothing about
//!    them. An upsert that rewrote the whole row would reset them to NULL,
//!    which [`crate::driver::load_state`] reads as "never synced" — making the
//!    next pass a full re-fetch of every message, every launch. ⚠ The `SET`
//!    list below is deliberately short for that reason; adding a column to it
//!    is a decision, not a tidy-up.
//!
//! # What is deliberately not here
//!
//! - **No hierarchy.** `mailboxes.parent_id` exists and stays NULL. The sidebar
//!   query in `lm-app` selects `name`, `path` and `role` and orders by
//!   `sort_order, path` — it renders a flat list, so a populated `parent_id`
//!   would be a column nothing reads, which is the empty-tables rule.
//! - **No deletion.** A mailbox that vanished server-side keeps its row.
//!   Removing it cascades into `message_mailboxes` and deletes the user's
//!   local copy of that mail, which is a deletion policy and not a discovery
//!   step — the same boundary [`crate::apply`] draws about `UIDVALIDITY`.
//! - **Only the first tier of 04 §2.2's precedence.** `SPECIAL-USE` is
//!   implemented; the Gmail `X-GM` tier and the localised-name table are not,
//!   so on a server advertising neither, every role is NULL and the sidebar
//!   shows plain folders. Named rather than approximated: a *wrong* Trash is
//!   worse than an unlabelled one.

use lm_imap::ListItem;

/// 06 §3.1's `role` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Inbox,
    Sent,
    Drafts,
    Trash,
    Junk,
    Archive,
    All,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Inbox => "inbox",
            Role::Sent => "sent",
            Role::Drafts => "drafts",
            Role::Trash => "trash",
            Role::Junk => "junk",
            Role::Archive => "archive",
            Role::All => "all",
        }
    }
}

/// 06 §3.1's `role_source` values — 04 §2.2's precedence, highest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoleSource {
    /// RFC 6154 attributes, and RFC 3501's `INBOX` — see [`classify`].
    SpecialUse,
    /// Gmail's `X-GM` folder attributes. ⚠ No producer here; see the module
    /// docs. The variant exists because the schema's vocabulary does.
    Gmail,
    /// The localised-name table. ⚠ No producer here either.
    Heuristic,
    /// The user said so. **Never written by discovery** — only read, to be
    /// preserved. See [`apply`].
    User,
}

impl RoleSource {
    pub fn as_str(self) -> &'static str {
        match self {
            RoleSource::SpecialUse => "special-use",
            RoleSource::Gmail => "gmail",
            RoleSource::Heuristic => "heuristic",
            RoleSource::User => "user",
        }
    }
}

/// One mailbox, ready to store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Discovered {
    /// 06 §3.1: *"full server path, wire form"*.
    ///
    /// ⚠⚠ The **wire** form, undecoded, because this is what gets sent back to
    /// the server in `SELECT` and what `sync_policy.watched` is matched
    /// against. Storing the decoded name here would make every non-ASCII
    /// mailbox unopenable — and would look completely correct in the sidebar.
    pub path: String,
    /// 06 §3.1: *"leaf name, decoded UTF-8"* — the last path segment, decoded.
    pub name: String,
    pub delimiter: Option<char>,
    pub role: Option<Role>,
    pub role_source: Option<RoleSource>,
}

/// A `LIST` entry that will not be stored, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rejected {
    pub raw: Vec<u8>,
    pub why: RejectWhy,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RejectWhy {
    /// `\Noselect` — a hierarchy node that cannot hold messages.
    ///
    /// ⚠ Skipped rather than stored, because there is **no column** recording
    /// selectability. Stored, it would appear in the sidebar as an ordinary
    /// folder that fails to open, and the failure would look like a sync bug
    /// rather than a mailbox that was never selectable.
    NotSelectable,
    /// The name could not be decoded — see [`lm_imap::Mutf7Error`].
    ///
    /// ⚠ Refused rather than stored with a lossy name, for the reason the
    /// decoder gives: this is a path, and a path that is wrong by one
    /// character is a mailbox that can never be opened.
    Undecodable(String),
    /// The wire form was not valid UTF-8, so it cannot be a TEXT column.
    ///
    /// ⚠ Distinct from `Undecodable`: modified UTF-7 is ASCII by construction,
    /// so this means the server sent raw 8-bit bytes without `UTF8=ACCEPT`.
    NonUtf8Path,
}

/// Classify one mailbox — 04 §2.2's precedence, as far as it is implemented.
///
/// ⚠⚠ **`INBOX` is tier one, not a heuristic.** RFC 3501 §5.1 makes `INBOX` a
/// protocol-mandated mailbox whose name is case-insensitive, so recognising it
/// is reading the standard rather than guessing from a name — which is what the
/// `Heuristic` tier means. A server that also tags it `\Inbox` gets the same
/// answer. Classifying it as `Heuristic` would make the sidebar's most
/// important row look like the least trustworthy one.
pub fn classify(item: &ListItem, path: &str) -> Option<(Role, RoleSource)> {
    if path.eq_ignore_ascii_case("INBOX") {
        return Some((Role::Inbox, RoleSource::SpecialUse));
    }
    let attr = item.special_use()?;
    let role = match attr.to_ascii_lowercase().as_str() {
        "\\sent" => Role::Sent,
        "\\drafts" => Role::Drafts,
        "\\trash" => Role::Trash,
        "\\junk" => Role::Junk,
        "\\archive" => Role::Archive,
        "\\all" => Role::All,
        // ⚠ `special_use` only returns the six it knows, so this is
        // unreachable today. Returning None rather than panicking: a server
        // adding a seventh RFC 6154 attribute must not take the app down.
        _ => return None,
    };
    Some((role, RoleSource::SpecialUse))
}

/// Turn a `LIST` response into rows. Pure: no store, no I/O, no clock.
///
/// `utf8_accept` is what the session negotiated — see
/// [`lm_imap::decode_name`] for why it cannot be sniffed.
pub fn plan(items: &[ListItem], utf8_accept: bool) -> (Vec<Discovered>, Vec<Rejected>) {
    let mut ok = Vec::new();
    let mut bad = Vec::new();

    for item in items {
        if item
            .attributes
            .iter()
            .any(|a| a.eq_ignore_ascii_case("\\Noselect"))
        {
            bad.push(Rejected {
                raw: item.name.clone(),
                why: RejectWhy::NotSelectable,
            });
            continue;
        }

        let Ok(path) = std::str::from_utf8(&item.name) else {
            bad.push(Rejected {
                raw: item.name.clone(),
                why: RejectWhy::NonUtf8Path,
            });
            continue;
        };
        let decoded = match lm_imap::decode_name(&item.name, utf8_accept) {
            Ok(d) => d,
            Err(e) => {
                bad.push(Rejected {
                    raw: item.name.clone(),
                    why: RejectWhy::Undecodable(e.to_string()),
                });
                continue;
            }
        };

        // The leaf, split on the server's delimiter. ⚠ Split on the DECODED
        // name, not the wire form: the delimiter is a character, and in the
        // wire form it could fall inside a Base64 run and split a name in half.
        let name = match item.delimiter {
            Some(d) => decoded.rsplit(d).next().unwrap_or(&decoded).to_string(),
            None => decoded.clone(),
        };
        let (role, role_source) = match classify(item, path) {
            Some((r, s)) => (Some(r), Some(s)),
            None => (None, None),
        };

        ok.push(Discovered {
            path: path.to_string(),
            name,
            delimiter: item.delimiter,
            role,
            role_source,
        });
    }
    (ok, bad)
}

/// What one discovery pass wrote.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stored {
    pub seen: usize,
    /// Rows that did not exist before this pass.
    pub created: usize,
    /// Rows whose `role` was left alone because the user had assigned it.
    pub user_roles_kept: usize,
}

/// Write discovered mailboxes — the write half, for one `write_blocking`
/// closure.
pub fn apply(
    conn: &rusqlite::Connection,
    account_id: i64,
    found: &[Discovered],
) -> Result<Stored, crate::SyncError> {
    let mut out = Stored {
        seen: found.len(),
        ..Default::default()
    };

    let mut existing =
        conn.prepare("SELECT id, role_source FROM mailboxes WHERE account_id = ?1 AND path = ?2")?;
    // ⚠⚠ THE `SET` LIST IS DELIBERATELY SHORT. `uid_validity`, `uid_next` and
    // `highest_modseq` are this row's sync state and discovery knows nothing
    // about them; rewriting them to NULL would make `load_state` report "never
    // synced" and re-fetch every message in the mailbox on every launch.
    //
    // ⚠⚠ And `role` is preserved when the user assigned it — 04 §2.2's
    // "the user's assignment always wins and is never overwritten by a later
    // detection pass". Done in SQL rather than by reading first and deciding in
    // Rust, so there is no window between the two.
    let mut upsert = conn.prepare(
        "INSERT INTO mailboxes (account_id, name, path, delimiter, role, role_source)
              VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(account_id, path) DO UPDATE SET
              name        = excluded.name,
              delimiter   = excluded.delimiter,
              role        = CASE WHEN mailboxes.role_source = 'user'
                                 THEN mailboxes.role ELSE excluded.role END,
              role_source = CASE WHEN mailboxes.role_source = 'user'
                                 THEN mailboxes.role_source ELSE excluded.role_source END",
    )?;

    for m in found {
        let prior: Option<(i64, Option<String>)> = existing
            .query_row(rusqlite::params![account_id, &m.path], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .ok();
        match &prior {
            None => out.created += 1,
            Some((_, Some(src))) if src == RoleSource::User.as_str() => out.user_roles_kept += 1,
            Some(_) => {}
        }

        upsert.execute(rusqlite::params![
            account_id,
            &m.name,
            &m.path,
            m.delimiter.map(|d| d.to_string()),
            m.role.map(Role::as_str),
            m.role_source.map(RoleSource::as_str),
        ])?;
    }
    Ok(out)
}

// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn item(name: &str, attrs: &[&str], delim: Option<char>) -> ListItem {
        ListItem {
            attributes: attrs.iter().map(|s| s.to_string()).collect(),
            delimiter: delim,
            name: name.as_bytes().to_vec(),
        }
    }

    /// ⚠ A REAL store, for the reason `lm-ingest` gives: a hand-rolled fixture
    /// schema is a second copy of 06 §3 that drifts from the migrations.
    ///
    /// ⚠ Returns the `TempDir` alongside the `Store` because `Store::conn`
    /// borrows, and the directory is deleted on drop — the same shape
    /// `tests/end_to_end.rs` uses.
    fn store() -> (tempfile::TempDir, lm_store::Store) {
        let dir = tempfile::tempdir().expect("tempdir");
        let s = lm_store::Store::open(dir.path().join("s.db")).expect("store");
        s.conn()
            .execute_batch(
                "INSERT INTO accounts
                   (id, uuid, display_name, email, kind, protocol_config, secret_handle,
                    sync_policy, state, created_at, updated_at)
                 VALUES (1, 'u', 'A', 'a@example.com', 'imap', '{}', 'h', '{}', '{}', 0, 0);",
            )
            .expect("account");
        (dir, s)
    }

    #[test]
    fn inbox_is_tier_one_and_case_insensitive() {
        let (ok, _) = plan(&[item("inBOx", &[], Some('/'))], false);
        assert_eq!(ok[0].role, Some(Role::Inbox));
        assert_eq!(
            ok[0].role_source,
            Some(RoleSource::SpecialUse),
            "INBOX is mandated by RFC 3501, not guessed from its name"
        );
    }

    #[test]
    fn rfc_6154_attributes_map_to_roles() {
        let items = [
            item("Sent", &["\\Sent"], Some('/')),
            item("Bin", &["\\Trash"], Some('/')),
            item("Spam", &["\\Junk"], Some('/')),
            item("Old", &["\\Archive"], Some('/')),
            item("D", &["\\Drafts"], Some('/')),
            item("Everything", &["\\All"], Some('/')),
        ];
        let (ok, bad) = plan(&items, false);
        assert!(bad.is_empty());
        let roles: Vec<_> = ok.iter().map(|m| m.role).collect();
        assert_eq!(
            roles,
            vec![
                Some(Role::Sent),
                Some(Role::Trash),
                Some(Role::Junk),
                Some(Role::Archive),
                Some(Role::Drafts),
                Some(Role::All),
            ]
        );
    }

    /// ⚠ A folder with no attribute gets NO role rather than a guessed one.
    /// The localised-name tier is not implemented, and a wrongly-labelled Trash
    /// is worse than an unlabelled folder.
    #[test]
    fn an_unattributed_folder_gets_no_role_rather_than_a_guess() {
        let (ok, _) = plan(&[item("Papierkorb", &[], Some('/'))], false);
        assert_eq!(ok[0].role, None);
        assert_eq!(ok[0].role_source, None);
    }

    /// ⚠⚠ THE PATH IS THE WIRE FORM AND THE NAME IS DECODED. Storing the
    /// decoded name as the path makes every non-ASCII mailbox unopenable while
    /// looking perfectly correct in the sidebar.
    #[test]
    fn the_path_stays_on_the_wire_and_only_the_leaf_is_decoded() {
        // "Ren&AOk-" is "René"; see lm_imap::mutf7.
        let (ok, _) = plan(&[item("Parent/Ren&AOk-", &[], Some('/'))], false);
        assert_eq!(ok[0].path, "Parent/Ren&AOk-", "the path was decoded");
        assert_eq!(ok[0].name, "Ren\u{00E9}", "the leaf was not decoded");
    }

    /// ⚠ The leaf is split on the DECODED name. Splitting the wire form could
    /// cut inside a Base64 run — the delimiter character can appear there.
    #[test]
    fn the_leaf_is_split_after_decoding_not_before() {
        // U+002F-free check: the decoded form is "a/b" only after decoding.
        // "&AC8-" is U+002F '/', so the wire form has no literal '/' at all.
        let (ok, _) = plan(&[item("x&AC8-y", &[], Some('/'))], false);
        assert_eq!(ok[0].path, "x&AC8-y");
        assert_eq!(
            ok[0].name, "y",
            "the delimiter inside the encoded run should split the decoded name"
        );
    }

    /// ⚠ `\Noselect` is skipped, not stored: there is no column for
    /// selectability, so a stored one is a sidebar folder that fails to open.
    #[test]
    fn a_noselect_node_is_skipped_and_named() {
        let (ok, bad) = plan(&[item("Archive", &["\\Noselect"], Some('/'))], false);
        assert!(ok.is_empty());
        assert_eq!(bad[0].why, RejectWhy::NotSelectable);
    }

    #[test]
    fn an_undecodable_name_is_refused_rather_than_stored_lossily() {
        let (ok, bad) = plan(&[item("bad&AOk", &[], Some('/'))], false);
        assert!(ok.is_empty());
        assert!(matches!(bad[0].why, RejectWhy::Undecodable(_)), "{bad:?}");
    }

    #[test]
    fn rows_are_written_and_are_idempotent() {
        let (_dir, st) = store();
        let conn = st.conn();
        let (found, _) = plan(
            &[
                item("INBOX", &[], Some('/')),
                item("Sent", &["\\Sent"], Some('/')),
            ],
            false,
        );
        let first = apply(conn, 1, &found).expect("apply");
        assert_eq!((first.seen, first.created), (2, 2));

        let again = apply(conn, 1, &found).expect("apply again");
        assert_eq!(again.created, 0, "a second pass created duplicate rows");

        let n: i64 = conn
            .query_row("SELECT count(*) FROM mailboxes", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 2);
    }

    /// ⚠⚠ 04 §2.2: "The user's assignment always wins and is never overwritten
    /// by a later detection pass." Without this, the user's Sent folder moves
    /// back every time the app starts.
    #[test]
    fn a_user_assigned_role_survives_rediscovery() {
        let (_dir, st) = store();
        let conn = st.conn();
        let (found, _) = plan(&[item("Archive", &["\\Archive"], Some('/'))], false);
        apply(conn, 1, &found).expect("first");

        // The user reassigns it.
        conn.execute(
            "UPDATE mailboxes SET role = 'sent', role_source = 'user' WHERE path = 'Archive'",
            [],
        )
        .unwrap();

        let again = apply(conn, 1, &found).expect("rediscover");
        assert_eq!(again.user_roles_kept, 1);
        let (role, src): (String, String) = conn
            .query_row(
                "SELECT role, role_source FROM mailboxes WHERE path = 'Archive'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            (role.as_str(), src.as_str()),
            ("sent", "user"),
            "discovery overwrote the user's own role assignment"
        );
    }

    /// ⚠⚠ THE ONE THAT COSTS MOST IF IT REGRESSES. Discovery must not touch a
    /// mailbox's sync state: rewriting `uid_validity`/`uid_next` to NULL makes
    /// `load_state` report "never synced", so every launch re-fetches every
    /// message in the mailbox — with no error anywhere.
    #[test]
    fn rediscovery_does_not_reset_the_mailboxs_sync_state() {
        let (_dir, st) = store();
        let conn = st.conn();
        let (found, _) = plan(&[item("INBOX", &[], Some('/'))], false);
        apply(conn, 1, &found).expect("first");
        conn.execute(
            "UPDATE mailboxes SET uid_validity = 42, uid_next = 99, highest_modseq = 7
              WHERE path = 'INBOX'",
            [],
        )
        .unwrap();

        apply(conn, 1, &found).expect("rediscover");

        let got: (Option<i64>, Option<i64>, Option<i64>) = conn
            .query_row(
                "SELECT uid_validity, uid_next, highest_modseq FROM mailboxes WHERE path='INBOX'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            got,
            (Some(42), Some(99), Some(7)),
            "discovery reset the mailbox's sync state — every launch would re-fetch everything"
        );
    }

    /// ⚠ The whole point: after discovery, `driver::plan_mailbox` can resolve a
    /// watched path. Before this module it returned None for every real
    /// account, so `run_pass` skipped every mailbox and stored nothing.
    #[test]
    fn after_discovery_the_driver_can_resolve_a_watched_path() {
        let (_dir, st) = store();
        let conn = st.conn();
        assert!(
            crate::driver::plan_mailbox(conn, 1, "INBOX", 0)
                .unwrap()
                .is_none(),
            "precondition: nothing resolves before discovery"
        );
        let (found, _) = plan(&[item("INBOX", &[], Some('/'))], false);
        apply(conn, 1, &found).expect("apply");
        assert!(
            crate::driver::plan_mailbox(conn, 1, "INBOX", 0)
                .unwrap()
                .is_some(),
            "the watched path still does not resolve after discovery"
        );
    }
}
