//! The sync engine, running inside the application — 02 §3.
//!
//! `lm_sync::engine::Engine` is the loop; this is what gives it a thread, a
//! store and a server to talk to. Until this module existed the engine had **no
//! caller**, which `lto` + `strip` made visible: the AppImage got 4 KB *smaller*
//! when the engine landed, because nothing reached it.
//!
//! # ⚠⚠ Its own OS thread. Not tokio, not `spawn_blocking`.
//!
//! Session 11 found three panics waiting on this path and every one is still
//! here: a blocking IMAP read starves a tokio worker, `lm-secrets`' keyring
//! calls `block_on`, and `lm_store::Writer::write_blocking` panics inside a
//! runtime **by design**. `spawn_blocking` is not a refuge either — its pool is
//! process-wide and unbounded, so parking a loop that lives as long as the
//! application takes one of its threads out of circulation permanently.
//!
//! ⚠ A plain `std::thread` is also what makes `Writer::write_blocking` *correct*
//! here rather than merely tolerated: it ends in `blocking_send`, which is only
//! safe off a runtime thread.
//!
//! # ⚠⚠ Shutdown must WAKE the loop, not wait for it
//!
//! The engine sleeps in `recv_timeout`, and its idle ceiling is 60 seconds. If
//! shutdown only set the stop flag, exit would block until that timeout expired
//! — and the matrix's watchdog gives the app **45 seconds** to report, so a
//! clean app would be scored as one that never started. [`Handle::shutdown`]
//! therefore sends `Command::Shutdown` *through the channel*, which returns
//! `recv_timeout` immediately, and only then joins.
//!
//! # What this deliberately does not do
//!
//! ✅ **`sync:progress` and the sidebar breaker state LANDED 2026-08-21.** Both
//! entries below said they were deliberately not done; they are done, and the
//! entries are corrected here rather than deleted, because a "deliberately not
//! done" note that outlives the work is the stale absence-claim this tree keeps
//! catching in module headers.
//!
//! ⚠ The blocker was never the event surface — it was that `start_or_restart`
//! runs before `tauri::Builder`, so the engine thread has no `AppHandle` to
//! emit through. [`set_emitter`] is the answer: the engine emits into
//! [`AppProgress`] from its first pass, and `AppProgress` drops events until an
//! `AppHandle` has been installed. **That launch window is real** and is named
//! in 02 §5 rather than hidden here.
//!
//! The two superseded entries, kept for their reasoning:
//!
//! - ~~**No `sync:progress` events.** 02 §5's event surface is typed through
//!   `ts-rs` and nothing in the UI subscribes yet; emitting into a void would
//!   be an event with no consumer, which is the empty-tables rule wearing a
//!   different hat. The engine returns `Stats` and the caller prints them.~~
//! - ~~**No sidebar breaker state.** Same reason: `Engine::breaker_state` exists
//!   and the UI has nowhere to put it yet.~~

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

use lm_sync::engine::{AccountPlan, ChannelTicker, Command, Engine, Fault, PassReport, PassRunner};
use lm_sync::schedule::Target;

/// How often the engine is asked to do housekeeping — 06 §5.
///
/// ⚠ An hour, and the number that matters is not this one. A message must be
/// seen orphaned on one visit and collected on a later one at least
/// `lm_store::retention::UNFILED_MIN_AGE` afterwards, so this interval sets how
/// *promptly* an orphan is noticed, never how soon it is deleted. Shortening it
/// cannot make the sweep collect anything early.
const HOUSEKEEPING_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// [`lm_sync::driver::StoreAccess`] over the application's split store.
///
/// ⚠⚠ This is the whole reason `run_pass` is generic. Reads go to the pool and
/// writes to the single writer thread, and the **network happens between them,
/// holding neither** — so a thirty-second IMAP fetch does not queue every other
/// write in the process behind it.
/// ⚠ `pub(crate)` and `Clone` since 2026-08-27 so 04 §2.5's watcher threads can
/// read the store on the same terms the pass does — `fetch_record` needs a
/// `StoreAccess`, and giving the watcher a second, simpler one would be a path
/// on which 10 §2.3's auth-expired marking silently does not happen.
#[derive(Clone)]
pub(crate) struct Pooled {
    reader: lm_store::Reader,
    writer: lm_store::Writer,
    /// ⚠ Cancelled on shutdown so a read in flight does not hold the thread
    /// past exit. Reads on this path are small (`plan_mailbox`), so this is
    /// belt-and-braces rather than the main lever — the main lever is that no
    /// new pass starts once the stop flag is set.
    token: tokio_util::sync::CancellationToken,
}

impl lm_sync::driver::StoreAccess for Pooled {
    fn read<T, F>(&self, f: F) -> Result<T, lm_sync::SyncError>
    where
        F: FnOnce(&rusqlite::Connection) -> Result<T, lm_sync::SyncError> + Send + 'static,
        T: Send + 'static,
    {
        // ⚠ NESTED, not converted. `read_blocking` demands the closure return
        // `Result<T, StoreError>`; putting `SyncError` inside `T` keeps the mail
        // domain's error out of `lm-store`, which would otherwise grow a
        // mail-shaped variant to satisfy a caller.
        self.reader
            .read_blocking(&self.token, move |c| Ok(f(c)))
            .map_err(|e| lm_sync::SyncError::Store(e.to_string()))?
    }

    fn write<T, F>(&self, f: F) -> Result<T, lm_sync::SyncError>
    where
        F: FnOnce(&rusqlite::Connection) -> Result<T, lm_sync::SyncError> + Send + 'static,
        T: Send + 'static,
    {
        self.writer
            .write_blocking(move |c| Ok(f(c)))
            .map_err(|e| lm_sync::SyncError::Store(e.to_string()))?
    }
}

/// The production [`PassRunner`]: what the engine's decisions actually do.
struct Runner {
    store: Pooled,
    blobs: lm_blob::Blobs,
    /// 04 §2.1's connection pool, one per account.
    ///
    /// ⚠⚠ THE RUNNER OWNS THESE BECAUSE THEY MUST OUTLIVE A PASS — which is
    /// the blocker `lm_sync::engine`'s header names for the IDLE loop, and the
    /// reason jobs are keyed by ACCOUNT rather than mailbox: without a pool a
    /// job per mailbox meant a fresh TCP handshake, TLS handshake, `LOGIN` and
    /// `LIST` for every folder on every poll.
    /// ⚠ Per account, not shared. A shared pool would let one account's
    /// backfill consume another's reserved interactive slot, and 04 §2.1's
    /// limits are per account because a server's limits are.
    pools: std::collections::BTreeMap<i64, lm_sync::pool::Pool<lm_sync::driver::ImapConnection>>,
    accounts: Vec<lm_sync::Account>,
    policy: lm_policy::EgressPolicy,
    tls: Arc<lm_imap::rustls::ClientConfig>,
    /// ⚠⚠ Opened LAZILY, on the first pass that needs it. Opening at startup
    /// would make every launch on a machine with no Secret Service — which is
    /// every one of the nine matrix images — pay for a D-Bus round trip and
    /// report a failure about a feature the user may not be using. With no
    /// accounts there are no passes, so there is no keyring call at all.
    /// ⚠ The REFRESHING wrapper, not the bare keyring — 10 §2.3's refresh has
    /// to happen in front of a pass or it never happens at all. A password
    /// account passes straight through it unchanged.
    /// ⚠⚠ SHARED WITH 04 §2.5's WATCHERS SINCE 2026-08-27, and the sharing is
    /// the point rather than tidiness. `lm_oauth::Refresher`'s per-account lock
    /// lives INSIDE the instance, so a watcher with its own copy would refresh
    /// the same account concurrently with a pass while appearing serialised —
    /// two redemptions of one refresh token, and on a provider that rotates
    /// them the second invalidates the first.
    /// ⚠ Still lazy: see [`crate::shared_creds`], which keeps the property the
    /// comment below describes.
    creds: Arc<crate::shared_creds::SharedCredentials>,
    /// Incremented once per handled [`Command::CloseIdleConnections`].
    ///
    /// ⚠⚠ **THE PRODUCER NEEDS THIS BECAUSE THE COMMAND CHANNEL CANNOT ACK.**
    /// `Command` derives `PartialEq`/`Eq`, so a reply channel cannot ride
    /// inside the enum without breaking every equality assertion in
    /// `lm_sync::engine`'s tests. A counter beside it costs one atomic and
    /// answers the only question the sleep listener actually has: *did the loop
    /// get to it before I have to let the machine suspend?*
    /// ⚠ A generation counter, NOT a "closed n connections" total. Zero closed
    /// is a perfectly good outcome; never reached is not, and a total cannot
    /// distinguish them.
    slept: Arc<std::sync::atomic::AtomicU64>,
    /// 04 §2.1's ceiling, after 04 §2.5's watchers have taken their share.
    ///
    /// ⚠⚠ **THIS IS THE ACCOUNTING THAT DID NOT EXIST.** A watcher owns a
    /// connection OUTSIDE the pool — a decision recorded in `crate::watcher`
    /// and not revisited here — so before this field an account opened
    /// `DEFAULT_MAX + 1` sockets while `Pool::max()` reported `DEFAULT_MAX`.
    /// Nothing was wrong by arithmetic (4 + 1 is under Gmail's 15); the ceiling
    /// simply was not the thing the code said it was.
    /// ✅⚠ CORRECTED 2026-08-28. This used to say the ceiling was *"applied to
    /// EVERY account's pool, including one whose watcher thread failed to spawn
    /// or has since exited"* — accurately, and that was the defect. `spawn_all`
    /// reports a failed spawn and carries on, so such an account polled with
    /// one slot fewer for the life of the process to leave room for a watcher
    /// that did not exist. It is now the ceiling that applies **while a
    /// reservation is held**, and [`crate::watch_reserve`] is asked per pass.
    /// ⚠ The direction of the old trade still stands where the answer is
    /// unknown: too few connections is a slower sync, too many is Gmail
    /// silently dropping the oldest socket — which is the watcher's.
    pool_ceiling: usize,
}

/// The ceiling for one account's pool, right now.
///
/// ⚠⚠ EXTRACTED SO IT CAN BE TESTED AT ALL. `Runner` needs a store, a blob
/// store, a TLS config and a credential store; nothing in this file constructs
/// one, and nothing ever has. Left inline, the only way to reach this decision
/// would have been a running application — which is how `pool_ceiling` came to
/// be applied to accounts with no watcher for a whole release without anything
/// noticing.
///
/// ⚠ `DEFAULT_MAX` when nothing is reserved: the account is using no connection
/// outside the pool, so 04 §2.1's configured ceiling is the whole ceiling.
fn ceiling_for(account_id: i64, while_reserved: usize) -> usize {
    if crate::watch_reserve::reserved(account_id) {
        while_reserved
    } else {
        lm_sync::pool::DEFAULT_MAX
    }
}

impl PassRunner for Runner {
    /// 04 §2.5's `PrepareForSleep`, arriving as
    /// [`Command::CloseIdleConnections`] — and the caller `Pool::close_all` did
    /// not have when it was written.
    ///
    /// ⚠⚠ **A LID CLOSE IS THE CASE THE POOL'S `NOOP` HANDLES WORST.** A socket
    /// the server or a NAT dropped while the machine slept is not merely dead —
    /// it may be dead *silently*, with no FIN, so the liveness `NOOP` does not
    /// fail fast but blocks until the read timeout. Closing before the suspend
    /// is what turns that into nothing at all.
    ///
    /// ⚠ Every account's pool, not the ones that look busy: a pool nobody has
    /// touched for four minutes is exactly the one holding the stalest socket.
    fn close_idle_connections(&mut self) -> usize {
        let n: usize = self.pools.values_mut().map(|p| p.close_all()).sum();
        // ⚠⚠ BUMPED EVEN WHEN `n` IS 0, and that is the point of a separate
        // counter. The producer needs to know the engine PROCESSED the command
        // — "there was nothing resting" and "the loop never got to it" are
        // opposite facts and a count of zero cannot tell them apart.
        self.slept.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        n
    }

    fn run(&mut self, target: Target, cancelled: &dyn Fn() -> bool) -> Result<PassReport, Fault> {
        let Some(account) = self.accounts.iter().find(|a| a.id == target.account_id) else {
            // Reconfigured away between the job being queued and being run.
            return Err(Fault {
                detail: format!("account {} is no longer configured", target.account_id),
                // ⚠ Not the server's fault — it must not open a breaker for an
                // account that no longer exists.
                server_fault: false,
            });
        };

        // ⚠⚠ THE REFRESHING WRAPPER IS BUILT ON FIRST USE, which is what gives
        // `lm_oauth::Refresher` a caller at all. Built once and kept: its
        // per-account locks are the serialisation 10 §2.3 requires, and a
        // wrapper rebuilt per pass would hold a fresh, empty lock table every
        // time — serialising nothing while looking as though it did.
        //
        // ⚠ MOVED INTO `shared_creds` 2026-08-27 so 04 §2.5's watcher threads
        // get THE SAME INSTANCE rather than one of their own. The laziness and
        // the policy-cloning both moved with it; see that module.
        let creds = match self.creds.get() {
            Ok(c) => c,
            Err(e) => {
                return Err(Fault {
                    // 10 §2.1: with no Secret Service and no vault, an account
                    // cannot be used and the app says so.
                    detail: format!("no credential store: {e}"),
                    server_fault: false,
                });
            }
        };

        // ⚠ `now` is read here rather than injected because this is the
        // production edge — everything below it takes `now` as a parameter for
        // the reason `lm_sync::schedule` gives, and this is where that chain
        // has to end.
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);

        // ⚠ `new(DEFAULT_MAX)` then `limit_to(ceiling)` rather than
        // `new(ceiling)`, because the two are different facts: `DEFAULT_MAX` is
        // what 04 §2.1 configures, and the ceiling is a constraint applied to
        // it. ⚠ Stated plainly so it is not read as more than it is: at
        // creation `limit_to`'s eviction loop cannot fire, because a new pool
        // has nothing resting. What this call changes is `max`.
        // ⚠⚠ ASKED PER PASS, NOT AT POOL CREATION, and that is the change. A
        // pool is created once and lives for the process, so a ceiling applied
        // only in `or_insert_with` is a launch-time constant wearing a live
        // fact's clothes — it could never widen again when a watcher stopped.
        // ⚠ `DEFAULT_MAX` when nothing is reserved: the account is using no
        // connection outside the pool, so 04 §2.1's configured ceiling is the
        // whole ceiling.
        // ⚠ Bound BEFORE the pool's mutable borrow, so the outbound closure
        // below captures the store rather than `self` — the two are disjoint
        // fields and only naming them separately makes that visible to the
        // borrow checker.
        let store = &self.store;
        let account_id = account.id;
        let ceiling = ceiling_for(account.id, self.pool_ceiling);
        let pool = self
            .pools
            .entry(account.id)
            .or_insert_with(|| lm_sync::pool::Pool::new(lm_sync::pool::DEFAULT_MAX));
        // ⚠ `set_max`, not `limit_to`: this has to be able to RAISE the ceiling
        // when a reservation ends, and `limit_to` only ever lowers — on purpose,
        // because a server's advertisement must not be undone. See `pool.rs`.
        // ⚠ Safe to call every pass: it is idempotent when nothing changed, and
        // nothing else lowers `max` today. A future caller of `limit_to` would
        // be overwritten here, which is why that is said out loud now rather
        // than discovered later.
        pool.set_max(ceiling);
        // ⚠ `Background`: this is the scheduled path. 04 §2.1 reserves a slot
        // for a user action, and calling everything Interactive would spend the
        // reservation on exactly the traffic it exists to queue behind.
        match lm_sync::driver::run_pass_pooled(
            pool,
            lm_sync::pool::Use::Background,
            &self.policy,
            self.tls.clone(),
            creds.as_ref(),
            account,
            &self.store,
            &self.blobs,
            lm_imap::FetchLimits::default(),
            now,
            Duration::from_secs(30),
            cancelled,
            // ⚠⚠ `WHOLE_ACCOUNT` BECOMES `None`, and the mapping lives here
            // because this is where 02 §8's key meets the driver's scope.
            // `WHOLE_ACCOUNT` is the ABSENCE of a mailbox scope, not a mailbox
            // numbered zero — passing 0 through would ask the driver to sync a
            // row id that cannot exist, and `plan_mailbox` would skip every
            // folder and report a pass that fetched nothing.
            if target.mailbox_id == lm_sync::engine::WHOLE_ACCOUNT {
                None
            } else {
                Some(target.mailbox_id)
            },
            // ⚠⚠ 04 §8's WRITE QUEUE, DRAINED ON THIS PASS'S OWN CONNECTION.
            // This is the caller `crate::imap_ops` existed without until now,
            // and the producer `lm_sync::engine`'s header records as missing.
            // ❗ On the pass's lease deliberately: a second connection would ask
            // a pool that reserves a slot for interactive work for more
            // concurrency, to redo a SELECT this pass had just done.
            &mut |conn| crate::imap_ops::drain_account(store, conn.session_mut(), account_id, now),
        ) {
            Ok(pass) => {
                let stored = pass
                    .mailboxes
                    .iter()
                    .map(|o| o.applied.message_ids.len())
                    .sum();
                // ⚠ Any refused mailbox makes the account's pass a refusal, so
                // the engine counts it and does NOT treat it as a failure —
                // a backoff cannot clear a UIDVALIDITY change.
                let refused = pass.mailboxes.iter().any(|o| {
                    !matches!(o.status, lm_sync::driver::PassStatus::Incremental)
                        && !o.status.is_ok()
                });
                let new_batches: Vec<(i64, Vec<i64>)> = pass
                    .mailboxes
                    .iter()
                    .filter(|o| !o.applied.message_ids.is_empty())
                    .map(|o| (o.mailbox_id, o.applied.message_ids.clone()))
                    .collect();
                if !new_batches.is_empty() {
                    use lm_sync::driver::StoreAccess as _;
                    let blobs = self.blobs.clone();
                    if let Ok(pairs) = self.store.write(move |conn| {
                        let mut out = Vec::new();
                        for (mb_id, msg_ids) in &new_batches {
                            let role: Option<String> = conn
                                .query_row(
                                    "SELECT role FROM mailboxes WHERE id = ?1",
                                    [mb_id],
                                    |r| r.get(0),
                                )
                                .ok()
                                .flatten();
                            if matches!(
                                role.as_deref(),
                                Some("sent" | "drafts" | "trash" | "junk")
                            ) {
                                continue;
                            }
                            for &msg_id in msg_ids {
                                if let Ok(v) = crate::rules::apply_rules_to_message(
                                    conn, &blobs, msg_id, *mb_id, now,
                                ) {
                                    out.extend(v);
                                }
                                let still_here: bool = conn
                                    .query_row(
                                        "SELECT COUNT(*) FROM message_mailboxes WHERE message_id = ?1 AND mailbox_id = ?2",
                                        [msg_id, *mb_id],
                                        |r| r.get::<_, i64>(0),
                                    )
                                    .map(|n| n > 0)
                                    .unwrap_or(false);
                                if still_here {
                                    if let Ok(Some(pair)) = crate::junk::evaluate_on_arrival(
                                        conn, &blobs, msg_id, *mb_id, now,
                                    ) {
                                        out.push(pair);
                                    }
                                }
                            }
                        }
                        Ok(out)
                    }) {
                        let mut seen = std::collections::HashSet::new();
                        for (acc, mb) in pairs {
                            if seen.insert((acc, mb)) {
                                notify_outbound(acc, mb);
                            }
                        }
                    }
                }
                Ok(PassReport {
                    target,
                    stored,
                    refused,
                })
            }
            Err(e) => Err(Fault {
                detail: e.to_string(),
                // ⚠ The rule lives in ONE place — `DriverError::is_server_fault`
                // — so a missing credential or an unimplemented mechanism can
                // never open a breaker.
                server_fault: e.is_server_fault(),
            }),
        }
    }
}

/// A running engine.
pub struct Handle {
    tx: mpsc::Sender<Command>,
    stop: Arc<AtomicBool>,
    token: tokio_util::sync::CancellationToken,
    join: Option<std::thread::JoinHandle<lm_sync::engine::Stats>>,
}

impl Handle {
    /// Stop the loop and wait for the pass in flight to finish.
    ///
    /// ⚠⚠ The order is load-bearing: set the flag **first** so no new pass
    /// starts, then send `Shutdown` to wake the loop out of `recv_timeout`
    /// immediately, and only then join. Joining without the send waits out the
    /// idle ceiling — 60 seconds against the matrix's 45-second watchdog.
    fn shutdown(mut self) -> Option<lm_sync::engine::Stats> {
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.tx.send(Command::Shutdown);
        self.token.cancel();
        self.join.take().and_then(|j| j.join().ok())
    }
}

/// The running engine, kept until exit.
///
/// ⚠⚠ A `Mutex<Option<_>>` rather than a plain value because [`Handle::shutdown`]
/// consumes `self` while Tauri's run callback is `FnMut` — it may fire more than
/// once and cannot move out of its captures. `take()` is what makes "shut down
/// exactly once" expressible.
static ENGINE: std::sync::Mutex<Option<Handle>> = std::sync::Mutex::new(None);

/// Start the engine, replacing any already running.
///
/// ⚠⚠ **Restart rather than reconfigure, and that is a deliberate trade.** The
/// engine's polling plans and the runner's account list have to move together —
/// a plan naming an account the runner has never loaded produces a pass that
/// fails with "no longer configured" forever. Threading both through a
/// `Configure` command means two things that must be kept in step; tearing the
/// thread down and building it from the store again means one. The cost is a
/// dropped queue and a reset breaker at the moment an account is added, which
/// is the moment a user *wants* everything retried.
///
/// ⚠ Called from `create_account`'s blocking half, which already runs off the
/// runtime — `spawn` reads through `read_blocking` and must not be on a tokio
/// worker.
pub fn start_or_restart(
    reader: lm_store::Reader,
    writer: lm_store::Writer,
    blobs: lm_blob::Blobs,
) -> Result<bool, String> {
    if let Some(old) = ENGINE.lock().ok().and_then(|mut g| g.take()) {
        old.shutdown();
    }
    match spawn(reader, writer, blobs)? {
        Some(h) => {
            *ENGINE.lock().map_err(|_| "engine lock poisoned")? = Some(h);
            Ok(true)
        }
        None => Ok(false),
    }
}

/// Tell a running engine that the write queue has work for this target.
///
/// ⚠⚠ THIS IS 02 §8's `Priority::Outbound` PRODUCER — the one
/// `lm_sync::engine`'s header recorded as missing from the day the priority
/// existed. It does not drain anything: it gets a pass SCHEDULED at the right
/// priority, and the drain happens inside that pass on its own connection.
///
/// ⚠ Best effort, and silent when no engine is running. The queue row is
/// already durable, so a lost notification costs latency and nothing else —
/// the next scheduled pass drains it. Failing the caller's enqueue because the
/// engine happens to be down would be the wrong trade entirely.
pub fn notify_outbound(account_id: i64, mailbox_id: i64) {
    if let Ok(g) = ENGINE.lock() {
        if let Some(h) = g.as_ref() {
            let _ = h.tx.send(Command::Outbound(lm_sync::schedule::Target {
                account_id,
                mailbox_id,
            }));
        }
    }
}

/// Enqueue an immediate interactive refresh pass for each `(account_id, mailbox_id)`.
pub fn trigger_sync_targets(targets: &[(i64, i64)]) -> usize {
    let mut queued = 0usize;
    if let Ok(g) = ENGINE.lock() {
        if let Some(h) = g.as_ref() {
            for &(account_id, mailbox_id) in targets {
                if h.tx
                    .send(Command::Refresh(lm_sync::schedule::Target {
                        account_id,
                        mailbox_id,
                    }))
                    .is_ok()
                {
                    queued += 1;
                }
            }
        }
    }
    queued
}

/// Stop the engine if one is running, and report what it did.
pub fn stop() -> Option<lm_sync::engine::Stats> {
    ENGINE
        .lock()
        .ok()
        .and_then(|mut g| g.take())
        .and_then(Handle::shutdown)
}

// ---------------------------------------------------------------------------
// 02 §5's `sync:progress`
// ---------------------------------------------------------------------------

/// The event name.
///
/// ⚠⚠ **`sync:progress`, not `lm://sync-progress`.** The `lm://` prefix on
/// `lm://link-clicked` appears **nowhere in the specification** — it is a
/// naming choice made in code — whereas this string is written down twice, in
/// 02 §5's event list and in 04 §2's step 4. Following the spec leaves the tree
/// with two event-naming conventions, which is recorded in HANDOFF rather than
/// fixed by renaming a shipped event out from under its listener.
pub const PROGRESS_EVENT: &str = "sync:progress";

/// The `AppHandle` [`AppProgress`] emits through, installed once one exists.
///
/// ⚠⚠ **This is the whole architectural blocker, and it is a `None` rather than
/// a redesign.** `main` calls [`start_or_restart`] before `tauri::Builder`
/// runs, deliberately: the engine must not be on the startup path, because a
/// failure to start it would take the window down with it and *"sync failed to
/// start"* would present as *"the app never appeared"* — session 11's
/// "an early return would have failed 74/74", which the matrix guards.
///
/// ⚠ So the handle arrives later and the engine does not wait for it. The cost,
/// stated rather than glossed: **events emitted before the handle is installed
/// are dropped.** Named in 02 §5. It is bounded by the time between the engine
/// thread starting and `build()` returning, and what is lost is at most the
/// first `Started` of the first pass — a dot that lights a moment late, never a
/// message that fails to arrive, because progress is a view of the store and
/// not a change to it.
enum Sink {
    /// No `AppHandle` yet. The latest event per account is held here.
    ///
    /// ⚠⚠ **The LATEST PER ACCOUNT, not a queue**, and that is the whole design.
    /// A queue needs a cap, and a cap needs an eviction policy, and an eviction
    /// policy on a loop that runs for the lifetime of the application is a leak
    /// with a slow fuse or a silent truncation. Keyed by account it is bounded
    /// by the number of accounts, which is bounded by the user.
    /// ⚠ It also happens to be exactly what the UI does with these events —
    /// `App.tsx` keeps one entry per account and the last one wins — so the
    /// replay converges on the same state the UI would have reached had it been
    /// listening all along. Replaying a *history* would be strictly worse: it
    /// would show a pass "starting" that has since finished.
    Waiting(std::collections::BTreeMap<i64, lm_sync::engine::SyncProgress>),
    Ready(tauri::AppHandle),
}

/// Where the engine's progress goes, before and after the window exists.
static EMITTER: std::sync::Mutex<Option<Sink>> = std::sync::Mutex::new(None);

/// Install the handle the engine emits through.
///
/// ⚠⚠ Called after `Builder::build()` and **not** from `.setup()`. Both run
/// once an `AppHandle` exists, and only one of them can abort the application:
/// a `.setup()` closure returns `Result` and an `Err` from it stops the app
/// from starting. Nothing here can fail, but a call site that *cannot* fail is
/// worth more than one that merely does not — this is the same reasoning that
/// keeps the engine off the startup path in the first place, applied to its
/// own fix.
pub fn set_emitter(app: tauri::AppHandle) {
    // ⚠ The replay is computed under the lock and PERFORMED outside it, for the
    // same reason `AppProgress::emit` clones the handle out: this runs on the
    // main thread during startup, and holding a process-wide mutex while Tauri
    // serialises to every webview would block the engine's next `emit` on the
    // UI.
    let backlog = {
        let Ok(mut g) = EMITTER.lock() else {
            return;
        };
        let held = match g.take() {
            Some(Sink::Waiting(m)) => m,
            // Already installed. Replacing the handle is fine; there is no
            // backlog because a `Ready` sink never accumulates one.
            Some(Sink::Ready(_)) | None => Default::default(),
        };
        *g = Some(Sink::Ready(app.clone()));
        held
    };
    // ⚠⚠ **THIS IS THE LAUNCH WINDOW BEING CLOSED.** Before this existed the
    // first pass's `Started` was emitted before `build()` returned and dropped,
    // and a first sync is precisely the long pass whose `Started` matters most
    // — so the dot stayed dark for exactly the period it exists to describe.
    for (_, p) in backlog {
        let _ = tauri::Emitter::emit(&app, PROGRESS_EVENT, SyncProgress::from(p));
    }
}

/// 02 §8's breaker, as the sidebar renders it.
#[derive(serde::Serialize, Debug, Clone, Copy, PartialEq, Eq, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Breaker {
    /// Not backing off. The account is being polled normally.
    Closed,
    /// 02 §8: *"state surfaced in the sidebar rather than hidden"*.
    ///
    /// ⚠ `step` indexes `lm_sync::schedule::BACKOFF`, so a UI that wants to say
    /// *how long* must own that ladder too. It is deliberately not a duration
    /// here: the remaining wait changes every second and an event carrying one
    /// would be stale before it was rendered.
    Backoff { step: usize },
}

/// How far a pass had got — the wire form of `lm_sync::engine::Phase`.
///
/// ⚠⚠ **Internally tagged (`kind`), which is what the UI must parse against.**
/// Session 14 shipped a false sentence past `tsc` by hand-writing a TypeScript
/// type in serde's EXTERNALLY tagged shape while the Rust type was internally
/// tagged; nothing ever matched and an inline type cannot be "wrong". Use the
/// generated `SyncPhase.ts`.
#[derive(serde::Serialize, Debug, Clone, PartialEq, Eq, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum SyncPhase {
    /// A pass is starting. Emitted before the network — see
    /// `lm_sync::engine::Phase::Started` for why that is the load-bearing part.
    Started,
    #[serde(rename_all = "camelCase")]
    Finished { stored: usize, refused: bool },
    #[serde(rename_all = "camelCase")]
    Failed { detail: String, server_fault: bool },
}

/// One `sync:progress` payload.
#[derive(serde::Serialize, Debug, Clone, PartialEq, Eq, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct SyncProgress {
    /// ⚠ Matches `AccountStatus::id`, which is how the sidebar joins the two.
    pub account_id: i64,
    /// ⚠ An id, not a name — see `lm_sync::engine::SyncProgress::mailbox_id`.
    pub mailbox_id: i64,
    pub phase: SyncPhase,
    pub breaker: Breaker,
    /// The LOCAL breaker — see `lm_sync::engine::SyncProgress::local`.
    ///
    /// ⚠⚠ **A NEW FIELD, NOT A TAGGED UNION, and the difference is why this was
    /// safe when carrying push health on this channel was not.** `App.tsx`'s
    /// listener is last-event-wins per account and replaces the payload
    /// WHOLESALE — which breaks only when two different producers write to the
    /// same channel. This field is emitted by the same producer, in the same
    /// event, at the same instant as `phase` and `breaker`, so a replacement
    /// carries all three consistently and there is nothing to clobber.
    pub local: Breaker,
}

impl From<lm_sync::engine::SyncProgress> for SyncProgress {
    fn from(p: lm_sync::engine::SyncProgress) -> Self {
        use lm_sync::engine::Phase;
        use lm_sync::schedule::BreakerState;
        SyncProgress {
            account_id: p.account_id,
            mailbox_id: p.mailbox_id,
            phase: match p.phase {
                Phase::Started => SyncPhase::Started,
                Phase::Finished { stored, refused } => SyncPhase::Finished { stored, refused },
                Phase::Failed {
                    detail,
                    server_fault,
                } => SyncPhase::Failed {
                    detail,
                    server_fault,
                },
            },
            breaker: match p.breaker {
                BreakerState::Closed => Breaker::Closed,
                BreakerState::Open { step } => Breaker::Backoff { step },
            },
            local: match p.local {
                BreakerState::Closed => Breaker::Closed,
                BreakerState::Open { step } => Breaker::Backoff { step },
            },
        }
    }
}

/// The production [`lm_sync::engine::Progress`] — emits, or drops if there is
/// nothing to emit through yet.
pub struct AppProgress;

impl lm_sync::engine::Progress for AppProgress {
    fn emit(&mut self, p: lm_sync::engine::SyncProgress) {
        // ⚠⚠ **THE ONLY PLACE A FAILED PASS IS EVER WRITTEN DOWN.**
        // `lm_sync::engine` contains ZERO `eprintln` — measured, not assumed —
        // and that is deliberate: it is drivable by a test with no store, no
        // server and no `lm-blob`, which an engine that logged would not be. So
        // the I/O lives here, at the production edge, exactly like `now` does.
        //
        // ⚠ BEFORE the sink is consulted, so a failure during the launch window
        // is still recorded. A dropped EVENT is recoverable — the UI re-reads —
        // but a dropped LOG LINE is gone, and the launch window is when a
        // credential problem is most likely to bite.
        //
        // ⚠ One line per failure, ASCII, and it is bounded now: both breakers
        // throttle retries, which took `sleep-live`'s probe from 15 failures in
        // 20 s to 3. Before that this would have been a hot loop writing a hot
        // log.
        if let lm_sync::engine::Phase::Failed {
            detail,
            server_fault,
        } = &p.phase
        {
            // ⚠ `server` vs `local` named in the line itself. The whole reason
            // there are two breakers is that these are claims about different
            // parties, and a log that flattened them would need the reader to
            // know the fault taxonomy to use it.
            eprintln!(
                "lm-mail: sync failed for account {} ({}): {detail}",
                p.account_id,
                if *server_fault { "server" } else { "local" }
            );
        }
        // ⚠ The handle is CLONED out of the lock rather than borrowed across
        // the emit. This runs on the engine thread, and holding a process-wide
        // mutex while Tauri serialises and posts to every webview would put the
        // one thread that must stay free for the next pass behind the UI.
        let app = {
            let Ok(mut g) = EMITTER.lock() else {
                return;
            };
            match g.get_or_insert_with(|| Sink::Waiting(Default::default())) {
                Sink::Ready(app) => app.clone(),
                // ⚠ Held, not dropped, and REPLACING any earlier event for this
                // account — see [`Sink::Waiting`]. `set_emitter` replays it.
                Sink::Waiting(held) => {
                    held.insert(p.account_id, p);
                    return;
                }
            }
        };
        let _ = tauri::Emitter::emit(&app, PROGRESS_EVENT, SyncProgress::from(p));
    }
}

// ---------------------------------------------------------------------------
// `accounts:changed` — the ping that makes 04 §2.5's push indicator reachable
// ---------------------------------------------------------------------------

/// "Something a `account_status` reports has changed; ask again."
///
/// ⚠⚠ **THIS EXISTS BECAUSE A CORRECT, TESTED, RENDERED INDICATOR COULD NEVER
/// APPEAR.** `App.tsx` called `loadAccountStatus()` once at mount and again
/// only after a re-consent, while `push_broken` becomes true on the watcher's
/// SECOND failure — seconds after mount, at the one moment nobody was asking.
/// 9 unit tests and the 76th self-test check passed the whole time, because
/// every one of them renders the field rather than fetching it.
///
/// ⚠ **A BARE PING, deliberately carrying no payload.** The alternative
/// considered and rejected was widening `sync:progress` into a tagged union:
/// its listener is last-event-wins per account and replaces wholesale, so a
/// watch event on that channel would clobber `phase` and `breaker` and stale
/// the syncing dot unless the frontend kept two slices — a change to a shipped
/// event contract, for a feature whose whole content is "re-read the thing you
/// already know how to read". The stated advantage of reusing the channel was
/// that it needed no new capability; that is not a real cost either way,
/// because `core:event:allow-listen` is granted per COMMAND, not per event
/// name (see `capabilities/window-controls.json`).
///
/// ⚠ Carrying the account id was rejected for a smaller reason: a payload
/// invites a partial update, and `account_status` is a whole-list read. Two
/// ways to learn the same fact is how they come to disagree.
pub const ACCOUNTS_CHANGED_EVENT: &str = "accounts:changed";

/// Tell the UI to re-read `account_status`. Drops if there is no window yet.
///
/// ⚠⚠ **DROPS RATHER THAN QUEUEING, and that is safe for a reason worth
/// writing down.** [`Sink::Waiting`] holds progress events because a dropped
/// `Started` loses a dot for a pass that has already begun. This is the
/// opposite shape: the UI's own mount-time `loadAccountStatus()` runs *after*
/// `set_emitter`, so a ping dropped before the handle exists is answered by the
/// fetch that follows it. What would NOT be safe is dropping one after mount —
/// which is why this reads the same `EMITTER` the engine does rather than
/// keeping a second handle that could be installed at a different time.
///
/// ⚠ It does not use `Sink::Waiting`'s map at all: that map is keyed by account
/// and typed as progress, and stuffing a different kind of event into it to
/// reuse the replay would be the tagged-union problem in a worse place.
pub fn notify_accounts_changed() {
    // ⚠ Cloned out of the lock — same reason as `AppProgress::emit`. This runs
    // on a WATCHER thread, and a watcher blocked on the UI is a watcher not
    // watching.
    let app = {
        let Ok(g) = EMITTER.lock() else {
            return;
        };
        match g.as_ref() {
            Some(Sink::Ready(app)) => app.clone(),
            Some(Sink::Waiting(_)) | None => {
                // ⚠⚠ NAMED SEPARATELY FROM THE EMIT, because "we told the UI"
                // and "there was no UI to tell" are different facts and only
                // one of them is a problem. Without this line a dropped ping
                // and a delivered one look identical from outside, which is the
                // position the whole feature was in before it had a caller.
                eprintln!(
                    "lm-mail: account status changed before the window existed; the mount-time read will cover it"
                );
                return;
            }
        }
    };
    // ⚠ ASCII and one line per TRANSITION, not per failure — see
    // `watch_health::failed`. A watcher retrying every 5 s must not fill a log.
    eprintln!("lm-mail: told the UI to re-read account status");
    let _ = tauri::Emitter::emit(&app, ACCOUNTS_CHANGED_EVENT, ());
}

/// Read the accounts and turn them into what the engine polls.
///
/// ⚠ Returns the policy too, built **from the accounts themselves**: 10 §5's
/// `Configured` mode with exactly the configured mail hosts is what
/// `local-only` means for a mail connection — an allowlist derived from what
/// the user set up, not a mode that trusts whatever it is handed.
fn load(conn: &rusqlite::Connection) -> Result<(Vec<lm_sync::Account>, Vec<AccountPlan>), String> {
    let loaded = lm_sync::Account::load_all(conn).map_err(|e| e.to_string())?;
    let plans = loaded
        .ok
        .iter()
        // ⚠⚠ 10 §2.3: *"it does not retry into a lockout"*. An account whose
        // refresh failed with `invalid_grant` gets that answer EVERY time, so
        // leaving it in the rotation asks the provider to reject it once per
        // interval, for ever. It gets no PLAN — which is stronger than a
        // breaker, because a breaker eventually retries and this must not until
        // the user acts.
        // ⚠ It stays in `accounts` (the returned list) so the UI can still show
        // it and offer re-consent. Dropping it from both would make an account
        // that needs attention simply vanish, which is worse than one that
        // shows an error.
        // ⚠ `Account::clear_auth_expired` plus a restart is what puts it back;
        // `create_account` already restarts the engine for exactly this reason.
        .filter(|a| !a.needs_reconsent())
        .map(|a| AccountPlan {
            account_id: a.id,
            interval: Duration::from_secs(a.policy.interval_secs.max(30)),
            // One job per account — see `lm_sync::engine::WHOLE_ACCOUNT`.
            targets: vec![Target {
                account_id: a.id,
                mailbox_id: lm_sync::engine::WHOLE_ACCOUNT,
            }],
        })
        .collect();
    Ok((loaded.ok, plans))
}

/// 06 §5's housekeeping — the first thing in Lamb Mail that gives storage back.
///
/// ❗ **Both halves of this were already written and neither had a caller.**
/// `lm_blob::Blobs::sweep` has been proven since 2026-08-19 with only its own
/// tests calling it — the sixth capability in this tree whose sole caller was a
/// test or an example, after `connect`, `idle_wait`, `list`,
/// `flag_changes_since` and `enable`. `lm_store::retention` is new, and it
/// would have been the seventh the moment it landed without this.
///
/// # ⚠⚠ The order is the whole design
///
/// Messages first, blobs second, and in that order **within one visit**:
/// deleting a message cascades its `message_parts` away, which is what makes
/// its attachments unreferenced. Sweeping blobs first would examine the same
/// files one interval before anything had released them, so every orphaned
/// attachment would survive an extra hour for no reason — and the symptom
/// would be a store that shrinks in two steps for reasons nobody could explain.
///
/// ⚠ The 24-hour delays are NOT redundant with each other. A blob may be
/// unreferenced because a message was collected (this path) or because an
/// insert is still in flight (06 §1's race). `Blobs::sweep` cannot tell them
/// apart and must not try.
/// Runs ONE maintenance pass and returns — `--housekeeping-once`.
///
/// ⚠⚠ THIS EXISTS BECAUSE THE QUEUE WAS OTHERWISE UNOBSERVABLE. `Maintenance`
/// is scheduled, never run, on the engine's first iteration — `maintain()` says
/// so in as many words — so the first real pass is HOUSEKEEPING_INTERVAL after
/// launch, an hour later. A rig session cannot see 04 §172's queue at all, and
/// "proven and callerless" is a failure this tree has already had once, with
/// `lm_blob::Blobs::sweep` sitting linked-but-uncalled for two sessions.
///
/// ⚠ Same shape as `--seed-from` and `--sync-once`: writes to the store and
/// exits without a window, so there is no path from an ordinary launch here.
/// ⚠ Takes the clock as an argument for the reason everything else in this file
/// does — both sweeps refuse to touch anything younger than 24 hours, so a
/// `now()` read inline makes this unreachable from a test.
pub fn housekeeping_once(
    store_path: &std::path::Path,
    clock: fn() -> std::time::SystemTime,
) -> Result<(), String> {
    let store = lm_store::Store::open(store_path).map_err(|e| format!("store: {e}"))?;
    let blobs = lm_blob::Blobs::open(
        store_path
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."))
            .join("blobs"),
    )
    .map_err(|e| format!("blob store: {e}"))?;
    // ⚠ A `WriterTask` owns the writer thread and `handle()` is the way to a
    // `Writer` — there is no `Store::writer()`. The task must outlive the pass,
    // which is why it is bound here rather than chained.
    let task = store.into_writer(1);
    let writer = task.handle();
    let mut hk = Housekeeping {
        writer,
        blobs,
        clock,
    };
    // ⚠ The SAME `run` the engine calls, not a re-implementation of it. A
    // second copy of this sequence would be a second thing to keep correct, and
    // the whole point is to exercise the path the app actually takes.
    <Housekeeping as lm_sync::engine::Maintenance>::run(&mut hk);
    Ok(())
}

struct Housekeeping {
    /// ⚠ The WRITER only, not a `Pooled`. Everything here happens in one write
    /// closure (see below), so a reader handle would be held for the life of
    /// the engine and never used.
    writer: lm_store::Writer,
    blobs: lm_blob::Blobs,
    /// ⚠⚠ Injected, and the whole reason the wiring has a test at all. Both
    /// sweeps below refuse to touch anything younger than 24 hours, so a
    /// `SystemTime::now()` read inline makes this function unobservable: a test
    /// can set the store up and can never reach the moment where it does
    /// anything. Session 13's `oauth_ipc` lesson, in its other form — there the
    /// side effect had to be injected to be *seen*, here the clock has to be
    /// injected to be *reached*.
    clock: fn() -> std::time::SystemTime,
}

impl lm_sync::engine::Maintenance for Housekeeping {
    fn interval(&self) -> Duration {
        HOUSEKEEPING_INTERVAL
    }

    fn run(&mut self) {
        let wall = (self.clock)();
        let secs = wall
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);

        // ⚠⚠ One `write_blocking`, not three calls. The retention sweep is a
        // write and the blob sweep reads the reference set it just changed; run
        // apart, the blob sweep would read a reference set from before the
        // deletions committed and find nothing to do. Same closure, in order.
        //
        // ⚠ The writer handle is used directly rather than through
        // `StoreAccess::write`, which wraps the closure's error as a
        // `SyncError`. None of this is a sync error, and mislabelling it would
        // put a disk problem on the mail engine's fault path.
        let blobs = self.blobs.clone();
        let outcome = self.writer.write_blocking(move |c| {
            let messages = lm_store::retention::sweep_messages(c, secs);
            let snapshots = store_file(c).map(|p| lm_store::retention::sweep_snapshots(&p, wall));
            let blobs2 = blobs.clone();
            let blobs_report = blobs.sweep(c, wall);

            // 04 §172's attachment-text queue.
            //
            // ⚠⚠ AFTER THE SWEEPS, NOT BEFORE. Retention removes the bodies of
            // mail the user deleted; extracting text from a blob that is about
            // to be swept is work thrown away, and worse, it would write index
            // text for a message the same closure then deletes.
            //
            // ⚠ Bounded by BATCHES, not by time. `run_pass` takes 32 messages,
            // so this drains up to 8*32 per housekeeping cycle and then stops
            // even if more are pending — 04 §172 calls this queue
            // "low-priority", and a loop that runs until a 200k mailbox is done
            // holds the writer for as long as that takes.
            // ❗ CONSEQUENCE, STATED: a large backlog drains at ~256 messages
            // per HOUSEKEEPING_INTERVAL, not immediately. New mail is queued at
            // ingest and is the small case; the big one is a first run after
            // this shipped.
            let mut queue = crate::attach_text::Pass::default();
            for _ in 0..8 {
                match crate::attach_text::run_pass(c, &|h| blobs2.get(h).ok()) {
                    Ok(p) if p.examined == 0 => break,
                    Ok(p) => {
                        queue.examined += p.examined;
                        queue.extracted += p.extracted;
                        queue.empty += p.empty;
                        queue.failed += p.failed;
                    }
                    // ⚠ Same policy as the sweeps above: a failed pass is a
                    // pass that did not happen, and the next one is an hour
                    // away. It must not become an engine fault.
                    Err(e) => {
                        eprintln!("lm-mail: attachment-text queue failed: {e}");
                        break;
                    }
                }
            }
            Ok((messages, snapshots, blobs_report, queue))
        });

        // ⚠ Housekeeping never propagates. `Maintenance::run` returns nothing
        // on purpose: a failed sweep is a sweep that did not happen, and the
        // next one is an hour away. Turning it into an engine fault would open
        // a breaker over a disk problem and stop syncing mail.
        match outcome {
            Err(e) => eprintln!("lm-mail: housekeeping could not run: {e}"),
            Ok((messages, snapshots, blob_report, queue)) => {
                // ⚠ One line for the whole pass, and only when it did
                // something. 200k messages is 200k lines otherwise.
                if queue.examined > 0 {
                    eprintln!(
                        "lm-mail: attachment text — {} examined, {} indexed, \
                         {} with none, {} unreadable",
                        queue.examined, queue.extracted, queue.empty, queue.failed
                    );
                }
                match messages {
                    Ok(r) if r.messages_removed > 0 || r.marked > 0 || r.unmarked > 0 => {
                        eprintln!(
                            "lm-mail: retention — {} marked, {} unmarked, {} messages removed, \
                             {} threads removed",
                            r.marked, r.unmarked, r.messages_removed, r.threads_removed
                        );
                    }
                    Ok(_) => {}
                    Err(e) => eprintln!("lm-mail: retention sweep failed: {e}"),
                }
                match snapshots {
                    Some(Ok(v)) if !v.is_empty() => {
                        eprintln!("lm-mail: removed {} expired migration snapshot(s)", v.len());
                    }
                    Some(Err(e)) => eprintln!("lm-mail: snapshot sweep failed: {e}"),
                    _ => {}
                }
                match blob_report {
                    Ok(r) if r.removed > 0 => {
                        eprintln!(
                            "lm-mail: blobs — {} removed, {} bytes freed, {} too young",
                            r.removed, r.bytes_freed, r.too_young
                        );
                    }
                    Ok(_) => {}
                    Err(e) => eprintln!("lm-mail: blob sweep failed: {e}"),
                }
            }
        }
    }
}

/// The file this connection actually has open, per SQLite.
///
/// ⚠⚠ Asked of the connection rather than threaded down from `store_path()`.
/// Six call sites reach `start_or_restart`, and a path passed through all of
/// them is six chances to pass a different one — while `pragma_database_list`
/// cannot disagree with the database it came from. That matters more than the
/// tidiness: `lm-relocate` exists in this tree precisely because paths here are
/// not fixed, and 06 §4's snapshots sit BESIDE the store wherever it is.
///
/// Returns `None` for a database with no file, which is what a `:memory:`
/// connection reports as an empty string.
fn store_file(conn: &rusqlite::Connection) -> Option<std::path::PathBuf> {
    let file: String = conn
        .query_row(
            "SELECT file FROM pragma_database_list WHERE name = 'main'",
            [],
            |r| r.get(0),
        )
        .ok()?;
    if file.is_empty() {
        return None;
    }
    Some(std::path::PathBuf::from(file))
}

/// Start the engine on its own thread.
///
/// ⚠ Returns `Ok(None)` when the store holds no usable account: the loop would
/// have nothing to poll, and a thread that exists only to sleep is a thread
/// whose failure modes nobody will ever see. It is started again by
/// [`start_or_restart`]'s caller once an account is created.
fn spawn(
    reader: lm_store::Reader,
    writer: lm_store::Writer,
    blobs: lm_blob::Blobs,
) -> Result<Option<Handle>, String> {
    let token = tokio_util::sync::CancellationToken::new();
    let (accounts, plans) = reader
        .read_blocking(&token, move |c| Ok(load(c)))
        .map_err(|e| e.to_string())??;

    if plans.is_empty() {
        return Ok(None);
    }

    let mut policy = lm_policy::EgressPolicy::new(lm_policy::EgressMode::Configured);
    for a in &accounts {
        policy = policy
            .with(&a.host, lm_policy::HostKind::MailOrCalendar)
            .map_err(|e| format!("account {}: host {:?} is unusable: {e}", a.id, a.host))?;
    }
    let tls = lm_imap::client_config(&[]).map_err(|e| format!("TLS setup: {e}"))?;

    let mut engine = Engine::new(lm_sync::engine::Rate::default());
    let stop = engine.stop_flag();
    let (tx, rx) = mpsc::channel();
    // ⚠ Shared with the sleep listener below, which is the only reader.
    let slept: Arc<std::sync::atomic::AtomicU64> = Default::default();
    // ⚠⚠ 04 §2.5's OTHER half of the suspend teardown. `CloseIdleConnections`
    // reaches the pool because the engine thread handles it; it cannot reach a
    // watcher, which is on its own thread blocked in `IDLE`. This flag is how
    // the watchers hear about a suspend. See `crate::sleep::spawn`.
    let suspending: Arc<std::sync::atomic::AtomicBool> = Default::default();
    // ⚠ ONE instance for the engine AND every watcher — see `crate::shared_creds`.
    let creds = Arc::new(crate::shared_creds::SharedCredentials::new(policy.clone()));

    let mut housekeeping = Housekeeping {
        writer: writer.clone(),
        blobs: blobs.clone(),
        clock: std::time::SystemTime::now,
    };

    let store = Pooled {
        reader,
        writer,
        token: token.clone(),
    };

    // ⚠ Cloned BEFORE the Runner takes ownership. 04 §2.5's watchers need the
    // same policy, TLS config, store and account list, and every one of them is
    // either an `Arc` or cheap — see `crate::watcher::WatchDeps`.
    let watch_limits = lm_sync::watch::WatchLimits::default();

    // 04 §2.1's ceiling, minus what 04 §2.5's watcher takes outside the pool.
    //
    // ⚠⚠ **`None` MEANS NO WATCHERS AT ALL, and refusing is the whole point.**
    // A watcher holding the last slot makes every background pass fail with
    // `PoolError::Exhausted` — which `pool.rs` says explicitly the breaker must
    // not count — while `last_error` has a single writer, so nothing surfaces
    // it. The observable result would be an account that never syncs, a breaker
    // reporting healthy, and no log line anywhere. Push is worth less than
    // sync, so push is what gets dropped.
    // ⚠ Not reachable with today's constants (4 - 1 = 3). It is here because
    // `DEFAULT_MAX` is a constant somebody will lower one day, and the failure
    // it guards is invisible in every surface the product has.
    let ceiling = watch_limits.pool_ceiling(lm_sync::pool::DEFAULT_MAX);
    if ceiling.is_none() {
        eprintln!(
            "lm-mail: pool ceiling {} leaves no slot for a pass once a watcher reserves {}; IDLE disabled, accounts will poll only",
            lm_sync::pool::DEFAULT_MAX,
            watch_limits.reserve
        );
    }
    let pool_ceiling = ceiling.unwrap_or(lm_sync::pool::DEFAULT_MAX);

    let watch_deps = crate::watcher::WatchDeps {
        policy: policy.clone(),
        tls: tls.clone(),
        creds: creds.clone(),
        store: store.clone(),
        tx: tx.clone(),
        suspending: suspending.clone(),
        stop: stop.clone(),
        limits: watch_limits,
    };
    let watch_accounts = accounts.clone();

    let mut runner = Runner {
        // ⚠ Empty: a pool is created lazily per account on its first pass, for
        // the same reason `creds` is opened lazily — an account that never
        // syncs should cost nothing.
        pools: Default::default(),
        store,
        blobs,
        accounts,
        policy,
        tls,
        creds: creds.clone(),
        slept: slept.clone(),
        pool_ceiling,
    };

    let join = std::thread::Builder::new()
        .name("lm-sync-engine".into())
        .spawn(move || {
            let mut ticker = ChannelTicker::new(rx);
            engine.configure(plans, std::time::Instant::now());
            engine.run(
                &mut ticker,
                &mut runner,
                &mut housekeeping,
                &mut AppProgress,
            )
        })
        .map_err(|e| format!("could not start the sync engine thread: {e}"))?;

    // 04 §2.5's PrepareForSleep — see `crate::sleep`.
    //
    // ⚠⚠ AFTER the engine thread exists, because the listener's first act on a
    // suspend is to send it a command; starting the listener first would open a
    // window in which a suspend delays the machine for a receiver that is not
    // reading yet.
    //
    // ⚠ A failure here is reported ONCE and never fatal. No system bus and no
    // logind is the ordinary case in a container — including all nine
    // support-matrix images — and refusing to sync mail because a laptop power
    // event cannot be observed would be the tail wagging the dog. What we fall
    // back to is `Pool::take`'s `NOOP`, which is what happened before this
    // module existed.
    match crate::sleep::spawn(tx.clone(), slept, suspending.clone()) {
        // ⚠ Nothing to hold. The listener is a daemon thread for the process —
        // see `crate::sleep::spawn`, which used to return a handle that turned
        // out to own nothing.
        Ok(()) => {}
        Err(crate::sleep::NotWatching::AlreadyRunning) => {}
        // ⚠ A bug in `crate::sleep`, not a property of the machine — named
        // separately so it cannot hide among the ordinary container case.
        Err(crate::sleep::NotWatching::ListenerDied(why)) => {
            eprintln!("lm-mail: the sleep listener failed to start ({why}); this is a defect, not a machine without logind");
        }
        Err(crate::sleep::NotWatching::NoLogind(why)) => {
            eprintln!("lm-mail: no suspend integration ({why}); pooled connections will be checked with NOOP on resume instead");
        }
    }

    // 04 §2.5's IDLE watchers — see `crate::watcher`.
    //
    // ⚠⚠ AFTER the sleep listener, for the same reason the listener comes after
    // the engine thread: a watcher started first would be blocked in `IDLE`
    // with nothing able to tell it a suspend is happening, and the first lid
    // close would hold the machine for the full inhibit delay and then suspend
    // with the socket open anyway.
    //
    // ⚠ Failure to start any single watcher is reported and never fatal — that
    // account polls on its interval, which is what every account did before
    // this existed.
    // ⚠ Skipped entirely when the ceiling refused — see `pool_ceiling` above.
    let started = if ceiling.is_some() {
        crate::watcher::spawn_all(&watch_accounts, watch_deps)
    } else {
        0
    };
    if ceiling.is_some() && started != watch_accounts.len() {
        eprintln!(
            "lm-mail: {started} of {} IDLE watchers started; the rest will poll only",
            watch_accounts.len()
        );
    }

    Ok(Some(Handle {
        tx,
        stop,
        token,
        join: Some(join),
    }))
}

// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use lm_sync::driver::StoreAccess;
    use lm_sync::engine::Maintenance;

    // ⚠⚠ THE DEFECT THIS FIXED, AS A TEST. `pool_ceiling` used to be applied to
    // every account's pool at creation — the field's own comment said "including
    // one whose watcher thread failed to spawn or has since exited". These run
    // under `watch_reserve`'s guard because the registry is process-global.

    #[test]
    fn an_account_with_no_watcher_gets_the_whole_configured_ceiling() {
        let _g = crate::watch_reserve::locked_for_test();
        assert_eq!(
            ceiling_for(1, 3),
            lm_sync::pool::DEFAULT_MAX,
            "a slot was held back for a watcher that does not exist"
        );
    }

    #[test]
    fn a_watched_account_leaves_its_watcher_a_slot() {
        let _g = crate::watch_reserve::locked_for_test();
        let _r = crate::watch_reserve::Reservation::hold(crate::watch_reserve::reserve(1));
        assert_eq!(
            ceiling_for(1, 3),
            3,
            "the watcher's connection is not in the pool"
        );
    }

    #[test]
    fn the_slot_comes_back_when_the_watcher_stops() {
        let _g = crate::watch_reserve::locked_for_test();
        {
            let _r = crate::watch_reserve::Reservation::hold(crate::watch_reserve::reserve(1));
            assert_eq!(ceiling_for(1, 3), 3);
        }
        assert_eq!(
            ceiling_for(1, 3),
            lm_sync::pool::DEFAULT_MAX,
            "the reservation outlived the watcher — the absence lm_sync::watch recorded"
        );
    }

    #[test]
    fn one_accounts_watcher_does_not_tighten_anothers_pool() {
        let _g = crate::watch_reserve::locked_for_test();
        let _r = crate::watch_reserve::Reservation::hold(crate::watch_reserve::reserve(1));
        assert_eq!(
            ceiling_for(2, 3),
            lm_sync::pool::DEFAULT_MAX,
            "the ceiling was global when the reservation is per account"
        );
    }

    /// A real store, split the way the application splits it.
    fn split() -> (
        tempfile::TempDir,
        lm_store::WriterTask,
        lm_store::ReaderPool,
    ) {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = lm_store::Store::open(dir.path().join("store.db")).expect("store");
        let (writer, pool) = store.split(lm_store::PoolConfig::default()).expect("split");
        (dir, writer, pool)
    }

    /// ⚠⚠ THE STATE EVERY ONE OF THE NINE MATRIX IMAGES LAUNCHES IN. An empty
    /// store means no usable account, and the engine must decline to start
    /// rather than spawn a thread with nothing to poll — and, more to the
    /// point, must not fail, print, or delay startup. Session 11's
    /// "an early return would have failed 74/74 on nine images" was exactly
    /// this shape: a startup path only exercised where the store is empty.
    #[test]
    fn an_empty_store_starts_no_engine_and_is_not_an_error() {
        let (dir, writer, pool) = split();
        let blobs = lm_blob::Blobs::open(dir.path().join("blobs")).expect("blobs");
        let started = spawn(pool.handle(), writer.handle(), blobs).expect("spawn must not error");
        assert!(
            started.is_none(),
            "a thread was started with no account to poll"
        );
    }

    /// ⚠⚠ `Writer::write_blocking` PANICS INSIDE A RUNTIME BY DESIGN, and this
    /// is the seam that calls it. The test runs on a plain thread — like the
    /// engine's — so it asserts the arrangement the application relies on, and
    /// it would panic rather than fail if that ever moved onto a runtime.
    #[test]
    fn the_pooled_store_reads_through_the_pool_and_writes_through_the_writer() {
        let (dir, writer, pool) = split();
        let store = Pooled {
            reader: pool.handle(),
            writer: writer.handle(),
            token: tokio_util::sync::CancellationToken::new(),
        };

        store
            .write(|c| {
                c.execute(
                    "INSERT INTO accounts
                       (id, uuid, display_name, email, kind, protocol_config, secret_handle,
                        sync_policy, state, created_at, updated_at)
                     VALUES (7, 'u', 'A', 'a@example.com', 'imap', '{}', 'h', '{}', '{}', 0, 0)",
                    [],
                )
                .map(|_| ())
                .map_err(lm_sync::SyncError::Sqlite)
            })
            .expect("write");

        let seen: i64 = store
            .read(|c| {
                c.query_row("SELECT count(*) FROM accounts WHERE id = 7", [], |r| {
                    r.get(0)
                })
                .map_err(lm_sync::SyncError::Sqlite)
            })
            .expect("read");
        assert_eq!(
            seen, 1,
            "the write did not reach the connection the pool reads"
        );
        drop(dir);
    }

    /// ⚠ A failure inside the closure comes back as the domain's error, not as
    /// a store error. The nesting in `Pooled` exists to keep `SyncError` out of
    /// `lm-store`, and a flattened version would turn every mail-layer failure
    /// into an opaque "store" one.
    #[test]
    fn a_failure_inside_the_closure_keeps_its_own_error() {
        let (dir, writer, pool) = split();
        let store = Pooled {
            reader: pool.handle(),
            writer: writer.handle(),
            token: tokio_util::sync::CancellationToken::new(),
        };
        let got: Result<(), lm_sync::SyncError> =
            store.read(|_| Err(lm_sync::SyncError::Store("mine".into())));
        assert!(
            matches!(got, Err(lm_sync::SyncError::Store(ref m)) if m == "mine"),
            "the closure's own error was replaced: {got:?}"
        );
        drop(dir);
    }

    // --- 06 §5's housekeeping ---------------------------------------------

    /// The injected clock's reading, in epoch seconds.
    ///
    /// ⚠ A static rather than a closure because `Housekeeping::clock` is a bare
    /// `fn` pointer: production wants `SystemTime::now` itself, with no
    /// allocation and nothing to configure, and a `Box<dyn Fn>` would exist
    /// only for these tests.
    static TEST_NOW: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

    fn test_clock() -> std::time::SystemTime {
        std::time::UNIX_EPOCH + Duration::from_secs(TEST_NOW.load(Ordering::SeqCst) as u64)
    }

    /// ⚠⚠ **THE END-TO-END CLAIM OF THIS WHOLE SLICE, IN ONE TEST.** An
    /// expunged message is unfiled by `lm_sync::reconcile`, and from that
    /// moment nothing in Lamb Mail had ever removed it, its thread, its
    /// indexed text or the attachment on disk it kept alive. This runs the
    /// production `Maintenance` implementation — not the pieces — and requires
    /// all four to go.
    ///
    /// ⚠ Two visits, because that is the design: the first marks, the second
    /// collects. A test that ran housekeeping once and asserted nothing had
    /// happened would pass against an implementation that does nothing at all.
    #[test]
    fn housekeeping_collects_an_orphan_its_thread_its_index_and_its_blob() {
        let (dir, writer_task, _pool) = split();
        let writer = writer_task.handle();
        let blobs = lm_blob::Blobs::open(dir.path().join("blobs")).expect("blobs");
        let hash = blobs.put(b"an attachment nobody will want").expect("put");
        assert!(blobs.contains(&hash));

        writer
            .write_blocking({
                let hash = hash.clone();
                move |c| {
                    c.execute_batch(
                        "INSERT INTO accounts
                           (id, uuid, display_name, email, kind, protocol_config,
                            secret_handle, sync_policy, state, created_at, updated_at)
                         VALUES (1,'u','T','t@e','imap','{}','h','{}','{}',0,0);
                         INSERT INTO mailboxes
                           (id, account_id, name, path, role, role_source, delimiter)
                         VALUES (1,1,'INBOX','INBOX','inbox','special-use','/');
                         INSERT INTO threads (id, root_message_id, base_subject,
                                              message_count, unread_count,
                                              has_flagged, last_date)
                         VALUES (1,1,'subject',1,1,0,100);
                         INSERT INTO messages
                           (id, account_id, thread_id, sender_display, date_received,
                            body_state, created_at, updated_at)
                         VALUES (1,1,1,'Ada <ada@e.test>',100,'full',0,0);
                         INSERT INTO fts_map (rowid, message_id) VALUES (1,1);
                         INSERT INTO messages_fts
                           (rowid, subject, sender, to_addrs, cc_addrs, body, attachment_text)
                         VALUES (1,'quarterly','ada','','','confidential body','');",
                    )?;
                    c.execute(
                        "INSERT INTO message_parts
                           (message_id, part_path, mime_type, size_bytes, blob_hash)
                         VALUES (1,'2','application/pdf',29,?1)",
                        [&hash],
                    )?;
                    Ok(())
                }
            })
            .expect("seed");

        // The message is in NO mailbox — exactly what `apply_vanished` leaves
        // behind, and what 04 §2.3 promised a sweep would collect.
        let mut hk = Housekeeping {
            writer: writer.clone(),
            blobs: blobs.clone(),
            clock: test_clock,
        };

        let t0: i64 = 1_800_000_000;
        TEST_NOW.store(t0, Ordering::SeqCst);
        hk.run();

        let still_there = writer
            .write_blocking(|c| {
                Ok(c.query_row("SELECT count(*) FROM messages", [], |r| r.get::<_, i64>(0))?)
            })
            .expect("count");
        assert_eq!(
            still_there, 1,
            "the first visit collected — the 24h delay is not in force"
        );
        assert!(
            blobs.contains(&hash),
            "the blob went while its message was still here"
        );

        // A day and an hour later.
        TEST_NOW.store(t0 + 25 * 60 * 60, Ordering::SeqCst);
        hk.run();

        let (msgs, threads, fts, parts) = writer
            .write_blocking(|c| {
                Ok((
                    c.query_row("SELECT count(*) FROM messages", [], |r| r.get::<_, i64>(0))?,
                    c.query_row("SELECT count(*) FROM threads", [], |r| r.get::<_, i64>(0))?,
                    c.query_row("SELECT count(*) FROM messages_fts", [], |r| {
                        r.get::<_, i64>(0)
                    })?,
                    c.query_row("SELECT count(*) FROM message_parts", [], |r| {
                        r.get::<_, i64>(0)
                    })?,
                ))
            })
            .expect("counts");
        assert_eq!(msgs, 0, "the orphaned message was never collected");
        assert_eq!(threads, 0, "its thread outlived every message in it");
        assert_eq!(
            fts, 0,
            "the indexed text of a deleted message is still on disk"
        );
        assert_eq!(parts, 0, "its parts survived, so the blob stays referenced");
        assert!(
            !blobs.contains(&hash),
            "⚠⚠ the attachment is still on disk. Messages must be collected \
             BEFORE blobs within one visit, or nothing has released it yet"
        );
    }

    /// ⚠⚠ The ordering claim, isolated. If the blob sweep ran BEFORE the
    /// retention sweep, this attachment would survive the visit that deleted
    /// its message and go an hour later — a store that shrinks in two steps for
    /// no reason anyone could explain, and a test that only checked the end
    /// state after two visits would never see it.
    #[test]
    fn the_blob_goes_on_the_same_visit_that_collects_its_message() {
        let (dir, writer_task, _pool) = split();
        let writer = writer_task.handle();
        let blobs = lm_blob::Blobs::open(dir.path().join("blobs")).expect("blobs");
        let hash = blobs.put(b"attachment").expect("put");

        writer
            .write_blocking({
                let hash = hash.clone();
                move |c| {
                    c.execute_batch(
                        "INSERT INTO accounts
                           (id, uuid, display_name, email, kind, protocol_config,
                            secret_handle, sync_policy, state, created_at, updated_at)
                         VALUES (1,'u','T','t@e','imap','{}','h','{}','{}',0,0);
                         INSERT INTO messages
                           (id, account_id, sender_display, date_received,
                            body_state, created_at, updated_at)
                         VALUES (1,1,'Ada <ada@e.test>',100,'full',0,0);",
                    )?;
                    c.execute(
                        "INSERT INTO message_parts
                           (message_id, part_path, mime_type, size_bytes, blob_hash)
                         VALUES (1,'2','application/pdf',10,?1)",
                        [&hash],
                    )?;
                    Ok(())
                }
            })
            .expect("seed");

        let mut hk = Housekeeping {
            writer: writer.clone(),
            blobs: blobs.clone(),
            clock: test_clock,
        };
        let t0: i64 = 1_800_000_000;
        TEST_NOW.store(t0, Ordering::SeqCst);
        hk.run(); // marks
        TEST_NOW.store(t0 + 25 * 60 * 60, Ordering::SeqCst);
        hk.run(); // collects the message AND, in the same visit, the blob

        assert!(!blobs.contains(&hash));
    }

    /// ⚠ `pragma_database_list` is what tells the snapshot sweep where the
    /// store is, instead of a path threaded through six call sites. If it
    /// stopped agreeing with the real file, 06 §4's snapshots would be swept
    /// from the wrong directory — which is silent, because "no files matched"
    /// and "nothing was expired" look identical.
    #[test]
    fn the_store_file_is_read_from_the_connection_not_guessed() {
        let (dir, writer_task, _pool) = split();
        let writer = writer_task.handle();
        let got = writer.write_blocking(|c| Ok(store_file(c))).expect("query");
        assert_eq!(
            got,
            Some(dir.path().join("store.db")),
            "the snapshot sweep would look in the wrong directory"
        );
    }

    // -----------------------------------------------------------------------
    // 02 §5's `sync:progress` — the wire form
    // -----------------------------------------------------------------------

    use lm_sync::engine::Phase;
    use lm_sync::engine::Progress as _;
    use lm_sync::engine::SyncProgress as EngineProgress;
    use lm_sync::schedule::BreakerState;

    /// ⚠⚠ `EMITTER` is a `static`, so these tests share it and cargo runs them
    /// in parallel. This serialises them and resets the sink, which is the
    /// difference between a suite that passes and one that passes *usually*.
    fn emitter_guard() -> std::sync::MutexGuard<'static, ()> {
        static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        *EMITTER.lock().expect("emitter lock") = None;
        g
    }

    /// What the sink is currently holding, in account order.
    fn held_events() -> Vec<EngineProgress> {
        match EMITTER.lock().expect("emitter lock").as_ref() {
            Some(Sink::Waiting(m)) => m.values().cloned().collect(),
            _ => Vec::new(),
        }
    }

    fn engine_event(phase: Phase, breaker: BreakerState) -> EngineProgress {
        engine_event_with(phase, breaker, BreakerState::Closed)
    }

    /// ⚠ The three-argument form, for the tests that care which breaker is
    /// which. The two-argument one is kept because most callers do not, and
    /// making every one of them name `Closed` would bury the two that matter.
    fn engine_event_with(
        phase: Phase,
        breaker: BreakerState,
        local: BreakerState,
    ) -> EngineProgress {
        EngineProgress {
            account_id: 7,
            mailbox_id: 42,
            phase,
            breaker,
            local,
        }
    }

    /// ⚠⚠ **THE MAPPING IS THE PART THAT CAN BE SILENTLY WRONG.** Every field
    /// here is an integer or an enum the compiler is happy to see swapped:
    /// `account_id` for `mailbox_id`, `Open` for `Closed`. None of it fails to
    /// compile and none of it fails `tsc` — it renders a plausible sidebar
    /// describing the wrong account.
    #[test]
    fn the_wire_form_carries_every_field_across_unchanged() {
        let w = SyncProgress::from(engine_event(
            Phase::Finished {
                stored: 5,
                refused: false,
            },
            BreakerState::Closed,
        ));
        assert_eq!(w.account_id, 7);
        assert_eq!(w.mailbox_id, 42);
        assert_eq!(w.breaker, Breaker::Closed);
        // ⚠ Added with the field. This test's NAME is "every field", and a
        // field added without a line here would quietly make that false — which
        // is the same rot the session that added it spent itself removing.
        assert_eq!(w.local, Breaker::Closed);
        assert_eq!(
            w.phase,
            SyncPhase::Finished {
                stored: 5,
                refused: false
            }
        );
    }

    /// ⚠⚠ **THE TWO BREAKERS MUST NOT BE SWAPPED, AND NOTHING ELSE WOULD
    /// CATCH IT.** They are the same type, the same wire shape and adjacent in
    /// the struct, so a transposed mapping compiles, passes `tsc`, and renders
    /// a sidebar that tells a user with a locked keyring to go and look at
    /// their mail server. Distinct steps on each side are what make the
    /// transposition visible.
    #[test]
    fn the_two_breakers_do_not_swap_on_the_way_to_the_wire() {
        let w = SyncProgress::from(engine_event_with(
            Phase::Started,
            BreakerState::Open { step: 1 },
            BreakerState::Open { step: 3 },
        ));
        assert_eq!(
            w.breaker,
            Breaker::Backoff { step: 1 },
            "02 §8's breaker took the local breaker's step"
        );
        assert_eq!(
            w.local,
            Breaker::Backoff { step: 3 },
            "the local breaker took 02 §8's step"
        );
    }

    /// ⚠ The ordinary case, stated because it is the one that renders: a
    /// credential fault opens the LOCAL breaker and leaves 02 §8's closed, and
    /// the wire has to carry that asymmetry or the sidebar cannot draw it.
    #[test]
    fn a_local_fault_reaches_the_wire_without_claiming_the_server_is_backing_off() {
        let w = SyncProgress::from(engine_event_with(
            Phase::Failed {
                detail: "no credential store".into(),
                server_fault: false,
            },
            BreakerState::Closed,
            BreakerState::Open { step: 0 },
        ));
        assert_eq!(w.breaker, Breaker::Closed);
        assert_eq!(w.local, Breaker::Backoff { step: 0 });
    }

    /// ⚠⚠ `Open { step }` must become `Backoff { step }` **with the step
    /// intact**. A conversion that dropped to `Closed` would remove 02 §8's
    /// "surfaced in the sidebar rather than hidden" while every test about the
    /// breaker itself stayed green — the breaker would still work perfectly and
    /// simply never be visible, which is the failure this whole slice exists to
    /// end.
    #[test]
    fn an_open_breaker_reaches_the_wire_as_a_backoff_at_the_same_step() {
        let w = SyncProgress::from(engine_event(Phase::Started, BreakerState::Open { step: 3 }));
        assert_eq!(w.breaker, Breaker::Backoff { step: 3 });
        assert_eq!(w.phase, SyncPhase::Started);
    }

    /// A fault's words and its breaker verdict both survive the crossing.
    #[test]
    fn a_failure_keeps_its_detail_and_its_server_fault_flag() {
        let w = SyncProgress::from(engine_event(
            Phase::Failed {
                detail: "connection reset".into(),
                server_fault: true,
            },
            BreakerState::Open { step: 0 },
        ));
        assert_eq!(
            w.phase,
            SyncPhase::Failed {
                detail: "connection reset".into(),
                server_fault: true,
            }
        );
    }

    /// ⚠⚠ **THE LAUNCH WINDOW, NOW HELD RATHER THAN DROPPED.**
    ///
    /// ❗ This test asserted the OPPOSITE until 2026-08-21 and was renamed
    /// rather than deleted, because the behaviour it pinned was real and the
    /// reason it changed is the point. It read
    /// `an_event_emitted_before_the_handle_exists_is_dropped_not_fatal`, and
    /// the drop was defended as costing "at most the first `Started` of the
    /// first pass". **Driving it on the rig showed that framing was too kind:**
    /// the first job is due immediately, so a first sync — the longest pass
    /// there is, and the one a user most wants a dot for — was exactly the pass
    /// whose `Started` fell in the window.
    ///
    /// ⚠ It still asserts through the SINK rather than through Tauri: whether
    /// an event was delivered cannot be checked without an `AppHandle`, and
    /// constructing one needs a running application. What is checkable here is
    /// that the event was RETAINED, which is the half that was missing.
    #[test]
    fn an_event_emitted_before_the_handle_exists_is_held_not_dropped() {
        let _lock = emitter_guard();
        let mut sink = AppProgress;
        sink.emit(engine_event(Phase::Started, BreakerState::Closed));
        let held = held_events();
        assert_eq!(held.len(), 1, "the event must be retained, got {held:?}");
        assert_eq!(held[0].phase, Phase::Started);
    }

    /// ⚠⚠ **THE LATEST PER ACCOUNT, NOT A HISTORY — AND THIS IS A CORRECTNESS
    /// PROPERTY, NOT A SIZE OPTIMISATION.** Replaying a queue would announce a
    /// pass as *starting* that has since finished, so the dot would pulse for a
    /// pass that is over. Keeping the latest converges on the state the UI
    /// would have reached had it been listening all along — which is exactly
    /// what `App.tsx` does with these events.
    /// ⚠ It is also what makes the buffer bounded without a cap: one entry per
    /// account, and a cap on a loop that runs for the life of the application
    /// would be either a leak or a silent truncation.
    #[test]
    fn only_the_latest_event_per_account_is_held() {
        let _lock = emitter_guard();
        let mut sink = AppProgress;
        sink.emit(engine_event(Phase::Started, BreakerState::Closed));
        sink.emit(engine_event(
            Phase::Finished {
                stored: 4,
                refused: false,
            },
            BreakerState::Closed,
        ));
        let held = held_events();
        assert_eq!(held.len(), 1, "one account, one entry, got {held:?}");
        assert_eq!(
            held[0].phase,
            Phase::Finished {
                stored: 4,
                refused: false
            },
            "the FINISHED event must win — replaying the start would pulse a \
             dot for a pass that is already over"
        );
    }

    /// ⚠ Two accounts are two entries. The bound is the account count, so this
    /// is what stops the "latest wins" rule from collapsing unrelated accounts
    /// onto one another.
    #[test]
    fn two_accounts_are_held_separately() {
        let _lock = emitter_guard();
        let mut sink = AppProgress;
        let mut a = engine_event(Phase::Started, BreakerState::Closed);
        a.account_id = 1;
        let mut b = engine_event(Phase::Started, BreakerState::Closed);
        b.account_id = 2;
        sink.emit(a);
        sink.emit(b);
        let held = held_events();
        assert_eq!(held.len(), 2, "got {held:?}");
        let mut ids: Vec<i64> = held.iter().map(|p| p.account_id).collect();
        ids.sort_unstable();
        assert_eq!(ids, vec![1, 2]);
    }

    /// The event name is 02 §5's, spelled the way the specification spells it.
    ///
    /// ⚠ Pinned by a test because it is a string on both sides of a boundary
    /// the compiler does not cross: `App.tsx` subscribes with a literal, and a
    /// rename here would silently stop every event reaching the UI.
    #[test]
    fn the_event_is_named_the_way_02_5_names_it() {
        assert_eq!(PROGRESS_EVENT, "sync:progress");
    }
}
