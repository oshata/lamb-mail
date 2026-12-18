# ADR-0004 — Provider abstraction with local models as a first-class tier

**Status:** accepted · **Date:** 2026-08-11

## Context

Two of the four target personas cannot send mail to a third-party API — the privacy-bound professional as a matter of obligation, the tinkerer as a matter of preference. The other two want the best available quality.

The common industry pattern is to build against one hosted vendor's SDK and treat local inference as a degraded "privacy mode" bolted on later. That pattern produces an app where local mode is untested, visibly worse, and quietly disabled for half the features.

## Decision

A **`Provider` trait** with three v1.0 implementations — Anthropic, OpenAI-compatible, and local (`llama.cpp`) — plus a `NullProvider` for the AI-disabled case.

Features bind to **named provider profiles**, not to providers. Binding is per feature, so summarisation can run locally while drafting runs hosted, with no code aware of the difference.

Three rules make local a real tier rather than a marketing one:

1. **Every P0 feature must be viable on an 8B-class local model**, or be explicitly marked hosted-only in the UI and disabled in `local-only` mode. There is no silent third state.
2. **Embeddings are always local.** Semantic search cannot depend on a hosted API, or it is not honestly offered to a user in `local-only` mode.
3. **No silent failover.** A local provider failing never routes to a hosted one.

## Consequences

**Positive**
- Vendor independence is structural. Switching providers is a config change.
- The privacy-bound persona gets a complete product, not a crippled one.
- `NullProvider` means the AI-disabled path is a code path that runs in tests, not an untested branch.
- Per-feature binding maps cleanly onto cost: cheap classification on Haiku or a local model, expensive judgement on a frontier model.
- The eval harness runs every feature against both a hosted and a local model, so the quality gap is a published number rather than a guess ([12 §6.1](../12-testing-quality.md#61-eval-sets)).

**Negative**
- The abstraction must span real capability differences — tool calling, structured output, context length, prompt caching — which means capability probing and per-provider feature gating rather than a uniform interface.
- Provider-specific optimisations (Anthropic's prompt caching and effort control, in particular) do not generalise, so the abstraction leaks by design in `ProviderCapabilities`.
- Shipping `llama-server` adds ~8 MB and a child-process lifecycle to manage.
- Rule 1 constrains feature design: a feature that only works on a frontier model has to be labelled as such, which is a harder conversation than shipping it silently degraded.

**Neutral**
- No official Anthropic Rust SDK exists, so the Messages API client is implemented directly over `reqwest`. That is more code, and it also means the request builder can *structurally* exclude parameters the target model rejects (`temperature`, `top_p`, `budget_tokens`, assistant prefill) rather than relying on convention.

## Alternatives considered

**Single hosted provider.** Simplest, best quality per unit of work. Rejected: it excludes two of four personas and makes the product hostage to one vendor's pricing and policy.

**OpenAI-compatible only, hosted and local alike.** Tempting — one interface, and llama.cpp, vLLM, LM Studio, and most gateways speak it. Rejected because it forfeits the capabilities that make the frontier tier worth using (adaptive thinking, effort control, prompt caching, structured tool output), all of which are outside the compatibility surface.

**Ollama as the only local runtime.** Excellent UX, model management solved. Rejected as the *only* option because it is a separate installation the user must perform — which breaks the single-file promise. Ollama is supported through the OpenAI-compatible provider; the bundled `llama-server` is what makes local work with zero setup.

**A gateway (LiteLLM, OpenRouter) for everything.** One interface, many models. Rejected because it routes all traffic through a third party, which is precisely the property the privacy-bound persona is avoiding.

## Revisit if

An official Anthropic Rust SDK ships (replace the hand-rolled client), or a local-inference runtime emerges that meaningfully outperforms `llama.cpp` on the target hardware profile.
