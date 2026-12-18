//! 04 §2.5's `PrepareForSleep` — the caller `Pool::close_all` was written
//! without.
//!
//! ```text
//! logind  --PrepareForSleep(true)-->  this thread
//!                                       |  Command::CloseIdleConnections
//!                                       v
//!                                     engine loop  -->  Runner::close_idle_connections
//!                                       |  bumps `slept`
//!                                       v
//!                                     release the inhibitor  -->  machine suspends
//! ```
//!
//! # ⚠⚠ WITHOUT THE INHIBITOR THIS WHOLE MODULE IS DECORATIVE
//!
//! `PrepareForSleep(true)` is a notification, not a request. logind sends it and
//! suspends — it waits only for processes holding a **delay** inhibitor, and
//! only for `InhibitDelayMaxSec`. A listener that merely subscribes to the
//! signal gets woken *while the machine is going down* and its work is a race it
//! usually loses. So taking the lock is not a refinement of this feature, it is
//! the feature; the signal subscription is the easy half.
//!
//! ✅ Measured on this machine 2026-08-26, rather than assumed: a `sleep`/`delay`
//! inhibitor is grantable to an ordinary uid (it appeared in
//! `systemd-inhibit --list` under uid 1000, unprivileged), and
//! `InhibitDelayMaxUSec` read 5,000,000 — five seconds. NetworkManager, UPower,
//! ModemManager and claude-desktop all hold exactly this kind of lock on the
//! same box, one of them for literally *"Application cleanup before suspend"*.
//!
//! # ⚠ The budget is READ, not hardcoded
//!
//! `InhibitDelayMaxSec` is configurable in `logind.conf`. Five seconds is this
//! machine's value, not a constant — and a hardcoded 5 s on a box configured to
//! 1 s would mean holding the lock past the point logind stops waiting, i.e.
//! suspending mid-teardown while believing there was time. [`spawn`]
//! reads the property and takes a fraction of whatever it says.
//!
//! # ⚠⚠ Absent logind is NORMAL and must not fail startup
//!
//! The nine support-matrix images run under Xvfb inside `docker run` with no
//! systemd and no system bus at all. So does any container, and so does a
//! machine using elogind's absence. Every failure here is a **degradation that
//! says so once** and never a startup error: the pool's `NOOP` liveness check
//! is the behaviour we fall back to, which is exactly the behaviour that
//! existed before this module.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lm_sync::engine::Command;

/// What fraction of logind's delay budget we are willing to spend.
///
/// ⚠⚠ NOT ALL OF IT. Releasing the inhibitor at the exact moment logind stops
/// waiting is a race with no margin — the round trip that releases it is itself
/// unbounded — and losing it means suspending with the teardown half done,
/// which is strictly worse than not trying. Two thirds leaves room for the
/// release to land.
const BUDGET_FRACTION: f64 = 0.66;

/// Used when logind will not say what its budget is.
///
/// ⚠ Deliberately SHORT. If the property could not be read, nothing is known
/// about how long this machine waits, and the safe direction under uncertainty
/// is to give the teardown less time rather than to hold a suspend open on a
/// guess.
const BUDGET_UNKNOWN: Duration = Duration::from_millis(750);

/// How often the ack counter is checked while waiting for the engine.
///
/// ⚠ A poll rather than a condvar because the counter is shared with a thread
/// that must not be given anything to block on. 10 ms is far below the budget
/// and far above the cost of an atomic load.
const ACK_POLL: Duration = Duration::from_millis(10);

/// ⚠⚠ Spawned at most once per process. A second listener would take a second
/// inhibitor and send a second command per suspend — the first harmless, the
/// second not, because `close_idle_connections` bumps the ack counter and two
/// bumps would let a *later* wait be satisfied by an *earlier* teardown.
static SPAWNED: AtomicBool = AtomicBool::new(false);

/// Why the listener is not running, when it is not.
///
/// ⚠ An enum rather than a logged string: "there is no system bus" and "logind
/// refused the lock" are different machines with different fixes, and a caller
/// that can only print them still should not be handed one sentence for both.
#[derive(Debug)]
pub enum NotWatching {
    /// Already spawned once in this process.
    AlreadyRunning,
    /// No system bus, no logind, or the lock was refused. Ordinary in a
    /// container.
    NoLogind(String),
    /// ⚠⚠ The listener thread stopped without answering — it panicked, or
    /// returned without sending. **A DISTINCT VARIANT BECAUSE FOLDING IT INTO
    /// [`NotWatching::NoLogind`] MADE A TEST UNABLE TO FAIL.**
    ///
    /// It used to share the timeout arm, so a `zbus::Connection::system()
    /// .await.unwrap()` in `watch` unwound the thread, dropped the ready
    /// channel, arrived here as `Disconnected`, and was reported as *"logind
    /// did not answer within 3s"* — about a thread that answered instantly by
    /// dying. The mutation was run and **three of four assertions caught their
    /// defect while this one passed**, which is how it was found.
    ///
    /// ⚠ It is also a different fault with a different fix: "this machine has
    /// no logind" is the ordinary container case and needs nothing, while "our
    /// own thread died" is a bug in this file.
    ListenerDied(String),
}

/// Start listening. Never fails the caller's startup.
///
/// ⚠ `slept` is the engine-side ack — see `sync_engine::Runner::slept`. The
/// listener reads it before sending and waits for it to CHANGE, so a teardown
/// that closed nothing is still an acknowledgement.
///
/// ⚠⚠ **RETURNS `()`, NOT A HANDLE, AND THE FIRST VERSION RETURNED A HANDLE.**
/// It was a `struct Watch { _private: () }` that the caller `mem::forget`-ed to
/// express "this lives for the process". Clippy refused it — *"call to
/// `std::mem::forget` with a value that does not implement `Drop`"* — and was
/// right about more than the lint: a type with no `Drop` owns nothing, so
/// `Watch` looked like an RAII guard while guarding nothing at all. Dropping it
/// on the floor and dropping it deliberately were the same program. The thread
/// is a daemon; saying so plainly is better than a value that implies a
/// lifetime it does not have.
///
/// ⚠ There is no `stop`. The thread is parked on a D-Bus signal stream, so
/// stopping it cooperatively means giving it a second thing to wait on, for a
/// shutdown path with nothing to clean up — the kernel closes the inhibitor fd
/// when the process exits. It does stop on its own if the engine's channel
/// closes, which is the case that would otherwise delay every suspend for a
/// receiver nobody is reading.
/// ⚠ `suspending` is set BEFORE the command is sent and cleared on resume.
/// 04 §2.5's IDLE watchers read it as their cancellation, because a watcher is
/// not on the engine thread and `Command::CloseIdleConnections` therefore
/// cannot reach it. See [`crate::watcher`].
///
/// ⚠⚠ THERE IS NO ORDERING REQUIREMENT BETWEEN THIS AND `close_all`, and that
/// is a PROPERTY OF THE WATCHER OWNING ITS CONNECTION OUTSIDE THE POOL rather
/// than luck. A leased watcher would have had one — `Pool::close_all` skips
/// checked-out connections, so the pool teardown would have had to wait for
/// every watcher to hand its lease back first. Outside the pool, the watcher
/// closes its own socket and the two teardowns are independent. What remains
/// is a DEADLINE, not an order: the watcher must notice within
/// `WatchLimits::poll` and that must be well inside `InhibitDelayMaxSec`.
pub fn spawn(
    tx: Sender<Command>,
    slept: Arc<AtomicU64>,
    suspending: Arc<AtomicBool>,
) -> Result<(), NotWatching> {
    if SPAWNED.swap(true, Ordering::SeqCst) {
        return Err(NotWatching::AlreadyRunning);
    }

    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();

    let spawned = std::thread::Builder::new()
        .name("lm-sleep".into())
        .spawn(move || {
            // ⚠⚠ Its own current-thread runtime, for the reason
            // `lm_secrets::probe_keyring` already states: 02 §4's concern is
            // a library bringing a rival SCHEDULER, not a runtime instance
            // for one connection. ⚠ And it must not be the engine's thread,
            // which `lm_sync::engine` requires to have no runtime at all.
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = ready_tx.send(Err(format!("no runtime for the sleep listener: {e}")));
                    return;
                }
            };
            rt.block_on(watch(tx, slept, suspending, ready_tx));
        });

    if let Err(e) = spawned {
        SPAWNED.store(false, Ordering::SeqCst);
        return Err(NotWatching::NoLogind(format!(
            "could not spawn the sleep thread: {e}"
        )));
    }

    // ⚠ Bounded. A system bus that accepts a connection and never answers
    // would otherwise park startup, and this is a nice-to-have feature on a
    // path that must reach a window.
    match ready_rx.recv_timeout(Duration::from_secs(3)) {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => Err(NotWatching::NoLogind(e)),
        // ⚠ The bus accepted a connection and then said nothing. Distinct from
        // the thread dying — see `NotWatching::ListenerDied`.
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(NotWatching::NoLogind(
            "logind did not answer within 3s; continuing without sleep integration".into(),
        )),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(NotWatching::ListenerDied(
            "the sleep listener thread stopped without answering".into(),
        )),
    }
}

#[zbus::proxy(
    interface = "org.freedesktop.login1.Manager",
    default_service = "org.freedesktop.login1",
    default_path = "/org/freedesktop/login1"
)]
trait LogindManager {
    /// ⚠ Returns a file descriptor, and **holding it is the lock**. Dropping it
    /// releases; there is no `Uninhibit` call.
    fn inhibit(
        &self,
        what: &str,
        who: &str,
        why: &str,
        mode: &str,
    ) -> zbus::Result<zbus::zvariant::OwnedFd>;

    /// ⚠ `true` means "about to suspend", `false` means "just resumed". One
    /// signal, two opposite meanings, and reacting to the wrong one closes
    /// connections at exactly the moment they are wanted again.
    #[zbus(signal)]
    fn prepare_for_sleep(&self, start: bool) -> zbus::Result<()>;

    #[zbus(property, name = "InhibitDelayMaxUSec")]
    fn inhibit_delay_max_usec(&self) -> zbus::Result<u64>;
}

/// Compute our share of logind's delay budget.
fn budget_from(usec: Option<u64>) -> Duration {
    match usec {
        Some(u) if u > 0 => {
            let ours = (u as f64 * BUDGET_FRACTION) as u64;
            // ⚠ Floored at the poll interval: a budget smaller than one poll
            // would mean never reading the ack even once, which reports "the
            // engine did not answer" on every suspend regardless of the truth.
            Duration::from_micros(ours).max(ACK_POLL)
        }
        _ => BUDGET_UNKNOWN,
    }
}

async fn watch(
    tx: Sender<Command>,
    slept: Arc<AtomicU64>,
    suspending: Arc<AtomicBool>,
    ready: std::sync::mpsc::Sender<Result<(), String>>,
) {
    let conn = match zbus::Connection::system().await {
        Ok(c) => c,
        Err(e) => {
            let _ = ready.send(Err(format!("no system bus: {e}")));
            return;
        }
    };
    let mgr = match LogindManagerProxy::new(&conn).await {
        Ok(m) => m,
        Err(e) => {
            let _ = ready.send(Err(format!("logind is not reachable: {e}")));
            return;
        }
    };

    // ⚠⚠ SUBSCRIBE BEFORE TAKING THE LOCK. Between the two there is a window,
    // and a suspend that begins inside it would find us holding a lock we are
    // not yet listening for the release of — the app delaying a suspend for
    // nothing, which is worse than not participating.
    let sleeps = match mgr.receive_prepare_for_sleep().await {
        Ok(s) => s,
        Err(e) => {
            let _ = ready.send(Err(format!("could not subscribe to PrepareForSleep: {e}")));
            return;
        }
    };

    let budget = budget_from(mgr.inhibit_delay_max_usec().await.ok());

    let mut lock = match take_lock(&mgr).await {
        Ok(fd) => Some(fd),
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    let _ = ready.send(Ok(()));

    // ⚠⚠ POLLED THROUGH `futures_core` RATHER THAN A `StreamExt`, and that is a
    // dependency decision rather than a style one. zbus 5.19 re-exports exactly
    // `async_trait`, `futures_core`, `ordered_stream` and `serde` — no
    // `futures-util` and no `futures-lite`. Reaching for `.next()` means adding
    // a futures crate to this workspace for one call, and `deny.toml` exists
    // because dependencies here are argued for rather than assumed. `poll_fn`
    // is std and says the same thing in three lines.
    use std::future::poll_fn;
    use zbus::export::futures_core::Stream;
    let mut sleeps = Box::pin(sleeps);
    while let Some(sig) = poll_fn(|cx| sleeps.as_mut().poll_next(cx)).await {
        let start = match sig.args() {
            Ok(a) => a.start,
            // ⚠ A signal we cannot decode is not a reason to stop watching: the
            // next one is very likely fine, and dropping the loop here would
            // silently disable sleep handling for the rest of the process.
            Err(_) => continue,
        };

        if !start {
            // Resumed. Re-arm for the next suspend.
            //
            // ⚠ Cleared HERE and nowhere else. A watcher supervisor parks while
            // this is set, so leaving it set after a resume would silently end
            // IDLE for the rest of the process — the failure would look like
            // "push stopped working after the laptop slept once", which is
            // exactly the kind nobody connects back to a power event.
            suspending.store(false, Ordering::SeqCst);
            //
            // ⚠⚠ NOTHING IS CLOSED HERE, and that is deliberate. On resume the
            // pool is already empty (we emptied it) or holds sockets whose
            // liveness `Pool::take`'s `NOOP` is about to establish. Closing
            // again would be busywork; triggering a sync would be a policy
            // decision belonging to the scheduler, not to a power event.
            lock = take_lock(&mgr).await.ok();
            continue;
        }

        // About to suspend.
        //
        // ⚠⚠ SET BEFORE THE COMMAND IS SENT, not after. The watchers are the
        // slow half of the teardown — they have to notice on their own poll —
        // so they get the head start. The engine's `close_all` is a memory
        // operation on a thread that is already awake.
        suspending.store(true, Ordering::SeqCst);
        let before = slept.load(Ordering::SeqCst);
        if tx.send(Command::CloseIdleConnections).is_err() {
            // ⚠ The engine is gone. Release and stop watching — a listener
            // holding a suspend open for a channel nobody reads is a laptop
            // that takes five seconds longer to sleep, for ever.
            drop(lock);
            return;
        }

        let deadline = Instant::now() + budget;
        while slept.load(Ordering::SeqCst) == before && Instant::now() < deadline {
            tokio::time::sleep(ACK_POLL).await;
        }

        // ⚠⚠ RELEASED WHETHER OR NOT THE ENGINE ANSWERED. The command is
        // handled on the engine loop's idle arm only, so a lid closed during a
        // pass leaves it queued behind up to a 30 s fetch — far past any
        // plausible budget. Holding on would not make the teardown happen; it
        // would only delay the suspend and then suspend anyway when logind
        // stopped waiting. See `Command::CloseIdleConnections`.
        drop(lock.take());
    }
}

async fn take_lock(mgr: &LogindManagerProxy<'_>) -> Result<zbus::zvariant::OwnedFd, String> {
    mgr.inhibit(
        // ⚠ `sleep` only. `shutdown` would delay every reboot for a teardown
        // that a terminating process gets for free, and `idle` is about the
        // screen.
        "sleep",
        "Lamb Mail",
        "Closing pooled IMAP connections before suspend",
        // ⚠⚠ `delay`, never `block`. A `block` inhibitor stops the machine
        // suspending at all until released, which for a mail client is taking
        // the user's laptop hostage over some idle sockets.
        "delay",
    )
    .await
    .map_err(|e| format!("logind refused a delay inhibitor: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ⚠⚠ The whole point of reading the property. A machine configured with a
    /// one-second delay must get a sub-second budget, not this machine's five.
    #[test]
    fn the_budget_is_a_fraction_of_what_logind_reports() {
        assert_eq!(
            budget_from(Some(5_000_000)),
            Duration::from_micros(3_300_000)
        );
        assert_eq!(budget_from(Some(1_000_000)), Duration::from_micros(660_000));
    }

    /// ⚠ A budget that cannot be read is SHORTER than the real one, never
    /// longer — the safe direction is to give up early rather than hold a
    /// suspend open on a guess.
    #[test]
    fn an_unreadable_budget_is_short_rather_than_generous() {
        assert_eq!(budget_from(None), BUDGET_UNKNOWN);
        assert_eq!(budget_from(Some(0)), BUDGET_UNKNOWN);
        assert!(
            BUDGET_UNKNOWN < budget_from(Some(5_000_000)),
            "the unknown-budget fallback must not exceed a real one"
        );
    }

    /// ⚠ A budget below one poll would never read the ack at all and would
    /// report "the engine did not answer" on every suspend, whatever happened.
    #[test]
    fn a_tiny_budget_is_floored_at_one_poll_rather_than_rounding_to_never() {
        assert_eq!(budget_from(Some(1)), ACK_POLL);
    }

    /// ⚠⚠ **STARTUP MUST NOT BLOCK OR PANIC ON A MACHINE WITH NO LOGIND**, and
    /// that machine is every one of the nine support-matrix images — they run
    /// under Xvfb inside `docker run`, with no systemd and no system bus. This
    /// is the path they all take.
    ///
    /// ⚠ It does not assert WHICH ordinary variant comes back: the answer
    /// legitimately differs between the container (no bus) and a developer's
    /// desktop (logind present), and a test demanding one would be red on the
    /// other machine for being right.
    ///
    /// ⚠⚠ **IT ASSERTS `ListenerDied` DID NOT HAPPEN, AND THAT LINE EXISTS
    /// BECAUSE THE FIRST VERSION OF THIS TEST COULD NOT FAIL.** Its doc comment
    /// claimed it caught "an `unwrap` on the bus connection (panic)". It did
    /// not: the panic unwinds the LISTENER thread, not this one, and reached
    /// the caller as a channel disconnect folded into the timeout arm. Running
    /// the mutation is what showed it — three of this module's four assertions
    /// caught their defect and this one sailed through.
    ///
    /// ⚠ Calls `spawn` exactly ONCE in this binary's test process, because
    /// `SPAWNED` is process-global by design. A second caller would get
    /// `AlreadyRunning` and assert nothing about the bus at all.
    #[test]
    fn startup_is_bounded_and_survives_a_machine_with_no_logind() {
        let (tx, _rx) = std::sync::mpsc::channel();
        let slept: Arc<AtomicU64> = Default::default();
        // ⚠ The watcher-cancellation flag. Nothing here reads it — this test is
        // about startup being BOUNDED — but it must be passed, and passing a
        // fresh one keeps the test from depending on any global.
        let suspending: Arc<AtomicBool> = Default::default();

        let at = Instant::now();
        let outcome = spawn(tx, slept, suspending);
        let took = at.elapsed();

        assert!(
            took < Duration::from_secs(4),
            "spawn took {took:?} — the ready channel is not bounded, so a bus \
             that accepts a connection and never answers would park startup"
        );
        // ⚠ Reported, not asserted: which arm this took is a property of the
        // machine. Printed so a run on a desktop and a run in the container are
        // distinguishable in the log rather than silently identical.
        assert!(
            !matches!(outcome, Err(NotWatching::ListenerDied(_))),
            "the listener thread died instead of reporting: {outcome:?}"
        );
        match outcome {
            Ok(()) => println!("logind present: the listener started"),
            Err(e) => println!("no sleep integration, as expected in a container: {e:?}"),
        }
    }
}
