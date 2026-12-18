# 02 — Architecture

## 1. Shape of the system

Lm-mail is a single desktop process tree: a Rust core that owns all state, network I/O, and policy, plus a webview that renders the UI and holds no authoritative state of its own. Optional child processes host local model inference and stdio MCP servers.

```
┌──────────────────────────────────────────────────────────────────────────┐
│ lm-mail (Tauri host process)                                             │
│                                                                          │
│  ┌───────────────────────────┐        ┌───────────────────────────────┐  │
│  │  Webview (WebKitGTK 4.1)  │        │  Rust core (tokio multi-thread)│ │
│  │  React 19 + TypeScript    │◄──IPC──►│                               │ │
│  │  - render only            │ typed  │  ┌─────────────────────────┐  │  │
│  │  - no credentials         │ cmds + │  │ command router          │  │  │
│  │  - no direct network      │ events │  ├─────────────────────────┤  │  │
│  │  - message HTML in a      │        │  │ store (SQLite WAL)      │  │  │
│  │    locked-down subframe   │        │  ├─────────────────────────┤  │  │
│  └───────────────────────────┘        │  │ mail engine  │ cal eng. │  │  │
│                                       │  ├──────────────┴──────────┤  │  │
│                                       │  │ sync scheduler          │  │  │
│                                       │  ├─────────────────────────┤  │  │
│                                       │  │ automation runtime      │  │  │
│                                       │  ├─────────────────────────┤  │  │
│                                       │  │ MCP server │ MCP client │  │  │
│                                       │  ├────────────┴────────────┤  │  │
│                                       │  │ LLM providers           │  │  │
│                                       │  ├─────────────────────────┤  │  │
│                                       │  │ policy + audit (egress, │  │  │
│                                       │  │ approvals, secrets)     │  │  │
│                                       │  └─────────────────────────┘  │  │
│                                       └───────────────┬───────────────┘  │
└───────────────────────────────────────────────────────┼──────────────────┘
                                                        │ spawn / stdio / HTTP
                         ┌──────────────────────────────┼─────────────────────┐
                         ▼                              ▼                     ▼
                ┌─────────────────┐          ┌──────────────────┐   ┌──────────────────┐
                │ llama-server    │          │ MCP server (ext) │   │ Remote endpoints │
                │ (child process) │          │ (stdio child)    │   │ IMAP/SMTP/CalDAV │
                └─────────────────┘          └──────────────────┘   │ JMAP/LLM/MCP     │
                                                                    └──────────────────┘
```

**Invariant:** the webview is a rendering surface. It never holds a credential, never opens a socket, and never sees a decrypted secret. Every capability it has is a typed IPC command that the core authorises.

## 2. Why Tauri and not the alternatives

Recorded in full in [ADR-0001](adr/0001-shell-tauri.md). Summary: the app needs (a) a mature TLS/IMAP/MIME/crypto ecosystem, (b) fine-grained control over a webview for untrusted HTML mail, (c) a small distributable, and (d) a UI toolkit that can express the target visual language without fighting a native theme. Rust gives (a) and the memory-safety properties this class of app needs when parsing hostile input. Tauri gives (b) and (c) — a ~10 MB shell against Electron's ~120 MB. Web tech gives (d): reproducing macOS-era vibrancy, spring animation, and control geometry in GTK4/libadwaita means fighting the toolkit's own design language at every step.

The cost is WebKitGTK: a single rendering engine, less consistent than Chromium, with real quirks on some distributions. That cost is accepted and mitigated by pinning to WebKitGTK 4.1, bundling it in the AppImage, and maintaining a rendering conformance suite (see [12 — Testing](12-testing-quality.md)).

## 3. Crate layout

A Cargo workspace. Each crate has one responsibility and a public API that does not leak its dependencies' types.

```
crates/
  lm-app/            # Tauri host: window, tray, IPC surface, lifecycle
  lm-core/           # Domain types: Account, Message, Event, Thread, Flag…
  lm-store/          # SQLite access, migrations, FTS5, blob cache, vectors
  lm-imap/           # IMAP client: connection pool, IDLE, QRESYNC, fetch planner
  lm-jmap/           # JMAP client: session, /changes, push
  lm-smtp/           # Submission, DSN handling, outbound queue transport
  lm-mime/           # Parse and build: RFC 5322/2045-2049, encodings, S/MIME, PGP
  lm-caldav/         # CalDAV + CardDAV: sync-collection, ETags, scheduling
  lm-ical/           # RFC 5545 parse/serialise, RRULE expansion, iMIP
  lm-sync/           # Scheduler, offline write queue, conflict resolution
  lm-search/         # Query parser, FTS5 planner, hybrid retrieval fusion
  lm-llm/            # Provider trait + Anthropic / OpenAI-compatible / local impls
  lm-mcp/            # MCP server, MCP client, transports, session lifecycle
  lm-automation/     # Rules engine, agent loop, approval gates, audit
  lm-policy/         # Egress enforcement, secret access, permission checks
  lm-secrets/        # Secret Service binding + encrypted-vault fallback
  lm-oauth/          # 10 §2.3's authorization-code flow with PKCE
  lm-collate/        # ICU sort keys — the ordering rule, shared with the UI
apps/
  ui/                # React 19 + Vite frontend
                     # NOTE: the M0 spike ships a single hand-written index.html
                     # here instead — deliberately, see docs/spike/README.md.
tools/
  xtask/             # Build, package, AppImage assembly, conformance runners
```

**Dependency direction is strictly downward.** `lm-core` depends on nothing in the workspace. `lm-policy` and `lm-secrets` are depended on by everything that touches the network or credentials, and depend on nothing but `lm-core`. Nothing depends on `lm-app`.

`lm-policy` is deliberately not a library of helpers — it owns the only HTTP client constructor in the workspace. A crate cannot make an outbound request without going through it, which is what makes `local-only` egress mode enforceable rather than aspirational (FR-10.7).

✅ **That constructor exists as of 2026-08-20**, with the first HTTP consumer: `lm_policy::HttpClient`, `reqwest` under `deny.toml`'s `wrappers = ["lm-policy"]`. ⚠⚠ **The dependency was chosen for enforceability, not for size, and the alternative was measured:** `hyper` + `hyper-rustls` cost **+2 crates** against reqwest's **+15**, because hyper 1.11 is already in the lock via Tauri — *and that is exactly why it was declined*. `wrappers` can only gate a crate that is not already in the tree for some other reason, so the hyper route would have degraded this section from a machine-checked rule to a convention. The 13 extra crates buy the check.
⚠ `cargo-deny`'s `warning[unused-wrapper]` — which had correctly reported "nothing here makes HTTP requests" since 2026-08-12 — disappeared by itself when the dependency landed, exactly as `deny.toml`'s comment predicted.
⚠ The client refuses redirects. `check` is applied to the URL the caller names, and a followed redirect connects to a host nobody checked — the whole policy defeated by one `Location` header the remote end controls.

**`lm-oauth` — ADDED 2026-08-20, and this section is the amendment.** The crate list above did not name it. 10 §2.3's flow needs both the HTTP client (`lm-policy`) and the credential record (`lm-secrets`), and the rule immediately above makes both of those bottom-level crates that depend on nothing but `lm-core` — so the flow cannot live in either without creating the sideways edge that rule exists to prevent. Putting it in `lm-sync` would give §3's scheduler a second responsibility. It therefore sits above both, which is also what lets `lm-smtp` and `lm-caldav` reach it later without depending on the scheduler.
⚠ The loopback redirect listener inside it is **hand-rolled** on `std::net`, which is the opposite call from the HTTP client — and deliberately: it serves one `GET` for the length of one sign-in, so there is no enforcement rule needing a nameable crate to gate, and an HTTP *server* dependency would be far larger than the code it replaces.

`lm-collate` exists for the same kind of reason, applied to a different hazard. Ordering a paged query needs byte-comparable sort keys, those come from ICU, and ICU is a C library — so binding it needs `unsafe`. `lm-store` is `#![forbid(unsafe_code)]`, and `forbid` cannot be overridden by an inner `allow`, which is precisely what makes it worth having. Rather than spend that property on one module, the `unsafe` gets a crate of its own: no dependencies, four foreign functions, a safe surface of two types. `lm-secrets` reached the same conclusion from the other side when it declined to `mlock` its own buffers.

**Added 2026-08-13**, and nothing depends on it yet — deliberately. Its keys are for a `sender_sort_key` column that lands with the code that writes messages, because migrations are forward-only and an empty column proves nothing. What exists now is the ordering *rule*, decided with evidence rather than inherited: [sender-sort-key-2026-08-13.md](spike/sender-sort-key-2026-08-13.md).

## 4. Threading and concurrency

One multi-threaded `tokio` runtime, with work partitioned by blocking characteristics:

| Pool | Work | Sizing |
| --- | --- | --- |
| Async runtime | Network I/O, protocol state machines, IPC dispatch | `num_cpus` workers |
| Reader pool | SQLite queries, blob I/O | 8 threads, bounded queue |
| Dedicated writer task | **All** SQLite writes, serialised through an mpsc channel | 1 |
| CPU pool (`rayon`) | MIME parse of large messages, embedding computation, RRULE expansion over long horizons | `num_cpus - 1` |
| Per-account connection tasks | One IDLE task and a small fetch-connection pool per account | 1 + up to 4 per account |

**Single-writer discipline.** SQLite is in WAL mode with many concurrent readers, but every write goes through one task. This eliminates a whole class of `SQLITE_BUSY` handling and makes transaction boundaries explicit and reviewable. Writes are batched: a sync pass that touches 5,000 messages issues one transaction, not 5,000.

**Cancellation is structural.** Every long-running operation takes a `CancellationToken`. Closing a mailbox cancels its outstanding fetches; cancelling a generation aborts the HTTP stream and, for local models, sends a stop to the inference server. Nothing relies on a task noticing that its receiver was dropped.

**Status, 2026-08-12.** The reader pool and read cancellation are done in `lm-store` and nothing calls them yet — see [store-concurrency-2026-08-12.md](spike/store-concurrency-2026-08-12.md). Two notes on the table above, both deliberate:

- The reader row said `spawn_blocking` until this landed. It was changed because the row is not implementable that way: tokio's blocking pool is process-wide, defaults to 512 threads and has an unbounded queue, so neither "8 threads" nor "bounded queue" survives contact with it, and a reader has to own its `Connection` for the life of the process besides. **The sizing and the bound are the requirement; the mechanism is a pool of dedicated OS threads.**
- The writer row already deviates the same way and for the same reason, and has since it landed: SQLite writes block, so it is a plain OS thread rather than a runtime task.

Cancellation reaches a query that is **already running**, not just a queued one, via SQLite's progress handler. Reads take a token; writes deliberately do not, because a cancelled write is a rolled-back transaction and it would fight the writer's drain-on-shutdown contract.

## 5. The IPC boundary

Tauri commands are the only path from UI to core. The boundary is typed at both ends from one source of truth: Rust types annotated for `ts-rs`, which emits `.d.ts` at build time. A UI change that expects a field the core does not send fails at `tsc`, not at runtime.

**Command shape.** Every command is `async`, returns `Result<T, AppError>`, and takes a single struct argument. No positional arguments, no `serde_json::Value` in a signature.

```rust
#[tauri::command]
async fn list_messages(
    state: tauri::State<'_, Core>,
    req: ListMessagesRequest,
) -> Result<Page<MessageSummary>, AppError>;
```

**Events flow the other way.** The core emits typed events for anything the UI must react to but did not ask for: `sync:progress`, `mail:new`, `message:updated`, `automation:approval-required`, `llm:token`, `mcp:server-state`. The UI subscribes; it never polls.

⚠⚠ **`sync:progress` has a launch window in which events are dropped, and it is a consequence of where the sync engine starts.** `main` starts the engine thread *before* `tauri::Builder` runs — deliberately, because a failure to start it must not take the window down with it, and a mail client that cannot sync is still a mail client that can read what it already has. There is therefore no `AppHandle` to emit through until `build()` returns, and `sync_engine::set_emitter` installs one at that point. Events emitted before it are discarded.

✅ **CLOSED 2026-08-21. Events emitted before the handle exists are now HELD and replayed when it arrives**, so nothing is lost. The sink keeps **the latest event per account**, not a queue — which is a correctness property before it is a size one: replaying a history would announce a pass as *starting* that has since finished, pulsing a dot for work that is over. Keeping the latest converges on the state the UI would have reached had it been listening throughout, which is exactly what `App.tsx` does with these events. It is bounded by the account count, so it needs no cap, and a cap on a loop that runs for the life of the application would be either a leak or a silent truncation.

⚠ **The superseded wording is kept because its estimate was WRONG and the correction is the useful part.** It read: *"The cost is bounded and is stated rather than hidden: what is lost is at most the first `Started` of the first pass, so a status dot may light a moment late."* Driving it on the rig showed that framing was too kind — the first job is due immediately, so a **first sync**, the longest pass there is and the one a user most wants a dot for, was precisely the pass whose `Started` fell in the window. "A moment late" was in fact "dark for the whole of the initial sync". **No mail was ever affected** — progress is a view of the store, never a change to it. ⚠ The emitter is installed after `build()` rather than from `.setup()` because a `.setup()` closure returns `Result` and an `Err` from it aborts the application; keeping the engine off the startup path and then wiring its emitter through a fallible callback would have reintroduced exactly what that decision avoided.

**Streaming.** LLM tokens and long sync progress use a channel-per-request pattern: the command returns a `stream_id`, the core emits `llm:token` events tagged with it, and the UI drops the subscription on completion or cancellation. This avoids both polling and unbounded event fan-out.

**Payload discipline.** The UI receives what it renders and nothing more. A message list request returns summaries (~200 bytes each), not bodies. Message HTML is delivered to the isolated render frame through a dedicated custom protocol handler, not through a command return value, so it never transits the main JS context.

## 6. Message rendering isolation

HTML mail is hostile input. It is rendered in a nested frame with:

- A custom URI scheme (`lmmail-body://<message-id>`) served by the Rust core, so the frame's origin is controlled and distinct from the app's.
- `sandbox` with only `allow-same-origin` — no scripts, no forms, no top-level navigation, no popups.
- A CSP delivered as a response header: `default-src 'none'; img-src lmmail-cid: lmmail-remote:; style-src 'unsafe-inline'; font-src 'none'`.
- HTML sanitised server-side (in Rust, via `ammonia` with a bespoke allowlist) before it reaches the frame — the CSP is defence in depth, not the primary control.
- Remote images rewritten to a `lmmail-remote:` scheme that the core refuses to resolve until the user unblocks (FR-10.3). Unblocking is per-message or per-sender and is recorded.

Link clicks are intercepted in the parent frame, checked for IDN/homograph and punycode deception, shown in the status area on hover, and opened through `xdg-open` only after policy check.

## 7. Data flow: a message arrives

Illustrates how the layers cooperate.

1. `lm-imap` IDLE task on account A receives `* 4823 EXISTS`.
2. It signals `lm-sync`, which schedules a fetch pass for that mailbox — coalescing with any pass already queued.
3. The fetch planner requests `UID FETCH` with `ENVELOPE BODYSTRUCTURE FLAGS INTERNALDATE RFC822.SIZE` for the new UID range, plus text bodies under the inline threshold.
4. `lm-mime` parses each message. Parsing is fallible and sandboxed by construction: no `unsafe`, hard limits on nesting depth (20), part count (500), and decoded size (100 MB), with a partial-parse result rather than a failure on limit breach.
5. The writer task inserts into `messages`, `message_parts`, and the FTS5 index in one transaction, and assigns a thread via `lm-core`'s threading rules.
6. `lm-automation` evaluates deterministic rules (FR-9.1) against the new rows. Actions are applied through the same store API the UI uses.
7. If a triage automation is enabled and its predicate matches, a job is enqueued for the agent runtime — asynchronously, never blocking the sync path.
8. The core emits `mail:new` with account, mailbox, thread, and summary. The UI updates counts and, if the relevant mailbox is visible, inserts the row.
9. If the sender is a VIP or the message matches a notification rule, a desktop notification is posted through the XDG portal.

Steps 4–6 are the only ones that can be slow; they run off the connection task so IDLE is never blocked.

## 8. Sync scheduling

`lm-sync` owns a priority queue of sync jobs. Priorities, highest first:

1. **Interactive** — user opened a mailbox, hit refresh, or searched a not-yet-synced range.
2. **Push-triggered** — IDLE/JMAP push said something changed.
3. **Outbound** — the offline write queue has pending operations.
4. **Periodic** — the per-account poll interval elapsed.
5. **Backfill** — historical messages within the sync window, running only when the queue is otherwise idle.

Each account has a token-bucket rate limiter to avoid tripping provider throttles, and a circuit breaker: three consecutive failures move the account to a backoff schedule (30 s → 1 m → 5 m → 15 m, capped) with the state surfaced in the sidebar rather than hidden.

**The offline write queue** is an append-only table of operations with a monotonic sequence number, an idempotency key, and a target. Replay is ordered per mailbox, parallel across mailboxes. An operation that fails permanently (message gone server-side, permission denied) is moved to a `failed` state and surfaced; it is never silently dropped, and it never blocks the queue behind it.

## 9. Error taxonomy

One error enum crosses the IPC boundary. Every variant carries enough for the UI to decide between retry, reauthenticate, reconfigure, and report.

```rust
pub enum AppError {
    Network   { retryable: bool, host: String, detail: String },
    Auth      { account: AccountId, kind: AuthErrorKind },   // Expired | Revoked | Rejected | MfaRequired
    Protocol  { protocol: Protocol, code: Option<String>, detail: String },
    Store     { kind: StoreErrorKind, recoverable: bool },
    Policy    { rule: PolicyRule, detail: String },          // egress denial, approval denial
    Provider  { provider: String, kind: ProviderErrorKind }, // RateLimited | Overloaded | ContextExceeded | Refused | Unavailable
    Mcp       { server: String, kind: McpErrorKind },
    Validation{ field: String, detail: String },
    Internal  { id: Uuid },                                  // logged with full context; opaque to the UI
}
```

Rules:
- **`Internal` is opaque.** Details go to the log with a correlation ID shown to the user; they never go to the UI.
- **Every error is actionable or explicitly not.** The UI maps each variant to a specific affordance — `Auth::Expired` renders a "Sign in again" button, not a red banner.
- **Retryability is data, not a string match.** No component inspects an error message to decide whether to retry.

## 10. Configuration

Three layers, most specific winning:

1. **Defaults** — compiled in.
2. **System policy** — `/etc/lm-mail/policy.toml`, read-only, for managed deployments. Can *restrict* (force `local-only` egress, disable AI, pin providers) but never loosen a user's stricter setting.
3. **User config** — `$XDG_CONFIG_HOME/lm-mail/config.toml`, human-editable, watched for changes and hot-reloaded where safe.

Secrets never appear in any of these. Config references credentials by handle; the handle resolves through `lm-secrets`.

## 11. What fails, and how

| Failure | Behaviour |
| --- | --- |
| Secret Service unavailable | Fall back to encrypted vault; prompt for passphrase once per session. Never fall back to plaintext. |
| Store corruption detected on open | Move the store aside, rebuild from servers, restore local-only content (drafts, rules, local calendars) from the quarantined copy. Report what was recovered. |
| Local model process crashes | Mark the provider unhealthy, fail the in-flight request with `Provider::Unavailable`, restart with backoff, do not silently reroute to a hosted provider. |
| MCP server misbehaves (bad schema, hang, flood) | Per-server timeout and output caps; a server exceeding them is quarantined with its state shown in the UI. Never blocks the app. |
| Disk full | Sync pauses, compose still works into an in-memory draft, a clear notice names the path and the shortfall. |
| Clock skew > 5 min | Warn; TLS and OAuth failures are attributed to skew rather than reported as generic auth errors. |

## 12. Extension points

Deliberately few, and all of them are MCP or config rather than a plugin ABI:

- **MCP servers** are the extension mechanism for capability (see [08](08-mcp-conformance.md)).
- **LLM providers** are configuration, not code, for anything OpenAI-compatible.
- **Rules and automations** are user data.
- **Themes** are a token file (see [03 — UI spec](03-ui-spec.md)); no arbitrary CSS injection, which would break the sanitisation model.

There is no in-process plugin API in v1.0. A plugin ABI would put third-party code inside the process that holds the user's credentials and parses hostile input; MCP puts it behind a process boundary and a permission model instead.
