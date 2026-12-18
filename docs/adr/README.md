# Architecture Decision Records

Structural and technology decisions, with the reasoning and the rejected alternatives. An ADR is written *before* the decision lands elsewhere in the spec or the code.

Format: Context → Decision → Consequences → Alternatives considered. Status is one of `proposed`, `accepted`, `superseded by ADR-NNNN`, `deprecated`.

| # | Title | Status |
| --- | --- | --- |
| [0001](0001-shell-tauri.md) | Tauri + Rust as the application shell | accepted |
| [0002](0002-storage-sqlite.md) | SQLite with a single writer as the local store | accepted |
| [0003](0003-mcp-as-extension-surface.md) | MCP as the only extension surface | accepted |
| [0004](0004-provider-abstraction.md) | Provider abstraction with local models as a first-class tier | accepted |
| [0005](0005-appimage-reference-format.md) | AppImage as the reference distribution format | accepted |
| [0006](0006-visual-era-pre-liquid-glass.md) | Target the Big Sur–Sequoia visual era, not Liquid Glass | accepted |
| [0007](0007-approval-at-capability-layer.md) | Enforce LLM safety at the capability layer, not the prompt layer | accepted |
| [0008](0008-webkitgtk-relocation-strategy.md) | Relocate WebKitGTK by absolute path into a per-user cache | accepted |
| [0009](0009-license-apache-2.md) | License Lamb Mail under Apache-2.0 | accepted |
