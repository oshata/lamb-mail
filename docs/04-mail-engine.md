# 04 — Mail Engine

Covers `lm-imap`, `lm-jmap`, `lm-smtp`, `lm-mime`, `lm-sync`, and `lm-search`. Requirements referenced: FR-2, FR-3, FR-4.

## 1. Protocol selection

At account setup, and re-checked weekly:

1. If a JMAP session resource resolves (`.well-known/jmap` or an explicitly configured URL) and advertises `urn:ietf:params:jmap:mail`, **use JMAP**. It is a better protocol for this application: real deltas, batched method calls, and structured push.
2. Otherwise use **IMAP + SMTP**.

The account record stores the negotiated protocol and its capability set. A protocol change is a re-sync, not a migration — the local store is protocol-agnostic (see [06 — Data model](06-data-model.md)), and remote identifiers are stored per protocol in `message_remote_ids`.

## 2. IMAP client

### 2.1 Connection model

Per account:

| Connection | Purpose | Lifetime |
| --- | --- | --- |
| **IDLE connection** | One per watched mailbox (default: Inbox only; configurable up to 5) | Persistent, re-issued every 29 min |
| **Fetch pool** | 1–4 connections for sync and on-demand fetch | Pooled, idle-timeout 5 min |
| **Interactive** | Reserved slot so a user action never queues behind a backfill | On demand |

⚠️⚠️ **THIS PARAGRAPH USED TO SAY: *"Servers advertising a connection limit lower than the configured pool get the lower value."* CORRECTED 2026-08-28, because IMAP HAS NO SUCH MECHANISM.** No capability carries a connection count — `lm_imap::Capabilities` is an opaque set of NAMES for exactly that reason — so nothing ever advertises one. ❗ That, and not neglect, is why `Pool::limit_to` sat with no caller outside its own tests for the life of the project: there was nothing to feed it. A sentence describing a mechanism the protocol lacks is worse than a missing sentence, because it reads as a rule somebody forgot to implement.

**What the ceiling actually is.** The pool's ceiling is **ours**, and the only thing that legitimately lowers it is our own use outside the pool. 2.5's IDLE watcher owns a connection the pool does not lease, so `WatchLimits::pool_ceiling` subtracts that reservation: a watched account opens `DEFAULT_MAX` connections **in total** (4), not `DEFAULT_MAX` plus one per watcher (5). ⚠️ A watcher is refused outright rather than started when the subtraction would leave the pool no slot — a watcher on the last slot makes every pass fail with `PoolError::Exhausted`, which the breaker explicitly does not count, so the visible result would be an account that never syncs while reporting healthy.

**What a server can actually tell us, and it is never in advance.** The real signals are failures: a `BYE` greeting (Dovecot's *"Maximum number of connections from user+IP exceeded"*) and a `NO [ALERT]` (Gmail's *"Too many simultaneous connections"*). Both are already parsed — `lm_imap::Error::Bye` and `ResponseCode::Alert`. ⚠️ **A reactive path that tightens the pool off those is NOT built.** It is the honest version of what this paragraph used to promise, and it is named here rather than implied.

**Gmail's limit (15) and its behaviour of dropping the OLDEST connection** are the reason the direction of every error here is chosen deliberately: too few connections is a slower sync, too many is a silently killed socket — and the oldest socket is the IDLE watcher's. ⚠️ We are under 15 by arithmetic and always have been; what changed in 2026-08-28 is that we are now under it **by rule**.

TLS via `rustls` with the platform trust store (`rustls-native-certs`), TLS 1.2 minimum. `STARTTLS` is used only when the server does not offer implicit TLS on 993, and the post-STARTTLS capability list is re-read (never trusted from the pre-TLS greeting — STARTTLS command injection defence).

### 2.2 Capability handling

| Capability | Use |
| --- | --- |
| `CONDSTORE` (RFC 7162) | `HIGHESTMODSEQ` for flag-change deltas |
| `QRESYNC` (RFC 7162) | `SELECT … (QRESYNC …)` for vanished-message deltas — the single biggest sync win |
| `IDLE` (RFC 2177) | Push |
| `MOVE` (RFC 6851) | Atomic move; otherwise `COPY` + `STORE \Deleted` + `UID EXPUNGE` |
| `UIDPLUS` (RFC 4315) | `UID EXPUNGE` (avoids expunging other clients' deletions), `APPENDUID` |
| `LIST-EXTENDED` / `SPECIAL-USE` (RFC 6154) | Identify Sent/Drafts/Trash/Junk/Archive without name heuristics |
| `ENABLE`, `UTF8=ACCEPT` (RFC 6855) | UTF-8 mailbox names and addresses |
| `COMPRESS=DEFLATE` (RFC 4978) | Bandwidth reduction, enabled by default on metered links |
| `LITERAL+` (RFC 7888) | Round-trip reduction |
| `X-GM-EXT-1` | Gmail labels, thread IDs, and raw search |
| `NOTIFY` (RFC 5465) | Multi-mailbox push where available, replacing extra IDLE connections |
| `OBJECTID` (RFC 8474) | Stable `EMAILID`/`THREADID` that survive mailbox moves |

Special-use detection order: `SPECIAL-USE` attributes → Gmail `X-GM` folder attributes → localised name matching against a curated table → user assignment. The user's assignment always wins and is never overwritten by a later detection pass.

### 2.3 Sync algorithm

**Initial sync of a mailbox:**
1. `SELECT` (with `QRESYNC` parameters if we have prior state) → record `UIDVALIDITY`, `UIDNEXT`, `HIGHESTMODSEQ`.
2. If `UIDVALIDITY` changed from stored, the mailbox has been recreated server-side: drop local UIDs for it and resync from scratch, preserving message bodies keyed by `Message-ID` to avoid re-downloading.
3. Fetch envelope + structure for the newest N UIDs (N = sync window, default 500 for first paint), newest first.
4. Emit `sync:progress`; the UI can render as soon as the first batch lands.
5. Continue backfilling at low priority to the configured window boundary.

**Incremental sync with QRESYNC:**
```
SELECT "INBOX" (QRESYNC (<uidvalidity> <modseq> <known-uids>))
```
The server returns `VANISHED (EARLIER)` for deletions and `FETCH` for flag changes since `<modseq>` in one round trip. This is the fast path and covers the overwhelming majority of resyncs.

**Incremental sync without QRESYNC:**
1. `UID FETCH <last-known+1>:* (…)` for new messages.
2. `UID SEARCH ALL` over the sync window, diffed against local UIDs, to detect deletions. Rate-limited to once per 15 min per mailbox because it is expensive.
3. With `CONDSTORE`: `UID FETCH 1:* (FLAGS) (CHANGEDSINCE <modseq>)` for flag deltas. Without it, flags are refetched for the visible window on mailbox open.

**What a `VANISHED` UID does to the store — DECIDED 2026-08-20, because §2.3 said what to fetch and never what to keep.**

An expunged UID **unfiles** the message from that mailbox: its `message_remote_ids` and `message_mailboxes` rows go, so it leaves that mailbox's list, which is the user-visible meaning of an expunge. **The `messages` row stays**, even when that was its last mailbox.

- §5 of [06](06-data-model.md#5-retention-and-vacuum) already makes message lifetime a *retention* policy (per-mailbox sync window, FR-2.9), and 06 §1 already runs deletion as a background sweep with a 24-hour delay rather than inline. A sync step that deleted messages would be a second, competing retention policy.
- ⚠️⚠️ **And it could not be done completely until 2026-08-21. That blocker is now GONE, and the decision above is unchanged.** `messages_fts` was FTS5 with `content=''` and no `contentless_delete=1`, so a row could not be removed by `DELETE`: `fts_map` cascades away and the indexed text of a deleted message would have remained on disk, unreachable and unremovable. Migration **0005** added the option and `lm_sync::reconcile`'s `a_contentless_fts_row_cannot_be_deleted` — which **ran** the statement and required the refusal — went red on the day it landed, exactly as designed, and is now `a_contentless_fts_row_can_be_deleted_but_this_module_still_does_not`. ⚠️ **The first two reasons above were never contingent on it and are now the whole of the argument:** deletion belongs to 06 §5's delayed background sweep, not to a sync step, because step 2 below leaves an entire mailbox orphaned between `drop_local_uids` and `relink` and an inline delete would collect it mid-reset.

⚠️ **The cost, stated rather than glossed:** a message expunged from every watched mailbox is invisible to the list but still occupies the store, and `threads.unread_count` still counts it — **until the sweep runs**. ✅ **That sweep was BUILT 2026-08-21**: `lm_store::retention::sweep_messages` collects a message 24 hours after it is first observed to be in no mailbox, removes its FTS row, and repairs the thread rollup including `unread_count`. See [06 §5](06-data-model.md#5-retention-and-vacuum) for the mark-then-collect design and why the delay is measured from the observation rather than from the unfiling. *Unfiled, pending retention* is no longer a promissory note.

**FR-2.2's tiers are a value, not an assumption — added 2026-08-20.** `lm_imap::Reconcile` carries which of the three routes above a pass actually got: QRESYNC (flags and `VANISHED` in one round trip), CONDSTORE (flags only, explicitly, and no deletion signal at all), or neither. ⚠️⚠️ The distinction it exists for is *"nothing changed"* against *"we cannot know what changed"* — both leave the collections empty and they mean opposite things. ⚠️ QRESYNC is read from what was **`ENABLE`d**, never from the capability list: RFC 7162 lets a server advertise it and decline, and `SELECT` carries QRESYNC parameters only in the enabled case, so a tier chosen from the capability list claims a fast path the next command does not take.

**The fallback deletion check — BUILT 2026-08-20, and it is the most destructive code in the client.** Step 2's `UID SEARCH ALL` diff runs when QRESYNC is absent, gated on `mailboxes.last_uid_scan_at` (migration 0004) so it costs at most one sweep per 15 minutes per mailbox. Its output is *"every UID we hold that the server did not list"*, applied by **unfiling** those messages.

⚠️⚠️ **A `SEARCH` response that was truncated, misparsed, or answered for the wrong mailbox produces a SHORT list, which turns straight into "unfile most of the mailbox"** — no error, and nothing re-fetches afterwards because the UIDs are below `UIDNEXT`. So the result count is checked against the `EXISTS` the server gave in `SELECT`, and **the check is deliberately one-sided**: mail can arrive between `SELECT` and `SEARCH`, so more UIDs than `EXISTS` is ordinary, and fewer is the only direction that can destroy anything. A refused scan reports `VanishedSource::Unavailable` and **does not stamp the rate limit** — stamping it would buy a server that answers badly fifteen minutes of silence.

⚠️ `VanishedSource::UidScanDeferred` — *"nobody looked"* — is deliberately distinct from `Unavailable` — *"we looked and cannot trust the answer"*. The first is recoverable by looking; the second is not, and only one of them may arm a rate limit.

⚠️ **Still not built, and named so it is not read as covered:** `FlagSource::Unavailable` on a server with neither QRESYNC nor CONDSTORE. The full `UID FETCH 1:* (FLAGS)` this section calls for is scoped to *"the visible window on mailbox open"*, and there is no mailbox-open event yet.

### 2.4 Fetch planning

The planner batches aggressively and fetches lazily:

- **Envelope pass:** `UID FETCH <set> (UID FLAGS INTERNALDATE RFC822.SIZE ENVELOPE BODYSTRUCTURE)` in chunks of 200 UIDs.
- **Body pass:** for each message, choose parts from the bodystructure. Fetch `text/plain` and `text/html` parts under 256 KB inline; skip larger and all `application/*` parts.
- **Attachment pass:** on demand, or eagerly for messages under a configurable total size (default 1 MB) when on unmetered connections.
- **Coalescing:** requests for the same UID within 50 ms merge. Scrolling a list quickly does not produce a fetch per row.
- **Prefetch:** the 10 rows ahead of the viewport in scroll direction, cancelled on direction change.

Peek variants (`BODY.PEEK[]`) are used everywhere to avoid setting `\Seen` implicitly. Read state is only ever set by explicit user action or rule.

### 2.5 IDLE lifecycle

```
SELECT mailbox → IDLE → wait
  ├─ untagged EXISTS/EXPUNGE/FETCH  → DONE, trigger sync, re-IDLE
  ├─ 29 min elapsed                 → DONE, NOOP, re-IDLE
  ├─ TCP error / timeout            → reconnect with backoff, re-SELECT, re-IDLE
  └─ app suspend (system sleep)     → DONE, close; on resume, full incremental sync first
```

Sleep/wake is detected via `org.freedesktop.login1` `PrepareForSleep`. On resume, connections are assumed dead and rebuilt rather than probed — probing a half-open connection costs more than reconnecting.

## 3. JMAP client

Preferred where available. The session object is fetched at connect and cached with its `state` string.

- **Deltas** via `Email/changes` and `Mailbox/changes` with the stored `sinceState`, followed by `Email/get` for the returned created/updated IDs. A `cannotCalculateChanges` error triggers a full `Email/query` resync for the mailbox.
- **Batching:** one request carries the full method chain — `Mailbox/changes`, `Email/changes`, `Email/get` — using back-references (`#ids`) so a mailbox refresh is a single HTTP round trip.
- **Push** via `EventSource` on the push URL, falling back to polling at the account interval if the connection cannot be established.
- **Uploads/downloads** use the session's `uploadUrl`/`downloadUrl` templates; blob IDs are stored alongside message parts.
- **Submission** via `EmailSubmission/set`, which replaces SMTP for JMAP accounts including the send-later case (`undoStatus`, `sendAt`).

JMAP gives correct, cheap deltas and removes the UIDVALIDITY class of bugs entirely, which is why it is the preferred path despite the smaller server population.

## 4. MIME handling (`lm-mime`)

Parsing hostile input is the highest-risk surface in the application. Rules:

1. **No `unsafe`** in the crate; `#![forbid(unsafe_code)]`.
2. **Hard limits**, enforced during parse, producing a partial result rather than an error: nesting depth 20, part count 500, header count 1000, header line 8 KB, decoded size 100 MB.
3. **Lenient by design.** Real mail violates the RFCs constantly. The parser accepts bare LF, 8-bit headers, malformed `Content-Type` parameters, unterminated multiparts, and duplicate headers; it records a `quirks` bitmask on the message so bugs are diagnosable.
4. **Encoding detection** in order: declared charset → `Content-Language` hint → `chardetng` statistical detection → Windows-1252 fallback (never UTF-8 fallback, which mangles legacy mail). Undecodable bytes become U+FFFD; the original bytes are retained in the blob store so a later fix can re-decode.
5. **Header decoding** per RFC 2047 with the common malformations handled: unencoded 8-bit, adjacent encoded words without whitespace, and split multi-byte sequences across encoded words.
6. **Address parsing** per RFC 5322 with group syntax, obsolete forms, and IDN (`Punycode` ↔ Unicode, with a confusable check surfaced in the UI).

**Message generation** produces conformant output: correct `Content-Transfer-Encoding` selection (7bit / quoted-printable / base64 by content), RFC 2231 parameter continuation for long filenames, `format=flowed` for plain text (RFC 3676), and a generated `Message-ID` using a random UUID plus the sending domain — never a hostname or username that leaks local identity.

## 5. Threading (FR-4.2)

Threading is computed locally and stored, not recomputed on read.

**Algorithm** — the JWZ algorithm with modern adjustments:
1. Build a container graph from `References` and `In-Reply-To`. `References` is authoritative; `In-Reply-To` supplies the parent when `References` is absent or truncated.
2. Prune empty containers, promote orphans.
3. Group remaining roots by RFC 5256 base subject (strip `Re:`, `Fwd:`, `[list]` prefixes, locale-aware) **only when** the messages are within a 90-day window and share at least one participant. Unbounded subject grouping is how "Re: Hi" merges thirty unrelated conversations.
4. Where the server supplies a thread ID (`X-GM-THRID`, JMAP `threadId`, `OBJECTID` `THREADID`), it takes precedence over local computation and local threads merge into it.

Threads span mailboxes and accounts. A conversation in the unified inbox shows messages from Inbox, Sent, and Archive interleaved chronologically, which is what makes unified inbox useful rather than merely aggregated.

## 6. Search (`lm-search`)

### 6.1 Index

SQLite FTS5 with a `unicode61` tokenizer plus a custom prefix configuration:

```sql
CREATE VIRTUAL TABLE messages_fts USING fts5(
  subject, sender, to_addrs, cc_addrs, body, attachment_text,
  content='', contentless_delete=1,
  tokenize="unicode61 remove_diacritics 2",
  prefix='2 3 4'
);
```

- Ranked with BM25, weighted: subject ×4, sender ×3, To ×2, Cc ×2, body ×1, attachment text ×0.5.
- Kept in sync by triggers on `messages`, batched inside the sync transaction.

✏️ **Three corrections, all of them things the built index does differently.**

1. **`content='messages'` was never possible.** 06 §3.3 chose `content=''` — contentless — because the indexed text is not a projection of `messages` columns: `body` comes from a decode that happens at ingest time and lives nowhere else. `fts_map` is the rowid↔id indirection that replaced `content_rowid`.
2. **There are no triggers.** The FTS row is written inside the same transaction as the message insert, by `lm_ingest::insert`. Triggers on a contentless table cannot produce the decoded body.
3. **`recipients` became `to_addrs` and `cc_addrs` — migration 0006, 2026-08-21.** §6.2 below lists `to` and `cc` as separate fields; one indexed column made them the same query, so `cc:alex` returned mail Alex was only addressed on. ⚠️ The weights move with it: `bm25()` is positional, and five weights over six columns scores `body` as a recipient column and leaves attachment text unweighted.
- **Attachment text** extracted for PDF, DOCX, ODT, TXT, and HTML, capped at 1 MB per attachment, extracted lazily on a low-priority queue rather than during sync.
- CJK handled by a segmentation step before tokenisation (`icu4x` word segmenter), since `unicode61` does not segment scriptio continua.

### 6.2 Query language

The token grammar from FR-4.7:

```
query      := term*
term       := field ':' value | quoted | word | '-' term
field      := from | to | cc | subject | body | mailbox | account | has | is | date | before | after | larger | smaller
value      := word | quoted | range
```

`is:` accepts `unread`, `read`, `flagged`, `replied`, `forwarded`, `vip`, `attachment`, `encrypted`, `signed`.
`date:` accepts ISO dates, ranges (`2026-01-01..2026-06-30`), and relative terms (`today`, `yesterday`, `last week`, `this month`).

The parser produces an AST that compiles to a SQL query combining FTS5 `MATCH` with structured predicates on the `messages` table. Structured-only queries (`is:unread mailbox:Inbox`) skip FTS entirely and use covering indices.

### 6.3 Server-side search

For mail outside the local sync window, the query is also issued server-side (`UID SEARCH` / Gmail `X-GM-RAW` / JMAP `Email/query`) and results merged, marked as "not synced" until fetched. This makes search complete rather than search-what-you-have-cached.

### 6.4 Hybrid semantic retrieval (FR-7.5)

When "Related" is enabled:
1. Lexical retrieval via FTS5 → top 100.
2. Vector retrieval via `sqlite-vec` over message embeddings → top 100.
3. Fusion by reciprocal rank: `score = Σ 1/(60 + rank_i)`.
4. Return the fused top N.

Embeddings are computed locally by a small ONNX model (default: a 384-dimension MiniLM-class model, ~90 MB, shipped separately from the AppImage and downloaded on opt-in). Embedding never requires a hosted API — semantic search must work in `local-only` mode or it is not a feature this product can honestly offer.

Only subject + first 2 KB of body text are embedded, chunked at 512 tokens with 64-token overlap for long messages.

## 7. Sending (`lm-smtp`)

**Path:** compose → validate → enqueue → hold (undo window) → submit → record.

- Submission on 587 with `STARTTLS` required, or 465 implicit TLS. `AUTH` mechanism chosen by server advertisement, preferring `XOAUTH2` > `PLAIN` (over TLS) > `LOGIN` > `CRAM-MD5`.
- `8BITMIME` and `SMTPUTF8` (RFC 6531) used when advertised; otherwise headers are encoded and 8-bit bodies converted.
- `DSN` (RFC 3461) requested for failure notification where supported, with results correlated back to the outbound record.
- **Undo Send** (FR-3.4) holds the message in the outbound queue for the configured window. The queue is durable — a crash during the hold window does not lose the message, and on restart the hold is honoured for its remaining time.
- After successful submission the message is `APPEND`ed to Sent (unless the server does this automatically — Gmail does; detected via capability and provider table) with `\Seen` set.
- **Failure handling:** 4xx → retry with backoff (1 m, 5 m, 15 m, 1 h, then hourly to 24 h). 5xx → move to a failed state, surface in the Outbox with the server's text verbatim, offer Edit / Retry / Delete. Never silently retry a 5xx; a permanent rejection retried in a loop is how users get blocked by their provider.

## 8. Offline write queue

Every mutation the user makes while offline — and in fact every mutation, period, since the queue is the only write path — becomes an operation record:

```rust
struct Operation {
    seq: i64,              // monotonic, per-account
    account: AccountId,
    kind: OpKind,          // SetFlags | Move | Copy | Delete | Expunge | Append | Submit | CreateMailbox | …
    target: OpTarget,      // message ids or mailbox
    payload: Vec<u8>,      // serialised op-specific data
    idempotency_key: Uuid,
    attempts: u32,
    state: OpState,        // Pending | InFlight | Done | Failed
    created_at: Timestamp,
    last_error: Option<String>,
}
```

Rules:
- **Local state updates immediately.** The UI reflects the change before the server knows about it; the operation record is what makes that safe.
- **Ordering is per-mailbox.** Operations on different mailboxes replay in parallel; operations on the same mailbox replay in sequence, because move-then-flag and flag-then-move are not equivalent.
- **Coalescing** happens before dispatch: five flag toggles on one message become one `SetFlags`; a move followed by a move becomes one move to the final destination; a move followed by a delete becomes a delete.
- **Idempotency:** replay after an ambiguous failure (we sent it, we don't know if it landed) is safe. Flag setting is naturally idempotent; `APPEND` uses `APPENDUID` or a `Message-ID` existence check to avoid duplicates.
- **Failure is visible.** A permanently failed operation surfaces with the affected message and a specific action, and it does not block the rest of the queue.

## 9. Rules engine (FR-9.1)

Deterministic, evaluated in user order, matching the Mail.app model exactly because that model is what the target user knows.

```rust
struct Rule {
    id: RuleId,
    name: String,
    enabled: bool,
    order: i32,
    match_mode: MatchMode,          // All | Any
    conditions: Vec<Condition>,
    actions: Vec<Action>,
}

enum Condition {
    From(StringPredicate), To(StringPredicate), Cc(StringPredicate),
    AnyRecipient(StringPredicate), Subject(StringPredicate),
    BodyContains(String), HeaderMatches { name: String, pred: StringPredicate },
    SenderIsVip, SenderInContacts, SenderNotInContacts,
    MessageIsJunk, DateReceived(DatePredicate), SizeBytes(NumPredicate),
    AttachmentType(String), Account(AccountId), Mailbox(MailboxId),
}

enum Action {
    MoveTo(MailboxId), CopyTo(MailboxId), Delete,
    SetFlagColour(FlagColour), AddNamedFlag(String), MarkRead, MarkUnread,
    Forward { to: Vec<Address>, prefix: Option<String> },
    Reply { template: TemplateId },
    PlaySound(SoundId), Notify, SetCategory(Category),
    RunAutomation(AutomationId),   // bridge into the agentic layer
    StopEvaluating,
}
```

Evaluation runs on arrival (post-parse, pre-notification) and on demand against a selection. `RunAutomation` is the only action that can invoke a model, and it enqueues rather than executing inline — a rule must never block the sync path on an inference call.

Rules are evaluated locally even for server-side-filtered accounts, because server filters and local filters have different visibility and users expect their local rules to run.

## 10. Junk handling

Two layers:

1. **Server verdict** — trust `X-Spam-Flag`, `X-Spam-Status`, and the server's Junk folder placement. This is the primary signal.
2. **Local classifier** — a naive Bayes model over tokenised headers and body, trained on the user's own Junk/Not-Junk corrections, stored locally, never shared. Starts in "training" mode (marks but does not move) for the first 200 corrections.

No third-party reputation service is contacted. Junk classification is entirely local — a mail client that phones a reputation API about every incoming message is a privacy problem regardless of how good the filtering is.
