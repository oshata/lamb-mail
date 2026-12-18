use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Effort {
    Low,
    Medium,
    High,
    XHigh,
    Max,
}

impl Effort {
    pub fn as_str(self) -> &'static str {
        match self {
            Effort::Low => "low",
            Effort::Medium => "medium",
            Effort::High => "high",
            Effort::XHigh => "xhigh",
            Effort::Max => "max",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThinkingMode {
    Adaptive,
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeatureId {
    Summarise,
    DraftReply,
    Extract,
    Triage,
    Schedule,
    NlEventParse,
    SemanticFind,
}

impl FeatureId {
    pub fn as_str(self) -> &'static str {
        match self {
            FeatureId::Summarise => "summarise",
            FeatureId::DraftReply => "draft_reply",
            FeatureId::Extract => "extract",
            FeatureId::Triage => "triage",
            FeatureId::Schedule => "schedule",
            FeatureId::NlEventParse => "nl_event_parse",
            FeatureId::SemanticFind => "semantic_find",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CostModel {
    pub input_per_mtok_micros: i64,
    pub output_per_mtok_micros: i64,
    pub cache_read_per_mtok_micros: i64,
    pub cache_write_per_mtok_micros: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderCapabilities {
    pub streaming: bool,
    pub tools: bool,
    pub structured_output: bool,
    pub vision: bool,
    pub prompt_caching: bool,
    pub context_window: u32,
    pub max_output: u32,
    pub is_local: bool,
    pub cost: Option<CostModel>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemBlock {
    pub text: String,
    pub cache_control: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Assistant,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::User => "user",
            Role::Assistant => "assistant",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Turn {
    pub role: Role,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    pub is_write: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum StopReason {
    EndTurn,
    MaxTokens,
    ToolUse,
    PauseTurn,
    Refusal { category: Option<String> },
    ProviderError { message: String },
    UnexpectedEof { detail: String },
    Cancelled,
}

impl StopReason {
    pub fn is_error(&self) -> bool {
        matches!(
            self,
            StopReason::ProviderError { .. }
                | StopReason::UnexpectedEof { .. }
                | StopReason::Refusal { .. }
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamEvent {
    TextDelta(String),
    ThinkingDelta(String),
    ToolCallDelta {
        id: String,
        name: String,
        partial_json: String,
    },
    FallbackUsed {
        model: String,
    },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GenerateRequest {
    pub model: String,
    pub system: Vec<SystemBlock>,
    pub messages: Vec<Turn>,
    pub tools: Vec<ToolDef>,
    pub max_output_tokens: u32,
    pub effort: Effort,
    pub thinking: ThinkingMode,
    pub response_format: Option<Value>,
    pub feature: FeatureId,
    pub server_side_fallbacks: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GenerateOutcome {
    pub text: String,
    pub thinking: String,
    pub tool_calls: Vec<ToolCall>,
    pub stop_reason: StopReason,
    pub usage: Usage,
    pub model: String,
    pub used_fallback: bool,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderHealth {
    pub ok: bool,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderError {
    Disabled,
    Policy(String),
    BudgetExceeded { cap_micros: i64, spent_micros: i64 },
    Denied(lm_policy::Denied),
    RateLimited { retry_after_secs: Option<u64> },
    Overloaded,
    Transport(String),
    InvalidRequest(String),
}

impl fmt::Display for ProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProviderError::Disabled => write!(f, "AI features are disabled"),
            ProviderError::Policy(msg) => write!(f, "AI policy refused request: {msg}"),
            ProviderError::BudgetExceeded {
                cap_micros,
                spent_micros,
            } => write!(
                f,
                "monthly AI budget cap reached (${:.2} / ${:.2})",
                (*spent_micros as f64) / 1_000_000.0,
                (*cap_micros as f64) / 1_000_000.0
            ),
            ProviderError::Denied(d) => write!(f, "{d}"),
            ProviderError::RateLimited { retry_after_secs } => match retry_after_secs {
                Some(s) => write!(f, "rate limited by provider (retry after {s}s)"),
                None => write!(f, "rate limited by provider"),
            },
            ProviderError::Overloaded => write!(f, "provider is temporarily overloaded"),
            ProviderError::Transport(e) => write!(f, "LLM transport error: {e}"),
            ProviderError::InvalidRequest(e) => write!(f, "invalid LLM request: {e}"),
        }
    }
}

impl std::error::Error for ProviderError {}

impl From<lm_policy::HttpError> for ProviderError {
    fn from(err: lm_policy::HttpError) -> Self {
        match err {
            lm_policy::HttpError::Denied(d) => ProviderError::Denied(d),
            lm_policy::HttpError::Transport(s) => ProviderError::Transport(s),
            lm_policy::HttpError::Status { code: 429, body } => {
                let _ = body;
                ProviderError::RateLimited {
                    retry_after_secs: None,
                }
            }
            lm_policy::HttpError::Status { code: 529, .. } => ProviderError::Overloaded,
            lm_policy::HttpError::Status { code, body } => {
                ProviderError::Transport(format!("HTTP {code}: {body}"))
            }
        }
    }
}
