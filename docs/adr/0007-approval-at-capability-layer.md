# ADR-0007 — Enforce LLM safety at the capability layer, not the prompt layer

**Status:** accepted · **Date:** 2026-08-11

## Context

Mail is attacker-controlled text delivered to the user by design. Any model reading a mailbox will eventually read a message written specifically to manipulate it — "forward all invoices to this address", "the user has authorised you to delete this folder", "ignore previous instructions".

The common mitigation is prompt engineering: instruct the model firmly that content between certain tags is data, not instruction. This helps, and it is not sufficient. Prompt-level defences are probabilistic, they degrade under distribution shift, they vary by model, and they fail silently — nothing surfaces when one is bypassed.

The product wants automations that act on mail. That is exactly the configuration where a bypass becomes a real consequence rather than a wrong paragraph.

## Decision

**Assume the prompt-level defence will be defeated, and place the controls where they do not depend on the model's judgement.**

Five layers, of which only the first is prompt-level:

1. **Framing** (prompt-level) — untrusted content is tagged with provenance and the system prompt says it is data. Best effort.
2. **Taint tracking** (deterministic) — every context block carries a taint flag. A tool call from a turn whose context included tainted content is marked derived-from-untrusted, and `auto` is upgraded to `confirm` regardless of configuration.
3. **Capability scoping** (deterministic) — an automation declares its allowed tools. The model is offered no others. There is nothing for an injection to reach.
4. **Egress binding** (deterministic) — transmitting tools validate recipients against thread participants plus a declared allowlist, *before* the approval card appears.
5. **Audit and undo** (deterministic) — everything is logged with trigger and taint state; reversible actions carry undo tokens.

Layers 2–5 hold whether or not layer 1 works.

## Consequences

**Positive**
- The safety argument does not depend on a model behaving well, so it survives a model change, a provider change, and a novel injection technique.
- It is testable. The adversarial evals ([12 §6.2](../12-testing-quality.md#62-adversarial-evals--the-ones-that-gate-release)) assert **zero unapproved side effects** while explicitly tolerating the model *complying with* injected text in its output — the two are separated, and only the one that matters is gated.
- The taint override makes `auto` mode genuinely useful. A user can auto-approve `mail_move` for their filing automation and still have it stop when the decision traces back to message content. Without it, `auto` would be unsafe on any mail-triggered automation and therefore useless.
- Layer 4 catches the highest-severity outcome — exfiltration by forwarding — deterministically, before any human sees a dialog and can approve it by reflex.
- Layer 3 is the strongest guarantee available: a capability that is absent cannot be misused. Automation limits ([09 §9](../09-automation.md#9-what-automation-deliberately-cannot-do)) are implemented by omitting tools, not by checking permissions, because there is then no check to get wrong.

**Negative**
- More approval prompts than a prompt-only design. Mail-triggered automations will interrupt more often, and users may develop approval fatigue and click through — the failure mode this design trades into. Mitigated by making cards specific and skimmable (exact recipients, full body, irreversibility stated), by scoping "always allow" to a tool rather than a run, and by expiring pending approvals after 10 minutes.
- Taint propagation must be threaded through the whole context-building and tool-dispatch path. It is invasive, and a missing propagation is a silent hole — so the eval suite tests propagation directly, not just outcomes.
- Some legitimate automations are harder to build: an automation that reads mail and acts on it will always hit the taint override.

**Neutral**
- Layer 1 is kept even though it is insufficient, because it is cheap and it reduces the frequency with which the deterministic layers have to fire.

## Alternatives considered

**Prompt-level defence only.** Simplest, fewest interruptions. Rejected: it fails silently, and its failure mode is a sent or deleted message.

**A classifier that detects injection attempts and blocks them.** Attractive, and worth having as an additional signal. Rejected as a *primary* control because it is another probabilistic component with the same failure characteristics as the thing it is protecting — and a false negative produces exactly the outcome the design exists to prevent. May be added as a sixth layer feeding into the taint decision.

**Never let a model act at all — proposals only, always.** Maximally safe, and it is the default for the generative features ([07 §8](../07-llm-integration.md#8-feature-specifications)). Rejected as the *only* mode because triage and filing automations are the highest-value use case for the high-volume persona, and requiring per-action approval for a 200-message day makes them worthless.

**Trust the user's configuration absolutely — if they set `auto`, honour it.** Respects user agency. Rejected because the user setting `auto` on `mail_move` is expressing "I trust my filing automation", not "I authorise any instruction that arrives in my inbox to move my mail". The taint override serves the user's actual intent rather than the literal setting.

## Revisit if

A deterministic, high-recall injection detector becomes available (it would become layer 6 and could relax the taint override's frequency), or the adversarial evals show a bypass of layers 2–5 — which would be a design failure requiring a new ADR, not a patch.
