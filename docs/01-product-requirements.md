# 01 — Product Requirements

Requirements are numbered and stable. Other documents reference these IDs; renumbering is a breaking change to the spec.

**Priority:** `P0` ship-blocking for v1.0 · `P1` v1.0 target, may slip to 1.1 · `P2` post-1.0.

---

## FR-1 Accounts and identity

| ID | Priority | Requirement |
| --- | --- | --- |
| FR-1.1 | P0 | Support unlimited concurrent mail accounts. Each has independent credentials, endpoints, signature, and sync policy. |
| FR-1.2 | P0 | Autoconfiguration: given an email address, resolve settings via Mozilla ISPDB, then RFC 6186 SRV records, then RFC 8314 well-known ports, then manual entry. Show which method succeeded. |
| FR-1.3 | P0 | OAuth 2.0 authorization code flow with PKCE (RFC 7636) for Google and Microsoft, using a loopback redirect on an ephemeral port. Refresh tokens stored per FR-10.2. |
| FR-1.4 | P0 | Password auth over TLS with SASL PLAIN/LOGIN/CRAM-MD5, and XOAUTH2 where required. |
| FR-1.4a | P0 | **iCloud**: IMAP/SMTP and CalDAV/CardDAV using an Apple **app-specific password**. Apple offers no OAuth to third-party clients, so this path must be first-class, not a fallback. Setup guides the user to appleid.apple.com and explains the 2FA prerequisite. Endpoints are known-good constants, not autodiscovered. |
| FR-1.5 | P0 | Per-account "take offline" toggle that pauses sync without deleting local data. |
| FR-1.6 | P1 | Multiple send identities (aliases) per account, each with its own display name, reply-to, and signature. |
| FR-1.7 | P1 | Import from Apple Mail: `.mbox` export, plus account settings from an exported plist where present. |
| FR-1.8 | P2 | Account migration export: full local store + settings as a single archive. |

## FR-2 Mail retrieval and sync

| ID | Priority | Requirement |
| --- | --- | --- |
| FR-2.1 | P0 | IMAP4rev1 (RFC 3501) with TLS 1.2+ only. Cleartext IMAP is refused with an explanatory error, not silently downgraded. |
| FR-2.2 | P0 | Use `CONDSTOR`/`QRESYNC` (RFC 7162) when advertised for incremental resync; fall back to UID-window scanning otherwise. |
| FR-2.3 | P0 | `IDLE` (RFC 2177) for push on the selected mailbox, with a 29-minute re-issue cycle and exponential backoff on failure. |
| FR-2.4 | P0 | Prefer JMAP (RFC 8620/8621) when the server advertises a session resource; use its `/changes` deltas and push via EventSource. |
| FR-2.5 | P0 | Bodystructure-aware fetch: headers and structure first, body text on demand, attachments on explicit request or when under the auto-download threshold. |
| FR-2.6 | P0 | Offline write queue: flag, move, delete, mark-read, and send operations recorded locally and replayed in order on reconnect, with conflict resolution per §FR-2.8. |
| FR-2.7 | P0 | `GMAIL-EXT` label semantics respected on Gmail (labels, not folders; All Mail deduplication). |
| FR-2.8 | P0 | Conflict policy: server wins for flags on divergence, local wins for message location if the local move is newer, and any unresolvable conflict is surfaced as a non-blocking notice with both states retained. |
| FR-2.9 | P1 | Configurable sync window per mailbox (all / 1 year / 6 months / 30 days / headers only). |
| FR-2.10 | P1 | Bandwidth-aware mode: suppress attachment prefetch and image loading on metered connections (detected via NetworkManager over D-Bus). |

## FR-3 Mail composition and sending

| ID | Priority | Requirement |
| --- | --- | --- |
| FR-3.1 | P0 | SMTP submission on 587 with STARTTLS or 465 implicit TLS. Generate RFC 5322-conformant messages with correct `Message-ID`, `Date`, `References`, and `In-Reply-To`. |
| FR-3.2 | P0 | Rich text composition producing `multipart/alternative` with a faithful `text/plain` alternative. Plain-text-only mode per identity. |
| FR-3.3 | P0 | Attachments with drag-and-drop, inline images via `cid:`, and a configurable size warning threshold. |
| FR-3.4 | P0 | Undo Send: hold outbound mail for a configurable 0–30 s window with an undo affordance in a toast. |
| FR-3.5 | P0 | Auto-save drafts every 5 s of idle to the local store and to the remote Drafts folder every 30 s. |
| FR-3.6 | P1 | Send Later with a local scheduler; queued messages visible in an Outbox and editable until dispatch. |
| FR-3.7 | P1 | Per-identity signatures with rich text, and a rule for placement above/below quoted text. |
| FR-3.8 | P1 | Recipient safety checks: external-domain warning, missing-attachment detection (body mentions "attached" with no attachment), and reply-all confirmation above a configurable recipient count. |

## FR-4 Mail organisation and browsing

| ID | Priority | Requirement |
| --- | --- | --- |
| FR-4.1 | P0 | Unified inbox aggregating all accounts, plus per-account mailbox trees, in a single collapsible sidebar. |
| FR-4.2 | P0 | Conversation threading using `References`/`In-Reply-To` with subject-normalisation fallback (RFC 5256 base subject rules). Threading is a view mode, toggleable. |
| FR-4.3 | P0 | Smart mailboxes: saved predicate queries over any indexed field, appearing as sidebar items, nestable in folders, with live counts. |
| FR-4.4 | P0 | Flags with seven colours plus named flags; multi-flag per message; flag filter in the sidebar. |
| FR-4.5 | P0 | VIP list; VIP senders get a badge, a dedicated smart mailbox, and separate notification treatment. |
| FR-4.6 | P0 | Message list with configurable preview line count (0–5), sort by date/from/subject/size/unread, and grouping by conversation. |
| FR-4.7 | P0 | Full-text search across headers, bodies, and attachment text, with a token-based search field (`from:`, `to:`, `subject:`, `has:attachment`, `is:unread`, `date:`, `mailbox:`) rendered as removable pills. |
| FR-4.8 | P1 | Attachment browser: a virtual view of all attachments across a mailbox, filterable by type and date. |
| FR-4.9 | P1 | Message categorisation into Primary / Transactions / Updates / Promotions, computed locally, user-correctable, and fully disableable. |
| FR-4.10 | P2 | Mail Drop-style large attachment offload to a user-configured WebDAV/S3 endpoint. |

## FR-5 Calendar

| ID | Priority | Requirement |
| --- | --- | --- |
| FR-5.1 | P0 | CalDAV (RFC 4791) with `sync-collection` (RFC 6578) incremental sync; ETag-based conflict detection. |
| FR-5.2 | P0 | Full RFC 5545 recurrence support including `RRULE`, `RDATE`, `EXDATE`, and `RECURRENCE-ID` overrides; correct handling of `BYSETPOS`, `BYDAY` with ordinals, and `WKST`. |
| FR-5.3 | P0 | Day, Week, Month, and Year views; mini-calendar; jump-to-date; today indicator. |
| FR-5.4 | P0 | Popover event inspector for create/edit, not a modal dialog. Escape cancels, Return commits. |
| FR-5.5 | P0 | Natural-language event entry: a single text field that parses "lunch with Sam Thursday 1pm at Blue Bottle" into title, attendee, date, time, and location. Deterministic parser first; LLM fallback only if enabled (FR-7.6). |
| FR-5.6 | P0 | Time zone correctness: events store `TZID` with IANA identifiers, render in the user's current zone, and display the original zone when it differs. Floating times handled per RFC 5545 §3.2.19. |
| FR-5.7 | P0 | Alerts: per-event and per-calendar defaults, delivered via XDG notifications, with snooze. |
| FR-5.8 | P0 | iMIP handling in mail: render invitations inline with Accept/Maybe/Decline, generate conformant REPLY, and process CANCEL and COUNTER. |
| FR-5.9 | P1 | Scheduling via CalDAV scheduling extensions (RFC 6638) when the server advertises them; iMIP-over-SMTP otherwise. |
| FR-5.10 | P1 | Free/busy lookup (RFC 6638 / RFC 4791 `free-busy-query`) shown in an availability strip when adding attendees. |
| FR-5.11 | P1 | Travel time computed from a location field, blocked before the event. Offline heuristic by default; routing provider optional and opt-in. |
| FR-5.12 | P1 | Read-only ICS subscriptions with a refresh interval and `webcal:` URL handling. |

## FR-6 Contacts

| ID | Priority | Requirement |
| --- | --- | --- |
| FR-6.1 | P0 | CardDAV (RFC 6352) sync of contacts for recipient autocomplete and display names. |
| FR-6.2 | P0 | "Previous recipients" store: addresses seen in sent mail, ranked by recency and frequency, merged into autocomplete and separately clearable. |
| FR-6.3 | P1 | Local address book for accounts without CardDAV; vCard 4.0 import/export. |
| FR-6.4 | P1 | Contact avatars from CardDAV `PHOTO`, then Gravatar if explicitly enabled, then generated monogram. Gravatar is off by default (egress). |

## FR-7 LLM features

| ID | Priority | Requirement |
| --- | --- | --- |
| FR-7.1 | P0 | A provider abstraction supporting at minimum: Anthropic Messages API, any OpenAI-compatible `/v1/chat/completions` endpoint, and a locally managed `llama.cpp` server. Provider selection is per-feature, not global. |
| FR-7.2 | P0 | All AI features are disabled by default and require explicit opt-in per feature, with a single global kill switch. |
| FR-7.3 | P0 | **Summarise thread** — a bounded summary of a conversation with per-message attribution. |
| FR-7.4 | P0 | **Draft reply** — generate a reply draft in the user's compose window. Never auto-sent under any configuration. |
| FR-7.5 | P0 | **Semantic find** — natural-language search over the mail corpus, combining FTS5 lexical retrieval with local embeddings (hybrid, reciprocal-rank fusion). |
| FR-7.6 | P1 | **Natural-language event entry fallback** — when the deterministic parser (FR-5.5) fails, offer LLM parsing if enabled. |
| FR-7.7 | P1 | **Extract** — pull action items, dates, and commitments out of a thread into a reviewable list. |
| FR-7.8 | P1 | **Triage** — classify and optionally act on incoming mail per user-defined criteria, subject to the approval model (FR-9.4). |
| FR-7.9 | P1 | **Schedule** — propose meeting times from a thread using local free/busy, then draft the invitation. |
| FR-7.10 | P0 | Streaming output for every generative feature, with visible cancellation. |
| FR-7.11 | P0 | Per-request cost and token accounting shown in a usage panel, with configurable monthly caps that hard-stop hosted calls. |
| FR-7.12 | P1 | Local model management: download, verify, and run GGUF models with a curated default list; report VRAM/RAM fit before download. |

## FR-8 MCP conformance

| ID | Priority | Requirement |
| --- | --- | --- |
| FR-8.1 | P0 | Ship an **MCP server** exposing mail and calendar as tools, resources, and prompts, over stdio and Streamable HTTP. |
| FR-8.2 | P0 | Implement protocol version negotiation per the MCP lifecycle; refuse unsupported versions with a clear error rather than guessing. |
| FR-8.3 | P0 | Ship an **MCP client** capable of attaching external servers over stdio and Streamable HTTP, with tool discovery and schema validation. |
| FR-8.4 | P0 | Every MCP tool declares a read/write classification. Write tools are gated per FR-9.4. |
| FR-8.5 | P0 | Support OAuth 2.1 authorization for remote MCP servers, including protected-resource metadata discovery and dynamic client registration where offered. |
| FR-8.6 | P1 | Expose MCP **resources** for mailboxes, threads, and calendars with stable URIs and subscription-based change notification. |
| FR-8.7 | P1 | Expose MCP **prompts** as named, argument-taking templates the user can invoke from the assistant. |
| FR-8.8 | P1 | Support **sampling** requests from attached servers, routed through the user's configured provider with an approval gate. |
| FR-8.9 | P2 | Support **elicitation** so servers can request structured user input mid-tool-call. |

## FR-9 Automation

| ID | Priority | Requirement |
| --- | --- | --- |
| FR-9.1 | P0 | Deterministic rules engine matching the Mail.app model: ordered rules, compound conditions (all/any), and actions (move, copy, flag, mark, forward, reply, run script, stop evaluating). |
| FR-9.2 | P0 | Rules run on new mail arrival and on demand against a selection. |
| FR-9.3 | P1 | Agentic automations: a trigger (new mail matching a predicate, schedule, or manual) plus a natural-language objective executed against the MCP tool surface with a bounded step count. |
| FR-9.4 | P0 | Three-level approval model per tool: `auto` (execute silently), `confirm` (require per-invocation approval), `never` (deny). Defaults: all read tools `auto`; `send`, `delete`, `move`, `reply`, and all external-server write tools `confirm`. |
| FR-9.5 | P0 | Full audit log of every automated action: timestamp, trigger, tool, arguments, result, model, and approval state. Exportable, never auto-pruned below 90 days. |
| FR-9.6 | P0 | A visible "undo" for every automated action that is reversible, and a clear indication where one is not. |
| FR-9.7 | P1 | Dry-run mode: execute an automation with all write tools stubbed, producing the action list without side effects. |

## FR-10 Security

| ID | Priority | Requirement |
| --- | --- | --- |
| FR-10.1 | P0 | TLS 1.2+ with certificate validation for all network operations; no user-facing option to disable validation. Pinning exceptions are per-host, explicit, and logged. |
| FR-10.2 | P0 | Credentials stored in the Secret Service API via D-Bus. Where unavailable, an encrypted local vault (Argon2id KDF, XChaCha20-Poly1305) unlocked by a user passphrase. Never plaintext on disk. |
| FR-10.3 | P0 | Remote content (images, trackers) blocked by default with a per-sender and per-message allow. Blocked-content count shown in the reading pane. |
| FR-10.4 | P0 | HTML mail rendered in a sandboxed webview context: no script execution, no plugin content, no top-level navigation, and a CSP that forbids all remote loads until unblocked. |
| FR-10.5 | P0 | Prompt-injection containment: message content passed to a model is wrapped as untrusted data with explicit provenance framing; tool-call decisions derived from untrusted content require the `confirm` gate regardless of the tool's default. |
| FR-10.6 | P0 | Secrets are never included in model context. The context builder redacts credentials, tokens, and vault contents structurally rather than by pattern match. |
| FR-10.7 | P0 | Egress policy modes: `local-only` (no non-configured host contacted), `configured` (default; only user-configured mail/cal/LLM/MCP endpoints), and `open`. `local-only` is enforced at the HTTP-client layer, not by convention. |
| FR-10.8 | P1 | OpenPGP and S/MIME: verify and decrypt on receipt, sign and encrypt on send, with key management via GnuPG agent and the system trust store respectively. |

## FR-11 Distribution

| ID | Priority | Requirement |
| --- | --- | --- |
| FR-11.1 | P0 | Single-file AppImage for x86-64, running on glibc ≥ 2.35 without installation. |
| FR-11.2 | P0 | Desktop integration: `.desktop` entry, AppStream metainfo, icons at all standard sizes, `mailto:` and `webcal:` handler registration. |
| FR-11.3 | P0 | Self-update via zsync delta, with GPG-signed releases and signature verification before swap. Updates never apply without consent. |
| FR-11.4 | P0 | XDG Base Directory compliance: config in `$XDG_CONFIG_HOME/lm-mail`, data in `$XDG_DATA_HOME/lm-mail`, cache in `$XDG_CACHE_HOME/lm-mail`. |
| FR-11.5 | P1 | aarch64 AppImage. |
| FR-11.6 | P1 | Wayland-native operation including fractional scaling, plus X11 fallback. |
| FR-11.7 | P2 | Flatpak and `.deb`/`.rpm` as secondary channels built from the same core. |

## FR-12 Appearance

| ID | Priority | Requirement |
| --- | --- | --- |
| FR-12.1 | P0 | Three viewing modes — **Light**, **Dark**, and **OLED** — plus *Match system*, which resolves `prefers-color-scheme` and substitutes the user's chosen dark variant. Selection persists per profile. The controls live in **Settings → Appearance** ([03 §11](03-ui-spec.md#11-settings)) and nowhere else: there is no appearance toggle in the toolbar, sidebar, or other chrome. |
| FR-12.2 | P0 | OLED mode uses true `#000000` backgrounds, non-white foreground text, opaque (non-translucent) sidebar material, and lifted separator/accent values. See [03 §2.1](03-ui-spec.md#21-colour). A mode that merely darkens the Dark palette does not satisfy this. |
| FR-12.3 | P0 | Mode switching is a token swap: instantaneous, no reflow of the message list, and no re-render or reload of message content in the isolated frame. |
| FR-12.4 | P0 | All three modes are covered by the build-time WCAG 2.2 AA contrast test (NFR-7) and by visual-regression baselines (NFR-7, [12 §7](12-testing-quality.md#7-ui-and-end-to-end)). |
| FR-12.5 | P1 | User-selectable accent colour, applied consistently across all three modes with per-mode luminance adjustment so it stays legible on both white and true black. |
| FR-12.6 | P1 | Message HTML is never force-inverted in dark or OLED mode. A per-message "dim images" control is offered instead, since inverting sender-authored content breaks logos, screenshots, and charts. |


## FR-13 Window chrome and menus

| ID | Priority | Requirement |
| --- | --- | --- |
| FR-13.1 | P0 | The application draws its **own menu bar inside the window**, shown by default. macOS supplies a system menu bar and Linux does not — KDE Plasma's global menu is an opt-in panel widget and GNOME has none — so an app that assumes the macOS arrangement ships with its menus missing. |
| FR-13.2 | P0 | The in-window menu bar is toggleable from **Settings → General** and from **View → Show Menu Bar**, for users whose desktop already presents the application menu. |
| FR-13.3 | P0 | Settings is reachable from at least the toolbar and `Ctrl+,` in addition to the menu bar, so hiding the menu bar can always be undone. No command is reachable *only* from the menu bar. |
| FR-13.4 | P1 | Menu structure mirrors the reference (`Lm-mail`, File, Edit, View, Mailbox, Message, Format, Window, Help) so existing muscle memory transfers, with Settings under the application menu rather than under Edit. |
| FR-13.5 | P0 | Toolbar and sidebar glyphs are inline vector artwork, never an icon font — a missing font renders as tofu boxes rather than degrading, and the AppImage cannot assume host fonts. |

---

## Non-functional requirements

| ID | Priority | Requirement |
| --- | --- | --- |
| NFR-1 | P0 | **Cold start** to interactive ≤1.2 s with a 200k-message store on a 4-core 2020-class CPU with NVMe. |
| NFR-2 | P0 | **Message list scroll** sustains 60 fps at 200k rows; frame budget 16.6 ms with a hard ceiling of 8 ms for list rendering work. |
| NFR-3 | P0 | **Search latency** ≤150 ms p95 for first page over 200k messages. |
| NFR-4 | P0 | **Idle memory** ≤400 MB RSS with three accounts and 200k messages synced, excluding webview page cache. |
| NFR-5 | P0 | **Idle CPU** <0.5% with IDLE connections held open. |
| NFR-6 | P0 | **Durability:** no message loss on `SIGKILL` at any point. All local mutations are transactional; the outbound queue is crash-safe and idempotent on replay. |
| NFR-7 | P0 | **Accessibility:** full keyboard operability, AT-SPI exposure of all interactive elements, WCAG 2.2 AA contrast in **all three viewing modes**, honours `prefers-reduced-motion`. |
| NFR-8 | P0 | **Internationalisation:** UTF-8 throughout, RTL layout support, ICU-backed collation and date formatting, translatable strings via Fluent. |
| NFR-9 | P1 | **AppImage size** ≤120 MB compressed excluding any bundled model weights. Model weights are never bundled. |
| NFR-10 | P0 | **Recovery:** a corrupt store is detected on open and rebuilt from the server without data loss for server-backed content; local-only content is preserved in a quarantine file. |
| NFR-11 | P0 | **Observability:** structured logs (`tracing`), opt-in only crash reporting, and a diagnostics bundle command that redacts credentials and message content by default. |
| NFR-12 | P1 | **Local model performance:** first token ≤2 s and ≥15 tok/s for an 8B Q4_K_M model on a 2020-class 8-core CPU; GPU offload used when available. |
