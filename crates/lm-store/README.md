# `lm-store` — the store

One SQLite database per user profile, per [06](../../docs/06-data-model.md).
**Nothing else opens the file**, which is why the `conn()` escape hatch carries
a note saying it is temporary.

## What exists

| Piece | State |
| --- | --- |
| Pragma set, **verified** rather than set | done |
| Forward-only migration runner, `user_version` bumped in-transaction | done |
| Downgrade guard (06 §4) with a message the user can act on | done |
| Migration `0001` — accounts, mailboxes, messages, threads, parts, FTS5 (§3.1–3.3) | done |
| Health probe: journal mode, schema version, rolled-back FTS5 round trip | done |
| Single-writer discipline (02 §4) | done — one writer thread, mpsc queue, batching, ordered shutdown |
| Reader pool (02 §4) | done — 8 threads, own connections, bounded queue, via `Store::split` |
| Cancellation (02 §4) | done — `CancellationToken` on every read, including in-flight |
| Calendar, contacts, rules, outbound queue, MCP state (§3.5–3.9) | not started |
| Blob store, retention sweeps, vacuum (§5) | not started |

## The writer

Every write goes through one thread (02 §4). SQLite in WAL mode takes many
concurrent readers and exactly one writer, and the usual way to discover that is
`SQLITE_BUSY` under load — a failure that depends on timing, shows up first in
production, and gets "fixed" with a retry loop that papers over an unclear
transaction boundary. Serialising removes the class instead of handling it.

The closure receives `&mut Connection` and owns its own transaction boundary,
which is what makes 02 §4's batching claim expressible: a sync pass touching
5,000 messages hands the writer **one** closure with one transaction, not 5,000
racing writes. Both shapes are tested.

It is a plain OS thread, not a runtime task: SQLite writes block, and a task
that blocks for the life of the process is a runtime worker permanently
unavailable for anything else. The library therefore depends on `tokio`'s
`sync` feature only — 02 §4 puts *one* runtime in the application, and a library
that brings its own scheduler is how a project ends up with two.

⚠️ **Shutdown does not wait for handles to be dropped, and that is deliberate.**
The first version joined the thread and relied on the channel closing when the
last `Writer` went away. That deadlocks whenever any clone is still alive — and
handles exist to be cloned and held, so "shut down once nobody holds one" is a
condition the caller cannot easily arrange or verify. It hung the test suite,
which is where it was caught. Shutdown now sets an explicit stop flag and pokes
the queue with a no-op so a parked thread wakes to see it. Work already queued
still runs (discarding it would be data loss that looks like a clean exit);
writes submitted afterwards fail with `WriterGone` rather than hanging.

A panicking write closure is caught, so one bad write does not kill the thread
and leave every later write in the process failing with an error that points
nowhere near the cause.

## The readers

`Store::split` hands back the writer and the pool together, so the two halves
cannot be built against different files or a different pragma set. Readers go
through the **same** `apply_pragmas` body as the writer — not a copy — because
`foreign_keys` is per-connection and off by default, and a reader that skipped
it would read through a schema whose `ON DELETE CASCADE` clauses it is not
enforcing while every query still looked completely normal.

Eight dedicated OS threads, each owning a connection for the life of the
process, fed by one bounded queue. **Not `spawn_blocking`**, despite 02 §4's
wording: tokio's blocking pool is process-wide, defaults to 512 threads and has
an unbounded queue, so neither the "8 threads" nor the "bounded queue" in that
row survives contact with it. That row is sizing, not an API choice — the
reasoning is in
[store-concurrency-2026-08-12.md](../../docs/spike/store-concurrency-2026-08-12.md).

Tokio's receiver is single-consumer, so the threads share it behind a `Mutex`.
The lock is held across `blocking_recv` — that is the parking spot — and
released before the job runs, so what is serialised is the handing-out of work
and never the work itself.

## Cancellation

02 §4 asks that every long-running operation take a `CancellationToken`. Reads
do, and it bites at two points:

1. **Before the query starts** — a cancelled job is discarded without touching
   SQLite. This is the common case: search-as-you-type queues a query per
   keystroke and all but the last are stale before a thread reaches them.
2. **While the query runs** — SQLite's progress handler, armed per job from the
   same token, aborts the statement. Without this, cancelling a search that has
   already begun scanning does nothing until it finishes, and the user
   experiences the cancel as ignored.

It surfaces as `StoreError::Cancelled`, deliberately distinct from a SQL error,
so a cancelled search is not shown to the user as a failure.

The handler also watches the shutdown flag, which is what bounds
`ReaderPool::shutdown`: a query nobody cancelled would otherwise pin its thread
and make process exit hang, indistinguishable from a deadlock. That was found by
perturbation, not by a test — Finding B in the spike write-up.

⚠️ Cancelling does **not** make a `read` call return early while every reader is
busy; a queued job is only inspected when a thread reaches it. A caller who must
not wait drops the future, which is what `tokio::select!` on their own token
does anyway.

**Writes take no token.** A cancelled write is a rolled-back transaction, which
is safe but not useful, and it would fight the writer's shutdown contract —
which deliberately *drains* rather than abandoning queued work, because
discarding a write is data loss. Readers discard on shutdown for the mirror-image
reason: discarding a query costs an answer nobody is waiting for.

## Two things that would otherwise be silently wrong

**Pragmas are read back.** `PRAGMA journal_mode = WAL` is a *request*. On a
filesystem that cannot support WAL — an NFS or SMB home directory — SQLite
quietly stays in `delete` mode and returns that as the statement's result.
Every write still works, so nothing looks broken, and the concurrency model the
rest of the application assumes is simply absent. `foreign_keys` is worse: it is
per-connection and **off by default**, so a connection that forgets it accepts
orphan rows into a schema whose `ON DELETE CASCADE` clauses read as though they
are enforced. Both are verified at open time, and there is a test that inserts
an orphan and requires the insert to fail.

**`user_version` is bumped inside the migration's own transaction.** Bumping it
afterwards leaves a window where the statements applied and the version did not,
and the next start replays them — for `CREATE TABLE` that is a hard failure on a
database that is perfectly fine.

## A known search gap, asserted so it cannot rot

`remove_diacritics 2` folds combining marks, not letters. `ü→u` works, so
*Müller* is found by typing *Muller*. But **ß is a letter**: *Grüße* folds to
`gruße`, and a user typing *Grusse* finds nothing. The same holds for `ø`, `æ`,
`ł`, and Turkish dotless `ı`.

The tempting fix is SQLite's ICU tokenizer and it is still the wrong one — but
**not for the reason given here until 2026-08-12**, which was that spike Finding
12 had measured ICU data *absent* on one of the nine images. It never was:
`libicudata.so.70` is bundled with all 170 CLDR tailorings and is identical on
every image ([Finding 15](../../docs/spike/README.md)). The divergence was the
session locale, and the UI now follows it on purpose
([`lib/collate.ts`](../../apps/ui-next/src/lib/collate.ts)).

The reasons that survive are about **matching, not ordering**: an index is a
durable artefact and a locale is a preference that changes, so tokenising with
the session's locale means a mailbox indexed under `tr_TR` stops matching after
a switch to `en_US`, with no migration to hang the invalidation off — and the
store file is portable between machines besides. Search also wants coarser
equivalence than sorting does: *Grusse* should find *Grüße* whatever alphabet
the user sorts by. Enabling `SQLITE_ENABLE_ICU` would also link ICU4C into a
Rust binary that currently links none.

So the fix remains a folding pass we own, applied identically at index and query
time, and it belongs with 03 §9's search work. Same conclusion, better reasons.

The test asserts **both** directions — that `gruße` matches and that `grusse`
does not — so if someone fixes the folding, the test fails and points at the
stale note rather than leaving a warning that is no longer true.

## Testing

```sh
docker run --rm -v "$PWD:/work" -w /work lm-mail/build-base:22.04 cargo test -p lm-store
```

39 tests. They are aimed at the failures that do not announce themselves:
foreign keys actually *enforced*, cascade actually reaching dependents,
re-opening not replaying a migration, a store from the future refused, FTS5
really matching, and the unread query using its partial index — that last one
asserted by reading `EXPLAIN QUERY PLAN`, because 06 §3.2 says it "must not
scan" and a row-count assertion passes just as happily against a full scan.

The writer tests run on a multi-threaded runtime and cover the cases that only
appear under contention: 50 concurrent writers all landing with no `SQLITE_BUSY`,
a 1,000-row batch as a single transaction, a failed batch rolling back without
disturbing the next write, a panicking closure leaving the writer usable, a
committed write visible to an independent reader connection, queued writes
surviving shutdown, and a post-shutdown write erroring instead of hanging.

The store is also exercised by the **shipped AppImage on all nine matrix
images**, where its health is a required condition of the self-test verdict.
See [matrix-2026-08-12.md](../../docs/spike/matrix-2026-08-12.md).

## Why nothing calls the reader pool, decided rather than deferred

**Settled 2026-08-13.** The pool exists, it is tested, and `lm-app` still only
opens the store for its health check. The open question was whether putting one
read through the pool *in the shipped binary* would be real matrix coverage or
ceremony. It is ceremony, and the reason is specific enough to be worth writing
down rather than rediscovering:

**The matrix varies distribution userspace, and that is the one axis the pool is
insensitive to.** `rusqlite` is `bundled` — SQLite is compiled from source into
the binary — so there is no host SQLite to differ. All nine images run one
kernel (this machine's) and one filesystem (overlayfs). What is left for a
ninefold run to disagree about, for eight extra connections to the same file, is
nothing.

The perturbation that *would* go red on the matrix and green under `cargo test`
exists, but it is **not in the pool** — it is in the wiring:

> Swap `reader.read(&token, …).await` for `reader.read_blocking(&token, …)` at
> the call site. `blocking_send` panics inside a runtime, so the shipped binary
> dies on all nine images.

That is a property of the *call site*, and a synthetic `SELECT 1` would only
protect a synthetic call site — M1's readers arrive through Tauri command
handlers that will look nothing like it. So the coverage does not transfer, and
wiring a read now buys a green row rather than a guarantee.

**What was done instead**, because it is the half that was genuinely missing:
`read_blocking` and `write_blocking` had **no call site anywhere in this suite**
— two public methods whose entire contract ("for callers that are not in async
context") lived in a doc comment. They now have four tests, including two that
assert the panic *happens*, so that the plausible repair — reaching for
`try_send`, which stops the panic and silently discards the `read_depth` bound —
cannot pass. P8, P9 and P10 in `packaging/perturb-store.sh` prove all three can
go red.

**This is a decision, not a leftover.** When M1 wires a real reader, the thing to
check is the call site's runtime context, and that check is now in place before
the caller is.
