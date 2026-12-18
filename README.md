# Lamb Mail

**A local-first Mail, Calendar, Contacts, and MCP Automation client for Linux, packaged as an AppImage.**

Lamb Mail brings a fast three-pane keyboard-driven mail workflow, RFC 5545 calendar & CalDAV/CardDAV sync, optional model-agnostic LLM assistance (local or API), and bounded agentic automations to Linux without vendor lock-in.

> All specification documents live in [`docs/`](docs/), and security architecture & verification reports are in [`SECURITY.md`](SECURITY.md) and [`docs/legal-review-1.0.md`](docs/legal-review-1.0.md).

---

## Implemented Capabilities (Milestones M0–M6)

- **Core & Security (`lm-policy`, `lm-store`, `lm-secrets`, `lm-sanitize`):**
  - SQLite WAL + FTS5 single-writer / multi-reader pool with `CancellationToken` interruption and pre-migration snapshot guards.
  - Pure-Rust TLS (`rustls`), single HTTP policy wrapper (`lm-policy`) with `local-only` / `configured` / `unrestricted` egress modes, `ammonia` HTML mail sanitisation inside an isolated `lmmail-body:` frame, and Secret Service / vault storage.
- **Full Mail Engine (`lm-imap`, `lm-mime`, `lm-ingest`, `lm-smtp`, `lm-sync`, `lm-oauth`):**
  - IMAP pool with IDLE, CONDSTORE/QRESYNC, Google/Microsoft OAuth (XOAUTH2), offline op-log coalescing & retry, rich-text `multipart/alternative` compose, attachments, drafts auto-save, Undo Send (`0–30 s`), signatures, deterministic rules (`RunAutomation`, `StopEvaluating`), and two-layer Junk filter.
- **Calendar & Contacts (`lm-ical`, `lm-caldav`, `lm-carddav`):**
  - Full RFC 5545 `RRULE` expander with `jiff` tzdb/DST support, Day/Week/Month/Year views, CalDAV sync (`sync-collection` + ETag fallback), iMIP RSVP with organizer alignment checks, natural-language event preview, CardDAV + local vCard 4.0 contacts, and weighted recipient autocomplete.
- **LLM Assistant & MCP (`lm-llm`, `lm-mcp`):**
  - Opt-in AI (off by default) supporting Anthropic, OpenAI-compatible, and loopback local `llama-server` profiles, pre-request monthly spend caps, thread summary, draft reply, structured extraction, and hybrid FTS5 + local embedding semantic search.
  - Built-in `--mcp-server` stdio JSON-RPC 2.0 server & isolated MCP client (`@secret:` handles, BLAKE3 description-mutation checks, quarantine).
- **Bounded Agentic Automation (`lm-automation`):**
  - Hard execution bounds (8 steps, 5m wall clock, 100k tokens, 20 calls, max 2 concurrent), taint override (`Auto` upgraded to `Confirm`), explicit Approval Cards (10-minute TTL), Dry Run (`would_execute`), inverse-order Undo, append-only `audit_log` (90-day floor, JSONL/CSV export), Triage, and free/busy Scheduling.
- **Polish, Import & Packaging (`lm-app`):**
  - Apple Mail (`.mbox` / `.plist`), Thunderbird profile, and vCard 4.0 import/export.
  - Fluent (`.ftl`) localization (`en`, `es`, `fr`, `ar` with RTL layout support), accessibility (`a11y.ts` + Orca release checklist), desktop integration, zsync + SHA-256/GPG update verification, `--uninstall`, and `x86_64` / `aarch64` AppImage pipeline.

---

## Verification & Development Commands

No host `cargo` is required when using the repository container helpers:

```bash
# Workspace crate tests & release gates
bash packaging/cargo-in-container.sh test -p lm-policy -p lm-ical -p lm-caldav -p lm-carddav -p lm-llm -p lm-mcp -p lm-automation -p lm-store

# Mutation / perturbation verification suite (BASE + 75 invariant checks)
bash packaging/harness-run.sh perturb-app

# Tauri command registry & legal/trademark gates
bash packaging/command-registry.sh
bash packaging/check-legal.sh
```

See [`docs/legal-review-1.0.md`](docs/legal-review-1.0.md) and [`SECURITY.md`](SECURITY.md) before publishing releases.

## License

Lamb Mail is licensed under the **Apache License, Version 2.0** (`Apache-2.0`). See [`LICENSE`](LICENSE) and [ADR-0009](docs/adr/0009-license-apache-2.md).
