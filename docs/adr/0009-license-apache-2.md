# ADR-0009: License Lamb Mail under Apache-2.0

- **Status:** accepted
- **Date:** 2026-12-17

## Context

Throughout M0–M6, Lamb Mail intentionally left the repository license undecided while keeping `deny.toml` restricted exclusively to permissive and weak file-level copyleft dependencies (`MIT`, `Apache-2.0`, `BSD-2/3-Clause`, `ISC`, `Zlib`, `Unicode-3.0`, `CC0-1.0`, `MPL-2.0`). Prior to releasing 1.0 binaries and AppStream metadata, the project needs a concrete OSI-approved license across Rust crates, the frontend UI package, and packaging metadata.

## Decision

License the entire Lamb Mail workspace, UI bundle, and documentation under the **Apache License, Version 2.0 (`Apache-2.0`)**, recorded in the root [`LICENSE`](../../LICENSE) file and propagated via `[workspace.package].license = "Apache-2.0"` in `Cargo.toml`, `"license": "Apache-2.0"` in `apps/ui-next/package.json`, and `<project_license>Apache-2.0</project_license>` in `packaging/io.lambmail.LambMail.metainfo.xml`.

## Consequences

- **Permissive adoption & patent grant:** Downstream users and contributors get explicit patent rights and patent retaliation protection under Section 3 of Apache-2.0, while Section 6 preserves trademark boundaries around the "Lamb Mail" name.
- **Crate reuse:** Domain crates (`lm-imap`, `lm-ical`, `lm-caldav`, `lm-carddav`, `lm-mcp`, `lm-automation`) align cleanly with idiomatic Rust/Tauri licensing expectations.
- **Runtime dependency compatibility:** All Rust dependencies vetted by `deny.toml` remain compatible with Apache-2.0; system/AppImage desktop libraries (`libwebkit2gtk-4.1`, `libgtk-3`, LGPL-2.1+) remain dynamically linked in accordance with their terms.

## Alternatives considered

- **MPL-2.0:** Strong fit for file-level copyleft, rejected in favor of standard Rust/Tauri ecosystem compatibility and simpler contributor onboarding.
- **GPL-3.0-or-later:** Rejected because permissive crate reuse (including non-GPL MCP and protocol tooling integrations) is preferred.
- **Dual / proprietary:** Rejected to keep community adoption and Linux distribution packaging frictionless.
