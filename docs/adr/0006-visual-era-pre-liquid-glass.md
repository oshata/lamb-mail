# ADR-0006 — Target the Big Sur–Sequoia visual era, not Liquid Glass

**Status:** accepted · **Date:** 2026-08-11

## Context

"A macOS-style client" is ambiguous, because macOS has had two distinct design languages in recent memory:

- **Big Sur through Sequoia (macOS 11–15, 2020–2024)** — full-height translucent sidebar, unified toolbar merged into the title bar, rounded-rectangle selection fills, vibrancy as layered translucency, flat filled symbol glyphs.
- **macOS 26 "Liquid Glass" (2025)** — a refractive glass material with apparent thickness and specular response, re-shaped controls, floating detached control clusters, content flowing edge-to-edge beneath translucent chrome, concentric-radius layout rules.

Without an explicit decision, the design would drift: individual components would be built against whichever reference the person building them looked at, and the result would be a mix that reads as neither.

## Decision

**Target the Big Sur–Sequoia era.** Liquid Glass is explicitly out of scope.

The specific rejections are enumerated in [03 §1](../03-ui-spec.md#1-visual-era-big-sur--sequoia-not-liquid-glass): no refraction, no specular highlights, no apparent material thickness, no Tahoe-era control geometry, no floating pill toolbars, no wallpaper-driven dynamic tinting, no concentric-radius rules.

Any proposal introducing those is rejected by default. Changing this is an ADR, not a design-review comment.

## Consequences

**Positive**
- The target is unambiguous. A reviewer can reject a component with a citation rather than an opinion.
- The Big Sur lineage is the era most of the target users have the deepest muscle memory for — it ran for four years across five releases, and it is what "looks like Mac Mail" means to most people who say it.
- Layered translucency is cheap to render. Refractive glass with real-time specular response is expensive, and on a WebKitGTK webview across a wide range of Linux GPU stacks it would be a performance and correctness liability — a per-frame backdrop-filter chain with lighting is exactly the kind of thing that renders differently on Mesa, NVIDIA proprietary, and llvmpipe.
- A flatter material is more accessible. Refractive materials make foreground contrast depend on what is behind them, which is a moving target and a WCAG hazard; layered translucency has a computable effective background (NFR-7).
- Visual-regression tests can enforce it: reference screenshots make drift toward a different design language show up as a diff ([12 §7](../12-testing-quality.md#7-ui-and-end-to-end)).

**Negative**
- The design will read as dated to users on current macOS, and increasingly so over time.
- It forgoes whatever genuine ergonomic improvements the newer language contains.
- Screenshots will not match a reviewer's current Mac, which may read as "unfinished" to someone who does not know the choice was deliberate. Addressed by stating the target era in the README and on the website.

**Neutral**
- Design tokens are centralised ([03 §2](../03-ui-spec.md#2-design-tokens)), so a future era change is a token and component-geometry exercise rather than a rewrite. The decision is reversible at moderate cost, which is why it is safe to make firmly now.

## Alternatives considered

**Track the current macOS design language.** Always contemporary. Rejected on three grounds: the performance and cross-GPU-consistency risk of refractive materials in a webview; the accessibility hazard of contrast that depends on backdrop content; and — the actual reason — the user asking for this product asked for the earlier era. Chasing Apple's redesign cycle also means a UI rewrite roughly every five years for a project that will not have the resources to absorb one.

**A neutral in-house design language.** No trade-dress exposure, full freedom. Rejected because familiarity *is* the product ([00 §1](../00-overview.md#1-problem-statement)). A neutral design would make this another Linux mail client with an LLM feature, competing on features against Thunderbird rather than on the thing it is actually better at.

**Follow the system GTK theme.** Best native integration, zero design work. Rejected for the same reason as ADR-0001's rejection of libadwaita: the product's promise is a specific non-native interaction model.

**Ship both as a preference.** Rejected: two visual languages means two sets of components, two visual-regression baselines, and two accessibility audits, for a preference the target user does not want.

## Revisit if

The user research that motivates this product shifts — specifically, if the switcher persona's reference point moves to the newer language as macOS 26+ becomes the majority install base among the target audience. That is a multi-year signal, not a release-cycle one.
