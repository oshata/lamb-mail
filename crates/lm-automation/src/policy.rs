use std::collections::BTreeMap;

use lm_llm::context::ToolApprovalMode;
use lm_mcp::server::builtin_tools;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Monotonic system-wide policy overrides (`/etc/lm-mail/policy.toml`).
/// Can only restrict a tool relative to user/default modes, never loosen it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemPolicy {
    pub tool_modes: BTreeMap<String, ToolApprovalMode>,
}

impl SystemPolicy {
    pub fn set(&mut self, tool: impl Into<String>, mode: ToolApprovalMode) {
        self.tool_modes.insert(tool.into(), mode);
    }

    pub fn mode_for(&self, tool: &str) -> Option<ToolApprovalMode> {
        self.tool_modes.get(tool).copied()
    }
}

fn restriction_rank(mode: ToolApprovalMode) -> u8 {
    match mode {
        ToolApprovalMode::Auto => 0,
        ToolApprovalMode::Confirm => 1,
        ToolApprovalMode::Never => 2,
    }
}

/// Tighten `current` using `constraint` so a policy layer can only make a tool MORE restricted.
pub fn tighten(current: ToolApprovalMode, constraint: ToolApprovalMode) -> ToolApprovalMode {
    if restriction_rank(constraint) > restriction_rank(current) {
        constraint
    } else {
        current
    }
}

/// Returns whether a built-in tool name is exposed on the automation surface (09 §9).
/// Settings, credential access, egress policy, approval configuration, MCP server management,
/// and audit log disabling are never exposed as automation tools.
pub fn is_automation_surface_tool(name: &str) -> bool {
    builtin_tools().iter().any(|t| t.name == name)
}

/// Structural hard limits enforced at the automation tool surface regardless of user settings (09 §9).
pub fn is_forbidden_invocation(tool_name: &str, args: &Value) -> Option<&'static str> {
    if !is_automation_surface_tool(tool_name) && !tool_name.contains(':') {
        return Some("tool is outside the permitted automation surface");
    }
    if tool_name == "mail_delete" && args.get("permanent").and_then(Value::as_bool) == Some(true) {
        return Some(
            "permanent delete is structurally unavailable to automations; move to Trash instead",
        );
    }
    None
}

/// Whether executing this tool is irreversible and must be labelled as such on ApprovalCards (09 §4.1, §6).
pub fn is_irreversible_tool(tool_name: &str, is_external: bool, is_write: bool) -> bool {
    if !is_write {
        return false;
    }
    if is_external {
        return true;
    }
    matches!(tool_name, "mail_send" | "calendar_respond_to_invitation")
}

/// 09 §4 approval resolution:
/// 1. Base default: reads -> `Auto`, writes & external writes -> `Confirm`.
/// 2. User setting (`mcp_tool_permissions`) if set.
/// 3. Taint override + hard `mail_send` rule: tainted writes or `mail_send` upgrade `Auto` -> `Confirm`.
/// 4. System policy monotonic tightening (`Never > Confirm > Auto`).
pub fn resolve_tool_approval(
    tool_name: &str,
    is_write: bool,
    is_external: bool,
    tainted: bool,
    user_mode: Option<ToolApprovalMode>,
    system_policy: &SystemPolicy,
) -> ToolApprovalMode {
    let default_mode = if !is_write && !is_external {
        ToolApprovalMode::Auto
    } else {
        ToolApprovalMode::Confirm
    };
    let mut mode = user_mode.unwrap_or(default_mode);
    if is_external && is_write && mode == ToolApprovalMode::Auto && user_mode.is_none() {
        mode = ToolApprovalMode::Confirm;
    }
    if (is_write && tainted) || tool_name == "mail_send" {
        mode = tighten(mode, ToolApprovalMode::Confirm);
    }
    if let Some(sys) = system_policy.mode_for(tool_name) {
        mode = tighten(mode, sys);
    }
    mode
}
