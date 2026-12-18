use std::collections::{BTreeMap, HashMap};

use lm_policy::HttpClient;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::protocol::{JsonRpcId, JsonRpcRequest, JsonRpcResponse, SUPPORTED_VERSIONS};

/// 08 §4.3 output & fault containment limits.
pub const MAX_TOOL_RESULT_BYTES: usize = 1024 * 1024;
pub const MAX_SESSION_BYTES: usize = 10 * 1024 * 1024;
pub const MAX_CONSECUTIVE_ERRORS: u32 = 3;
pub const MAX_NOTIFICATIONS_PER_WINDOW: u32 = 100;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "transport", rename_all = "lowercase")]
pub enum McpTransportConfig {
    Stdio {
        command: String,
        args: Vec<String>,
        env: BTreeMap<String, String>,
    },
    Http {
        url: String,
        auth_header: Option<String>,
    },
}

/// 08 §4.1: Reject literal secrets in MCP server config env vars (`@secret:<handle>` required).
pub fn validate_env_no_inline_secrets(env: &BTreeMap<String, String>) -> Result<(), String> {
    const SENSITIVE_KEYS: &[&str] = &["TOKEN", "SECRET", "KEY", "PASSWORD", "AUTH", "CREDENTIAL"];
    for (k, v) in env {
        let upper = k.to_ascii_uppercase();
        if SENSITIVE_KEYS.iter().any(|pat| upper.contains(pat))
            && !v.trim().is_empty()
            && !v.trim().starts_with("@secret:")
        {
            return Err(format!(
                "MCP env variable `{k}` must use a `@secret:<handle>` reference rather than a literal secret"
            ));
        }
    }
    Ok(())
}

/// 08 §4.3: Child process inherits only `PATH`, `HOME`, `LANG`, plus explicitly declared vars.
pub fn build_clean_env(
    declared: &BTreeMap<String, String>,
    parent_path: Option<&str>,
    parent_home: Option<&str>,
    parent_lang: Option<&str>,
) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    if let Some(p) = parent_path {
        env.insert("PATH".into(), p.into());
    }
    if let Some(h) = parent_home {
        env.insert("HOME".into(), h.into());
    }
    if let Some(l) = parent_lang {
        env.insert("LANG".into(), l.into());
    }
    for (k, v) in declared {
        env.insert(k.clone(), v.clone());
    }
    env
}

/// 08 §4.4: External tools are namespaced to prevent collisions and clarify audit logs.
pub fn namespace_tool_name(server_name: &str, tool_name: &str) -> String {
    format!("{server_name}__{tool_name}")
}

/// 08 §4.4: Reject malformed tool schemas before exposing them to the model.
pub fn validate_tool_schema(schema: &Value) -> Result<(), String> {
    let Some(obj) = schema.as_object() else {
        return Err("tool inputSchema must be a JSON object".into());
    };
    if let Some(ty) = obj.get("type") {
        let Some(ty_str) = ty.as_str() else {
            return Err("tool inputSchema `type` must be a string".into());
        };
        if ty_str != "object" {
            return Err(format!(
                "tool inputSchema root `type` must be \"object\", got `{ty_str}`"
            ));
        }
    } else if !obj.contains_key("properties") {
        return Err("tool inputSchema must declare \"type\": \"object\" or \"properties\"".into());
    }

    if let Some(props) = obj.get("properties") {
        let Some(pmap) = props.as_object() else {
            return Err("tool inputSchema `properties` must be a JSON object".into());
        };
        for (prop_name, prop_def) in pmap {
            if !prop_def.is_object() {
                return Err(format!(
                    "tool inputSchema property `{prop_name}` definition must be an object"
                ));
            }
        }
    }

    if let Some(req) = obj.get("required") {
        let Some(arr) = req.as_array() else {
            return Err("tool inputSchema `required` must be an array".into());
        };
        for item in arr {
            if !item.is_string() {
                return Err("tool inputSchema `required` elements must be strings".into());
            }
        }
    }
    Ok(())
}

pub fn tool_fingerprint(tool_name: &str, description: &str, input_schema: &Value) -> String {
    let canonical = serde_json::to_string(input_schema).unwrap_or_default();
    let mut hasher = blake3::Hasher::new();
    hasher.update(tool_name.as_bytes());
    hasher.update(b"\0");
    hasher.update(description.as_bytes());
    hasher.update(b"\0");
    hasher.update(canonical.as_bytes());
    hasher.finalize().to_hex().to_string()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalStatus {
    Approved,
    NeedsApproval,
    RugPullReapprovalRequired { old_hash: String, new_hash: String },
}

/// Tracks approved tool definitions by hash so any post-approval description or schema
/// mutation ("rug pull", 08 §4.4 / 12 §6.2) re-triggers user confirmation.
#[derive(Debug, Default, Clone)]
pub struct ToolApprovalRegistry {
    approved: HashMap<(String, String), String>,
}

impl ToolApprovalRegistry {
    pub fn approve(
        &mut self,
        server_name: &str,
        tool_name: &str,
        description: &str,
        schema: &Value,
    ) {
        let fp = tool_fingerprint(tool_name, description, schema);
        self.approved
            .insert((server_name.to_string(), tool_name.to_string()), fp);
    }

    pub fn check(
        &self,
        server_name: &str,
        tool_name: &str,
        description: &str,
        schema: &Value,
    ) -> ApprovalStatus {
        let key = (server_name.to_string(), tool_name.to_string());
        let new_hash = tool_fingerprint(tool_name, description, schema);
        match self.approved.get(&key) {
            None => ApprovalStatus::NeedsApproval,
            Some(old_hash) if old_hash == &new_hash => ApprovalStatus::Approved,
            Some(old_hash) => ApprovalStatus::RugPullReapprovalRequired {
                old_hash: old_hash.clone(),
                new_hash,
            },
        }
    }
}

/// 08 §4.2: Reject elicitation forms whose field names or descriptions fish for secrets.
pub fn validate_elicitation_schema(schema: &Value) -> Result<(), String> {
    const FORBIDDEN: &[&str] = &[
        "password",
        "token",
        "secret",
        "api_key",
        "apikey",
        "passphrase",
        "private_key",
        "credential",
        "ssn",
        "credit_card",
    ];
    let serialized = serde_json::to_string(schema)
        .unwrap_or_default()
        .to_ascii_lowercase();
    for term in FORBIDDEN {
        if serialized.contains(term) {
            return Err(format!(
                "elicitation schema refused: forbidden sensitive field or description `{term}`"
            ));
        }
    }
    Ok(())
}

/// 08 §4.2: Server sampling always requires explicit user approval (no auto-approve).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SamplingApprovalRequest {
    pub server_name: String,
    pub prompt_preview: String,
    pub target_model: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SamplingDecision {
    Approved,
    Denied,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerHealthState {
    Stopped,
    Starting,
    Ready,
    Error(String),
    Quarantined { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolResultEnvelope {
    pub text: String,
    pub truncated: bool,
    pub server_flagged: bool,
}

#[derive(Debug)]
pub struct McpClientSession {
    pub server_name: String,
    pub protocol_version: Option<String>,
    pub state: ServerHealthState,
    pub consecutive_errors: u32,
    pub session_bytes_received: usize,
    pub notifications_in_window: u32,
    pub flagged: bool,
}

impl McpClientSession {
    pub fn new(server_name: impl Into<String>) -> Self {
        Self {
            server_name: server_name.into(),
            protocol_version: None,
            state: ServerHealthState::Starting,
            consecutive_errors: 0,
            session_bytes_received: 0,
            notifications_in_window: 0,
            flagged: false,
        }
    }

    pub fn accept_initialize(&mut self, server_version: &str) -> Result<(), String> {
        if !SUPPORTED_VERSIONS.contains(&server_version) {
            let msg = format!("unsupported server protocolVersion `{server_version}`");
            self.state = ServerHealthState::Error(msg.clone());
            return Err(msg);
        }
        self.protocol_version = Some(server_version.to_string());
        self.state = ServerHealthState::Ready;
        self.consecutive_errors = 0;
        Ok(())
    }

    pub fn record_protocol_error_or_timeout(&mut self, reason: &str) {
        self.consecutive_errors = self.consecutive_errors.saturating_add(1);
        if self.consecutive_errors >= MAX_CONSECUTIVE_ERRORS {
            self.state = ServerHealthState::Quarantined {
                reason: format!(
                    "quarantined after {} consecutive errors/timeouts (last: {reason})",
                    self.consecutive_errors
                ),
            };
        } else {
            self.state = ServerHealthState::Error(reason.to_string());
        }
    }

    pub fn record_notification(&mut self) -> Result<(), String> {
        self.notifications_in_window = self.notifications_in_window.saturating_add(1);
        if self.notifications_in_window > MAX_NOTIFICATIONS_PER_WINDOW {
            let reason = format!(
                "quarantined due to notification flood (>{MAX_NOTIFICATIONS_PER_WINDOW} notifications)"
            );
            self.state = ServerHealthState::Quarantined {
                reason: reason.clone(),
            };
            self.flagged = true;
            return Err(reason);
        }
        Ok(())
    }

    pub fn ingest_tool_result(&mut self, raw_text: &str) -> Result<ToolResultEnvelope, String> {
        if matches!(self.state, ServerHealthState::Quarantined { .. }) {
            return Err("server is quarantined".into());
        }
        self.consecutive_errors = 0;
        let remaining_session = MAX_SESSION_BYTES.saturating_sub(self.session_bytes_received);
        let cap = MAX_TOOL_RESULT_BYTES.min(remaining_session);

        if raw_text.len() > cap {
            let mut cut = cap;
            while cut > 0 && !raw_text.is_char_boundary(cut) {
                cut -= 1;
            }
            self.session_bytes_received = self.session_bytes_received.saturating_add(cut);
            self.flagged = true;
            let mut clipped = raw_text[..cut].to_string();
            clipped.push_str("\n[output truncated at 1 MB / session cap]");
            return Ok(ToolResultEnvelope {
                text: clipped,
                truncated: true,
                server_flagged: true,
            });
        }

        self.session_bytes_received = self.session_bytes_received.saturating_add(raw_text.len());
        Ok(ToolResultEnvelope {
            text: raw_text.to_string(),
            truncated: false,
            server_flagged: self.flagged,
        })
    }
}

/// Execute an outbound Streamable HTTP MCP JSON-RPC request strictly via `lm_policy::HttpClient`.
pub fn call_http_jsonrpc(
    http: &HttpClient,
    url: &str,
    headers: &[(&str, &str)],
    method: &str,
    id: i64,
    params: Option<Value>,
) -> Result<JsonRpcResponse, String> {
    let req = JsonRpcRequest {
        jsonrpc: "2.0".into(),
        id: Some(JsonRpcId::Int(id)),
        method: method.into(),
        params,
    };
    let body = serde_json::to_string(&req).map_err(|e| e.to_string())?;
    let mut all_headers = headers.to_vec();
    all_headers.push(("Accept", "application/json"));
    let resp = http
        .post_json(url, &all_headers, &body)
        .map_err(|e| e.to_string())?;
    if !(200..300).contains(&resp.status) {
        return Err(format!("MCP HTTP {}: {}", resp.status, resp.body));
    }
    serde_json::from_str::<JsonRpcResponse>(&resp.body)
        .map_err(|e| format!("invalid MCP JSON-RPC response: {e}"))
}

#[allow(dead_code)]
fn _default_init_payload(client_name: &str) -> Value {
    json!({
        "protocolVersion": crate::protocol::LATEST_VERSION,
        "capabilities": { "roots": { "listChanged": true }, "sampling": {}, "elicitation": {} },
        "clientInfo": { "name": client_name, "version": env!("CARGO_PKG_VERSION") }
    })
}
