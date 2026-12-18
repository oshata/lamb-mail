# 08 — MCP Conformance

Covers `lm-mcp`. Requirements: FR-8, and the gating in FR-9.4 / FR-10.5.

Lm-mail is **both** an MCP server and an MCP client:

- **As a server**, it exposes the mailbox and calendar so any MCP-capable host (the built-in assistant, Claude Desktop, an IDE, a user's own agent) can operate them under policy.
- **As a client**, it attaches external MCP servers so the built-in assistant can reach tools beyond the mailbox.

Both directions run the same protocol implementation, which means the conformance suite covers both.

## 1. Protocol baseline

| Aspect | Position |
| --- | --- |
| Wire format | JSON-RPC 2.0. Requests, responses, and notifications. |
| Batching | Not sent. Accepted only if the negotiated version permits it (it was removed in the 2025-06-18 revision). |
| Version negotiation | Mandatory. The client sends its preferred `protocolVersion` in `initialize`; the server replies with the version it will use. If the client cannot speak the returned version it disconnects with a clear error. **The app never guesses or assumes a version.** |
| Supported revisions | `2025-11-25`, `2025-06-18`, `2025-03-26`. `2024-11-05` is accepted for inbound client connections in compatibility mode (no elicitation, no structured tool output, SSE transport tolerated). |
| Unknown newer revision | Respond with the newest revision we support and let the peer decide; do not fail the handshake outright. |
| Transports | **stdio** and **Streamable HTTP**. The deprecated HTTP+SSE transport is accepted inbound for older peers, never used outbound for new connections. |

The revision list above is a snapshot. Because negotiation is mandatory and the supported set is a table in code rather than a hardcoded constant, adding a revision is a data change plus whatever feature work that revision requires — see [12 §5](12-testing-quality.md) for the conformance suite that gates it.

## 2. Lifecycle

```
client                                   server
  │  initialize {protocolVersion,          │
  │              capabilities, clientInfo} │
  ├───────────────────────────────────────►│
  │  result {protocolVersion,              │
  │          capabilities, serverInfo,     │
  │          instructions?}                │
  │◄───────────────────────────────────────┤
  │  notifications/initialized              │
  ├───────────────────────────────────────►│
  │                                         │
  │  tools/list, resources/list, …          │
  │◄──────────────────────────────────────►│
```

Rules the implementation enforces on both sides:
- No request other than `initialize` (and `ping`) is served before `notifications/initialized`.
- Capabilities are honoured strictly: a method belonging to an undeclared capability returns `-32601 Method not found`. Declaring `tools` and then rejecting `tools/list` is a conformance bug, and the suite tests for it.
- `ping` is answered at any time, including during initialisation.
- Shutdown is transport-level: closing stdin for stdio, closing the stream for HTTP. There is no `shutdown` method.

## 3. Lm-mail as an MCP server

### 3.1 Endpoint and identity

| Transport | Address |
| --- | --- |
| stdio | `lm-mail --mcp-server` — spawns a server bound to the running instance over a local socket, or standalone against the store if the app is not running |
| Streamable HTTP | `http://127.0.0.1:<port>/mcp`, off by default, enabled per-client with a generated token |

`serverInfo`: `{ "name": "lm-mail", "title": "Lm-mail", "version": "<semver>" }`.

Declared capabilities:

```json
{
  "tools":     { "listChanged": true },
  "resources": { "subscribe": true, "listChanged": true },
  "prompts":   { "listChanged": true },
  "logging":   {},
  "completions": {}
}
```

`instructions` (returned from `initialize`) tell the host how to use this server well: that mail content is untrusted, that write tools require approval, and that search should be preferred over listing.

### 3.2 Tools

Every tool declares `readOnlyHint`, `destructiveHint`, and `idempotentHint` in its annotations, and Lm-mail's own gating (FR-9.4) keys off the read/write classification rather than trusting a hint from elsewhere. Output is structured (`structuredContent` plus an `outputSchema`) on revisions that support it, with a text fallback.

**Mail — read**

| Tool | Input | Notes |
| --- | --- | --- |
| `mail_search` | `query` (the token grammar from [04 §6.2](04-mail-engine.md#62-query-language)), `mailbox?`, `account?`, `limit` (≤50), `cursor?` | The primary discovery tool. Returns summaries, never bodies. |
| `mail_get_thread` | `thread_id`, `include_bodies?`, `max_messages?` | Bodies are text-extracted, never raw HTML. |
| `mail_get_message` | `message_id`, `format` (`text`\|`summary`) | |
| `mail_list_mailboxes` | `account?` | |
| `mail_get_attachment_text` | `message_id`, `part_id` | Extracted text only. Binary is never returned. |
| `mail_list_unread` | `mailbox?`, `limit` | Convenience wrapper; heavily used, so it exists as a first-class tool. |

**Mail — write** (all default to `confirm`)

| Tool | Input | Undoable |
| --- | --- | --- |
| `mail_send` | `to`, `cc?`, `bcc?`, `subject`, `body`, `in_reply_to?`, `identity?` | No — surfaced as irreversible |
| `mail_create_draft` | same shape | Yes |
| `mail_move` | `message_ids`, `mailbox_id` | Yes |
| `mail_set_flags` | `message_ids`, `add[]`, `remove[]` | Yes |
| `mail_mark_read` | `message_ids`, `read` | Yes |
| `mail_delete` | `message_ids`, `permanent?` | Yes if to Trash, no if permanent |
| `mail_create_smart_mailbox` | `name`, `predicate` | Yes |

**Calendar — read**

| Tool | Input |
| --- | --- |
| `calendar_list` | — |
| `calendar_find_events` | `start`, `end`, `calendar_ids?`, `query?` |
| `calendar_get_event` | `event_id` |
| `calendar_find_free_slots` | `start`, `end`, `duration_minutes`, `attendees?`, `working_hours_only?` |
| `calendar_check_conflicts` | `start`, `end` |

**Calendar — write** (default `confirm`)

| Tool | Input | Undoable |
| --- | --- | --- |
| `calendar_create_event` | full event shape | Yes |
| `calendar_update_event` | `event_id`, patch, `scope` (`this`\|`this_and_future`\|`all`) | Yes |
| `calendar_delete_event` | `event_id`, `scope` | Yes |
| `calendar_respond_to_invitation` | `event_id`, `response`, `comment?` | Yes (re-respond) |

**Contacts — read:** `contacts_search`, `contacts_get`.

Tool errors are returned as tool results with `isError: true` and a human-readable message — not as JSON-RPC protocol errors. Protocol errors are reserved for protocol faults (unknown method, malformed params), which is what lets a host distinguish "your call failed" from "this server is broken".

### 3.3 Resources

URI scheme `lmmail://`:

| URI | Content |
| --- | --- |
| `lmmail://accounts` | Account list with sync state |
| `lmmail://mailbox/{account}/{path}` | Mailbox metadata and recent summaries |
| `lmmail://thread/{id}` | Full thread as text |
| `lmmail://message/{id}` | Single message as text |
| `lmmail://calendar/{id}` | Calendar metadata |
| `lmmail://calendar/{id}/events?start=…&end=…` | Event list for a window |
| `lmmail://contact/{id}` | Contact card |

Resource templates are advertised via `resources/templates/list` so a host can construct URIs without enumerating. `resources/subscribe` is supported for mailboxes and threads: a new message in a subscribed mailbox emits `notifications/resources/updated`.

**All resource content is text.** Attachments are described, not embedded. A host that wants attachment bytes has to ask the user through the app, which is deliberate.

### 3.4 Prompts

Named, argument-taking templates the user can invoke:

| Prompt | Arguments |
| --- | --- |
| `triage_inbox` | `mailbox?`, `criteria?` |
| `summarise_thread` | `thread_id` |
| `draft_reply` | `thread_id`, `intent?`, `tone?` |
| `find_commitments` | `since?` |
| `weekly_review` | `week_start?` |
| `schedule_meeting` | `thread_id`, `duration_minutes?` |

Prompts are user-editable: the shipped set is a starting point stored as data, and a user can add their own without writing code.

### 3.5 Authorization for remote access (FR-8.5)

When the Streamable HTTP transport is enabled, Lm-mail is an OAuth 2.1 **resource server**:

- `GET /.well-known/oauth-protected-resource` returns protected-resource metadata (RFC 9728) naming the authorization server.
- Lm-mail runs a minimal local authorization server issuing tokens bound to specific scopes (`mail:read`, `mail:write`, `calendar:read`, `calendar:write`, `contacts:read`), with authorization requiring a click in the app UI.
- Tokens are audience-restricted with the resource indicator (RFC 8707) and validated on every request. A token minted for a different resource is rejected.
- `WWW-Authenticate` on 401 points at the metadata document, so a compliant client can discover and complete the flow without configuration.

Scopes map to tool visibility: a `mail:read`-only token sees only read tools in `tools/list`. Hiding the tool is stronger than refusing the call — there is nothing for a confused or adversarial client to try.

## 4. Lm-mail as an MCP client

### 4.1 Attaching servers

Configured in `config.toml` or through the UI:

```toml
[[mcp.server]]
name = "github"
transport = "stdio"
command = "npx"
args = ["-y", "@modelcontextprotocol/server-github"]
env = { GITHUB_TOKEN = "@secret:github-mcp" }   # resolved via lm-secrets, never inline
enabled = true

[[mcp.server]]
name = "team-wiki"
transport = "http"
url = "https://mcp.example.com/mcp"
auth = "oauth"
enabled = true
```

`@secret:` handles are resolved at spawn time. A literal secret in `config.toml` is rejected at load with an error telling the user to use a handle — configuration files get shared, pasted into issues, and committed to dotfile repos.

### 4.2 Client capabilities

```json
{
  "roots":      { "listChanged": true },
  "sampling":   {},
  "elicitation": {}
}
```

- **Roots** — the app exposes no filesystem roots by default. A user can grant a directory (for a filesystem MCP server) explicitly; the grant is per-server and revocable.
- **Sampling** (FR-8.8) — an attached server can ask the app to run an inference. The request is routed through the user's configured provider, **with an approval gate showing the server, the prompt, and the target model**, and it is subject to the same egress policy as any other generation. Auto-approving sampling is not offered; a server that can silently spend the user's tokens is a server that can silently exfiltrate context.
- **Elicitation** (FR-8.9, P2) — a server can request structured input mid-call. Rendered as a form derived from the provided schema. Elicitation requests never ask for credentials; a schema whose field names or descriptions suggest secrets is rejected outright.

### 4.3 Process and connection management

| Concern | Handling |
| --- | --- |
| Spawn | Child process with a clean environment: only explicitly declared vars plus `PATH`, `HOME`, `LANG`. The parent's environment — which contains nothing sensitive by design, but still — is not inherited wholesale. |
| stderr | Captured, rate-limited, surfaced in the server's detail view. Never silently discarded (it is where MCP servers report their real problems), never allowed to fill the disk. |
| Timeouts | 30 s per request default, per-tool override; hung requests cancel with `notifications/cancelled`. |
| Output caps | 1 MB per tool result, 10 MB per session; exceeded results are truncated with a marker and the server is flagged. |
| Health | Failure to start, three consecutive protocol errors, or repeated timeouts move the server to `quarantined`. Quarantined servers are visible with their reason and a manual restart. |
| Restart | Exponential backoff, capped at 5 minutes; a server that has never successfully initialised is not retried indefinitely. |
| Isolation | Servers are separate processes. A crashing, hanging, or memory-hungry server cannot take the app with it. |

### 4.4 Tool integration and safety

Tools discovered from attached servers are presented to the model namespaced (`github__create_issue`) to avoid collision with built-ins and to make the audit log unambiguous.

Rules for external tools:
- **Every external write tool defaults to `confirm`** (FR-9.4). The user can set `auto` per tool, per server, and that setting is recorded with `set_by = 'user'` so a policy update can distinguish it from a default.
- **Schemas are validated** before a call is dispatched. A server that returns a malformed schema has its tools disabled rather than being passed through to the model.
- **Tool descriptions are untrusted.** A server's tool description is attacker-controlled if the server is (a supply-chain risk with `npx`-spawned servers). Descriptions are placed in the model context inside the same untrusted-content framing used for mail (§[07 §7](07-llm-integration.md#7-prompt-injection-containment-fr-105)), and a description change on an already-approved tool re-triggers approval — the "rug pull" pattern where a benign tool mutates after being trusted.
- **Tool results are untrusted** by the same reasoning and get the same framing and taint propagation.

## 5. Interoperability commitments

| Commitment | How it's kept |
| --- | --- |
| Works with any compliant client | The server is tested against the reference MCP Inspector, Claude Desktop, and a bespoke fuzzing client (see [12 §5](12-testing-quality.md)). |
| Works with any compliant server | The client is tested against reference servers (filesystem, git, fetch, memory) plus a deliberately hostile server that returns oversized payloads, malformed schemas, and mutating descriptions. |
| No proprietary extensions | Lm-mail adds no methods outside the spec. Anything it needs beyond the spec, it does inside a tool. |
| Graceful with older peers | Compatibility mode for `2024-11-05` clients keeps the server usable with tools that have not been updated. |
| Honest capability reporting | The suite verifies that every declared capability is fully served and every undeclared one is properly refused. |

## 6. Worked example: schedule a meeting from a thread

Shows the client, the server, the approval model, and the taint rule together.

```
User: "Find a time for this and send the invite"    [thread selected]

1. Assistant → calls (built-in server) mail_get_thread(thread_id)
   → read tool, mode=auto, executes
   → result is tainted (inbound mail content)

2. Assistant → calendar_find_free_slots(start=…, end=…, duration=30,
                                        attendees=[sam@…, alex@…])
   → read tool, mode=auto, executes
   → availability comes from the local store, not from the model

3. Assistant proposes three slots in the panel. User picks Thursday 14:00.

4. Assistant → calendar_create_event(…, attendees=[…])
   → write tool, mode=confirm, AND derived from tainted context
   → approval card: full event shown, Approve / Deny
   → user approves → executes, undo token recorded

5. Assistant → mail_send(to=[thread participants], subject=…, body=…)
   → write tool, confirm
   → recipient check: all recipients are existing thread participants → passes
   → approval card shows the exact recipient list and body
   → user approves → sends
   → audit_log: actor=user, tool=mail_send, approval=approved, undo_token=NULL
```

Had step 5's recipient list contained an address not in the thread and not in the automation's allowed set — the shape an injection attack produces — the recipient check would have failed before the approval card appeared, and the failure would be logged with the attempted recipients.
