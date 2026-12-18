# ADR-0001 — Tauri + Rust as the application shell

**Status:** accepted · **Date:** 2026-08-11

## Context

The application needs to: parse hostile MIME and iCalendar input safely; hold IMAP, SMTP, CalDAV, and TLS connections; render arbitrary attacker-controlled HTML in an isolated context; reproduce a specific non-native visual language; and ship as a small single file.

Those requirements pull in different directions. Safe parsing and mature protocol libraries argue for Rust. Rendering hostile HTML in isolation argues for a browser engine. Reproducing a non-native design argues *against* a native toolkit. A small artifact argues against Electron.

## Decision

Build the core in **Rust** and the UI in a **webview via Tauri 2**, using WebKitGTK 4.1 on Linux.

The webview renders and nothing else. All state, credentials, network I/O, and policy live in Rust. The boundary is a typed IPC surface generated from Rust types.

## Consequences

**Positive**
- Memory safety across every parser touching untrusted input — the highest-risk surface in the product.
- A browser engine is already present for message rendering, so isolating hostile HTML uses a mechanism designed for exactly that instead of a bespoke one.
- Artifact size ~95 MB against Electron's ~150 MB+ baseline before application code.
- Idle memory and CPU sit near the NFR-4/NFR-5 targets rather than fighting them.
- The visual language can be expressed directly, without fighting a toolkit's own design opinions.
- Cross-platform in principle, if Linux stops being the only target.

**Negative**
- **WebKitGTK is the single largest technical risk in the project** (risk R1). One engine, less consistent than Chromium, with distribution-specific quirks. Mitigated by bundling it, pinning to 4.1, and running a rendering conformance corpus in CI from M0.
- Two languages, two toolchains, two dependency ecosystems.
- The Rust GUI ecosystem's smaller talent pool relative to Electron.
- Tauri's plugin ecosystem is thinner than Electron's; several integrations (tray, portals, notifications) need direct implementation.

**Neutral**
- The IPC boundary requires explicit typing, which is friction that also happens to be the enforcement mechanism for "the UI holds no state".

## Alternatives considered

**Electron + TypeScript.** Largest ecosystem, most consistent rendering (Chromium), fastest UI iteration. Rejected on artifact size (>150 MB before app code, against a 120 MB budget), idle memory (typically 300–500 MB before the app does anything), and — decisively — because the parsing layer would be JavaScript or a native addon. Neither is where you want a MIME parser handling attacker-controlled input.

**GTK4 + libadwaita (Rust).** Native, small, excellent Wayland and a11y integration. Rejected because the product's core promise is a *specific non-GNOME* interaction model. Reproducing Big Sur-era vibrancy, control geometry, and motion in libadwaita means opposing the toolkit at every widget, and the result would look like neither. The a11y and integration advantages are real and are addressed instead by explicit AT-SPI work ([03 §15](../03-ui-spec.md#15-accessibility)).

**Qt 6 / QML (C++ or Rust bindings).** Strong control over custom look and feel, mature, performant. Rejected on the C++ parsing surface, a heavier build toolchain and licensing complexity, and a much thinner ecosystem for JMAP, MCP, and modern LLM clients.

**Flutter.** Excellent control over rendering and motion. Rejected because the Linux desktop target is the least mature of its platforms, the Dart ecosystem lacks the protocol libraries this app needs, and it would mean a third language alongside the Rust core it would still require.

## Revisit if

WebKitGTK issues consume more than ~15% of engineering time over a release cycle, or a Chromium-based Tauri backend becomes viable on Linux. In either case this ADR is superseded rather than amended.
