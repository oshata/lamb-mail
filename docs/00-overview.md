# 00 — Overview and Scope

## 1. Problem statement

Users moving from macOS to Linux lose two applications with no close equivalent: Mail.app and Calendar.app. The gap is not feature coverage — Thunderbird and Evolution match or exceed Apple on raw features — it is *interaction model*. Apple's clients are organised around a small number of strong conventions:

- A single window with a persistent, collapsible sidebar and a three-pane message browser.
- A **unified inbox** that treats all accounts as one stream by default, with per-account drill-down available but not required.
- **Smart mailboxes** as saved queries that behave exactly like real mailboxes.
- Aggressive keyboard operability with a small, memorable shortcut set.
- A calendar whose primary interaction is a **popover inspector**, not a modal dialog.
- Natural-language event entry ("lunch with Sam Thursday at 1") as a first-class input path.

Linux clients generally optimise for configurability over convention. Lm-mail optimises for convention.

Separately, LLM features in mail clients today are bolted on: a "summarise" button wired to one vendor's endpoint, with the user's mail shipped wholesale to that vendor. Lm-mail treats the model as a swappable component and the mail corpus as a governed resource, using MCP as the interface on both sides.

## 2. Product summary

A desktop application for Linux that:

1. Manages multiple mail accounts (IMAP, JMAP, SMTP) with full offline capability.
2. Manages multiple calendars and contact stores (CalDAV, CardDAV, ICS subscriptions).
3. Presents both through a UI that follows macOS Mail/Calendar conventions from the Big Sur–Sequoia era.
4. Exposes its own data and actions as an **MCP server**, so any MCP-capable model or agent can operate the mailbox under policy.
5. Consumes **MCP servers** as tools, so the built-in assistant can reach beyond the mailbox.
6. Runs models via hosted APIs *or* fully locally, with no functional cliff between the two.
7. Ships as one AppImage with no installation step.

## 3. Target users

| Persona | Situation | What they need from Lm-mail |
| --- | --- | --- |
| **The switcher** | Long-time Mac user now on Fedora/Ubuntu for work. Muscle memory is macOS. | Layout and shortcuts that don't require relearning. Import from Apple Mail export. |
| **The privacy-bound professional** | Lawyer, clinician, journalist. Cannot send client mail to a third-party API. | Local model support that is not a degraded tier. Hard egress controls with proof. |
| **The high-volume operator** | Founder/PM/support lead, 200+ messages a day across three accounts. | Triage automation, drafting from templates, meeting scheduling without leaving the app. |
| **The tinkerer** | Runs Ollama, writes MCP servers, wants their tools in their mail client. | Documented MCP surface, config as text, no vendor lock. |

## 4. Scope

### 4.1 In scope for v1.0

**Mail**
- IMAP4rev1 (RFC 3501) with CONDSTORE/QRESYNC where offered; JMAP (RFC 8620/8621) preferred when the server advertises it.
- SMTP submission (RFC 6409) with STARTTLS and implicit TLS.
- OAuth 2.0 (PKCE, loopback redirect) for Gmail and Microsoft 365; SASL PLAIN/XOAUTH2/LOGIN for others.
- Unified inbox, per-account mailboxes, smart mailboxes, VIPs, flags with colours, threading/conversation view.
- Full-text offline search with the macOS-style token search bar.
- Compose with rich text and plain text, attachments, signatures per account, send-later, undo send.
- Deterministic rule engine (the Mail.app rules model), applied locally and on demand to selected messages.
- S/MIME and OpenPGP verification and decryption; signing and encryption on send.

**Calendar & contacts**
- CalDAV (RFC 4791) read/write, scheduling extensions (RFC 6638) where the server supports them.
- Local calendars and read-only ICS subscriptions with refresh intervals.
- Day / Week / Month / Year views, mini-calendar, popover inspector, natural-language event creation.
- iMIP invitation handling in mail (REQUEST/REPLY/CANCEL/COUNTER) with inline RSVP.
- Free/busy lookup, travel time, alerts and notifications.
- CardDAV contacts for autocomplete, avatars, and VIP resolution.

**LLM & automation**
- Provider abstraction over Anthropic Messages API, OpenAI-compatible endpoints, and local `llama.cpp` / Ollama.
- Built-in assistant with: summarise thread, draft reply, extract tasks and dates, triage/categorise, find (semantic search), schedule a meeting.
- MCP server exposing mail and calendar as tools/resources/prompts.
- MCP client for attaching external servers.
- Agentic automations with an explicit approval and audit model.

**Platform**
- x86-64 AppImage; aarch64 AppImage as a secondary artifact.
- Desktop integration: `.desktop`, AppStream metainfo, `mailto:`/`webcal:` handlers, XDG notifications, tray via StatusNotifierItem.
- Delta self-update over zsync, signed.

### 4.2 Out of scope for v1.0

- Exchange Web Services / MAPI (Microsoft 365 is supported via IMAP/SMTP + OAuth, and via Graph in a later milestone).
- Mobile or web clients.
- Notes, Reminders, or Tasks as separate apps (task *extraction* is in scope; a task manager is not).
- Windows and macOS builds. The core is portable, but only Linux is a supported target.
- Server-side spam filtering (client-side rules and a local classifier only).
- Multi-user or shared-mailbox delegation flows beyond what IMAP ACL exposes.

### 4.3 Explicit non-goals

- **Not a configurability showcase.** Where Apple's client makes a decision for the user, Lm-mail makes the same decision. Options are added only when a real user segment is blocked without them.
- **Not a model showcase.** LLM features must degrade to "absent" cleanly. Every core workflow works with all AI disabled.
- **Not a Flatpak-first app.** Flatpak and native packages may follow, but AppImage is the reference distribution and its constraints (bundled deps, no sandbox) shape the design.

## 5. Success criteria

| Criterion | Measure |
| --- | --- |
| Familiarity | A macOS Mail user completes triage of a 50-message inbox with no documentation. Measured in moderated usability testing, ≥8 of 10 participants. |
| Cold-start performance | Window drawn and last-viewed mailbox interactive in ≤1.2 s on a 2020-class laptop with a 200k-message store. |
| Search | Full-text query over 200k messages returns first page in ≤150 ms p95. |
| Offline fidelity | Every read, compose, flag, move, and calendar edit works offline and reconciles without user intervention on reconnect. |
| Local-model parity | Summarise and draft-reply features are rated usable with an 8B-class local model by ≥70% of testers who use them. |
| Egress control | With "local only" mode set, an on-host network capture during a full assistant session shows zero packets to non-configured hosts. |
| Distribution | AppImage runs unmodified on Ubuntu 22.04+, Fedora 38+, Debian 12+, Arch, and openSUSE Tumbleweed. |

## 6. Legal and trademark constraints

These constraints gate the design work and are non-negotiable.

1. **No Apple assets.** No icons, images, sounds, cursors, or animation curves extracted from macOS. All assets are original.
2. **No Apple fonts.** SF Pro, SF Symbols, and New York are licensed for use on Apple platforms only. Lm-mail bundles Inter and Inter Display, with `system-ui` fallback; symbols are drawn in-house or sourced from a permissively licensed set (Lucide, ISC).
3. **No decompilation or derivation from Apple binaries.** All behaviour is specified from observed, documented, public behaviour of shipping software.
4. **No trademark use implying endorsement.** The product is not called "Mail for Linux", is not marketed as an Apple product, and uses "macOS" only in nominative comparison ("familiar to macOS Mail users").
5. **Interaction design is the target, not trade dress.** Where a visual element is purely ornamental and strongly identified with Apple, it is reinterpreted rather than reproduced.

Product and marketing copy must be reviewed against this list before any public release.

## 7. Visual era

The reference design language is **macOS Big Sur through Sequoia (macOS 11–15, 2020–2024)**:

- Full-height translucent sidebar with vibrancy behind it.
- Unified toolbar merged with the title bar, no separate title strip.
- Rounded rectangle selection fills; large corner radii on the window and controls.
- Flat, coloured, filled symbol glyphs in the sidebar.
- Materials expressed as layered translucency, not as refractive glass.

The macOS 26 "Liquid Glass" redesign — with its refractive, specular, depth-layered material and re-shaped controls — is **explicitly out of scope**. Any visual proposal that introduces glass refraction, dynamic specular highlights, or the Tahoe-era control geometry is rejected by default. This is a deliberate product decision: the target user's muscle memory and aesthetic expectation is the Big Sur lineage.

## 8. Glossary

| Term | Meaning in this spec |
| --- | --- |
| **Account** | A configured mail or calendar identity with credentials and endpoints. |
| **Store** | The local SQLite database plus the on-disk blob cache for attachments and bodies. |
| **Sync engine** | The Rust subsystem that reconciles remote state with the store. |
| **Smart mailbox** | A saved query rendered as a mailbox in the sidebar. |
| **Conversation** | A set of messages grouped by threading rules; the UI unit in threaded view. |
| **Provider** | An LLM backend implementation (Anthropic, OpenAI-compatible, local). |
| **Tool** | An MCP tool: a named, schema'd, side-effecting or read-only operation. |
| **Automation** | A user-configured trigger + action pair, deterministic or agentic. |
| **Approval gate** | A required human confirmation before a side-effecting tool executes. |
| **Egress policy** | The rule set governing what data may leave the machine and to where. |

## 9. Related documents

Requirements are enumerated in [01 — Product requirements](01-product-requirements.md). Every requirement carries an ID (`FR-*`/`NFR-*`) that other documents reference; changes to behaviour should start there.
