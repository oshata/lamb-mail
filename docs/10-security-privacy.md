# 10 — Security and Privacy

Covers `lm-policy` and `lm-secrets`, and the security posture of every other crate. Requirements: FR-10, plus the containment model in [07 §7](07-llm-integration.md#7-prompt-injection-containment-fr-105).

## 1. Threat model

### 1.1 What we defend against

| # | Adversary | Capability | Primary control |
| --- | --- | --- | --- |
| T1 | **Message sender** | Sends arbitrary MIME, HTML, CSS, attachments, calendar invites | Sandboxed rendering, hardened parsers, no script execution |
| T2 | **Message sender (tracking)** | Embeds remote images, tracking pixels, CSS beacons | Remote content blocked by default; strict CSP |
| T3 | **Message sender (injection)** | Writes instructions aimed at the user's LLM | Untrusted framing + taint tracking + capability scoping + approval gates |
| T4 | **Network attacker** | On-path, can present certificates | TLS 1.2+, validation always on, no downgrade path |
| T5 | **Local attacker (file access)** | Reads `$XDG_DATA_HOME` from a backup, stolen disk, or another user | Credentials never in the store; OS keyring or encrypted vault |
| T6 | **Malicious MCP server** | Arbitrary tool schemas, descriptions, results; may mutate after approval | Process isolation, output caps, untrusted framing, re-approval on description change |
| T7 | **Malicious/compromised LLM provider** | Sees everything sent to it; can return adversarial output | Explicit egress disclosure, `local-only` mode, output is never auto-applied |
| T8 | **Supply chain** | Compromised crate, npm package, or MCP server | Lockfiles, `cargo-deny`, `cargo-audit`, reproducible builds, vendored deps |
| T9 | **Calendar spoofer** | Sends forged iMIP to inject or cancel meetings | Organiser/sender alignment check; cancels never applied silently |

### 1.2 What we do not defend against

Stated plainly so nobody relies on a guarantee that is not there:

- **A compromised host.** Malware running as the user can read the store, the keyring (once unlocked), and process memory. Full-disk encryption and OS hygiene are the user's layer.
- **A malicious mail provider.** The provider has the mail. Client-side encryption (PGP/S-MIME) is the mitigation, and it only covers content, not metadata.
- **Traffic analysis.** Connection timing and volume to a mail host are observable.
- **A model that is wrong.** Correctness of generated content is the user's to verify; the design makes verification possible (attribution, review-before-apply) rather than claiming correctness.
- **AppImage-level sandboxing.** AppImages run unconfined. See §9.

## 2. Secret handling (FR-10.2, FR-10.6)

### 2.1 Storage

**Primary — Secret Service.** D-Bus `org.freedesktop.secrets`, backed by GNOME Keyring or KWallet. Items are stored with attributes `{application: "lm-mail", handle: "<handle>"}` and the collection's own unlock policy.

⚠️ **DEVIATION, 2026-08-20: access is via `zbus` directly, NOT via the `keyring` crate, and the reason is measured rather than preferred.** This paragraph said "access via the `keyring` crate" from the day it was written, before anything stored a secret. When the backend was actually built, both of `keyring` 3.6.3's routes to a Secret Service turned out to cost something this project has already refused elsewhere:

| Route | Cost, measured 2026-08-20 in the pinned container |
| --- | --- |
| `sync-secret-service` | 12 crates, but pulls `libdbus-sys` → **links `libdbus-1`**, a C library |
| `async-secret-service` + `crypto-rust` | pure Rust, but **34 new crates** *and* **zbus 4.4.0 beside the workspace's 5.19.0** — zvariant 4.2 beside 5.14, six crates duplicated — plus `async-io`/`async-executor`/`blocking`, which is smol's executor |

The first breaks 11 §2.1's system-library contract across nine distributions, and contradicts the reason `zbus` was chosen for the capability probe in the first place: *"it speaks the D-Bus wire protocol over the session socket directly, so it needs NO `libdbus-1`"*. The second brings a **second executor**, which 02 §4 rules out and which is the stated reason zbus's own `async-io` default is already switched off here. `deny.toml`'s `multiple-versions = "warn"` would fire on all six duplicated crates.

`zbus` 5.19 is already a dependency, already `tokio`-backed, and already speaks to this exact bus name. The Secret Service API is four methods (`OpenSession`, `SearchItems`, `CreateItem`, `GetSecret`) over proxies it already generates. **Zero new dependencies.**

⚠️ **The session algorithm is `plain`, not `dh-ietf1024`, and that is a threat-model decision rather than a shortcut.** `plain` means the secret crosses the session bus in cleartext D-Bus messages. The session bus socket is `0600` to the user, so an adversary who can read it is running as the user — which §1.2 already concedes explicitly: *"Malware running as the user can read the store, the keyring (once unlocked), and process memory."* `dh-ietf1024` would buy nothing against an adversary the model has already declined to defend against, and would cost `aes`, `cbc`, `hkdf`, `hmac`, `num-bigint` and `rand`. ⚠ If §1.2 ever narrows so that a same-user process **is** in scope, this decision has to be reopened — it rests on that concession and on nothing else.

**Fallback — encrypted vault.** When no Secret Service provider is available (minimal WMs, headless, some container setups):

```
File: $XDG_DATA_HOME/lm-mail/vault.age
KDF:  Argon2id — m=64 MiB, t=3, p=4, 32-byte random salt
AEAD: XChaCha20-Poly1305, 24-byte random nonce per record
AAD:  vault version || handle
```

Unlocked once per session with a passphrase; the derived key lives in `mlock`ed, `zeroize`-on-drop memory. Failed-attempt backoff after 5 tries.

**Never a fallback:** plaintext on disk. If neither path is available the account cannot be configured, and the app says so.

**Status, 2026-08-12.** *Neither backend is implemented.* What exists is the **capability probe** — whether this session has a Secret Service — plus §2.2's type discipline. Storage lands with M1, when there is a credential whose shape is known: `accounts.secret_handle` is a single `TEXT NOT NULL`, while §2.3's OAuth needs an access token, a refresh token and an expiry, and whether one handle names a bundle is not a thing to guess ahead of the code that stores it.

The probe is a **D-Bus query for `org.freedesktop.secrets`, never a `dlopen` of `libsecret`.** The two disagree by distribution: `libsecret-1.so.0` ships in the `archlinux:latest` base image and on none of the other eight support images, while a Secret Service is on the bus for *none* of them — so a library probe would report one image differently from the other eight, running the identical binary. Availability means *a daemon answering*, and `Activatable` counts, because a fresh GNOME session starts nothing until something asks for a secret.

Verified against real providers rather than only against their absence — see [keyring-probe-2026-08-12.md](spike/keyring-probe-2026-08-12.md). The nine matrix images can only ever observe "no keyring", so on their own they cannot distinguish a working probe from one hard-coded to say so.

### 2.2 In memory

- All secret-bearing types are `zeroize::Zeroizing` and implement `Drop`.
- `Debug` and `Display` are implemented manually to print `[redacted]`. A secret cannot be accidentally logged via `{:?}` because the impl does not exist to print it.
- `serde::Serialize` is not implemented for secret types. A secret cannot be serialised into an IPC payload, a log line, or a prompt, because there is no code that can do it.
- Secrets never cross the IPC boundary **outbound**. The UI shows "Configured" / "Not configured", never a value, not even masked.

⚠️ **CLARIFIED 2026-08-20, with the owner, because the original wording did not survive contact with account setup.** It read *"Secrets never cross the IPC boundary"* with no direction, and that is unsatisfiable: [03 §14](03-ui-spec.md#14-onboarding)'s first onboarding screen is a webview, and a password the user types there has to reach `lm-secrets` somehow. Read literally the rule forbids the only flow the product needs.

**The rule is directional. Outbound is forbidden absolutely; inbound is permitted exactly once, through one named command.**

- **Outbound — never, and it is enforced by construction rather than by review.** 02 §5 makes every IPC return type `Serialize`, and `Secret` deliberately implements no `Serialize`, so a secret in a command's return type is a compile error. That is the guarantee this rule exists to protect: no secret in a log line, a prompt, a crash report, or a UI payload.
- **Inbound — one `#[tauri::command]`, taking a `String`, which moves straight into a `Secret`, stores it, and returns only a "configured" enum.** It never reads one back.

⚠️⚠️ **What that costs, stated because the alternative is a reader assuming it is wiped.** The typed password exists un-zeroized in the webview's JavaScript heap, in the IPC serialisation buffer, and in the `String` before it is moved — none of which this code can reach. It is the same category of exposure as the D-Bus message body in §2.1, and it is bounded by 10 §1.2, which already concedes that malware running as the user reads process memory. **It is not zero, and nothing here should claim it is.**

⚠️ **The rejected alternative, recorded so it is not re-proposed as new.** A native GTK dialog owned by the Rust side would honour the original wording literally and keep the password out of the webview entirely. It was declined because it puts a second UI toolkit inside 03 §14's onboarding sequence, visibly breaking the flow that spec describes — and because it does not remove the exposure, it only moves it from the JS heap to a GTK entry buffer.

### 2.3 OAuth (FR-1.3)

Authorization code flow with PKCE (S256), loopback redirect on `127.0.0.1:<ephemeral>`, opened in the **system browser** — never in an embedded webview, which defeats the user's ability to verify the origin and their password manager's ability to check it.

- `state` is a 32-byte random value, verified on return.
- Refresh happens 5 minutes before expiry, serialised per account so concurrent requests do not race and burn a single-use refresh token.
- Refresh failure marks the account `Auth::Expired` with a re-consent affordance; it does not retry into a lockout.
- Client IDs for Google and Microsoft are public identifiers embedded in the binary (as they are for every desktop OAuth client); no client secret is embedded, which is why PKCE is mandatory rather than optional.

## 3. Transport security (FR-10.1)

- `rustls` with `rustls-native-certs`; TLS 1.2 minimum, 1.3 preferred. No OpenSSL anywhere in the dependency tree (checked by `cargo-deny`).
- Certificate validation is **always on**. There is no preference, no hidden flag, and no environment variable that disables it.
- A validation failure presents the certificate details and a per-host, explicitly-recorded exception path — for the genuine case of a self-hosted server with a private CA. Exceptions are pinned to the exact SPKI, stored, logged, and shown in settings. They are not "accept everything from now on".
- STARTTLS: capability lists are re-read after the TLS handshake, never trusted from the cleartext greeting (defends the STARTTLS command-injection class).
- SNI always sent. Hostname verification always performed against the configured name.

## 4. Rendering untrusted content (FR-10.3, FR-10.4)

Layered, so that any single failure does not become code execution.

| Layer | Control |
| --- | --- |
| 1. Parse | `lm-mime` with `#![forbid(unsafe_code)]` and hard resource limits ([04 §4](04-mail-engine.md#4-mime-handling-lm-mime)) |
| 2. Sanitise | `ammonia` with a strict allowlist, applied in Rust before the HTML reaches the webview. Removes `<script>`, `<object>`, `<embed>`, `<iframe>`, `<form>`, all event handlers, `javascript:`/`data:` URLs, and CSS `expression()`/`@import`/`url()` to non-allowlisted schemes |
| 3. Isolate | Nested frame on a distinct custom-scheme origin, `sandbox="allow-same-origin"` — no scripts, no forms, no navigation, no popups |
| 4. CSP | `default-src 'none'; img-src lmmail-cid: lmmail-remote:; style-src 'unsafe-inline'; font-src 'none'; frame-src 'none'; connect-src 'none'` |
| 5. Scheme control | `lmmail-remote:` resolves to nothing until the user unblocks; `lmmail-cid:` resolves only to parts of *this* message |
| 6. Interaction | Link clicks intercepted in the parent, URL shown on hover, punycode/homograph check, `xdg-open` only after policy check |

**Remote content blocking** (FR-10.3) is on by default. The reading pane shows "N blocked images" with `Load` and `Always load from <sender>`. Allowlisting is per-sender address and recorded; there is no global "load everything" toggle, because that is the setting that silently undoes the whole control.

CSS is allowed inline because mail without CSS is unreadable, but it is sanitised, and layout-based exfiltration vectors (`url()` in a non-allowlisted scheme, `@import`, attribute selectors combined with background images) are removed at layer 2 rather than relied on being blocked at layer 4.

## 5. Egress policy (FR-10.7)

Three modes, enforced in `lm-policy` at the HTTP-client construction point:

| Mode | Behaviour |
| --- | --- |
| `local-only` | Only `127.0.0.1`/`::1` and configured *mail and calendar* hosts. All LLM providers except `kind = "local"` are disabled. No telemetry, no avatar services, no routing, no update checks. |
| `configured` (default) | Only hosts derived from user configuration: mail, calendar, LLM providers, MCP servers, update endpoint. |
| `open` | Any host. Required only for MCP servers that fetch arbitrary URLs. |

**Enforcement is structural.** `lm-policy` owns the only function in the workspace that constructs a `reqwest::Client`, and the returned client carries a connection interceptor that resolves the target against the allowed set before connecting. A crate cannot make an unlogged, unchecked outbound request without adding a new HTTP dependency, which `cargo-deny` rejects at CI.

⚠️ **Most of this application's egress is not HTTP, and until 2026-08-19 the policy could not be asked about it.** IMAP, SMTP and LDAP are `(host, port)` TCP connections with no URL and no scheme, while `EgressPolicy::check` takes a URL and refuses everything that is not `http`/`https`. The only way to ask it about a mail connection was to hand it a synthetic `https://imap.example.com/` — a request nobody was making. That made the `local-only` definition above, *"loopback and the configured **mail and calendar** hosts"*, a promise its enforcement could not keep for precisely the connections it names.

✅ **`EgressPolicy::check_endpoint(host, port)` closes it**, sharing one decision function with `check` so the two cannot drift — two copies would be two answers to *"is this host allowed"*, and the first divergence would be a host reachable by IMAP and not by HTTPS, or the reverse. A test asserts the two entry points agree across every mode and a set of hosts including near-misses and loopback.

⚠️ **The port is named, not judged.** The allowed set is per-host, for the reason `check` already gives — a rule keyed on anything else invites a value that satisfies the rule and connects somewhere else. `check_endpoint` takes the port so a denial can say what was being reached for and so the call site reads as the question it asks. Making the policy port-aware would be a change to the **configuration** model, since the allowlist has no port in it; that is a decision, not an implementation detail, and it has not been taken.

**Status, 2026-08-19.** The decision layer exists and is tested: `EgressPolicy::check` (URLs) and `EgressPolicy::check_endpoint` (`host`/`port`) implement the three modes above, with **28 tests** covering the cases that actually break allowlists — userinfo impersonation (`https://allowed@evil/`), suffix and prefix near-misses, homograph hosts compared in punycode, IP literals, IPv6, trailing dots, non-`http` schemes, and a `host:port` string passed where a bare host was wanted. The `reqwest::Client` constructor is **not** written yet, because nothing in the workspace makes an HTTP request; it lands with the first consumer. ⚠️ `lm-imap` is not that consumer — IMAP is TLS over TCP, not HTTP, so the `deny.toml` ban stays unexercised until autoconfiguration or JMAP arrives.

⚠️ **Extending the tests to endpoints found a real defect in the existing code**, which is the argument for mirroring the `check` cases rather than sampling them: `allow("2001:db8::1", …)` returned `Unparseable`, because `url` requires an IPv6 literal in brackets and both a config file and a `SocketAddr` produce it without them. **An IPv6 mail host could not be configured at all.** It failed closed, so nothing was exposed — and nothing said so either. Fixed on both the stored and the checked side, and verified by reverting the fix and watching the test go red.

What is already live is the *ban*: `deny.toml` denies every HTTP client crate workspace-wide with `lm-policy` as the sole permitted wrapper, verified against a tree that today contains no HTTP client at all. Putting the rule in place before there is anything to violate it is the cheap ordering — the alternative is retrofitting it around existing call sites.

⚠️ **Two limits worth stating rather than assuming.** Both apply to `check` and `check_endpoint` alike. The policy decides on **names, not packets**: a host that passes and then resolves to an unexpected address (DNS rebinding, or a CNAME to an internal service) is not caught by it. That needs a resolver-level guard at connection time and belongs with the client constructor. And the ban is a *dependency* check — it stops a crate adding its own HTTP client, not a crate shelling out to `curl`.

The allowed set is derived from config at startup and on config change. Denials produce `AppError::Policy` with the host named, surfaced to the user rather than swallowed — a silently blocked request looks identical to a bug.

**Verification** is part of the release checklist: with `local-only` set, a full session (sync, read, assistant run, MCP tool call) is run under packet capture and asserted to contain zero flows to non-configured hosts (per the success criterion in [00 §5](00-overview.md#5-success-criteria)).

## 6. LLM-specific privacy

| Control | Detail |
| --- | --- |
| **Disclosure** | The assistant panel always states the model and whether data leaves the machine. Not a settings-page disclosure — an at-the-point-of-use one. |
| **No silent failover** | A local provider failing never routes to a hosted one ([07 §9](07-llm-integration.md#9-failure-and-degradation)). |
| **Minimal context** | Only the selected thread plus what the feature needs. Never "the whole mailbox for context". |
| **No training** | Hosted providers are configured with any available no-training flag, and the docs state plainly that this is the provider's promise, not something the app can enforce. |
| **Attachments** | Never sent as content unless the user explicitly attaches one to a request. |
| **Cost as a signal** | The usage panel is also a privacy panel: hosted spend is a proxy for how much mail left the machine, and both are shown together. |
| **Retention** | Prompts and completions are not stored. `llm_usage` keeps counts and cost, not content. Enabling content logging is a debug-only flag that prints a warning banner in the UI for as long as it is on. |

## 7. Calendar-specific risks

- **iMIP spoofing:** `ORGANIZER` is checked against the authenticated sender (`From` + DKIM `d=` alignment + `Authentication-Results`). Mismatch is shown on the invitation card. A `CANCEL` from a mismatched sender is never applied automatically under any setting.
- **Injection via event fields:** `SUMMARY`, `DESCRIPTION`, and `LOCATION` are attacker-controlled and rendered as plain text, never HTML. When they enter model context they carry the untrusted framing.
- **Alarm abuse:** an event with hundreds of `VALARM`s is capped at 5 alarms per event on ingest.
- **Recurrence bombs:** expansion is windowed and capped ([05 §3.2](05-calendar-contacts.md#32-recurrence-fr-52)); an `RRULE` with `FREQ=SECONDLY` cannot exhaust memory.

## 8. Supply chain

| Control | Implementation |
| --- | --- |
| Dependency policy | `cargo-deny`: licence allowlist, no duplicate versions of crypto crates, no OpenSSL, banned crate list |
| Vulnerability scanning | `cargo-audit` and `npm audit` in CI, failing on high severity |
| Lockfiles | `Cargo.lock` and `package-lock.json` committed; CI builds with `--locked` |
| `unsafe` policy | `#![forbid(unsafe_code)]` in every crate that parses external input (`lm-mime`, `lm-ical`, `lm-imap`, `lm-jmap`, `lm-caldav`); elsewhere `unsafe` requires a review and a comment justifying it |
| Build reproducibility | Pinned toolchain via `rust-toolchain.toml`, pinned base image, `SOURCE_DATE_EPOCH` set; release artifacts are byte-reproducible from a clean checkout |
| Release signing | GPG detached signature plus a SHA-256 sum, both published; the updater verifies the signature before swapping the binary (FR-11.3) |
| MCP servers | Third-party code by definition. Isolated as processes ([08 §4.3](08-mcp-conformance.md#43-process-and-connection-management)), never auto-installed, never auto-updated. |

`cargo-deny` is installed from a pinned release tarball, not from `cargo-deny-action`, because the version the action bundles cannot parse the current RustSec database — see [the spike write-up, Finding 9](spike/README.md#finding-9--three-more-harness-gaps-and-why-the-app-looked-broken). A dependency-policy check that fails for a reason unrelated to the dependencies is worse than no check, because it is indistinguishable from one that works.

### 8.1 Unmaintained transitive dependencies

`vulnerability` and `yanked` are hard failures. `unmaintained` is scoped to crates we depend on directly (`unmaintained = "workspace"` in `deny.toml`), because Tauri 2 on Linux carries 14 unmaintained crates that we cannot act on:

| Advisory | Crates | Reached through | Resolution |
| --- | --- | --- | --- |
| RUSTSEC-2024-0411/0412/0413/0415/0416/0418/0419/0420 | the gtk-rs GTK3 bindings (`gtk`, `gdk`, `gdkx11`, `atk`, `gtk3-macros`, …) | `tauri` → `wry` | When Tauri moves to GTK4. Not ours to schedule. |
| RUSTSEC-2024-0370 | `proc-macro-error` | `tauri` macro crates | Upstream replacement (`proc-macro-error2`) has to happen in Tauri. |
| RUSTSEC-2025-0075/0080/0081/0098/0100 | `unic-char-range`, `unic-common`, `unic-char-property`, `unic-ucd-version`, `unic-ucd-ident` | `tauri-utils` → `urlpattern` | Whole `rust-unic` project is unmaintained; needs `urlpattern` to migrate. |

None is a vulnerability, and every one reports "No safe upgrade is available". Gating CI on them would produce a permanently red pipeline we have no way to turn green — which trains the team to ignore the pipeline, the exact failure this policy exists to prevent. The table is reviewed whenever the Tauri dependency is bumped; anything that appears here as a *vulnerability* rather than *unmaintained* fails the build regardless of who owns it.

## 9. AppImage and sandboxing — an honest statement

**AppImages are not sandboxed.** The app runs with the full privileges of the user. Anything it can read, a compromised Lm-mail can read.

Mitigations that are actually in place:
- Memory-safe language for all parsing.
- No `unsafe` in the parsers.
- The webview process is separate and is where hostile content is rendered; WebKitGTK's own process model provides its sandbox for that content.
- No SUID, no privileged helpers, no system-wide daemon.
- The optional Flatpak build (FR-11.7, post-1.0) *is* sandboxed with a documented, minimal permission set, and is the recommended distribution for users who want confinement.

The documentation says this rather than implying isolation the format does not provide.

## 10. Data lifecycle and user rights

| Right | How |
| --- | --- |
| **See what's stored** | A data-inspector view: store size, per-account counts, cache size, model files, audit-log size. |
| **Export everything** | Mailboxes as `.mbox`, calendars as `.ics`, contacts as `.vcf`, audit log as JSONL, config as TOML. No proprietary lock-in. |
| **Delete an account's data** | Removing an account deletes its messages, blobs (refcount-aware), and secrets, and revokes its OAuth token where the provider supports revocation. |
| **Delete everything** | A single action that removes the profile directory and all keyring items, with a confirmation naming exactly what will be destroyed. |
| **Diagnostics without exposure** | The diagnostics bundle (NFR-11) redacts credentials and message content by default, includes only structure and errors, and shows the user the bundle contents before it is written. |

## 11. Incident response

- **Security contact** and PGP key published in `SECURITY.md`, with a 90-day coordinated disclosure window.
- **Advisories** published as GitHub Security Advisories with CVEs requested for anything affecting users.
- **Update urgency** is signalled in the update dialog: a security update says so and explains what it fixes.
- **Credential rotation guidance** shipped for the case where a user's store or vault is exposed: which credentials to rotate, in what order, and how to revoke OAuth grants at each provider.
