# Security Policy — Lamb Mail

## Supported Versions

Only the latest release on `main` receives security fixes and signed updates.

## Reporting a Vulnerability

Please report security issues privately rather than opening a public GitHub issue.
Include steps to reproduce, affected crate or IPC command, and impact assessment.

## Architecture & Threat Model Summary

Lamb Mail enforces structural security boundaries described in [`docs/10-security-privacy.md`](docs/10-security-privacy.md):

1. **Single Egress Gate (`lm-policy`):** `deny.toml` bans alternative HTTP crates (`reqwest` is linked solely inside `crates/lm-policy`) and bans OpenSSL (`rustls` + platform trust store is enforced workspace-wide). Supports `local-only` (zero outbound traffic except loopback), `configured`, and `unrestricted` egress modes.
2. **HTML Mail Isolation (`lm-sanitize`):** Message HTML renders inside a dedicated `lmmail-body:` frame stripped by `ammonia` (`html5ever` tree sanitiser) with zero external images by default, click-interception (`lmmail-link:`) with homograph punycode checks, and WebKitGTK `bwrap` sandbox relocation when supported by the host kernel.
3. **Secret Hygiene (`lm-secrets`):** Credentials live in Secret Service (`org.freedesktop.secrets`) or encrypted local vault via zeroized `Secret` values without `Serialize`/`Debug` leakage.
4. **LLM & MCP Containment (`lm-llm`, `lm-mcp`, `lm-automation`):**
   - All AI features default to **Off** (`ai_settings.enabled = 0`).
   - Inbound mail and MCP tool outputs are tagged **tainted**, forcing explicit per-invocation approval cards on write tools (including overriding `auto` tool permissions) and blocking non-thread outbound recipients before approval cards render.
   - External MCP servers accept `@secret:` handles only (never inline secrets) and trigger BLAKE3 description-mutation re-approval.
   - `mail_delete(permanent=true)` is structurally absent from the automation surface; `audit_log` enforces a 90-day minimum retention floor.

## Verifying AppImage Releases & Updates

1. Verify `SHA256SUMS` against the release binary (`sha256sum -c SHA256SUMS`).
2. Verify detached GPG signatures (`SHA256SUMS.asc` and `Lamb-Mail-*.AppImage.asc`).
3. In-app update verification (`crates/lm-app/src/updater.rs`) refuses unsigned updates and SHA-256 mismatches as security events, and blocks update checks in `local-only` egress mode.

## Honest Sandboxing Disclosure

The AppImage format is an unprivileged self-extracting bundle without Flatpak/Snap portal confinement. When `bwrap` user namespaces are available, WebKitGTK isolates `WebKitWebProcess` and `WebKitNetworkProcess`; hosts without unprivileged `bwrap` run the renderer without namespace isolation and surface that status transparently in diagnostics.
