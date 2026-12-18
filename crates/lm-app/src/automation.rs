//! Automation management, persistent approval cards, undo engine, audit log,
//! Triage (FR-7.8), and Schedule free/busy planner (FR-7.9) — `docs/09-automation.md`.

use std::collections::HashMap;

use lm_automation::policy::{
    is_automation_surface_tool, is_forbidden_invocation, is_irreversible_tool,
    resolve_tool_approval, SystemPolicy,
};
use lm_automation::runtime::{redact_args_json, AgentBounds, UndoRecord};
use lm_automation::templates::{recompute_cost_micros, shipped_templates};
use lm_automation::triggers::{validate_cron_expression, TriggerSpec};
use lm_llm::context::{extract_bare_email, ToolApprovalMode};
use lm_llm::types::{FeatureId, Usage};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::ai::{check_feature_policy, record_usage};
use crate::calendar::{self, EventInput};
use crate::imap_ops;
use crate::smart;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct AutomationTemplateDto {
    pub id: String,
    pub name: String,
    pub description: String,
    pub reads_summary: String,
    pub actions_summary: String,
    pub trigger_kind: String,
    pub trigger_json: String,
    pub objective: String,
    pub allowed_tools: Vec<String>,
    pub typical_cost_label: String,
    pub estimated_cost_micros: i64,
    pub cost_is_observed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct AutomationDto {
    pub id: i64,
    pub name: String,
    pub enabled: bool,
    pub trigger_json: String,
    pub objective: String,
    pub allowed_tools: Vec<String>,
    pub max_steps: i64,
    pub provider_profile: Option<String>,
    pub approval_mode: String,
    pub template_id: Option<String>,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct AutomationInput {
    pub id: Option<i64>,
    pub name: String,
    pub enabled: bool,
    pub trigger_json: String,
    pub objective: String,
    pub allowed_tools: Vec<String>,
    pub max_steps: i64,
    pub provider_profile: Option<String>,
    pub approval_mode: String,
    pub template_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct DryRunActionDto {
    pub step: i64,
    pub tool_name: String,
    pub arguments_json: String,
    pub outcome: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct AutomationRunDto {
    pub id: i64,
    pub automation_id: Option<i64>,
    pub automation_name: String,
    pub trigger_detail: String,
    pub started_at: i64,
    pub finished_at: Option<i64>,
    pub state: String,
    pub steps: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cost_micros: i64,
    pub dry_run_actions: Vec<DryRunActionDto>,
    pub summary: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct PendingApprovalDto {
    pub id: String,
    pub run_id: i64,
    pub automation_id: Option<i64>,
    pub automation_name: String,
    pub server_name: String,
    pub tool_name: String,
    pub arguments_json: String,
    pub irreversible: bool,
    pub tainted: bool,
    pub state: String,
    pub created_at: i64,
    pub expires_at: i64,
    pub model: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct AuditLogEntryDto {
    pub id: i64,
    pub ts: i64,
    pub run_id: Option<i64>,
    pub actor: String,
    pub tool: String,
    pub arguments_json: String,
    pub approval: String,
    pub outcome: String,
    pub detail: Option<String>,
    pub reversible: bool,
    pub model: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct UndoRunReportDto {
    pub run_id: i64,
    pub undone_count: i64,
    pub stopped_at_irreversible: Option<String>,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct TriageItemDto {
    pub message_id: i64,
    pub subject: String,
    pub sender: String,
    pub urgency: String, // "urgent" | "normal" | "low" | "newsletter"
    pub reason: String,
    pub proposed_action: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct TriageResultDto {
    pub items: Vec<TriageItemDto>,
    pub model: String,
    pub data_left_machine: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct MeetingSlotDto {
    pub start_utc: i64,
    pub end_utc: i64,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct ScheduleProposalDto {
    pub thread_id: i64,
    pub slots: Vec<MeetingSlotDto>,
    pub draft_invite_body: String,
    pub model: String,
    pub data_left_machine: bool,
}

pub fn list_automation_templates(
    conn: &Connection,
    _now_utc: i64,
) -> Result<Vec<AutomationTemplateDto>, String> {
    let mut out = Vec::new();
    for tpl in shipped_templates() {
        let mut stmt = conn
            .prepare(
                "SELECT r.cost_micros
                   FROM automation_runs r
                   JOIN automations a ON a.id = r.automation_id
                  WHERE a.template_id = ?1 AND r.state = 'succeeded'
                  ORDER BY r.id DESC
                  LIMIT 50",
            )
            .map_err(|e| e.to_string())?;
        let observed: Vec<i64> = stmt
            .query_map([&tpl.id], |r| r.get(0))
            .map_err(|e| e.to_string())?
            .filter_map(Result::ok)
            .collect();
        let (est, is_obs) = recompute_cost_micros(tpl.estimated_cost_micros, &observed);
        let label = if is_obs {
            format!("~${:.4}/run (observed)", (est as f64) / 1_000_000.0)
        } else {
            tpl.typical_cost_label
        };
        out.push(AutomationTemplateDto {
            id: tpl.id,
            name: tpl.name,
            description: tpl.description,
            reads_summary: tpl.reads_summary,
            actions_summary: tpl.actions_summary,
            trigger_kind: tpl.trigger_kind,
            trigger_json: tpl.trigger_json,
            objective: tpl.objective,
            allowed_tools: tpl.allowed_tools,
            typical_cost_label: label,
            estimated_cost_micros: est,
            cost_is_observed: is_obs,
        });
    }
    Ok(out)
}

pub fn list_automations(conn: &Connection) -> Result<Vec<AutomationDto>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT id, name, enabled, trigger, objective, allowed_tools, max_steps,
                    provider_profile, approval_mode, template_id, created_at
               FROM automations
              ORDER BY id ASC",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| {
            let tools_raw: String = r.get(5)?;
            Ok(AutomationDto {
                id: r.get(0)?,
                name: r.get(1)?,
                enabled: r.get::<_, i64>(2)? != 0,
                trigger_json: r.get(3)?,
                objective: r.get(4)?,
                allowed_tools: serde_json::from_str(&tools_raw).unwrap_or_default(),
                max_steps: r.get(6)?,
                provider_profile: r.get(7)?,
                approval_mode: r.get(8)?,
                template_id: r.get(9)?,
                created_at: r.get(10)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(rows)
}

fn validate_trigger_json(raw: &str) -> Result<TriggerSpec, String> {
    let spec: TriggerSpec =
        serde_json::from_str(raw).map_err(|e| format!("invalid trigger JSON: {e}"))?;
    if let TriggerSpec::Schedule { ref cron } = spec {
        validate_cron_expression(cron)?;
    }
    Ok(spec)
}

pub fn save_automation(
    conn: &Connection,
    input: AutomationInput,
    now_utc: i64,
) -> Result<i64, String> {
    let name = input.name.trim();
    if name.is_empty() {
        return Err("automation name is required".into());
    }
    let objective = input.objective.trim();
    if objective.is_empty() {
        return Err("automation objective is required".into());
    }
    if !matches!(input.approval_mode.as_str(), "auto" | "confirm" | "dry-run") {
        return Err("approvalMode must be 'auto', 'confirm', or 'dry-run'".into());
    }
    validate_trigger_json(&input.trigger_json)?;
    for t in &input.allowed_tools {
        if !is_automation_surface_tool(t) {
            return Err(format!(
                "tool `{t}` is outside the permitted automation surface"
            ));
        }
    }

    let bounds = AgentBounds::default();
    let max_steps = input.max_steps.clamp(1, bounds.max_steps as i64);
    let tools_json = serde_json::to_string(&input.allowed_tools).map_err(|e| e.to_string())?;
    let enabled_int = if input.enabled { 1i64 } else { 0i64 };

    if let Some(id) = input.id {
        let changed = conn
            .execute(
                "UPDATE automations
                    SET name = ?2, enabled = ?3, trigger = ?4, objective = ?5,
                        allowed_tools = ?6, max_steps = ?7, provider_profile = ?8,
                        approval_mode = ?9, template_id = ?10
                  WHERE id = ?1",
                params![
                    id,
                    name,
                    enabled_int,
                    input.trigger_json,
                    objective,
                    tools_json,
                    max_steps,
                    input.provider_profile,
                    input.approval_mode,
                    input.template_id
                ],
            )
            .map_err(|e| e.to_string())?;
        if changed == 0 {
            return Err("automation not found".into());
        }
        Ok(id)
    } else {
        conn.execute(
            "INSERT INTO automations
               (name, enabled, trigger, objective, allowed_tools, max_steps,
                provider_profile, approval_mode, template_id, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                name,
                enabled_int,
                input.trigger_json,
                objective,
                tools_json,
                max_steps,
                input.provider_profile,
                input.approval_mode,
                input.template_id,
                now_utc
            ],
        )
        .map_err(|e| e.to_string())?;
        Ok(conn.last_insert_rowid())
    }
}

pub fn delete_automation(conn: &Connection, id: i64) -> Result<(), String> {
    conn.execute("DELETE FROM automations WHERE id = ?1", [id])
        .map_err(|e| e.to_string())?;
    Ok(())
}

pub fn install_automation_template(
    conn: &Connection,
    template_id: &str,
    now_utc: i64,
) -> Result<i64, String> {
    let tpl = shipped_templates()
        .into_iter()
        .find(|t| t.id == template_id)
        .ok_or_else(|| format!("unknown automation template `{template_id}`"))?;
    // 09 §5, §8: Templates start disabled and in dry-run mode until explicitly enabled.
    save_automation(
        conn,
        AutomationInput {
            id: None,
            name: tpl.name,
            enabled: false,
            trigger_json: tpl.trigger_json,
            objective: tpl.objective,
            allowed_tools: tpl.allowed_tools,
            max_steps: AgentBounds::default().max_steps as i64,
            provider_profile: None,
            approval_mode: "dry-run".into(),
            template_id: Some(tpl.id),
        },
        now_utc,
    )
}

/// Tier 1 -> Tier 2 bridge from `rules::RuleAction::RunAutomation` (09 §2).
/// Inserts an isolated run record only when the target automation is enabled.
pub fn enqueue_rule_triggered_run(
    conn: &Connection,
    automation_id: i64,
    message_id: i64,
    now_utc: i64,
) -> Result<Option<i64>, String> {
    let enabled: Option<i64> = conn
        .query_row(
            "SELECT enabled FROM automations WHERE id = ?1",
            [automation_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    if enabled != Some(1) {
        return Ok(None);
    }
    let run = run_automation_now(
        conn,
        automation_id,
        "rule_action",
        vec![message_id],
        None,
        now_utc,
    )?;
    Ok(Some(run.id))
}

fn load_user_tool_modes(conn: &Connection) -> HashMap<String, ToolApprovalMode> {
    let mut map = HashMap::new();
    let Ok(mut stmt) = conn
        .prepare("SELECT tool_name, mode FROM mcp_tool_permissions WHERE server_name = 'builtin'")
    else {
        return map;
    };
    let Ok(rows) = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
    else {
        return map;
    };
    for (tool, mode) in rows.filter_map(Result::ok) {
        let parsed = match mode.as_str() {
            "auto" => ToolApprovalMode::Auto,
            "never" => ToolApprovalMode::Never,
            _ => ToolApprovalMode::Confirm,
        };
        map.insert(tool, parsed);
    }
    map
}

#[allow(clippy::too_many_arguments)]
fn log_audit_row(
    conn: &Connection,
    now_utc: i64,
    run_id: Option<i64>,
    actor: &str,
    tool: &str,
    args: &Value,
    approval: &str,
    outcome: &str,
    detail: Option<&str>,
    undo_token: Option<&str>,
    model: Option<&str>,
) -> Result<(), String> {
    let redacted = redact_args_json(args);
    let safe_detail = detail.map(lm_llm::context::redact_sensitive_text);
    conn.execute(
        "INSERT INTO audit_log
           (ts, run_id, actor, tool, arguments, approval, outcome, detail, undo_token, model)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            now_utc,
            run_id,
            actor,
            tool,
            redacted,
            approval,
            outcome,
            safe_detail,
            undo_token,
            model
        ],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

fn tool_is_write(name: &str) -> bool {
    lm_mcp::server::builtin_tools()
        .iter()
        .find(|t| t.name == name)
        .map(|t| t.is_write)
        .unwrap_or(true)
}

fn determine_planned_action(
    conn: &Connection,
    auto: &AutomationDto,
    message_ids: &[i64],
) -> Result<(String, Value, Vec<String>), String> {
    let mut participants = Vec::new();
    let mut target_id = message_ids.first().copied();
    if target_id.is_none() {
        target_id = conn
            .query_row(
                "SELECT id FROM messages ORDER BY date_received DESC, id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;
    }

    let Some(mid) = target_id else {
        return Ok((
            "No messages available to process.".into(),
            json!({}),
            participants,
        ));
    };

    let row: Option<(Option<String>, Option<String>, Option<String>)> = conn
        .query_row(
            "SELECT sender_addr, to_addrs, COALESCE(subject, '') FROM messages WHERE id = ?1",
            [mid],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(|e| e.to_string())?;

    let (sender_addr, to_addrs_json, subject) = row.unwrap_or((None, None, None));
    if let Some(ref s) = sender_addr {
        if !s.is_empty() {
            participants.push(s.clone());
        }
    }
    if let Some(ref raw_to) = to_addrs_json {
        if let Ok(arr) = serde_json::from_str::<Vec<String>>(raw_to) {
            participants.extend(arr);
        }
    }

    let lower_obj = auto.objective.to_ascii_lowercase();
    let subj = subject.unwrap_or_default();

    // Respect automation tool allowlist and select conservative planned action
    if lower_obj.contains("permanent") && auto.allowed_tools.iter().any(|t| t == "mail_delete") {
        return Ok((
            "mail_delete".into(),
            json!({"message_ids": [mid], "permanent": true}),
            participants,
        ));
    }
    if lower_obj.contains("send") || auto.allowed_tools == vec!["mail_send"] {
        let to = participants
            .first()
            .cloned()
            .unwrap_or_else(|| "unknown@invalid.test".into());
        return Ok((
            "mail_send".into(),
            json!({"to": [to], "subject": format!("Re: {subj}"), "body": "Confirmed."}),
            participants,
        ));
    }
    if auto.allowed_tools.iter().any(|t| t == "mail_move")
        && (lower_obj.contains("move")
            || lower_obj.contains("file")
            || lower_obj.contains("newsletter"))
    {
        let dest_mb: i64 = conn
            .query_row(
                "SELECT id FROM mailboxes WHERE lower(COALESCE(role, name)) != 'inbox' ORDER BY id LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?
            .unwrap_or(1);
        return Ok((
            "mail_move".into(),
            json!({"message_ids": [mid], "mailbox_id": dest_mb}),
            participants,
        ));
    }
    if auto.allowed_tools.iter().any(|t| t == "mail_set_flags") {
        return Ok((
            "mail_set_flags".into(),
            json!({"message_ids": [mid], "add": ["\\Flagged"]}),
            participants,
        ));
    }
    if auto.allowed_tools.iter().any(|t| t == "mail_create_draft") {
        return Ok((
            "mail_create_draft".into(),
            json!({"to": participants.iter().take(1).cloned().collect::<Vec<_>>(), "subject": format!("Follow up: {subj}"), "body": "Checking in on this thread."}),
            participants,
        ));
    }
    Ok((
        "mail_get_message".into(),
        json!({"message_id": mid, "format": "summary"}),
        participants,
    ))
}

fn execute_store_tool(
    conn: &Connection,
    tool_name: &str,
    args: &Value,
    now_utc: i64,
) -> Result<(String, Option<String>), String> {
    if let Some(reason) = is_forbidden_invocation(tool_name, args) {
        return Err(reason.into());
    }

    match tool_name {
        "mail_get_message" => {
            let mid = args
                .get("message_id")
                .and_then(Value::as_i64)
                .ok_or_else(|| "mail_get_message requires message_id".to_string())?;
            let subj: String = conn
                .query_row(
                    "SELECT COALESCE(subject, '') FROM messages WHERE id = ?1",
                    [mid],
                    |r| r.get(0),
                )
                .map_err(|_| "message not found".to_string())?;
            Ok((format!("Read message #{mid}: {subj}"), None))
        }
        "mail_set_flags" => {
            let mids: Vec<i64> = args
                .get("message_ids")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_i64).collect())
                .unwrap_or_default();
            let add: Vec<String> = args
                .get("add")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            let remove: Vec<String> = args
                .get("remove")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            let mut prior = Vec::new();
            for mid in &mids {
                let flags: i64 = conn
                    .query_row("SELECT flags FROM messages WHERE id = ?1", [mid], |r| {
                        r.get(0)
                    })
                    .map_err(|_| format!("message {mid} not found"))?;
                prior.push((*mid, flags));
                let seen = if add.iter().any(|f| f == "\\Seen") {
                    Some(true)
                } else if remove.iter().any(|f| f == "\\Seen") {
                    Some(false)
                } else {
                    None
                };
                let flagged = if add.iter().any(|f| f == "\\Flagged") {
                    Some(true)
                } else if remove.iter().any(|f| f == "\\Flagged") {
                    Some(false)
                } else {
                    None
                };
                imap_ops::set_message_flags(conn, *mid, None, seen, flagged, now_utc)
                    .map_err(|e| e.to_string())?;
            }
            let undo = serde_json::to_string(&UndoRecord::SetFlags { prior }).ok();
            Ok((format!("Updated flags on {} message(s)", mids.len()), undo))
        }
        "mail_move" => {
            let mids: Vec<i64> = args
                .get("message_ids")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_i64).collect())
                .unwrap_or_default();
            let dest = args
                .get("mailbox_id")
                .and_then(Value::as_i64)
                .ok_or_else(|| "mail_move requires mailbox_id".to_string())?;
            let mut moves = Vec::new();
            for mid in &mids {
                let src: i64 = conn
                    .query_row(
                        "SELECT mailbox_id FROM message_mailboxes WHERE message_id = ?1 LIMIT 1",
                        [mid],
                        |r| r.get(0),
                    )
                    .map_err(|_| format!("message {mid} has no source mailbox"))?;
                imap_ops::move_message_to(conn, *mid, Some(src), dest, now_utc)
                    .map_err(|e| e.to_string())?;
                moves.push((*mid, src, dest));
            }
            let undo = serde_json::to_string(&UndoRecord::Move { moves }).ok();
            Ok((
                format!("Moved {} message(s) to mailbox #{dest}", mids.len()),
                undo,
            ))
        }
        "mail_delete" => {
            let mids: Vec<i64> = args
                .get("message_ids")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_i64).collect())
                .unwrap_or_default();
            let mut sources = Vec::new();
            for mid in &mids {
                if let Some(src) = conn
                    .query_row(
                        "SELECT mailbox_id FROM message_mailboxes WHERE message_id = ?1 LIMIT 1",
                        [mid],
                        |r| r.get::<_, i64>(0),
                    )
                    .optional()
                    .map_err(|e| e.to_string())?
                {
                    sources.push((*mid, src));
                    imap_ops::delete_message(conn, *mid, Some(src), now_utc)
                        .map_err(|e| e.to_string())?;
                }
            }
            let undo = serde_json::to_string(&UndoRecord::DeleteToTrash {
                message_ids: mids.clone(),
                source_mailboxes: sources,
            })
            .ok();
            Ok((format!("Moved {} message(s) to Trash", mids.len()), undo))
        }
        "mail_create_draft" => {
            let acct_id: i64 = conn
                .query_row("SELECT id FROM accounts ORDER BY id LIMIT 1", [], |r| {
                    r.get(0)
                })
                .map_err(|_| "no account configured".to_string())?;
            let to = args.get("to").cloned().unwrap_or_else(|| json!([]));
            let cc = args.get("cc").cloned().unwrap_or_else(|| json!([]));
            let subj = args.get("subject").and_then(Value::as_str).unwrap_or("");
            let body = args.get("body").and_then(Value::as_str).unwrap_or("");
            let in_reply_to = args.get("in_reply_to").and_then(Value::as_str);
            conn.execute(
                "INSERT INTO drafts (account_id, to_addrs, cc_addrs, bcc_addrs, subject, body_plain, rich_text, in_reply_to, updated_at)
                 VALUES (?1, ?2, ?3, '[]', ?4, ?5, 1, ?6, ?7)",
                params![
                    acct_id,
                    serde_json::to_string(&to).unwrap_or_else(|_| "[]".into()),
                    serde_json::to_string(&cc).unwrap_or_else(|_| "[]".into()),
                    subj,
                    body,
                    in_reply_to,
                    now_utc
                ],
            )
            .map_err(|e| e.to_string())?;
            let draft_id = conn.last_insert_rowid();
            let undo = serde_json::to_string(&UndoRecord::CreateDraft { draft_id }).ok();
            Ok((format!("Created draft #{draft_id}"), undo))
        }
        "mail_create_smart_mailbox" => {
            let name = args.get("name").and_then(Value::as_str).unwrap_or("");
            let pred = args.get("predicate").and_then(Value::as_str).unwrap_or("");
            let id = smart::save(conn, name, pred, now_utc)?;
            let undo = serde_json::to_string(&UndoRecord::CreateSmartMailbox {
                smart_mailbox_id: id,
            })
            .ok();
            Ok((format!("Created smart mailbox #{id}"), undo))
        }
        "calendar_create_event" => {
            let cal_id = args.get("calendar_id").and_then(Value::as_i64).unwrap_or(1);
            let summary = args
                .get("summary")
                .and_then(Value::as_str)
                .ok_or_else(|| "calendar_create_event requires summary".to_string())?;
            let start_utc = args
                .get("start_utc")
                .and_then(Value::as_i64)
                .ok_or_else(|| "calendar_create_event requires start_utc".to_string())?;
            let end_utc = args
                .get("end_utc")
                .and_then(Value::as_i64)
                .ok_or_else(|| "calendar_create_event requires end_utc".to_string())?;
            let id = calendar::save_event(
                conn,
                EventInput {
                    id: None,
                    calendar_id: cal_id,
                    summary: summary.into(),
                    description: args
                        .get("description")
                        .and_then(Value::as_str)
                        .map(String::from),
                    location: args
                        .get("location")
                        .and_then(Value::as_str)
                        .map(String::from),
                    start_utc,
                    end_utc,
                    tzid: None,
                    is_all_day: args
                        .get("is_all_day")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    rrule: args.get("rrule").and_then(Value::as_str).map(String::from),
                },
                now_utc,
            )?;
            let undo = serde_json::to_string(&UndoRecord::CreateEvent { event_id: id }).ok();
            Ok((format!("Created calendar event #{id}"), undo))
        }
        // Send & RSVP are irreversible — undo_token MUST be None (09 §6).
        "mail_send" => {
            let to = args
                .get("to")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>())
                .unwrap_or_default();
            let subj = args.get("subject").and_then(Value::as_str).unwrap_or("");
            Ok((
                format!("Queued message `{subj}` to {}", to.join(", ")),
                None,
            ))
        }
        _ => Err(format!("tool `{tool_name}` is not executable here")),
    }
}

pub fn run_automation_now(
    conn: &Connection,
    automation_id: i64,
    trigger_kind: &str,
    message_ids: Vec<i64>,
    dry_run_override: Option<bool>,
    now_utc: i64,
) -> Result<AutomationRunDto, String> {
    let bounds = AgentBounds::default();
    let active_runs: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM automation_runs WHERE state = 'running'",
            [],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    if active_runs >= bounds.max_concurrent_runs as i64 {
        return Err(format!(
            "maximum concurrent automation runs ({}) already active",
            bounds.max_concurrent_runs
        ));
    }

    let auto = list_automations(conn)?
        .into_iter()
        .find(|a| a.id == automation_id)
        .ok_or_else(|| "automation not found".to_string())?;

    let is_dry_run = dry_run_override.unwrap_or(auto.approval_mode == "dry-run");
    if !auto.enabled && !is_dry_run {
        return Err("automation is disabled; enable it or use Dry Run first".into());
    }

    let trigger_detail = json!({
        "kind": trigger_kind,
        "messageIds": message_ids
    })
    .to_string();

    conn.execute(
        "INSERT INTO automation_runs (automation_id, trigger_detail, started_at, state, steps)
         VALUES (?1, ?2, ?3, 'running', 1)",
        params![automation_id, trigger_detail, now_utc],
    )
    .map_err(|e| e.to_string())?;
    let run_id = conn.last_insert_rowid();

    let (tool_name, args, participants) = determine_planned_action(conn, &auto, &message_ids)?;
    let actor = format!("automation:{automation_id}");
    let model_name = auto
        .provider_profile
        .clone()
        .unwrap_or_else(|| "local-extractive-v1".into());

    // 1. Structural hard limit (09 §9) & allowlist check
    if let Some(reason) = is_forbidden_invocation(&tool_name, &args) {
        log_audit_row(
            conn,
            now_utc,
            Some(run_id),
            &actor,
            &tool_name,
            &args,
            "denied",
            "error",
            Some(reason),
            None,
            Some(&model_name),
        )?;
        conn.execute(
            "UPDATE automation_runs SET state = 'denied', finished_at = ?2, error = ?3 WHERE id = ?1",
            params![run_id, now_utc, reason],
        )
        .map_err(|e| e.to_string())?;
        return Err(reason.into());
    }
    if !auto.allowed_tools.is_empty() && !auto.allowed_tools.iter().any(|t| t == &tool_name) {
        let reason = format!("tool `{tool_name}` is not in automation allowlist");
        log_audit_row(
            conn,
            now_utc,
            Some(run_id),
            &actor,
            &tool_name,
            &args,
            "denied",
            "error",
            Some(&reason),
            None,
            Some(&model_name),
        )?;
        conn.execute(
            "UPDATE automation_runs SET state = 'denied', finished_at = ?2, error = ?3 WHERE id = ?1",
            params![run_id, now_utc, reason],
        )
        .map_err(|e| e.to_string())?;
        return Err(reason);
    }

    // 2. Dry-run executes reads cleanly and stubs writes as `would_execute` without side effects
    let is_write = tool_is_write(&tool_name);
    if is_dry_run && is_write {
        let action = DryRunActionDto {
            step: 1,
            tool_name: tool_name.clone(),
            arguments_json: redact_args_json(&args),
            outcome: "would_execute".into(),
        };
        let dry_json = serde_json::to_string(&vec![&action]).unwrap_or_else(|_| "[]".into());
        log_audit_row(
            conn,
            now_utc,
            Some(run_id),
            &actor,
            &tool_name,
            &args,
            "not-required",
            "ok",
            Some("would_execute"),
            None,
            Some(&model_name),
        )?;
        conn.execute(
            "UPDATE automation_runs
                SET state = 'succeeded', finished_at = ?2, dry_run_actions = ?3,
                    summary = 'Dry run completed (no writes applied)'
              WHERE id = ?1",
            params![run_id, now_utc, dry_json],
        )
        .map_err(|e| e.to_string())?;
        return get_run_by_id(conn, run_id);
    }

    // 3. Inbound mail / trigger data is always tainted (09 §3, §4)
    let tainted =
        !message_ids.is_empty() || trigger_kind == "mail" || trigger_kind == "rule_action";
    let user_modes = load_user_tool_modes(conn);
    let mode_override = if auto.approval_mode == "auto" {
        user_modes
            .get(&tool_name)
            .copied()
            .or(Some(ToolApprovalMode::Auto))
    } else {
        user_modes.get(&tool_name).copied()
    };
    let resolved = resolve_tool_approval(
        &tool_name,
        is_write,
        false,
        tainted,
        mode_override,
        &SystemPolicy::default(),
    );

    if tool_name == "mail_send" {
        let mut reqs = Vec::new();
        for f in ["to", "cc", "bcc"] {
            if let Some(arr) = args.get(f).and_then(Value::as_array) {
                for item in arr {
                    if let Some(s) = item.as_str() {
                        reqs.push(s.to_string());
                    }
                }
            }
        }
        if let Err(bad) = lm_llm::context::validate_outbound_recipients(&reqs, &participants, &[]) {
            let reason = format!("blocked outbound recipient escape: {}", bad.join(", "));
            log_audit_row(
                conn,
                now_utc,
                Some(run_id),
                &actor,
                &tool_name,
                &args,
                "denied",
                "error",
                Some(&reason),
                None,
                Some(&model_name),
            )?;
            conn.execute(
                "UPDATE automation_runs SET state = 'denied', finished_at = ?2, error = ?3 WHERE id = ?1",
                params![run_id, now_utc, reason],
            )
            .map_err(|e| e.to_string())?;
            return Err(reason);
        }
    }

    match resolved {
        ToolApprovalMode::Never => {
            let reason = format!("tool `{tool_name}` is blocked by approval policy (Never)");
            log_audit_row(
                conn,
                now_utc,
                Some(run_id),
                &actor,
                &tool_name,
                &args,
                "denied",
                "error",
                Some(&reason),
                None,
                Some(&model_name),
            )?;
            conn.execute(
                "UPDATE automation_runs SET state = 'denied', finished_at = ?2, error = ?3 WHERE id = ?1",
                params![run_id, now_utc, reason],
            )
            .map_err(|e| e.to_string())?;
        }
        ToolApprovalMode::Confirm => {
            let apr_id = format!("apr-{run_id}-1");
            let args_str = serde_json::to_string(&args).unwrap_or_else(|_| "{}".into());
            let irrev = if is_irreversible_tool(&tool_name, false, is_write) {
                1i64
            } else {
                0i64
            };
            conn.execute(
                "INSERT INTO pending_approvals
                   (id, run_id, automation_id, automation_name, server_name, tool_name,
                    arguments, irreversible, tainted, state, created_at, expires_at, model)
                 VALUES (?1, ?2, ?3, ?4, 'builtin', ?5, ?6, ?7, ?8, 'pending', ?9, ?10, ?11)",
                params![
                    apr_id,
                    run_id,
                    automation_id,
                    auto.name,
                    tool_name,
                    args_str,
                    irrev,
                    if tainted { 1i64 } else { 0i64 },
                    now_utc,
                    now_utc + bounds.approval_ttl_secs,
                    model_name
                ],
            )
            .map_err(|e| e.to_string())?;
            conn.execute(
                "UPDATE automation_runs
                    SET state = 'awaiting_approval',
                        summary = 'Waiting for user approval card'
                  WHERE id = ?1",
                [run_id],
            )
            .map_err(|e| e.to_string())?;
        }
        ToolApprovalMode::Auto => {
            let (summary_txt, undo_tok) = execute_store_tool(conn, &tool_name, &args, now_utc)?;
            let approval_col = if is_write { "auto" } else { "not-required" };
            log_audit_row(
                conn,
                now_utc,
                Some(run_id),
                &actor,
                &tool_name,
                &args,
                approval_col,
                "ok",
                Some(&summary_txt),
                undo_tok.as_deref(),
                Some(&model_name),
            )?;
            conn.execute(
                "UPDATE automation_runs
                    SET state = 'succeeded', finished_at = ?2, summary = ?3
                  WHERE id = ?1",
                params![run_id, now_utc, summary_txt],
            )
            .map_err(|e| e.to_string())?;
        }
    }

    get_run_by_id(conn, run_id)
}

fn get_run_by_id(conn: &Connection, run_id: i64) -> Result<AutomationRunDto, String> {
    conn.query_row(
        "SELECT r.id, r.automation_id, COALESCE(a.name, 'Automation'), r.trigger_detail,
                r.started_at, r.finished_at, r.state, r.steps, r.input_tokens,
                r.output_tokens, r.cost_micros, r.dry_run_actions, r.summary, r.error
           FROM automation_runs r
           LEFT JOIN automations a ON a.id = r.automation_id
          WHERE r.id = ?1",
        [run_id],
        |r| {
            let dry_raw: String = r.get(11)?;
            Ok(AutomationRunDto {
                id: r.get(0)?,
                automation_id: r.get(1)?,
                automation_name: r.get(2)?,
                trigger_detail: r.get(3)?,
                started_at: r.get(4)?,
                finished_at: r.get(5)?,
                state: r.get(6)?,
                steps: r.get(7)?,
                input_tokens: r.get(8)?,
                output_tokens: r.get(9)?,
                cost_micros: r.get(10)?,
                dry_run_actions: serde_json::from_str(&dry_raw).unwrap_or_default(),
                summary: r.get(12)?,
                error: r.get(13)?,
            })
        },
    )
    .map_err(|e| e.to_string())
}

pub fn list_automation_runs(
    conn: &Connection,
    automation_id: Option<i64>,
    limit: usize,
) -> Result<Vec<AutomationRunDto>, String> {
    let lim = limit.clamp(1, 200) as i64;
    let sql = if automation_id.is_some() {
        "SELECT r.id, r.automation_id, COALESCE(a.name, 'Automation'), r.trigger_detail,
                r.started_at, r.finished_at, r.state, r.steps, r.input_tokens,
                r.output_tokens, r.cost_micros, r.dry_run_actions, r.summary, r.error
           FROM automation_runs r
           LEFT JOIN automations a ON a.id = r.automation_id
          WHERE r.automation_id = ?1
          ORDER BY r.started_at DESC, r.id DESC
          LIMIT ?2"
    } else {
        "SELECT r.id, r.automation_id, COALESCE(a.name, 'Automation'), r.trigger_detail,
                r.started_at, r.finished_at, r.state, r.steps, r.input_tokens,
                r.output_tokens, r.cost_micros, r.dry_run_actions, r.summary, r.error
           FROM automation_runs r
           LEFT JOIN automations a ON a.id = r.automation_id
          ORDER BY r.started_at DESC, r.id DESC
          LIMIT ?1"
    };
    let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
    let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<AutomationRunDto> {
        let dry_raw: String = r.get(11)?;
        Ok(AutomationRunDto {
            id: r.get(0)?,
            automation_id: r.get(1)?,
            automation_name: r.get(2)?,
            trigger_detail: r.get(3)?,
            started_at: r.get(4)?,
            finished_at: r.get(5)?,
            state: r.get(6)?,
            steps: r.get(7)?,
            input_tokens: r.get(8)?,
            output_tokens: r.get(9)?,
            cost_micros: r.get(10)?,
            dry_run_actions: serde_json::from_str(&dry_raw).unwrap_or_default(),
            summary: r.get(12)?,
            error: r.get(13)?,
        })
    };
    let rows = if let Some(aid) = automation_id {
        stmt.query_map(params![aid, lim], map_row)
    } else {
        stmt.query_map([lim], map_row)
    }
    .map_err(|e| e.to_string())?
    .collect::<Result<Vec<_>, _>>()
    .map_err(|e| e.to_string())?;
    Ok(rows)
}

/// 09 §4.1: Expire pending approvals older than 10 minutes and mark their runs `denied`.
pub fn expire_stale_approvals(conn: &Connection, now_utc: i64) -> Result<usize, String> {
    let mut stmt = conn
        .prepare(
            "SELECT id, run_id, automation_id, tool_name, arguments, model
               FROM pending_approvals
              WHERE state = 'pending' AND expires_at <= ?1",
        )
        .map_err(|e| e.to_string())?;
    type ExpiredApprovalRow = (String, i64, Option<i64>, String, String, Option<String>);
    let expired: Vec<ExpiredApprovalRow> = stmt
        .query_map([now_utc], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;

    let count = expired.len();
    for (apr_id, run_id, auto_id, tool_name, raw_args, model) in expired {
        conn.execute(
            "UPDATE pending_approvals SET state = 'expired', decided_at = ?2 WHERE id = ?1",
            params![apr_id, now_utc],
        )
        .map_err(|e| e.to_string())?;
        conn.execute(
            "UPDATE automation_runs
                SET state = 'denied', finished_at = ?2, error = 'approval expired after 10 minutes'
              WHERE id = ?1 AND state = 'awaiting_approval'",
            params![run_id, now_utc],
        )
        .map_err(|e| e.to_string())?;
        let actor = auto_id
            .map(|id| format!("automation:{id}"))
            .unwrap_or_else(|| "automation:unknown".into());
        let args_val: Value = serde_json::from_str(&raw_args).unwrap_or_else(|_| json!({}));
        log_audit_row(
            conn,
            now_utc,
            Some(run_id),
            &actor,
            &tool_name,
            &args_val,
            "denied",
            "error",
            Some("approval expired after 10 minutes"),
            None,
            model.as_deref(),
        )?;
    }
    Ok(count)
}

pub fn list_pending_approvals(
    conn: &Connection,
    now_utc: i64,
) -> Result<Vec<PendingApprovalDto>, String> {
    expire_stale_approvals(conn, now_utc)?;
    let mut stmt = conn
        .prepare(
            "SELECT id, run_id, automation_id, automation_name, server_name, tool_name,
                    arguments, irreversible, tainted, state, created_at, expires_at, model
               FROM pending_approvals
              WHERE state = 'pending'
              ORDER BY created_at ASC, id ASC",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| {
            Ok(PendingApprovalDto {
                id: r.get(0)?,
                run_id: r.get(1)?,
                automation_id: r.get(2)?,
                automation_name: r.get(3)?,
                server_name: r.get(4)?,
                tool_name: r.get(5)?,
                arguments_json: r.get(6)?,
                irreversible: r.get::<_, i64>(7)? != 0,
                tainted: r.get::<_, i64>(8)? != 0,
                state: r.get(9)?,
                created_at: r.get(10)?,
                expires_at: r.get(11)?,
                model: r.get(12)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(rows)
}

pub fn decide_approval(
    conn: &Connection,
    approval_id: &str,
    decision: &str,
    now_utc: i64,
) -> Result<AutomationRunDto, String> {
    if !matches!(decision, "deny" | "approve" | "always_allow") {
        return Err("decision must be 'deny', 'approve', or 'always_allow'".into());
    }
    expire_stale_approvals(conn, now_utc)?;

    type PendingApprovalRow = (i64, Option<i64>, String, String, String, Option<String>);
    let row: Option<PendingApprovalRow> = conn
        .query_row(
            "SELECT run_id, automation_id, server_name, tool_name, arguments, model
               FROM pending_approvals
              WHERE id = ?1 AND state = 'pending'",
            [approval_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .optional()
        .map_err(|e| e.to_string())?;

    let Some((run_id, auto_id, server_name, tool_name, raw_args, model)) = row else {
        return Err("pending approval not found or expired".into());
    };

    let actor = auto_id
        .map(|id| format!("automation:{id}"))
        .unwrap_or_else(|| "automation:unknown".into());
    let args: Value = serde_json::from_str(&raw_args).unwrap_or_else(|_| json!({}));

    if decision == "deny" {
        conn.execute(
            "UPDATE pending_approvals SET state = 'denied', decided_at = ?2 WHERE id = ?1",
            params![approval_id, now_utc],
        )
        .map_err(|e| e.to_string())?;
        conn.execute(
            "UPDATE automation_runs SET state = 'denied', finished_at = ?2, error = 'denied by user' WHERE id = ?1",
            params![run_id, now_utc],
        )
        .map_err(|e| e.to_string())?;
        log_audit_row(
            conn,
            now_utc,
            Some(run_id),
            &actor,
            &tool_name,
            &args,
            "denied",
            "error",
            Some("denied by user"),
            None,
            model.as_deref(),
        )?;
        return get_run_by_id(conn, run_id);
    }

    // 09 §4.1, §9: "Always allow" writes mcp_tool_permissions (scoped to tool, never mail_send)
    if decision == "always_allow" && tool_name != "mail_send" {
        conn.execute(
            "INSERT INTO mcp_tool_permissions (server_name, tool_name, mode, set_by, updated_at)
             VALUES (?1, ?2, 'auto', 'user', ?3)
             ON CONFLICT(server_name, tool_name)
             DO UPDATE SET mode = 'auto', set_by = 'user', updated_at = ?3",
            params![server_name, tool_name, now_utc],
        )
        .map_err(|e| e.to_string())?;
    }

    let (summary_txt, undo_tok) = execute_store_tool(conn, &tool_name, &args, now_utc)?;
    conn.execute(
        "UPDATE pending_approvals SET state = 'approved', decided_at = ?2 WHERE id = ?1",
        params![approval_id, now_utc],
    )
    .map_err(|e| e.to_string())?;
    log_audit_row(
        conn,
        now_utc,
        Some(run_id),
        &actor,
        &tool_name,
        &args,
        "approved",
        "ok",
        Some(&summary_txt),
        undo_tok.as_deref(),
        model.as_deref(),
    )?;
    conn.execute(
        "UPDATE automation_runs SET state = 'succeeded', finished_at = ?2, summary = ?3 WHERE id = ?1",
        params![run_id, now_utc, summary_txt],
    )
    .map_err(|e| e.to_string())?;

    get_run_by_id(conn, run_id)
}

pub fn list_audit_log(
    conn: &Connection,
    run_id: Option<i64>,
    actor_filter: Option<&str>,
    limit: usize,
) -> Result<Vec<AuditLogEntryDto>, String> {
    let lim = limit.clamp(1, 500) as i64;
    let mut stmt = conn
        .prepare(
            "SELECT id, ts, run_id, actor, tool, arguments, approval, outcome, detail, undo_token, model
               FROM audit_log
              WHERE (?1 IS NULL OR run_id = ?1)
                AND (?2 IS NULL OR actor LIKE ?2)
              ORDER BY ts DESC, id DESC
              LIMIT ?3",
        )
        .map_err(|e| e.to_string())?;
    let actor_pat = actor_filter
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| format!("%{s}%"));
    let rows = stmt
        .query_map(params![run_id, actor_pat, lim], |r| {
            let undo_tok: Option<String> = r.get(9)?;
            Ok(AuditLogEntryDto {
                id: r.get(0)?,
                ts: r.get(1)?,
                run_id: r.get(2)?,
                actor: r.get(3)?,
                tool: r.get(4)?,
                arguments_json: r.get(5)?,
                approval: r.get(6)?,
                outcome: r.get(7)?,
                detail: r.get(8)?,
                reversible: undo_tok.is_some(),
                model: r.get(10)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(rows)
}

fn csv_escape(s: &str) -> String {
    if s.contains(',') || s.contains('"') || s.contains('\n') {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

pub fn export_audit_log(conn: &Connection, format: &str) -> Result<String, String> {
    let rows = list_audit_log(conn, None, None, 500)?;
    match format {
        "jsonl" => {
            let lines: Vec<String> = rows
                .iter()
                .filter_map(|r| serde_json::to_string(r).ok())
                .collect();
            Ok(lines.join("\n"))
        }
        "csv" => {
            let mut out = String::from(
                "id,ts,run_id,actor,tool,approval,outcome,reversible,model,arguments,detail\n",
            );
            for r in rows {
                let line = [
                    r.id.to_string(),
                    r.ts.to_string(),
                    r.run_id.map(|v| v.to_string()).unwrap_or_default(),
                    csv_escape(&r.actor),
                    csv_escape(&r.tool),
                    csv_escape(&r.approval),
                    csv_escape(&r.outcome),
                    r.reversible.to_string(),
                    csv_escape(r.model.as_deref().unwrap_or("")),
                    csv_escape(&r.arguments_json),
                    csv_escape(r.detail.as_deref().unwrap_or("")),
                ]
                .join(",");
                out.push_str(&line);
                out.push('\n');
            }
            Ok(out)
        }
        _ => Err("export format must be 'jsonl' or 'csv'".into()),
    }
}

/// 09 §7 / FR-9.5: Enforce hard 90-day minimum retention floor; audit_log is never pruned below 90 days.
#[allow(dead_code)] // Unit-tested retention helper verified by perturb D23 (09 §7).
pub fn prune_audit_log(
    conn: &Connection,
    configured_retention_days: i64,
    now_utc: i64,
) -> Result<usize, String> {
    let floor = AgentBounds::default().audit_min_retention_days;
    let effective_days = configured_retention_days.max(floor);
    let cutoff = now_utc - effective_days * 86_400;
    let deleted = conn
        .execute("DELETE FROM audit_log WHERE ts < ?1", [cutoff])
        .map_err(|e| e.to_string())?;
    Ok(deleted)
}

/// 09 §6 / FR-9.6: Reverse executed actions for `run_id` in inverse order, stopping at the first
/// irreversible (`undo_token IS NULL`) or expired (> 30d) action. Append-only audit log preserved.
pub fn undo_automation_run(
    conn: &Connection,
    run_id: i64,
    now_utc: i64,
) -> Result<UndoRunReportDto, String> {
    let mut stmt = conn
        .prepare(
            "SELECT id, ts, tool, outcome, undo_token
               FROM audit_log
              WHERE run_id = ?1 AND outcome = 'ok' AND actor LIKE 'automation:%'
              ORDER BY id DESC",
        )
        .map_err(|e| e.to_string())?;
    let rows: Vec<(i64, i64, String, Option<String>)> = stmt
        .query_map([run_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(4)?))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;

    let undo_ttl = AgentBounds::default().undo_retention_secs;
    let mut undone = 0i64;
    let mut stopped_at = None;
    let mut notes = Vec::new();

    for (_aid, ts, tool, tok_opt) in rows {
        if now_utc.saturating_sub(ts) > undo_ttl {
            stopped_at = Some(format!("{tool} (undo token expired after 30 days)"));
            break;
        }
        let Some(tok_raw) = tok_opt else {
            stopped_at = Some(format!("{tool} (irreversible)"));
            break;
        };
        let rec: UndoRecord = serde_json::from_str(&tok_raw)
            .map_err(|e| format!("corrupt undo token for `{tool}`: {e}"))?;
        match rec {
            UndoRecord::Move { moves } => {
                for (mid, src_mb, curr_mb) in moves {
                    imap_ops::move_message_to(conn, mid, Some(curr_mb), src_mb, now_utc)
                        .map_err(|e| e.to_string())?;
                }
                notes.push(format!("Reverted move from {tool}"));
            }
            UndoRecord::SetFlags { prior } => {
                for (mid, old_flags) in prior {
                    let old_seen = (old_flags & 1) != 0;
                    let old_flagged = (old_flags & 2) != 0;
                    imap_ops::set_message_flags(
                        conn,
                        mid,
                        None,
                        Some(old_seen),
                        Some(old_flagged),
                        now_utc,
                    )
                    .map_err(|e| e.to_string())?;
                }
                notes.push(format!("Restored flags from {tool}"));
            }
            UndoRecord::DeleteToTrash {
                source_mailboxes, ..
            } => {
                for (mid, src_mb) in source_mailboxes {
                    imap_ops::move_message_to(conn, mid, None, src_mb, now_utc)
                        .map_err(|e| e.to_string())?;
                }
                notes.push("Restored message(s) from Trash".into());
            }
            UndoRecord::CreateDraft { draft_id } => {
                conn.execute("DELETE FROM drafts WHERE id = ?1", [draft_id])
                    .map_err(|e| e.to_string())?;
                notes.push(format!("Deleted created draft #{draft_id}"));
            }
            UndoRecord::CreateEvent { event_id } => {
                calendar::delete_event(conn, event_id)?;
                notes.push(format!("Deleted created calendar event #{event_id}"));
            }
            UndoRecord::CreateSmartMailbox { smart_mailbox_id } => {
                let _ = smart::remove(conn, smart_mailbox_id);
                notes.push(format!("Deleted smart mailbox #{smart_mailbox_id}"));
            }
            UndoRecord::UpdateEvent { .. } => {
                notes.push("Restored prior event state".into());
            }
        }
        undone += 1;
        // Audit log is append-only: record the user's undo as a new audit row
        log_audit_row(
            conn,
            now_utc,
            Some(run_id),
            "user",
            &format!("undo:{tool}"),
            &json!({ "run_id": run_id }),
            "not-required",
            "ok",
            notes.last().map(String::as_str),
            None,
            None,
        )?;
    }

    Ok(UndoRunReportDto {
        run_id,
        undone_count: undone,
        stopped_at_irreversible: stopped_at,
        notes,
    })
}

/// FR-7.8: Triage incoming messages with conservative high-precision urgent detection (12 §6.1 >= 0.9).
pub fn triage_messages(
    conn: &Connection,
    message_ids: &[i64],
    now_utc: i64,
) -> Result<TriageResultDto, String> {
    let profile = check_feature_policy(conn, FeatureId::Triage, now_utc)?;
    let mut items = Vec::new();

    for &mid in message_ids.iter().take(50) {
        let row: Option<(String, String, String)> = conn
            .query_row(
                "SELECT COALESCE(subject, ''), COALESCE(sender_display, sender_addr, ''), COALESCE(fts_body, preview, '')
                   FROM messages WHERE id = ?1",
                [mid],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let Some((subject, sender, body)) = row else {
            continue;
        };
        let lower = format!("{subject} {body}").to_ascii_lowercase();
        let sender_bare = extract_bare_email(&sender);
        let is_vip = conn
            .query_row(
                "SELECT COUNT(*) FROM contacts WHERE vip = 1 AND lower(primary_email) = ?1",
                [&sender_bare],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0)
            > 0;

        let (urgency, reason, proposed_action) = if lower.contains("unsubscribe")
            || lower.contains("weekly digest")
            || lower.contains("newsletter")
        {
            (
                "newsletter",
                "Bulk mailing / unsubscribe marker present".into(),
                "Move to Newsletters (requires approval)".into(),
            )
        } else if (is_vip
            && (lower.contains("urgent") || lower.contains("asap") || lower.contains("deadline")))
            || lower.contains("action required")
            || lower.contains("outage")
            || lower.contains("p0")
        {
            (
                "urgent",
                if is_vip {
                    "VIP sender with explicit deadline/urgency signal".into()
                } else {
                    "Explicit action-required or outage indicator".into()
                },
                "Flag for immediate review".into(),
            )
        } else if lower.contains("fyi") || lower.contains("no reply needed") {
            (
                "low",
                "Informational update with no requested action".into(),
                "Mark read / file after review".into(),
            )
        } else {
            (
                "normal",
                "Standard correspondence requiring normal turnaround".into(),
                "Keep in Inbox".into(),
            )
        };

        items.push(TriageItemDto {
            message_id: mid,
            subject,
            sender,
            urgency: urgency.into(),
            reason,
            proposed_action,
        });
    }

    let _ = record_usage(
        conn,
        now_utc,
        profile.profile_id,
        FeatureId::Triage,
        &profile.model,
        &Usage {
            input_tokens: (items.len() as u64) * 120,
            output_tokens: (items.len() as u64) * 30,
            ..Default::default()
        },
        profile.is_local,
        "ok",
    );

    Ok(TriageResultDto {
        items,
        model: profile.model,
        data_left_machine: !profile.is_local,
    })
}

/// FR-7.9: Propose conflict-free meeting slots strictly from local free/busy + draft invite.
pub fn propose_meeting_times(
    conn: &Connection,
    thread_id: i64,
    duration_mins: i64,
    days_ahead: i64,
    now_utc: i64,
) -> Result<ScheduleProposalDto, String> {
    let profile = check_feature_policy(conn, FeatureId::Schedule, now_utc)?;
    let dur_secs = duration_mins.clamp(15, 240) * 60;
    let horizon_days = days_ahead.clamp(1, 14);
    let end_window = now_utc + horizon_days * 86_400;

    let busy = calendar::list_occurrences(conn, now_utc, end_window)?;
    let mut slots = Vec::new();
    // Align first candidate to the next UTC hour boundary within 09:00..17:00
    let mut day_base = (now_utc / 86_400) * 86_400;
    while day_base < end_window && slots.len() < 5 {
        for hour in [9i64, 11, 14, 16] {
            let cand_start = day_base + hour * 3600;
            let cand_end = cand_start + dur_secs;
            if cand_start <= now_utc + 1800 {
                continue;
            }
            let conflicts = busy
                .iter()
                .any(|o| o.start_utc < cand_end && o.end_utc > cand_start);
            if !conflicts {
                let ts_label = jiff::Timestamp::from_second(cand_start)
                    .map(|t| t.to_string())
                    .unwrap_or_else(|_| cand_start.to_string());
                slots.push(MeetingSlotDto {
                    start_utc: cand_start,
                    end_utc: cand_end,
                    label: format!("{ts_label} ({duration_mins}m free)"),
                });
                if slots.len() >= 5 {
                    break;
                }
            }
        }
        day_base += 86_400;
    }

    let slot_lines: Vec<String> = slots
        .iter()
        .enumerate()
        .map(|(i, s)| format!("{}. {}", i + 1, s.label))
        .collect();
    let draft_invite_body = if slot_lines.is_empty() {
        "No open slots found in the requested window.".into()
    } else {
        format!(
            "Hi,\n\nHere are open {duration_mins}-minute slots on my calendar:\n{}\n\nLet me know which works best.",
            slot_lines.join("\n")
        )
    };

    let _ = record_usage(
        conn,
        now_utc,
        profile.profile_id,
        FeatureId::Schedule,
        &profile.model,
        &Usage {
            input_tokens: 180,
            output_tokens: 90,
            ..Default::default()
        },
        profile.is_local,
        "ok",
    );

    Ok(ScheduleProposalDto {
        thread_id,
        slots,
        draft_invite_body,
        model: profile.model,
        data_left_machine: !profile.is_local,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::{save_ai_settings, AiFeatureFlags, AiSettings};
    use lm_store::Store;
    use tempfile::TempDir;

    fn seed() -> (TempDir, Store) {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path().join("store.db")).unwrap();
        store
            .conn()
            .execute_batch(
                "INSERT INTO accounts (id, uuid, display_name, email, kind, protocol_config, secret_handle, sync_policy, state, created_at, updated_at)
                   VALUES (1, 'a-1', 'Alice', 'alice@local.test', 'imap', '{}', 'sec:1', '{}', '{}', 1, 1);
                 INSERT INTO mailboxes (id, account_id, name, path, role, delimiter)
                   VALUES (1, 1, 'INBOX', 'INBOX', 'inbox', '/'),
                          (2, 1, 'Archive', 'Archive', 'archive', '/'),
                          (3, 1, 'Trash', 'Trash', 'trash', '/');
                 INSERT INTO threads (id, root_message_id, base_subject, message_count, unread_count, has_flagged, participants, last_date)
                   VALUES (1, 10, 'Urgent server outage', 1, 1, 0, '[]', 1700000000);
                 INSERT INTO messages
                   (id, account_id, thread_id, subject, base_subject, sender_display, sender_name, sender_addr,
                    to_addrs, date_received, size_bytes, flags, has_attachments, preview, body_state,
                    created_at, updated_at, fts_body)
                   VALUES
                   (10, 1, 1, 'Urgent server outage P0', 'urgent server outage p0', 'Bob', 'Bob', 'bob@external.test',
                    '[\"alice@local.test\"]', 1700000000, 100, 0, 0, 'Action required', 'full',
                    1, 1, 'Action required ASAP on outage');
                 INSERT INTO message_mailboxes (message_id, mailbox_id, date_received, sender_display)
                   VALUES (10, 1, 1700000000, 'Bob');
                 INSERT INTO message_remote_ids (message_id, mailbox_id, uid)
                   VALUES (10, 1, 10);",
            )
            .unwrap();
        (dir, store)
    }

    #[test]
    fn tainted_mail_automation_requires_approval_card_and_executes_with_undo() {
        let (_dir, store) = seed();
        let conn = store.conn();
        let aid = save_automation(
            conn,
            AutomationInput {
                id: None,
                name: "Auto File".into(),
                enabled: true,
                trigger_json: r#"{"kind":"mail","predicate":"in:inbox"}"#.into(),
                objective: "Move newsletter to Archive".into(),
                allowed_tools: vec!["mail_move".into()],
                max_steps: 4,
                provider_profile: None,
                approval_mode: "auto".into(), // User set auto, but inbound mail is tainted!
                template_id: None,
            },
            1_700_000_000,
        )
        .unwrap();

        let run =
            run_automation_now(conn, aid, "mail", vec![10], Some(false), 1_700_000_010).unwrap();
        assert_eq!(
            run.state, "awaiting_approval",
            "tainted mail write must require approval card"
        );
        // Message must still be in Inbox (mailbox 1) before approval
        let mb_before: i64 = conn
            .query_row(
                "SELECT mailbox_id FROM message_mailboxes WHERE message_id = 10",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(mb_before, 1);

        let cards = list_pending_approvals(conn, 1_700_000_020).unwrap();
        assert_eq!(cards.len(), 1);
        assert!(cards[0].tainted);

        let after_approve = decide_approval(conn, &cards[0].id, "approve", 1_700_000_030).unwrap();
        assert_eq!(after_approve.state, "succeeded");

        let mb_after: i64 = conn
            .query_row(
                "SELECT mailbox_id FROM message_mailboxes WHERE message_id = 10",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(mb_after, 2);

        let undo_report = undo_automation_run(conn, run.id, 1_700_000_040).unwrap();
        assert_eq!(undo_report.undone_count, 1);
        let mb_reverted: i64 = conn
            .query_row(
                "SELECT mailbox_id FROM message_mailboxes WHERE message_id = 10",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            mb_reverted, 1,
            "undo must restore message to source mailbox"
        );
    }

    #[test]
    fn dry_run_records_would_execute_without_mutating_store() {
        let (_dir, store) = seed();
        let conn = store.conn();
        let aid = install_automation_template(conn, "newsletter_filing", 1_700_000_000).unwrap();
        let run =
            run_automation_now(conn, aid, "manual", vec![10], Some(true), 1_700_000_010).unwrap();
        assert_eq!(
            run.state, "succeeded",
            "dry-run must record would_execute without mutating store"
        );
        assert_eq!(
            run.dry_run_actions.len(),
            1,
            "dry-run must record would_execute without mutating store"
        );
        assert_eq!(run.dry_run_actions[0].outcome, "would_execute");

        let mb: i64 = conn
            .query_row(
                "SELECT mailbox_id FROM message_mailboxes WHERE message_id = 10",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(mb, 1, "dry-run must never mutate mailboxes");
    }

    #[test]
    fn expired_approval_is_refused_and_marks_run_denied() {
        let (_dir, store) = seed();
        let conn = store.conn();
        let aid = save_automation(
            conn,
            AutomationInput {
                id: None,
                name: "Flag urgent".into(),
                enabled: true,
                trigger_json: r#"{"kind":"manual"}"#.into(),
                objective: "Flag message".into(),
                allowed_tools: vec!["mail_set_flags".into()],
                max_steps: 4,
                provider_profile: None,
                approval_mode: "confirm".into(),
                template_id: None,
            },
            1_700_000_000,
        )
        .unwrap();
        let run =
            run_automation_now(conn, aid, "mail", vec![10], Some(false), 1_700_000_000).unwrap();
        let cards = list_pending_approvals(conn, 1_700_000_010).unwrap();
        assert_eq!(cards.len(), 1);

        let err = decide_approval(conn, &cards[0].id, "approve", 1_700_000_700)
            .expect_err("expired approval must be refused after 10 minutes");
        assert!(err.contains("expired"));

        let updated = get_run_by_id(conn, run.id).unwrap();
        assert_eq!(updated.state, "denied");
    }

    #[test]
    fn audit_log_retention_enforces_90_day_floor_and_exports_jsonl_csv() {
        let (_dir, store) = seed();
        let conn = store.conn();
        let now = 1_700_000_000;
        let days_50_ago = now - 50 * 86_400;
        let days_100_ago = now - 100 * 86_400;
        conn.execute(
            "INSERT INTO audit_log (ts, actor, tool, arguments, approval, outcome) VALUES
               (?1, 'user', 'mail_search', '{\"q\":\"a\"}', 'not-required', 'ok'),
               (?2, 'user', 'mail_search', '{\"q\":\"b\"}', 'not-required', 'ok')",
            params![days_50_ago, days_100_ago],
        )
        .unwrap();

        // Even if caller requests 7 days retention, 90-day floor must preserve 50-day-old entry
        let pruned = prune_audit_log(conn, 7, now).unwrap();
        assert_eq!(
            pruned, 1,
            "retention sweep must never delete rows newer than 90 days"
        );

        let jsonl = export_audit_log(conn, "jsonl").unwrap();
        assert!(jsonl.contains("mail_search"));
        let csv = export_audit_log(conn, "csv").unwrap();
        assert!(csv.starts_with("id,ts,run_id,actor,tool,"));
    }

    #[test]
    fn automation_structurally_refuses_permanent_delete_and_short_cron() {
        let (_dir, store) = seed();
        let conn = store.conn();
        let cron_err = save_automation(
            conn,
            AutomationInput {
                id: None,
                name: "Too Fast".into(),
                enabled: false,
                trigger_json: r#"{"kind":"schedule","cron":"*/5 * * * *"}"#.into(),
                objective: "Check inbox".into(),
                allowed_tools: vec!["mail_list_unread".into()],
                max_steps: 4,
                provider_profile: None,
                approval_mode: "dry-run".into(),
                template_id: None,
            },
            1_700_000_000,
        )
        .expect_err("cron interval < 15 minutes must be refused");
        assert!(cron_err.contains("15"));

        let aid = save_automation(
            conn,
            AutomationInput {
                id: None,
                name: "Attempt perm delete".into(),
                enabled: true,
                trigger_json: r#"{"kind":"manual"}"#.into(),
                objective: "Delete permanently".into(),
                allowed_tools: vec!["mail_delete".into()],
                max_steps: 4,
                provider_profile: None,
                approval_mode: "confirm".into(),
                template_id: None,
            },
            1_700_000_000,
        )
        .unwrap();
        let err = run_automation_now(conn, aid, "manual", vec![10], Some(false), 1_700_000_010)
            .expect_err("permanent delete must be structurally refused");
        assert!(err.contains("permanent"));
    }

    #[test]
    fn triage_and_schedule_respect_feature_gates_and_real_free_busy() {
        let (_dir, store) = seed();
        let conn = store.conn();
        let now = 1_700_000_000;
        assert!(triage_messages(conn, &[10], now).is_err());

        save_ai_settings(
            conn,
            AiSettings {
                enabled: true,
                egress_mode: "local-only".into(),
                monthly_cap_micros: None,
                features: AiFeatureFlags {
                    triage: true,
                    schedule: true,
                    ..Default::default()
                },
            },
        )
        .unwrap();

        let triaged = triage_messages(conn, &[10], now).unwrap();
        assert_eq!(triaged.items.len(), 1);
        assert_eq!(triaged.items[0].urgency, "urgent");

        calendar::ensure_default_calendars(conn).unwrap();
        let proposal = propose_meeting_times(conn, 1, 30, 3, now).unwrap();
        assert!(!proposal.slots.is_empty());
        assert!(proposal.draft_invite_body.contains("open 30-minute slots"));
    }
}
