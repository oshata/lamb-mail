//! 03 §223's account status — *"a status dot: syncing, error, offline. Clicking
//! the error dot opens the account's error detail, not settings."*
//!
//! ❗ **The dot existed in the mock and not in the product.** `Sidebar.tsx`
//! carried a `status` field and three CSS classes from the day the shell was
//! built, and the store-backed branch — the one a user with a real account
//! sees — rendered a bare heading with no dot at all. `tsc` was clean and the
//! matrix was 74/74 throughout, which is 03 §14's onboarding lesson exactly:
//! neither instrument looks at the screen.
//!
//! # ⚠⚠ A COMMAND, NOT AN EVENT, AND THAT IS WHAT MAKES IT BUILDABLE NOW
//!
//! 02 §5 says *"the UI subscribes; it never polls"*, and when this module was
//! written the sidebar's other missing half — `sync:progress` — was blocked on
//! a real architectural problem: `sync_engine::start_or_restart` runs before
//! `tauri::Builder`, so there was no `AppHandle` to `emit` through.
//!
//! ✅ **THAT BLOCKER IS GONE — `sync:progress` SHIPPED 2026-08-21**, and this
//! paragraph went on calling it "blocked for four sessions" until 2026-08-28.
//! ⚠ Corrected rather than deleted, because the rot is the lesson: the sentence
//! was accurate the day it was written and became a claim about a feature that
//! had since landed, in a file nobody had reason to reopen. `sync_engine`'s
//! `Sink::Waiting` is how the handle problem was actually solved.
//!
//! ⚠ That blocker was about **emitting**. This reads. Account status lives in
//! `accounts.state`, which the engine already writes through the store, so the
//! UI can ask for it without anything being pushed — and the question that has
//! stalled progress events does not have to be settled first.
//!
//! ⚠ The cost, stated rather than glossed: a status change is not seen until
//! something asks. For `Auth::Expired` that is the right trade — it is a state
//! an account stays in until a human acts, not a thing that ticks. **It is the
//! wrong trade for `sync:progress`**, which is why this is not a precedent for
//! polling that, and 02 §5 is not being reinterpreted here.
//!
//! # ⚠ Why `error` is not simply "there is a `last_error`"
//!
//! ⚠⚠ **THIS PARAGRAPH SAID THE OPPOSITE OF THE TRUTH UNTIL 2026-08-27**, and
//! the correction matters more than the original claim did. It read:
//! *"`AccountState::last_error` is set by transient faults too — a network that
//! was down, a keyring that was locked."*
//!
//! It is not. `last_error` has exactly ONE writer —
//! [`lm_sync::Account::set_auth_expired`] — and that fires only for
//! `CredentialError::NeedsReconsent`, the durable user-must-act case. A network
//! that was down and a keyring that was locked write **nothing**. Measured: a
//! probe account failing fifteen times in twenty seconds left `accounts.state`
//! as `{}`.
//!
//! ❗ The CONCLUSION below was right and its REASON was inverted, which is the
//! more dangerous shape: rendering a red dot for transient faults would make the
//! sidebar cry wolf and teach the user to ignore the one state that needs them,
//! and [`AccountStatus::needs_reconsent`] is the durable one and the only thing
//! that lights `error` here. But that safety is currently a PROPERTY OF THE
//! FIELD BEING EMPTY, not of this decision — so anything that starts populating
//! `last_error` on transient faults silently changes what the sidebar means.
//!
//! ⚠ The consequence today: [`AccountStatus`]'s `detail` is
//! `state.last_error.clone()`, so it is `None` for **every** transient failure.
//! An account failing continuously has nothing to show in the sidebar, and
//! nothing logs it either.

use serde::Serialize;

/// What the dot shows — 03 §223's three states.
#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub enum DotState {
    /// The account is being polled and nothing is wrong.
    Syncing,
    /// The account needs the user before it can sync again.
    Error,
    /// The account is disabled, so nothing is polling it.
    ///
    /// ⚠ NOT "the network is down". This process does not know that, and a dot
    /// that claimed to would be wrong most of the time it was shown.
    Offline,
}

/// What removing an account would delete from THIS MACHINE — 03 §11's Accounts
/// pane names these in the confirmation.
///
/// ⚠⚠ **LOCAL COUNTS. NOTHING HERE DESCRIBES THE SERVER.** The sentence the
/// user reads is "this many copies stored on this computer", and the mail on
/// the server is untouched by the removal these numbers describe.
#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct AccountFootprint {
    pub messages: i64,
    pub mailboxes: i64,
}

impl From<lm_sync::setup::Footprint> for AccountFootprint {
    fn from(f: lm_sync::setup::Footprint) -> Self {
        Self {
            messages: f.messages,
            mailboxes: f.mailboxes,
        }
    }
}

/// One account, as the sidebar needs it.
#[derive(Serialize, Debug, Clone, PartialEq, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct AccountStatus {
    pub id: i64,
    /// What the sidebar heading says, so the UI can match a status to a
    /// section without a second lookup.
    pub display_name: String,
    pub email: String,
    pub state: DotState,
    /// `accounts.enabled`, carried RAW rather than left to be read back out of
    /// [`Self::state`].
    ///
    /// ⚠⚠ **[`DotState`] CANNOT ANSWER THIS AND MUST NOT BE ASKED TO.**
    /// `state_of` collapses two independent facts into 03 §223's three dots and
    /// resolves the collision in `error`'s favour on purpose — so an account
    /// that is BOTH disabled and expired reports `Error`, not `Offline`. A
    /// Settings pane deriving "is this off?" from the dot would offer *Disable*
    /// on an account that is already disabled, for exactly the accounts whose
    /// owner is most likely to be in there fixing something.
    ///
    /// ⚠ The dot is right to collapse them; the collapse is just lossy, and the
    /// management surface is where the loss matters.
    pub enabled: bool,
    /// True when 10 §2.3's `Auth::Expired` marker is set — the one state a
    /// re-consent can clear.
    pub needs_reconsent: bool,
    /// ⚠ The provider's own code where there is one. `invalid_grant` is the
    /// difference between *"you revoked this"* and *"we are misconfigured"*,
    /// and 03 §223 opens *"the account's error detail"*, which is this.
    pub detail: Option<String>,
    /// When the account was first marked, epoch seconds.
    ///
    /// ⚠ FIRST, not latest — `Account::set_auth_expired` keeps the earliest on
    /// purpose, so "expired since" does not creep forward every time it is
    /// looked at.
    pub since: Option<i64>,
    /// 04 §2.5's IDLE watcher has failed repeatedly for this account.
    ///
    /// ⚠⚠ **DELIBERATELY NOT A [`DotState`], AND NOT IN [`Self::detail`].**
    /// 03 §223 specifies three dot states and this is none of them: the account
    /// is still being polled on its interval, so `Syncing` is TRUE and `Error`
    /// — which means *"needs the user"* — would be a lie that trains people to
    /// ignore the one state that does need them.
    /// ⚠ And `detail` is rendered by `AccountError.tsx` as *"Reported by the
    /// provider"*. An IDLE socket that died is not something the provider
    /// reported; putting it there would attribute our own network failure to
    /// the server on the screen a user opens to find out what went wrong.
    ///
    /// ⚠ False until a watcher has failed TWICE in a row — see
    /// `crate::watch_health`. A single blip must not light anything.
    /// ⚠ Also false when nothing is known: "we have not looked" and "it is
    /// broken" are different, and only one of them should show.
    pub push_broken: bool,
    /// Why the watcher last failed, when [`Self::push_broken`].
    ///
    /// ⚠ OURS, not the provider's — which is exactly why it is a separate
    /// field from `detail` rather than sharing it.
    pub push_detail: Option<String>,
    /// When the current failing streak began, epoch seconds. FIRST, not latest,
    /// for the same reason [`Self::since`] is.
    pub push_since: Option<i64>,
}

/// Every account's status, ordered by id so the sidebar does not reshuffle.
///
/// ⚠⚠ **Queries the table directly rather than through
/// `Account::load_all`, and that is not a shortcut.** `load_all` selects
/// `WHERE enabled = 1` — it is the driver's view, and the driver has no
/// business with an account it will not poll. Reading through it here would
/// make [`DotState::Offline`] **unreachable**: a disabled account would simply
/// not appear, and the sidebar would show nothing where 03 §223 specifies a
/// grey outline. `a_disabled_account_is_offline` is what said so.
///
/// ⚠ `AccountState` is deserialised with `lm-sync`'s own type rather than by
/// reading fields out of the JSON here. The meaning of `auth_expired_at` — set
/// once, earliest wins — lives with the code that writes it, and a second
/// reader that reimplemented it would be free to disagree.
pub fn load(conn: &rusqlite::Connection) -> Result<Vec<AccountStatus>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT id, display_name, email, enabled, state
               FROM accounts
              ORDER BY id",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, String>(4)?,
            ))
        })
        .map_err(|e| e.to_string())?;

    // ⚠ Taken ONCE, before the loop, so every account in one response is judged
    // against the same instant. Sampling per row would let two accounts in the
    // same sidebar disagree about whether a watcher that just reconnected is
    // broken.
    let health = crate::watch_health::snapshot();

    let mut out = Vec::new();
    for row in rows {
        let (id, display_name, email, enabled, state) = row.map_err(|e| e.to_string())?;
        // ⚠ A `state` this build cannot parse is not a reason to hide the
        // account. `Default` means "nothing is known to be wrong", which is
        // the same thing an empty `{}` means — and every account row written
        // before `auth_expired_at` existed carries exactly that.
        let state: lm_sync::account::AccountState =
            serde_json::from_str(&state).unwrap_or_default();
        let needs_reconsent = state.auth_expired_at.is_some();
        out.push(AccountStatus {
            id,
            display_name,
            email,
            state: state_of(needs_reconsent, enabled != 0),
            enabled: enabled != 0,
            needs_reconsent,
            detail: state.last_error.clone(),
            since: state.auth_expired_at,
            // ⚠ `unwrap_or_default` means an account with no watcher entry
            // reports healthy — see `crate::watch_health` on why "we have not
            // looked" must not light an indicator.
            push_broken: health.get(&id).map(|h| h.is_broken()).unwrap_or(false),
            push_detail: health
                .get(&id)
                .filter(|h| h.is_broken())
                .and_then(|h| h.detail.clone()),
            push_since: health
                .get(&id)
                .filter(|h| h.is_broken())
                .and_then(|h| h.since),
        });
    }
    Ok(out)
}

/// ⚠⚠ Order matters: an account that is BOTH disabled and expired shows
/// `error`, not `offline`. Disabled is a thing the user did on purpose and can
/// undo; expired is a thing that happened to them and needs an action they have
/// not been told about yet. Showing the reversible one would hide the other.
fn state_of(needs_reconsent: bool, enabled: bool) -> DotState {
    if needs_reconsent {
        DotState::Error
    } else if !enabled {
        DotState::Offline
    } else {
        DotState::Syncing
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lm_sync::account::Account;

    fn store() -> (tempfile::TempDir, lm_store::Store) {
        let d = tempfile::tempdir().expect("tempdir");
        let s = lm_store::Store::open(d.path().join("store.db")).expect("store");
        (d, s)
    }

    fn seed(conn: &rusqlite::Connection, id: i64, email: &str, enabled: i64) {
        conn.execute(
            "INSERT INTO accounts
               (id, uuid, display_name, email, kind, protocol_config, secret_handle,
                sync_policy, enabled, state, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, 'imap',
                     '{\"imap\":{\"host\":\"imap.e.test\",\"port\":993,\
                       \"security\":\"implicit_tls\",\"username\":\"u\"}}',
                     ?2, '{\"window_days\":90,\"interval_secs\":300,\"watched\":[\"INBOX\"]}',
                     ?5, '{}', 0, 0)",
            rusqlite::params![id, format!("u{id}"), format!("Acct {id}"), email, enabled],
        )
        .expect("seed");
    }

    /// ⚠⚠ THE POINT OF THE WHOLE FIELD: a broken watcher must NOT change the
    /// dot. The account is still polled on its interval, so `Syncing` is true;
    /// `Error` means "needs the user" and 03 §223 reserves it for that.
    #[test]
    fn a_broken_watcher_is_reported_without_touching_the_dot() {
        let _g = crate::watch_health::lock_for_test();
        let (_d, st) = store();
        let c = st.conn();
        seed(c, 1, "a@e.test", 1);
        // Two failures — one is a blip, see `watch_health::BROKEN_AFTER`.
        crate::watch_health::failed(1, "connection refused".into(), 100);
        crate::watch_health::failed(1, "connection refused".into(), 130);

        let got = load(c).expect("load");
        let a = got.iter().find(|a| a.id == 1).expect("account 1");
        assert!(a.push_broken, "a twice-failed watcher must be reported");
        assert_eq!(a.push_detail.as_deref(), Some("connection refused"));
        assert_eq!(a.push_since, Some(100), "first of the streak, not latest");
        assert_eq!(
            a.state,
            DotState::Syncing,
            "the DOT must stay syncing — the account is still being polled"
        );
        assert!(!a.needs_reconsent, "push is not a credential problem");
        assert_eq!(
            a.detail, None,
            "the provider reported nothing; `detail` renders as \"Reported by \
             the provider\" and must not carry our own socket error"
        );
    }

    /// ⚠ One failure is a blip. Reporting it would put a mark in the sidebar
    /// every time a laptop changed networks.
    #[test]
    fn a_single_watcher_failure_is_not_reported() {
        let _g = crate::watch_health::lock_for_test();
        let (_d, st) = store();
        let c = st.conn();
        seed(c, 1, "a@e.test", 1);
        crate::watch_health::failed(1, "transient".into(), 100);

        let a = load(c)
            .expect("load")
            .into_iter()
            .find(|a| a.id == 1)
            .expect("acct");
        assert!(!a.push_broken);
        assert_eq!(a.push_detail, None, "no detail while not broken");
    }

    /// ⚠⚠ "We have not looked" is not "it is broken". An account with no
    /// watcher entry — every account for the first moments of every launch —
    /// must report healthy, or the indicator means nothing.
    #[test]
    fn an_account_with_no_watcher_entry_reports_healthy_push() {
        let _g = crate::watch_health::lock_for_test();
        let (_d, st) = store();
        let c = st.conn();
        seed(c, 7, "g@e.test", 1);

        let a = load(c)
            .expect("load")
            .into_iter()
            .find(|a| a.id == 7)
            .expect("acct");
        assert!(!a.push_broken);
        assert_eq!(a.push_since, None);
    }

    #[test]
    fn a_healthy_account_is_syncing() {
        let (_d, s) = store();
        seed(s.conn(), 1, "ada@e.test", 1);
        let v = load(s.conn()).expect("load");
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].state, DotState::Syncing);
        assert!(!v[0].needs_reconsent);
        assert_eq!(v[0].detail, None);
    }

    #[test]
    fn a_disabled_account_is_offline() {
        let (_d, s) = store();
        seed(s.conn(), 1, "ada@e.test", 0);
        assert_eq!(load(s.conn()).expect("load")[0].state, DotState::Offline);
    }

    /// The state this whole track exists for.
    #[test]
    fn an_expired_account_is_an_error_and_carries_the_providers_reason() {
        let (_d, s) = store();
        seed(s.conn(), 1, "ada@e.test", 1);
        Account::set_auth_expired(s.conn(), 1, 1_800_000_000, "invalid_grant").expect("mark");

        let v = load(s.conn()).expect("load");
        assert_eq!(v[0].state, DotState::Error);
        assert!(v[0].needs_reconsent);
        assert_eq!(
            v[0].detail.as_deref(),
            Some("invalid_grant"),
            "03 §223 opens the account's ERROR DETAIL — \"expired\" alone is not one"
        );
        assert_eq!(v[0].since, Some(1_800_000_000));
    }

    /// ⚠⚠ Both at once. Disabled is reversible and the user did it; expired is
    /// not and they have not been told. Showing `offline` here would hide the
    /// state that needs them behind the one that does not.
    #[test]
    fn an_account_that_is_disabled_and_expired_shows_the_error() {
        let (_d, s) = store();
        seed(s.conn(), 1, "ada@e.test", 0);
        Account::set_auth_expired(s.conn(), 1, 1_800_000_000, "invalid_grant").expect("mark");
        assert_eq!(load(s.conn()).expect("load")[0].state, DotState::Error);
    }

    /// ⚠ Ordered, so a sidebar re-render does not reshuffle the accounts under
    /// the user's cursor.
    #[test]
    fn accounts_come_back_in_a_stable_order() {
        let (_d, s) = store();
        seed(s.conn(), 3, "c@e.test", 1);
        seed(s.conn(), 1, "a@e.test", 1);
        seed(s.conn(), 2, "b@e.test", 1);
        let ids: Vec<i64> = load(s.conn()).expect("load").iter().map(|a| a.id).collect();
        assert_eq!(ids, vec![1, 2, 3]);
    }

    #[test]
    fn no_accounts_is_an_empty_list_not_an_error() {
        let (_d, s) = store();
        assert_eq!(load(s.conn()).expect("load"), vec![]);
    }
}
