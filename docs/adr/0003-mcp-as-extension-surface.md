# ADR-0003 — MCP as the only extension surface

**Status:** accepted · **Date:** 2026-08-11

## Context

Two requirements point at the same place from opposite directions:

1. The LLM layer needs a tool interface — a way for a model to read mail, search, move messages, and create events.
2. Users want to extend the client — connect it to their issue tracker, their notes, their internal systems.

These are usually solved separately: a bespoke internal tool API for (1), and a plugin system for (2). That produces two interfaces, two permission models, and two sets of security assumptions.

There is also a strong pull toward an in-process plugin API, because that is what Thunderbird and every other extensible mail client does.

## Decision

**Use MCP for both, and ship no in-process plugin API.**

- The app's own capabilities are exposed as an **MCP server**, and the built-in assistant reaches them through that server exactly as an external host would.
- External capability is added by attaching **MCP servers** as a client.
- There is no plugin ABI, no scripting host inside the process, and no third-party code in the address space that holds the user's credentials.

## Consequences

**Positive**
- One interface, one permission model, one audit trail. The gating in FR-9.4 applies uniformly to built-in and external tools because there is no distinction to make.
- The built-in assistant uses the same surface external hosts do, so that surface is exercised continuously rather than being a compatibility afterthought.
- Users can drive their mailbox from Claude Desktop, an IDE, or their own agent without the app doing anything special.
- The extension ecosystem is not ours to build. Any MCP server that exists already works here.
- **Extensions are processes, not libraries.** A misbehaving extension cannot read the keyring, cannot crash the app, and cannot see message content it was not passed.
- The security story is explainable in a paragraph, which matters for the privacy-bound persona.

**Negative**
- Higher latency than an in-process call — JSON-RPC over stdio or HTTP rather than a function call. Measured at ~1–3 ms locally, which is irrelevant next to any operation a tool actually performs.
- Extensions cannot alter the UI. A plugin cannot add a sidebar section or a toolbar button. This is a real capability loss and is accepted: UI extension is exactly the mechanism through which extensions historically break clients across upgrades.
- MCP is a young protocol; revisions land regularly. Mitigated by mandatory version negotiation and a supported-revision table treated as data (risk R5).
- Users who want an extension must have or write an MCP server, which is a higher bar than a userscript.

**Neutral**
- The app is bound to MCP's evolution. Given that MCP is where the ecosystem has converged for exactly this problem, that is the bet worth making.

## Alternatives considered

**A bespoke internal tool API plus a separate plugin system.** The conventional split. Rejected because it means two permission models — and the one attached to the plugin system would inevitably be the weaker of the two, while having the greater capability.

**WASM plugins.** Sandboxed, in-process, fast. Genuinely attractive. Rejected for v1.0 because the host-interface design work is substantial, the ecosystem is small, and MCP already covers the actual use cases. Worth revisiting if a class of extension emerges that genuinely needs sub-millisecond in-process calls.

**Native shared-library plugins.** Maximum capability, maximum risk. Rejected outright: third-party native code in a process holding mail credentials and parsing hostile input is the wrong trade at any capability level.

**A scripting host (Lua, JS) with a sandboxed API.** Familiar, low friction for users. Rejected because a sandbox is only as good as its API surface, and building a safe API surface for a scripting host is the same amount of work as MCP with none of the interoperability.

## Revisit if

UI extension becomes a repeated, blocking user need — in which case the answer is a *declarative* UI-contribution manifest (data, not code), not a plugin ABI.
