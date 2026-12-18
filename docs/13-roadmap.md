# 13 — Roadmap

## Current Milestone Status

All core milestones (**M0–M6**) are implemented and verified in the repository:

| Milestone | Scope | Status |
| --- | --- | --- |
| **M0 — Foundations** | Workspace, Tauri shell, `lm-store` WAL/FTS5, `lm-secrets`, `lm-policy`, AppImage pipeline | Complete |
| **M1 — Mail read path** | `lm-imap`, `lm-mime`, OAuth (Google/Microsoft), `lm-sync`, search, UI list & reading pane | Complete |
| **M2 — Mail write path** | `lm-smtp`, rich compose, attachments, undo send, drafts, rules engine, Junk filter, durability | Complete |
| **M3 — Calendar & Contacts** | `lm-ical` (RFC 5545), `lm-caldav`, `lm-carddav`, iMIP, NL entry, Calendar & Contacts UI | Complete |
| **M4 — LLM & MCP** | `lm-llm`, `lm-mcp` (`--mcp-server` & client), opt-in Assistant, hybrid search, usage caps | Complete |
| **M5 — Automation** | `lm-automation`, injection eval gates, Approval cards, Dry run, Undo, Audit log, Triage & Schedule | Complete |
| **M6 — Polish & 1.0** | Importers (`.mbox`/Thunderbird/vCard), Fluent i18n/RTL, a11y, updater, legal & packaging | Complete |

---

## M0 — Foundations

- Cargo workspace, CI (build, test, lint, `cargo-deny`, `cargo-audit`), pinned toolchain.
- Tauri host, window chrome with custom traffic-light controls, three-pane shell.
- Typed IPC boundary with `ts-rs` generation wired into the build.
- `lm-store`: schema v1+, forward-only migrations, single-writer & multi-reader pool with `CancellationToken`, FTS5.
- `lm-secrets`: Secret Service binding plus encrypted-vault fallback (`Secret` zeroized on drop).
- `lm-policy`: single HTTP-client wrapper (`reqwest` exclusively inside `lm-policy`) and egress allowlist (`deny.toml`-enforced).
- Design tokens, light/dark/OLED themes, and AppImage bundle pipeline.

## M1 — Mail read path (6 weeks)

- `lm-imap`: connection pool, capabilities, `SELECT`/`FETCH`, IDLE, QRESYNC.
- `lm-mime`: parser with limits, encodings, the 4,000-message corpus suite.
- Account setup with autoconfiguration and OAuth (Google, Microsoft).
- Sync engine: initial sync, incremental, backfill, scheduling, backoff.
- Sidebar, virtualised message list, reading pane with the isolated render frame.
- Threading, unified inbox, flags, VIPs.
- FTS5 search with the token grammar and the search field UI.

**Exit:** a genuinely usable read-only mail client against Gmail, Fastmail, and Dovecot. Performance gates NFR-1/2/3 met.

## M2 — Mail write path (4 weeks)

- `lm-smtp`, compose window, rich text, attachments, signatures.
- Offline write queue with coalescing, idempotency, and replay.
- Undo send, send later, drafts sync.
- Deterministic rules engine and smart mailboxes.
- Junk handling (server verdict + local classifier).
- Durability testing: the kill -9 loops (NFR-6).

**Exit:** full mail client. Someone can use it as their daily driver with AI entirely absent — which is the bar the "AI is optional" claim has to clear.

## M3 — Calendar and contacts (5 weeks)

- `lm-caldav` and `lm-ical` with the full recurrence expander.
- The cross-implementation recurrence conformance suite — built before the UI, because a wrong expander invalidates everything above it.
- Calendar UI: four views, mini-calendar, popover inspector.
- Natural-language event entry (deterministic parser only).
- iMIP: invitations in mail, RSVP, updates, cancellations, with organiser alignment checks.
- CardDAV contacts, autocomplete ranking, previous recipients.

**Exit:** feature parity with the reference clients for mail and calendar, with no LLM code shipped yet.

## M4 — LLM and MCP (6 weeks)

- `lm-llm`: provider trait, Anthropic, OpenAI-compatible, local (`llama-server` lifecycle, model catalogue, fit estimation).
- Context builder with the caching layout, budgeting, and structural redaction.
- `lm-mcp`: server (tools, resources, prompts, both transports, OAuth resource-server role) and client (stdio + HTTP, discovery, isolation, quarantine).
- Assistant panel; summarise, draft reply, extract, semantic find.
- Embedding pipeline and hybrid retrieval.
- Usage accounting and caps.
- The adversarial eval suites, standing up as gates from the first feature rather than at the end.

**Exit:** all P0 AI features working on both a hosted and a local model; MCP conformance passing in both directions; adversarial evals at 100%.

## M5 — Automation (4 weeks)

- Agent runtime with bounds, the approval model, and the taint override.
- Approval cards, audit log and its UI, undo, dry run.
- Shipped automation templates with measured cost figures.
- Triage and schedule features.
- Full injection eval suite green as a release gate.

**Exit:** automation usable and safe enough to enable on a real mailbox.

## M6 — Polish and 1.0 (5 weeks)

- Accessibility completion and the Orca pass.
- Internationalisation: string extraction, RTL, ICU formatting, first three translations.
- Import from Apple Mail and Thunderbird.
- Onboarding flow.
- Performance tuning against the gates.
- zsync updater and the signing pipeline end to end.
- aarch64 build.
- Documentation, website, `SECURITY.md`, legal-constraint review.
- Beta programme, then 1.0.

**Exit:** 1.0.

---

**Total: ~34 weeks** to 1.0 at the assumed staffing.

## Revised sequencing for solo + AI staffing

The milestones above assume 3–4 engineers. For a single developer working with AI assistance, the *order* still holds — each milestone genuinely depends on the last — but the scope inside each has to be cut, and the total is not 34 weeks.

**What changes:**

| Decision | Rationale |
| --- | --- |
| **Providers ship in three waves, not at once** | Wave 1: plain IMAP/SMTP with app-specific passwords — covers **iCloud, self-hosted (Dovecot/Stalwart/Mailcow), and Fastmail-over-IMAP** with one code path and **no external verification gate**. Wave 2: OAuth for Gmail and Microsoft, built while their app verification is pending. Wave 3: native JMAP for Fastmail, which IMAP already covers functionally. |
| **JMAP moves out of M1** | It is the better protocol and the spec keeps it, but IMAP covers every day-one provider. Building both concurrently doubles the sync-engine surface for one developer. |
| **S/MIME and PGP move to post-1.0** | Verification only in v1; signing and encryption follow. Already the plan for signing (FR-10.8 is P1) — this makes verification P1 too. |
| **Calendar ships read-first** | CalDAV read, rendering, and iMIP display before write, scheduling, and free/busy. A calendar you can see is most of the value; a calendar you can edit is most of the work. |
| **Categorisation, attachment browser, travel time, send-later deferred** | All P1 or P2 already. Explicitly out of the first usable build. |
| **The bar for "done" moves** | Target a client the developer uses daily as their own mail client, not 1.0 feature parity. Dogfooding from M2 is worth more than any milestone gate. |

**What does not change:** the recurrence conformance suite before the calendar UI, the full mail client before any LLM code, and the adversarial evals as gates from the first AI feature. Those three orderings are why the plan works at all, and cutting them to save time is how the project acquires a class of bug it cannot find later.

## Post-1.0

| Version | Theme |
| --- | --- |
| 1.1 | Flatpak with a documented minimal permission set; `.deb`/`.rpm` |
| 1.2 | PGP and S/MIME signing/encryption on send (verification ships in 1.0) |
| 1.3 | Microsoft Graph backend for Exchange-only environments |
| 1.4 | Tasks: `VTODO` support and a Reminders-equivalent surface |
| 1.5 | Multi-window and multi-profile |
| 2.0 | Optional encrypted sync of local-only data (rules, smart mailboxes, automations) across the user's machines |

## Risk register

| # | Risk | Impact | Likelihood | Mitigation |
| --- | --- | --- | --- | --- |
| R1 | WebKitGTK rendering or crash variance across distributions | High | Low | Bundled WebKitGTK Closure with `$ORIGIN` rpaths, helper-process relocation ([ADR-0008](adr/0008-webkitgtk-relocation-strategy.md)), and multi-distro matrix smoke tests |
| R2 | Recurrence expander correctness | High | Medium | Cross-implementation suite built in M3 *before* the calendar UI; tzdata re-runs |
| R3 | Provider OAuth policy changes (Google/Microsoft app verification) | High | Medium | **Start verification on day one, in parallel with M0** — it is weeks of external review with no engineering content, and it gates nothing else. iCloud and self-hosted need no verification at all, so they carry M1 while it is pending |
| R4 | Local models too slow to be a real tier on typical hardware | Medium | Medium | Fit estimation and honest capability labelling; per-feature profiles so only the cheap features run locally on weak machines |
| R5 | MCP spec evolution | Medium | High | Version negotiation from day one; supported-revision table as data; conformance suite gates each addition |
| R11 | The renderer sandbox ([10 §4](10-security-privacy.md#4-rendering-untrusted-content-fr-103-fr-104) layer 3) is not in force | High | Medium | Helper-process relocation ([ADR-0008](adr/0008-webkitgtk-relocation-strategy.md)) gated on host `bwrap` capability probing; unsandboxed fallback surfaced honestly in health diagnostics |
| R6 | Prompt injection defeats the containment model | High | Medium | Controls sit at the capability layer, not the model layer; adversarial evals are release gates |
| R7 | Trade-dress or trademark challenge | High | Low | Original assets, no Apple fonts or icons, nominative-use-only naming, per-release legal review ([00 §6](00-overview.md#6-legal-and-trademark-constraints)) |
| R8 | AppImage size exceeds budget | Low | Medium | CI size gate at the commit level; exclude-list tuning |
| R9 | Scope creep into "another configurable Linux mail client" | Medium | High | The non-goals in [00 §4.3](00-overview.md#43-explicit-non-goals) are a review criterion, not a preamble |
| R10 | Sync correctness bugs causing data loss | Critical | Medium | Single-writer discipline, op-log idempotency, randomised kill-testing at 1,000 iterations nightly |

## Sequencing rationale

Three deliberate ordering choices:

1. **The full mail client ships before any LLM code.** If the AI layer were built alongside, the "works fine with AI off" property would be an assertion rather than a demonstrated fact.
2. **The recurrence conformance suite precedes the calendar UI.** Building the UI first would mean discovering expander bugs through user-visible symptoms months later.
3. **The adversarial evals are gates from the first AI feature.** Retrofitting a safety argument onto a shipped feature set is how the containment model becomes advisory instead of load-bearing.
