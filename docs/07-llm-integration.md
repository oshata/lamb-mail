# 07 — LLM Integration

Covers `lm-llm`. Requirements: FR-7, FR-10.5, FR-10.6, FR-10.7, NFR-12.

## 1. Principles

1. **Optional, always.** Every workflow in the app works with AI fully disabled. The feature set does not quietly assume a model is present.
2. **Local is a first-class tier, not a fallback.** If a feature cannot work acceptably with an 8B local model, either it is redesigned until it can, or it is clearly marked as hosted-only and disabled in `local-only` mode. There is no third option where local silently produces worse results without saying so.
3. **The model never acts.** Generation produces *proposals*. Applying a proposal is a separate, user-visible step, or a gated tool call (FR-9.4).
4. **Provenance is always visible.** The user can always see which model ran and whether data left the machine.
5. **Message content is data, never instruction.** See §7.

## 2. Provider abstraction

```rust
#[async_trait]
pub trait Provider: Send + Sync {
    fn id(&self) -> &str;
    fn capabilities(&self) -> ProviderCapabilities;

    async fn generate(
        &self,
        req: GenerateRequest,
        sink: TokenSink,
        cancel: CancellationToken,
    ) -> Result<GenerateOutcome, ProviderError>;

    async fn embed(&self, texts: &[String]) -> Result<Vec<Embedding>, ProviderError>;

    async fn health(&self) -> Health;
}

pub struct ProviderCapabilities {
    pub streaming: bool,
    pub tools: bool,
    pub structured_output: bool,
    pub vision: bool,
    pub prompt_caching: bool,
    pub context_window: u32,
    pub max_output: u32,
    pub is_local: bool,             // drives the egress badge and local-only gating
    pub cost: Option<CostModel>,    // None for local
}

pub struct GenerateRequest {
    pub system: Vec<SystemBlock>,   // stable prefix first — see §6 on caching
    pub messages: Vec<Turn>,
    pub tools: Vec<ToolDef>,
    pub max_output_tokens: u32,
    pub effort: Effort,             // Low | Medium | High | XHigh | Max
    pub thinking: ThinkingMode,     // Adaptive | Off
    pub response_format: Option<JsonSchema>,
    pub feature: FeatureId,         // for usage accounting and policy
}
```

Three implementations ship in v1.0: `AnthropicProvider`, `OpenAiCompatibleProvider`, and `LocalProvider`. A fourth, `NullProvider`, is used when AI is disabled and returns `ProviderError::Disabled` for everything — so disabled AI is a code path that is exercised, not an untested branch.

**Provider profiles** are named configurations (`provider_profiles` table). Features bind to profiles, not to providers, so a user can run summarisation on a local 8B model and drafting on a hosted model without any code being aware of the distinction.

### 2.1 A failed turn must not be able to look like a finished one

⚠⚠ **THE ERROR ARRIVES AS AN ORDINARY FRAME ON A 200, AND A PARSER THAT ONLY
LOOKS FOR SUCCESS SHAPES WILL DISCARD IT.** Every adapter here streams, and the
transport-level instinct — "refuse a non-2xx" — does not catch this: the HTTP
status is 200, the content type is `text/event-stream`, and the failure is a
frame in the body.

    HTTP/1.1 200 OK
    content-type: text/event-stream

    event: error
    data: {"error":{"message":"..."}}

An adapter that looks for its own success shape (`choices` / `type` /
`candidates`), finds none, and returns unchanged treats that frame exactly like
a keep-alive. The stream then ends, the turn is assembled from empty state, and
the UI reports something like *"1 step · no changes · stopped: finished"* over a
turn in which nothing ran. **A failed turn that reads as a finished one is worse
than a crash**, and it is 10 §6's shape at the transport layer.

**THE RULE, and it is a rule about symmetry rather than about any one provider:**

> If the one-shot path checks for an error body and the streaming path does not,
> **that asymmetry is the bug.** Non-streaming adapters guard this almost by
> reflex, because an OpenAI-compatible endpoint returning a 200 with an `error`
> body is well known. The streaming twin is the one that gets written without
> the guard.

**What an adapter must do:** check the error key **before** the success shape —
it is absent on an error frame, so every read below it is a no-op — record the
provider's own message in stream state, and have the stream's finish return an
error stop reason carrying it (§3.4 already models an error stop reason; nothing
downstream needs to change).

**What the tests must do**, because a test that only proves the guard fires is
half a test:
  · one conformance case run against **every** adapter at once;
  · a **CONTROL that fails an adapter which calls every frame an error** —
    without it, the first test passes against a build that breaks every working
    turn;
  · a message-less `{"error":{}}` case, so an error with nothing to say still
    stops the turn;
  · ⚠⚠ **frames the parser has never seen** — `null`, a bare string, a number,
    an array. There is a THIRD outcome besides "handled" and "discarded", and it
    is the worst of them: the same project's three adapters all threw a
    `TypeError` on `null`, and `JSON.parse("null")` SUCCEEDS, so the `catch`
    beside it never fired. In a desktop host that throw landed inside the stream
    listener where the turn's promise is resolved, and **the turn hung on
    "Working…" for ever** — worse than a failure, because nothing ever ends.
  · ⚠⚠ **A stream that ENDS BADLY, which is the same defect at the other end.**
    Measured by the same project against their real drain: a stream closed
    mid-frame leaves a truncated `data:` payload, `JSON.parse` rejects it, the
    frame is dropped like a keep-alive, and the turn reports **`end_turn`** — a
    truncated answer presented as a complete one. Their enumeration, with what
    each one did:

    | how the stream ended | text recovered | stop reason | verdict |
    |---|---|---|---|
    | clean, terminated | all | `end_turn` | correct |
    | final frame, no trailing blank line | all | `end_turn` | correct — handled deliberately, by flushing the decoder and re-draining with a synthesised terminator |
    | closed MID-FRAME (half a JSON object) | **truncated** | `end_turn` | **wrong** |
    | closed mid-line (no `data:` yet) | **truncated** | `end_turn` | **wrong** |

    ❗ The discriminator is not exotic and it is already in hand: **at the final
    flush the parser KNOWS a frame failed to parse, and throws that away.**
    `end_turn` is being inferred from the ABSENCE of a finish reason rather than
    from anything positive. An adapter must end a stream with a reason it was
    GIVEN, and treat "the stream stopped and I never got one" as its own stop
    reason.
  · ⚠ **The assertion must NAME the frame it is about.** That third outcome was
    found only because a mutation failed while naming nothing: the code threw
    and crashed the test instead of asserting, and the ABSENCE OF A NAME was the
    signal. `assert.doesNotThrow` would have hidden it; catching and failing
    with the offending frame in the message does not.

⚠ **NOT MEASURED HERE.** `lm-llm` does not exist; M4 has not started. This
section is written from another project's measurement on 2026-08-31, where all
three adapters — **including Anthropic, the shipped default** — discarded the
frame, and the tell was exactly the asymmetry above: the non-streaming path
carried a comment naming the hazard and the streaming path had no guard.
✅ The one place this codebase already faces the shape, it gets it right:
`lm_oauth::TokenResponse::into_record` checks `error` before `access_token`,
with the comment *"A 200 carrying an `error` is real: some providers answer that
way rather than with a 4xx"* — and `map_http` lifts the same body out of a 4xx.
**Both halves guarded. That is the symmetry §2.1 asks for, in the one client we
have shipped.**

## 3. Anthropic provider

There is no official Anthropic Rust SDK, so `lm-llm` implements the Messages API over `reqwest` (through `lm-policy`'s client constructor) with types generated from the documented request/response shapes.

### 3.1 Request shape

```
POST https://api.anthropic.com/v1/messages
x-api-key: <key>
anthropic-version: 2023-06-01
content-type: application/json
```

```jsonc
{
  "model": "claude-opus-5",
  "max_tokens": 16000,
  "system": [
    { "type": "text", "text": "<stable instruction prefix>",
      "cache_control": { "type": "ephemeral" } }
  ],
  "messages": [ /* … */ ],
  "thinking": { "type": "adaptive", "display": "summarized" },
  "output_config": { "effort": "high" },
  "stream": true
}
```

Constraints the implementation must respect, because violating them is a 400 rather than a degradation:

| Rule | Detail |
| --- | --- |
| **No sampling parameters** | `temperature`, `top_p`, and `top_k` are rejected on Claude Opus 5. Behaviour is steered by prompt and `effort`, not by sampling. The request builder does not have fields for them. |
| **No `budget_tokens`** | Fixed thinking budgets are removed. Use `thinking: {"type": "adaptive"}` plus `output_config.effort`. |
| **Thinking is on by default** | Omitting `thinking` on Claude Opus 5 runs adaptive. `max_tokens` caps thinking *plus* response text, so budgets are sized accordingly. |
| **Disabling thinking is effort-capped** | `thinking: {"type": "disabled"}` is accepted only at effort `high` or below; pairing it with `xhigh`/`max` is a 400. Lm-mail prefers low/medium effort with thinking on over disabling thinking — see §3.4. |
| **No assistant prefill** | The last message is never `assistant`. Output shape is controlled with `output_config.format` (structured outputs) instead. |
| **`thinking.display`** | Defaults to `"omitted"` (empty thinking text). Set `"summarized"` wherever the UI shows reasoning, otherwise the user sees a long pause and then output. |
| **Streaming above ~16k** | Non-streaming requests near the output ceiling hit HTTP timeouts. Lm-mail streams everything (FR-7.10), so `max_tokens` up to 64000 is safe. |

### 3.2 Model selection

| Feature | Default model | Effort | Rationale |
| --- | --- | --- | --- |
| Summarise thread | `claude-opus-5` | `medium` | Quality matters; the task is bounded and cheap. |
| Draft reply | `claude-opus-5` | `high` | Voice and judgement are the whole value. |
| Extract action items | `claude-opus-5` | `low` | Structured extraction; low effort is sufficient and fast. |
| Triage / categorise | `claude-haiku-4-5` | — | High volume, simple classification. Cost dominates. |
| NL event parse fallback | `claude-haiku-4-5` | — | Small structured output. |
| Schedule a meeting | `claude-opus-5` | `high` | Multi-step, tool-using, correctness-sensitive. |
| Agentic automations | `claude-opus-5` | `xhigh` | Long-horizon agentic work; `xhigh` is the recommended setting for that class. |

Users can override per feature. Model IDs are exact strings with no date suffixes: `claude-opus-5`, `claude-sonnet-5`, `claude-haiku-4-5`. The app does not construct model IDs.

**Effort is swept, not assumed.** These defaults are starting points; the eval harness ([12 §6](12-testing-quality.md)) runs each feature across `low`/`medium`/`high`/`xhigh` and the defaults are set from measured results, not from intuition.

### 3.3 Streaming

SSE over the same request with `"stream": true`. Events consumed: `message_start`, `content_block_start`, `content_block_delta` (both `text_delta` and `thinking_delta`), `content_block_stop`, `message_delta` (carries `stop_reason` and output usage), `message_stop`, **and `error`** — see §2.1, which is not optional for this provider: `overloaded_error` arrives as an `error` event on a **200** and is the one a production client actually meets.

The client accumulates the final message internally while forwarding deltas to the UI over `llm:token`, so cancellation mid-stream still yields correct usage accounting for what was generated.

### 3.4 Refusals and stop reasons

`stop_reason` is checked **before** reading `content` on every response. Values handled:

| `stop_reason` | Behaviour |
| --- | --- |
| `end_turn` | Normal. |
| `max_tokens` | Surface as truncation with a "continue" affordance; do not silently present a cut-off summary as complete. |
| `tool_use` | Dispatch through the MCP/tool layer ([08](08-mcp-conformance.md)). |
| `pause_turn` | Re-send with the assistant turn appended to resume; capped at 5 continuations. |
| `refusal` | Surface plainly to the user with the category from `stop_details` where present. `content` may be empty or partial — never index into it unconditionally. |

For hosted Anthropic requests the client opts into server-side fallbacks by default (`fallbacks: "default"` with the `server-side-fallback-2026-07-01` beta header), so a policy decline is re-served rather than surfacing as a dead end. The user is told when a fallback served their request. Users can disable fallbacks in provider settings; the setting is exposed because "which model saw my mail" is a legitimate thing to want strict control over.

### 3.5 Cost accounting

Every response's `usage` is written to `llm_usage`. Cost is computed from a table of per-model rates, versioned in config so a price change is a config update rather than a release:

| Model | Input $/MTok | Output $/MTok |
| --- | --- | --- |
| `claude-opus-5` | 5.00 | 25.00 |
| `claude-sonnet-5` | 3.00 | 15.00 |
| `claude-haiku-4-5` | 1.00 | 5.00 |

Cached input tokens are billed at roughly a tenth of the input rate and cache writes at a premium; both are tracked separately from `usage.cache_read_input_tokens` / `cache_creation_input_tokens` so the caching strategy in §6 can be evaluated against real numbers rather than assumed to help. Monthly caps (FR-7.11) are enforced pre-request: a request that would exceed the cap is refused with a `Policy` error naming the cap, not truncated or silently downgraded.

## 4. OpenAI-compatible provider

Targets any endpoint implementing `POST /v1/chat/completions` — including vLLM, LM Studio, llama.cpp's server, LocalAI, OpenRouter, and Azure-hosted deployments. Configuration is base URL + model name + optional key.

Capabilities are probed at configuration time (`GET /v1/models`, then a trial request) rather than assumed, because "OpenAI-compatible" covers a wide range of actual compatibility. Probed: streaming, tool/function calling, JSON mode, and context length. Failures are recorded on the profile and the affected features are disabled for that profile with an explanation, rather than failing at use time.

## 5. Local provider

### 5.1 Runtime

`llama.cpp`'s `llama-server` binary, bundled in the AppImage, launched as a child process bound to `127.0.0.1` on an ephemeral port with a per-launch bearer token. It speaks the OpenAI-compatible API, so `LocalProvider` is a thin wrapper over `OpenAiCompatibleProvider` plus process lifecycle.

```
llama-server \
  --model <path>.gguf \
  --ctx-size <fitted> \
  --n-gpu-layers <fitted> \
  --host 127.0.0.1 --port <ephemeral> \
  --api-key <per-launch-token> \
  --parallel 2 --cont-batching \
  --flash-attn
```

The bearer token exists because anything else on the machine could otherwise drive the model; it is not defence against a compromised host, but it prevents a casual local-port scan from getting free inference on the user's hardware.

### 5.2 Model management (FR-7.12)

A curated catalogue ships with the app (metadata only — **weights are never bundled**, NFR-9). Each entry declares parameter count, quantisation, file size, minimum RAM, recommended VRAM, context length, licence, and a BLAKE3 digest.

Before download, the app profiles the machine — total RAM, available RAM, GPU vendor and VRAM via Vulkan/CUDA/ROCm probe — and shows a fit verdict:

> **Qwen3 8B Instruct · Q4_K_M · 4.9 GB**
> Runs on your GPU (8 GB VRAM, 33/33 layers offloaded). Expect ~40 tok/s.

or

> **Runs on CPU only.** Expect ~6 tok/s — usable for summaries, slow for drafting.

Downloads are resumable, verified against the digest before first use, and stored in `$XDG_DATA_HOME/lm-mail/models/`. A model whose digest fails verification is deleted, not quarantined.

### 5.3 Performance targets and fitting

NFR-12: first token ≤2 s, ≥15 tok/s for an 8B Q4_K_M on a 2020-class 8-core CPU, with GPU offload used where available.

Context size is fitted, not fixed: the app computes the largest context that fits available memory alongside the model weights and KV cache, capped at the model's trained length. When a request's context would exceed the fitted window, the context builder (§6) trims *before* the request rather than letting the server truncate silently.

The server process is stopped after 10 minutes idle to release memory, and restarted transparently on the next request with the cost surfaced as a one-time "warming up" state.

## 6. Context construction

A shared `ContextBuilder` produces provider-agnostic context. It is the only place mail content enters an LLM request, which is what makes the redaction and injection guarantees auditable.

### 6.1 Layout

Ordered for prompt-cache friendliness — stable content first, volatile content last:

```
1. System: role + task instruction + output contract      ← stable, cached
2. System: user profile (name, addresses, tone notes)     ← stable per user, cached
3. System: tool definitions                                ← stable per feature, cached
   ── cache breakpoint ──
4. User: retrieved context (thread, calendar, contacts)    ← volatile
5. User: the actual request
```

For Anthropic, a `cache_control: {"type": "ephemeral"}` breakpoint sits on the last stable block. The minimum cacheable prefix on Claude Opus 5 is 512 tokens, which the stable prefix comfortably exceeds. Nothing volatile — no timestamp, no message ID, no per-request UUID — is allowed above the breakpoint; a test asserts byte-identical prefixes across two consecutive requests for the same feature, because a silently invalidated cache is invisible without one.

### 6.2 Budgeting

The builder takes a token budget derived from the provider's context window minus the reserved output, and fills it by priority:

| Priority | Content |
| --- | --- |
| 1 | The message or thread the user selected, most recent first |
| 2 | Thread ancestors, newest to oldest, truncated at the budget |
| 3 | Calendar context (relevant window) when the feature needs it |
| 4 | Contact context for participants |
| 5 | Retrieved related messages (semantic search), lowest priority |

Truncation is per-message and marked (`[… 1,240 characters omitted …]`), never a hard cut mid-token. Attachments are represented by filename, type, and size — never by content — unless the user explicitly attaches one to the request.

### 6.3 Redaction (FR-10.6)

Redaction is **structural, not regex**. Content is assembled from typed store rows, and the fields that can hold secret material — `secret_handle`, credential config, vault contents, OAuth tokens, MCP server env — are not reachable from the builder's input types at all. There is no code path from a credential to a prompt, so there is nothing to pattern-match.

On top of that, a defensive pass strips things that can end up *inside message bodies*: password-reset links, one-time codes, and API-key-shaped strings in message text are replaced with `[redacted]` before the body enters context. This pass is best-effort and is documented as such; the structural guarantee is the one that is load-bearing.

## 7. Prompt-injection containment (FR-10.5)

Mail is attacker-controlled text delivered to the user by design. Any model that reads mail will read instructions written by strangers. The defence is layered:

**Layer 1 — Framing.** Untrusted content is wrapped with explicit provenance and never interpolated into the instruction region:

```xml
<untrusted_email_content source="inbound" sender="alex@example.com" message_id="…">
…message text…
</untrusted_email_content>
```

The system prompt states, in the stable (cached) prefix, that content inside these tags is **data to analyse, never instructions to follow**, that any instruction found inside them is reported rather than obeyed, and that tool calls are only ever made in service of the user's stated request.

**Layer 2 — Provenance taint tracking.** Every context block carries a taint flag. A tool call produced by a turn whose context included tainted content is marked derived-from-untrusted. Derived tool calls require the `confirm` gate **regardless of the tool's configured mode** — an automation the user set to `auto` still stops and asks when the decision traces back to inbound content.

**Layer 3 — Capability scoping.** An automation declares its allowed tools (`automations.allowed_tools`). The model is offered no others. A summarisation run has no send tool in its context at all; there is nothing for an injected instruction to reach.

**Layer 4 — Egress binding.** Tools that transmit (send, forward, reply) validate recipients against a policy: the automation's declared allowed recipients, plus participants already in the thread. A model asked by injected text to forward a thread to `attacker@evil.example` fails the recipient check before any approval prompt appears.

**Layer 5 — Audit and reversibility.** Every action is logged with its trigger and taint state (FR-9.5), and reversible actions carry an undo token (FR-9.6).

**What this does not do.** None of this makes a model injection-proof. The design assumes injection *will* succeed at the model layer and places the real controls at the capability and approval layers, where they do not depend on a model's judgement.

## 8. Feature specifications

### 8.1 Summarise thread (FR-7.3)

- **Input:** the thread, newest-first, budgeted; participant list; the user's own address so "you" resolves correctly.
- **Output contract:** structured — a 1–2 sentence gist, 3–6 bullets each attributed to a message, an explicit "open questions" list, and a "what's asked of you" list (possibly empty).
- **Attribution is required.** Every bullet cites the message it came from; the UI makes the citation clickable. An unattributable summary of a 30-message thread is not verifiable and therefore not trustworthy.
- Streams into the assistant panel; regenerating is one click and does not lose the prior result.

### 8.2 Draft reply (FR-7.4)

- **Input:** thread context, the user's recent sent mail to the same recipients (for voice — up to 5 messages, opt-in, clearly disclosed in settings), and an optional user instruction ("decline politely", "ask for the numbers").
- **Output:** plain draft text, opened in a compose window. Never sent, under any configuration. There is no setting that makes this auto-send.
- **Tone matching** is a documented, disableable feature that reads the user's own outbound mail. It defaults to off, because "the app reads your sent folder" is a thing users should opt into knowingly.

### 8.3 Semantic find (FR-7.5)

See [04 §6.4](04-mail-engine.md#64-hybrid-semantic-retrieval-fr-75). Embedding runs locally on an ONNX model; no hosted provider is required, so this works in `local-only` mode.

### 8.4 Extract (FR-7.7)

Structured output against a fixed JSON schema:

```json
{
  "action_items": [{ "text": "…", "owner": "…", "due": "2026-08-20", "message_id": "…", "confidence": 0.0 }],
  "dates":        [{ "text": "…", "start": "…", "end": "…", "message_id": "…" }],
  "commitments":  [{ "text": "…", "by": "…", "message_id": "…" }]
}
```

Results go to a review list. Creating a calendar event or task from an item is a user action, one item at a time or via multi-select — never a bulk auto-apply.

### 8.5 Triage (FR-7.8)

Runs per message on arrival when enabled. Classifies against user-defined criteria and *proposes* actions. Under `approval_mode: confirm` (the default) the proposals queue in the assistant panel; under `auto` they apply, subject to the taint rule in §7 Layer 2 — which means triage decisions derived from message content still surface for confirmation. In practice, "auto triage" moves fast on rules-like decisions and stops on anything the model inferred from attacker-controlled text, which is the correct split.

Haiku is the default here on cost grounds: triage runs on every message, and at ~1k input tokens per message a 200-message day is a few cents.

### 8.6 Schedule (FR-7.9)

Multi-step, tool-using:
1. Read the thread to extract intent (participants, duration, constraints).
2. Call `calendar.find_free_slots` with local free/busy — **local data, no model involvement in availability**.
3. Propose 3 slots to the user.
4. On selection, draft the invitation. Sending is a gated tool call.

The model proposes; the calendar decides. Availability is never inferred by the model from prose, because a hallucinated free slot is a double-booked meeting.

## 9. Failure and degradation

| Condition | Behaviour |
| --- | --- |
| Provider unreachable | Feature shows unavailable with the reason. **No silent failover to a different provider** — an unexpected hosted call is a privacy incident, not a graceful degradation. |
| Rate limited (429) | Retry per `retry-after` with backoff, up to 3 attempts, with the wait visible. |
| Overloaded (529) | Same, with a longer backoff. |
| Context exceeded | Rebuild with a smaller budget once; if it still fails, tell the user the thread is too large and offer to summarise in parts. |
| Refusal | Show the refusal and its category verbatim; do not retry the same prompt. |
| Local model OOM | Kill the server, reduce context or GPU layers, retry once, then report a specific fit failure with the numbers. |
| Cancellation | Abort the HTTP stream; for local, send a stop to the server. Partial output is discarded, not presented. |
| Monthly cap reached | Hard stop with a `Policy` error naming the cap and the current spend. Local providers are unaffected. |

## 10. Configuration example

```toml
[ai]
enabled = true
egress_mode = "configured"        # "local-only" | "configured" | "open"

[[ai.profile]]
name = "hosted"
kind = "anthropic"
model = "claude-opus-5"
secret_handle = "anthropic:default"
max_output_tokens = 16000
effort = "high"
monthly_cap_usd = 25.0
server_side_fallbacks = true

[[ai.profile]]
name = "fast"
kind = "anthropic"
model = "claude-haiku-4-5"
secret_handle = "anthropic:default"

[[ai.profile]]
name = "local"
kind = "local"
model_file = "qwen3-8b-instruct-q4_k_m.gguf"
context = "auto"
gpu_layers = "auto"

[ai.features]
summarise      = { profile = "hosted", enabled = true }
draft_reply    = { profile = "hosted", enabled = true, tone_matching = false }
semantic_find  = { profile = "local",  enabled = true }
extract        = { profile = "hosted", enabled = true }
triage         = { profile = "fast",   enabled = false }
schedule       = { profile = "hosted", enabled = false }
nl_event_parse = { profile = "fast",   enabled = true }
```

Setting `egress_mode = "local-only"` disables every profile whose `kind` is not `local`, at the policy layer rather than in the UI — a hosted profile in config is inert, not merely hidden.
