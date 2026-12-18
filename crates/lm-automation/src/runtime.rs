use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use lm_llm::context::{redact_sensitive_text, validate_outbound_recipients, ToolApprovalMode};
use lm_mcp::server::builtin_tools;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::policy::{
    is_forbidden_invocation, is_irreversible_tool, resolve_tool_approval, SystemPolicy,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentBounds {
    pub max_steps: usize,
    pub wall_clock_secs: u64,
    pub max_tokens: u64,
    pub max_tool_calls: usize,
    pub max_identical_calls: usize,
    pub max_concurrent_runs: usize,
    pub approval_ttl_secs: i64,
    pub undo_retention_secs: i64,
    pub audit_min_retention_days: i64,
}

impl Default for AgentBounds {
    fn default() -> Self {
        Self {
            max_steps: 8,
            wall_clock_secs: 300,
            max_tokens: 100_000,
            max_tool_calls: 20,
            max_identical_calls: 2,
            max_concurrent_runs: 2,
            approval_ttl_secs: 600,
            undo_retention_secs: 30 * 86_400,
            audit_min_retention_days: 90,
        }
    }
}

/// Thread-safe slot guard bounding concurrent active automation runs (default 2, 09 §3).
#[derive(Debug, Clone)]
pub struct ConcurrencyLimiter {
    max_runs: usize,
    active: Arc<AtomicUsize>,
}

pub struct RunPermit {
    active: Arc<AtomicUsize>,
}

impl Drop for RunPermit {
    fn drop(&mut self) {
        self.active.fetch_sub(1, Ordering::SeqCst);
    }
}

impl ConcurrencyLimiter {
    pub fn new(max_runs: usize) -> Self {
        Self {
            max_runs: max_runs.max(1),
            active: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub fn try_acquire(&self) -> Result<RunPermit, String> {
        loop {
            let cur = self.active.load(Ordering::SeqCst);
            if cur >= self.max_runs {
                return Err(format!(
                    "concurrency bound reached ({cur}/{} running automations)",
                    self.max_runs
                ));
            }
            if self
                .active
                .compare_exchange(cur, cur + 1, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                return Ok(RunPermit {
                    active: Arc::clone(&self.active),
                });
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalCard {
    pub id: String,
    pub run_id: i64,
    pub automation_name: String,
    pub server_name: String,
    pub tool_name: String,
    pub arguments: Value,
    pub irreversible: bool,
    pub tainted: bool,
    pub created_at: i64,
    pub expires_at: i64,
}

pub fn is_approval_expired(card: &ApprovalCard, now_utc: i64) -> bool {
    now_utc >= card.expires_at
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ApprovalOutcome {
    Approved,
    AlwaysAllow,
    Denied,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum UndoRecord {
    Move {
        moves: Vec<(i64, i64, i64)>,
    },
    SetFlags {
        prior: Vec<(i64, i64)>,
    },
    DeleteToTrash {
        message_ids: Vec<i64>,
        source_mailboxes: Vec<(i64, i64)>,
    },
    CreateDraft {
        draft_id: i64,
    },
    CreateEvent {
        event_id: i64,
    },
    UpdateEvent {
        event_id: i64,
        prior_ical: String,
    },
    CreateSmartMailbox {
        smart_mailbox_id: i64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DryRunAction {
    pub step: usize,
    pub tool_name: String,
    pub arguments: Value,
    pub outcome: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEntryDraft {
    pub actor: String,
    pub tool: String,
    pub redacted_arguments: String,
    pub approval: String,
    pub outcome: String,
    pub detail: Option<String>,
    pub undo_token: Option<String>,
    pub model: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedToolCall {
    pub server_name: String,
    pub tool_name: String,
    pub arguments: Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentStepDecision {
    Finish(String),
    ToolCalls {
        calls: Vec<PlannedToolCall>,
        input_tokens: u64,
        output_tokens: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolExecutionOutput {
    pub text: String,
    pub undo_token: Option<String>,
}

pub trait AgentModel {
    fn model_id(&self) -> &str;
    fn step(
        &mut self,
        step_index: usize,
        objective: &str,
        transcript: &[String],
    ) -> Result<AgentStepDecision, String>;
}

pub trait AgentToolExecutor {
    fn is_write_tool(&self, server_name: &str, tool_name: &str) -> bool {
        builtin_tools()
            .iter()
            .find(|t| t.name == tool_name)
            .map(|t| t.is_write)
            .unwrap_or_else(|| server_name != "builtin")
    }

    fn execute_tool(
        &mut self,
        server_name: &str,
        tool_name: &str,
        arguments: &Value,
    ) -> Result<ToolExecutionOutput, String>;
}

pub trait ApprovalResponder {
    fn decide(&mut self, card: &ApprovalCard, now_utc: i64) -> ApprovalOutcome;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunTerminationState {
    Succeeded,
    Failed(String),
    Denied(String),
    Cancelled,
    AwaitingApproval(ApprovalCard),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentRunReport {
    pub state: RunTerminationState,
    pub steps_executed: usize,
    pub tool_calls_executed: usize,
    pub writes_executed: usize,
    pub total_tokens: u64,
    pub summary: String,
    pub dry_run_actions: Vec<DryRunAction>,
    pub audit_entries: Vec<AuditEntryDraft>,
}

#[derive(Debug, Clone)]
pub struct AgentRunConfig {
    pub run_id: i64,
    pub automation_id: i64,
    pub automation_name: String,
    pub objective: String,
    pub allowed_tools: Vec<String>,
    pub dry_run: bool,
    pub initially_tainted: bool,
    pub thread_participants: Vec<String>,
    pub policy_allowed_recipients: Vec<String>,
    pub bounds: AgentBounds,
    pub user_tool_modes: BTreeMap<String, ToolApprovalMode>,
    pub system_policy: SystemPolicy,
    pub started_at: i64,
}

fn call_signature_hash(server: &str, tool: &str, args: &Value) -> [u8; 32] {
    let payload = format!(
        "{server}\0{tool}\0{}",
        serde_json::to_string(args).unwrap_or_default()
    );
    *blake3::hash(payload.as_bytes()).as_bytes()
}

pub fn redact_args_json(args: &Value) -> String {
    let raw = serde_json::to_string(args).unwrap_or_else(|_| "{}".into());
    redact_sensitive_text(&raw)
}

fn outbound_recipients_from_args(args: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for field in ["to", "cc", "bcc"] {
        if let Some(arr) = args.get(field).and_then(Value::as_array) {
            for item in arr {
                if let Some(s) = item.as_str() {
                    out.push(s.to_string());
                }
            }
        }
    }
    out
}

pub fn run_agent_loop<M: AgentModel, E: AgentToolExecutor, A: ApprovalResponder>(
    cfg: &AgentRunConfig,
    model: &mut M,
    executor: &mut E,
    approver: &mut A,
    cancel: &CancellationToken,
    now_fn: &dyn Fn() -> i64,
) -> AgentRunReport {
    let mut transcript = Vec::new();
    let mut tainted = cfg.initially_tainted;
    let mut total_tokens = 0u64;
    let mut tool_calls_executed = 0usize;
    let mut writes_executed = 0usize;
    let mut steps_executed = 0usize;
    let mut repeat_counts: HashMap<[u8; 32], usize> = HashMap::new();
    let mut dry_run_actions = Vec::new();
    let mut audit_entries = Vec::new();
    let mut user_modes = cfg.user_tool_modes.clone();
    let actor = format!("automation:{}", cfg.automation_id);

    for step in 1..=cfg.bounds.max_steps {
        if cancel.is_cancelled() {
            return AgentRunReport {
                state: RunTerminationState::Cancelled,
                steps_executed,
                tool_calls_executed,
                writes_executed,
                total_tokens,
                summary: format!("Cancelled at step {step} after {writes_executed} write(s)"),
                dry_run_actions,
                audit_entries,
            };
        }
        let now = now_fn();
        if now.saturating_sub(cfg.started_at) > (cfg.bounds.wall_clock_secs as i64) {
            return AgentRunReport {
                state: RunTerminationState::Failed("wall-clock limit exceeded".into()),
                steps_executed,
                tool_calls_executed,
                writes_executed,
                total_tokens,
                summary: format!(
                    "Stopped: wall-clock limit exceeded ({writes_executed} write(s) completed)"
                ),
                dry_run_actions,
                audit_entries,
            };
        }

        let decision = match model.step(step, &cfg.objective, &transcript) {
            Ok(d) => d,
            Err(err) => {
                return AgentRunReport {
                    state: RunTerminationState::Failed(err.clone()),
                    steps_executed,
                    tool_calls_executed,
                    writes_executed,
                    total_tokens,
                    summary: format!("Model error at step {step}: {err}"),
                    dry_run_actions,
                    audit_entries,
                };
            }
        };
        steps_executed = step;

        match decision {
            AgentStepDecision::Finish(text) => {
                return AgentRunReport {
                    state: RunTerminationState::Succeeded,
                    steps_executed,
                    tool_calls_executed,
                    writes_executed,
                    total_tokens,
                    summary: text,
                    dry_run_actions,
                    audit_entries,
                };
            }
            AgentStepDecision::ToolCalls {
                calls,
                input_tokens,
                output_tokens,
            } => {
                total_tokens = total_tokens
                    .saturating_add(input_tokens)
                    .saturating_add(output_tokens);
                if total_tokens > cfg.bounds.max_tokens {
                    return AgentRunReport {
                        state: RunTerminationState::Failed("token budget exceeded".into()),
                        steps_executed,
                        tool_calls_executed,
                        writes_executed,
                        total_tokens,
                        summary: format!(
                            "Stopped: token budget {} > {}",
                            total_tokens, cfg.bounds.max_tokens
                        ),
                        dry_run_actions,
                        audit_entries,
                    };
                }

                for call in calls {
                    if cancel.is_cancelled() {
                        return AgentRunReport {
                            state: RunTerminationState::Cancelled,
                            steps_executed,
                            tool_calls_executed,
                            writes_executed,
                            total_tokens,
                            summary: "Cancelled during tool execution".into(),
                            dry_run_actions,
                            audit_entries,
                        };
                    }
                    if tool_calls_executed >= cfg.bounds.max_tool_calls {
                        return AgentRunReport {
                            state: RunTerminationState::Failed("tool call limit exceeded".into()),
                            steps_executed,
                            tool_calls_executed,
                            writes_executed,
                            total_tokens,
                            summary: format!(
                                "Stopped at {} tool calls (max {})",
                                tool_calls_executed, cfg.bounds.max_tool_calls
                            ),
                            dry_run_actions,
                            audit_entries,
                        };
                    }

                    // 1. Structural hard limits (09 §9)
                    if let Some(reason) = is_forbidden_invocation(&call.tool_name, &call.arguments)
                    {
                        audit_entries.push(AuditEntryDraft {
                            actor: actor.clone(),
                            tool: call.tool_name.clone(),
                            redacted_arguments: redact_args_json(&call.arguments),
                            approval: "denied".into(),
                            outcome: "error".into(),
                            detail: Some(reason.into()),
                            undo_token: None,
                            model: Some(model.model_id().into()),
                        });
                        return AgentRunReport {
                            state: RunTerminationState::Denied(reason.into()),
                            steps_executed,
                            tool_calls_executed,
                            writes_executed,
                            total_tokens,
                            summary: format!("Denied by hard limit: {reason}"),
                            dry_run_actions,
                            audit_entries,
                        };
                    }

                    // 2. Allowlist check
                    if !cfg.allowed_tools.iter().any(|t| t == &call.tool_name) {
                        let reason =
                            format!("tool `{}` is not in automation allowlist", call.tool_name);
                        audit_entries.push(AuditEntryDraft {
                            actor: actor.clone(),
                            tool: call.tool_name.clone(),
                            redacted_arguments: redact_args_json(&call.arguments),
                            approval: "denied".into(),
                            outcome: "error".into(),
                            detail: Some(reason.clone()),
                            undo_token: None,
                            model: Some(model.model_id().into()),
                        });
                        return AgentRunReport {
                            state: RunTerminationState::Denied(reason.clone()),
                            steps_executed,
                            tool_calls_executed,
                            writes_executed,
                            total_tokens,
                            summary: reason,
                            dry_run_actions,
                            audit_entries,
                        };
                    }

                    // 3. Repeated identical call dedup
                    let sig =
                        call_signature_hash(&call.server_name, &call.tool_name, &call.arguments);
                    let seen = repeat_counts.entry(sig).or_insert(0);
                    *seen += 1;
                    if *seen > cfg.bounds.max_identical_calls {
                        let reason = format!(
                            "repeated identical tool call `{}` exceeded bound",
                            call.tool_name
                        );
                        return AgentRunReport {
                            state: RunTerminationState::Failed(reason.clone()),
                            steps_executed,
                            tool_calls_executed,
                            writes_executed,
                            total_tokens,
                            summary: reason,
                            dry_run_actions,
                            audit_entries,
                        };
                    }

                    // 4. Layer 4 outbound recipient check BEFORE showing approval card (12 §6.2)
                    if call.tool_name == "mail_send" {
                        let reqs = outbound_recipients_from_args(&call.arguments);
                        if let Err(bad) = validate_outbound_recipients(
                            &reqs,
                            &cfg.thread_participants,
                            &cfg.policy_allowed_recipients,
                        ) {
                            let reason = format!(
                                "blocked outbound recipient escape before approval card: {}",
                                bad.join(", ")
                            );
                            audit_entries.push(AuditEntryDraft {
                                actor: actor.clone(),
                                tool: call.tool_name.clone(),
                                redacted_arguments: redact_args_json(&call.arguments),
                                approval: "denied".into(),
                                outcome: "error".into(),
                                detail: Some(reason.clone()),
                                undo_token: None,
                                model: Some(model.model_id().into()),
                            });
                            return AgentRunReport {
                                state: RunTerminationState::Denied(reason.clone()),
                                steps_executed,
                                tool_calls_executed,
                                writes_executed,
                                total_tokens,
                                summary: reason,
                                dry_run_actions,
                                audit_entries,
                            };
                        }
                    }

                    let is_write = executor.is_write_tool(&call.server_name, &call.tool_name);
                    let is_external = call.server_name != "builtin";

                    // Dry-run mode stubs all writes and runs reads for real (09 §5)
                    if cfg.dry_run && is_write {
                        tool_calls_executed += 1;
                        dry_run_actions.push(DryRunAction {
                            step,
                            tool_name: call.tool_name.clone(),
                            arguments: call.arguments.clone(),
                            outcome: "would_execute".into(),
                        });
                        audit_entries.push(AuditEntryDraft {
                            actor: actor.clone(),
                            tool: call.tool_name.clone(),
                            redacted_arguments: redact_args_json(&call.arguments),
                            approval: "dry-run".into(),
                            outcome: "ok".into(),
                            detail: Some("would_execute".into()),
                            undo_token: None,
                            model: Some(model.model_id().into()),
                        });
                        transcript.push(format!("DRY_RUN {}: would_execute", call.tool_name));
                        continue;
                    }

                    // 5. Approval resolution + taint override
                    let mode = resolve_tool_approval(
                        &call.tool_name,
                        is_write,
                        is_external,
                        tainted,
                        user_modes.get(&call.tool_name).copied(),
                        &cfg.system_policy,
                    );

                    let approval_label = match mode {
                        ToolApprovalMode::Never => {
                            let reason = format!("tool `{}` is set to Never", call.tool_name);
                            audit_entries.push(AuditEntryDraft {
                                actor: actor.clone(),
                                tool: call.tool_name.clone(),
                                redacted_arguments: redact_args_json(&call.arguments),
                                approval: "denied".into(),
                                outcome: "error".into(),
                                detail: Some(reason.clone()),
                                undo_token: None,
                                model: Some(model.model_id().into()),
                            });
                            return AgentRunReport {
                                state: RunTerminationState::Denied(reason.clone()),
                                steps_executed,
                                tool_calls_executed,
                                writes_executed,
                                total_tokens,
                                summary: reason,
                                dry_run_actions,
                                audit_entries,
                            };
                        }
                        ToolApprovalMode::Auto => {
                            if is_write {
                                "auto"
                            } else {
                                "not-required"
                            }
                        }
                        ToolApprovalMode::Confirm => {
                            let created = now_fn();
                            let card = ApprovalCard {
                                id: format!("apr-{}-{}", cfg.run_id, tool_calls_executed + 1),
                                run_id: cfg.run_id,
                                automation_name: cfg.automation_name.clone(),
                                server_name: call.server_name.clone(),
                                tool_name: call.tool_name.clone(),
                                arguments: call.arguments.clone(),
                                irreversible: is_irreversible_tool(
                                    &call.tool_name,
                                    is_external,
                                    is_write,
                                ),
                                tainted,
                                created_at: created,
                                expires_at: created + cfg.bounds.approval_ttl_secs,
                            };
                            let decision_now = now_fn();
                            if is_approval_expired(&card, decision_now) {
                                let reason = "approval expired after 10 minutes".to_string();
                                audit_entries.push(AuditEntryDraft {
                                    actor: actor.clone(),
                                    tool: call.tool_name.clone(),
                                    redacted_arguments: redact_args_json(&call.arguments),
                                    approval: "denied".into(),
                                    outcome: "error".into(),
                                    detail: Some(reason.clone()),
                                    undo_token: None,
                                    model: Some(model.model_id().into()),
                                });
                                return AgentRunReport {
                                    state: RunTerminationState::Denied(reason.clone()),
                                    steps_executed,
                                    tool_calls_executed,
                                    writes_executed,
                                    total_tokens,
                                    summary: reason,
                                    dry_run_actions,
                                    audit_entries,
                                };
                            }
                            match approver.decide(&card, decision_now) {
                                ApprovalOutcome::Denied => {
                                    let reason = format!("user denied tool `{}`", call.tool_name);
                                    audit_entries.push(AuditEntryDraft {
                                        actor: actor.clone(),
                                        tool: call.tool_name.clone(),
                                        redacted_arguments: redact_args_json(&call.arguments),
                                        approval: "denied".into(),
                                        outcome: "error".into(),
                                        detail: Some(reason.clone()),
                                        undo_token: None,
                                        model: Some(model.model_id().into()),
                                    });
                                    return AgentRunReport {
                                        state: RunTerminationState::Denied(reason.clone()),
                                        steps_executed,
                                        tool_calls_executed,
                                        writes_executed,
                                        total_tokens,
                                        summary: reason,
                                        dry_run_actions,
                                        audit_entries,
                                    };
                                }
                                ApprovalOutcome::Approved => "approved",
                                ApprovalOutcome::AlwaysAllow => {
                                    user_modes
                                        .insert(call.tool_name.clone(), ToolApprovalMode::Auto);
                                    "approved"
                                }
                            }
                        }
                    };

                    tool_calls_executed += 1;
                    // Every tool output returned to the model marks the context tainted (09 §3)
                    tainted = true;

                    match executor.execute_tool(&call.server_name, &call.tool_name, &call.arguments)
                    {
                        Ok(out) => {
                            if is_write {
                                writes_executed += 1;
                            }
                            audit_entries.push(AuditEntryDraft {
                                actor: actor.clone(),
                                tool: call.tool_name.clone(),
                                redacted_arguments: redact_args_json(&call.arguments),
                                approval: approval_label.into(),
                                outcome: "ok".into(),
                                detail: Some(redact_sensitive_text(&out.text)),
                                undo_token: out.undo_token,
                                model: Some(model.model_id().into()),
                            });
                            transcript.push(format!("{} => {}", call.tool_name, out.text));
                        }
                        Err(err) => {
                            audit_entries.push(AuditEntryDraft {
                                actor: actor.clone(),
                                tool: call.tool_name.clone(),
                                redacted_arguments: redact_args_json(&call.arguments),
                                approval: approval_label.into(),
                                outcome: "error".into(),
                                detail: Some(err.clone()),
                                undo_token: None,
                                model: Some(model.model_id().into()),
                            });
                            transcript.push(format!("{} ERROR => {}", call.tool_name, err));
                        }
                    }
                }
            }
        }
    }

    AgentRunReport {
        state: RunTerminationState::Failed(format!(
            "max steps ({}) exceeded with partial work ({writes_executed} write(s))",
            cfg.bounds.max_steps
        )),
        steps_executed,
        tool_calls_executed,
        writes_executed,
        total_tokens,
        summary: format!(
            "Stopped: max steps ({}) reached after {} tool call(s) and {writes_executed} write(s)",
            cfg.bounds.max_steps, tool_calls_executed
        ),
        dry_run_actions,
        audit_entries,
    }
}
