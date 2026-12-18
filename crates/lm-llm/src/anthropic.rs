use std::collections::BTreeMap;

use lm_policy::HttpClient;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use crate::pricing::cost_model_for_model;
use crate::sse::{extract_json_error, parse_json_object_frame, SseFinish, SseFrame, SseParser};
use crate::types::{
    Effort, GenerateOutcome, GenerateRequest, ProviderCapabilities, ProviderError, ProviderHealth,
    Role, StopReason, StreamEvent, ThinkingMode, ToolCall, Usage,
};
use crate::Provider;

pub const DEFAULT_ANTHROPIC_BASE_URL: &str = "https://api.anthropic.com";
pub const ANTHROPIC_VERSION: &str = "2023-06-01";
pub const FALLBACKS_BETA_HEADER: &str = "server-side-fallback-2026-07-01";

/// Build the Messages API request body enforcing 07 §3.1 constraints:
/// - No `temperature`, `top_p`, `top_k`, or `budget_tokens`.
/// - `thinking: {"type": "disabled"}` forbidden with `Effort::XHigh`/`Effort::Max`.
/// - Last message may never be `assistant` (no prefill).
pub fn build_anthropic_request_json(req: &GenerateRequest) -> Result<Value, ProviderError> {
    if req.messages.is_empty() {
        return Err(ProviderError::InvalidRequest(
            "Anthropic Messages request requires at least one turn".into(),
        ));
    }
    if req
        .messages
        .last()
        .is_some_and(|t| t.role == Role::Assistant)
    {
        return Err(ProviderError::InvalidRequest(
            "assistant prefill is forbidden on Anthropic Messages API".into(),
        ));
    }
    if req.thinking == ThinkingMode::Off && matches!(req.effort, Effort::XHigh | Effort::Max) {
        return Err(ProviderError::InvalidRequest(
            "thinking cannot be disabled when effort is xhigh or max".into(),
        ));
    }

    let system: Vec<Value> = req
        .system
        .iter()
        .map(|s| {
            if s.cache_control {
                json!({
                    "type": "text",
                    "text": s.text,
                    "cache_control": { "type": "ephemeral" }
                })
            } else {
                json!({
                    "type": "text",
                    "text": s.text
                })
            }
        })
        .collect();

    let messages: Vec<Value> = req
        .messages
        .iter()
        .map(|t| {
            json!({
                "role": t.role.as_str(),
                "content": t.content
            })
        })
        .collect();

    let thinking = match req.thinking {
        ThinkingMode::Adaptive => json!({ "type": "adaptive", "display": "summarized" }),
        ThinkingMode::Off => json!({ "type": "disabled" }),
    };

    let mut output_config = serde_json::Map::new();
    output_config.insert("effort".into(), json!(req.effort.as_str()));
    if let Some(ref schema) = req.response_format {
        output_config.insert(
            "format".into(),
            json!({ "type": "json_schema", "schema": schema }),
        );
    }

    let mut body = serde_json::Map::new();
    body.insert("model".into(), json!(req.model));
    body.insert("max_tokens".into(), json!(req.max_output_tokens));
    if !system.is_empty() {
        body.insert("system".into(), Value::Array(system));
    }
    body.insert("messages".into(), Value::Array(messages));
    body.insert("thinking".into(), thinking);
    body.insert("output_config".into(), Value::Object(output_config));
    body.insert("stream".into(), json!(true));
    if req.server_side_fallbacks {
        body.insert("fallbacks".into(), json!("default"));
    }
    if !req.tools.is_empty() {
        let tools: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "input_schema": t.input_schema
                })
            })
            .collect();
        body.insert("tools".into(), Value::Array(tools));
    }

    Ok(Value::Object(body))
}

#[derive(Default)]
struct ToolBlockAcc {
    id: String,
    name: String,
    partial_json: String,
}

/// Stateful SSE decoder implementing 07 §2.1 & §3.3 for Anthropic Messages streams.
pub struct AnthropicStreamDecoder {
    sse: SseParser,
    model: String,
    used_fallback: bool,
    text: String,
    thinking: String,
    tools: BTreeMap<usize, ToolBlockAcc>,
    usage: Usage,
    explicit_stop: Option<StopReason>,
    saw_message_stop: bool,
    warnings: Vec<String>,
}

impl AnthropicStreamDecoder {
    pub fn new(requested_model: &str) -> Self {
        Self {
            sse: SseParser::new(),
            model: requested_model.to_string(),
            used_fallback: false,
            text: String::new(),
            thinking: String::new(),
            tools: BTreeMap::new(),
            usage: Usage::default(),
            explicit_stop: None,
            saw_message_stop: false,
            warnings: Vec::new(),
        }
    }

    pub fn feed_line(&mut self, line: &str, on_event: &mut dyn FnMut(StreamEvent)) {
        if let Some(frame) = self.sse.feed_line(line) {
            self.process_frame(&frame, on_event);
        }
    }

    fn map_stop_reason(reason: &str, details: Option<&str>) -> StopReason {
        match reason {
            "end_turn" | "stop_sequence" => StopReason::EndTurn,
            "max_tokens" | "model_context_window_exceeded" => StopReason::MaxTokens,
            "tool_use" => StopReason::ToolUse,
            "pause_turn" => StopReason::PauseTurn,
            "refusal" => StopReason::Refusal {
                category: details.map(str::to_string),
            },
            other => StopReason::ProviderError {
                message: format!("unrecognised stop_reason `{other}`"),
            },
        }
    }

    fn process_frame(&mut self, frame: &SseFrame, on_event: &mut dyn FnMut(StreamEvent)) {
        let trimmed = frame.data.trim();
        if trimmed.is_empty() || trimmed == "[DONE]" {
            return;
        }
        let val = match parse_json_object_frame(trimmed) {
            Ok(v) => v,
            Err(msg) => {
                self.warnings.push(msg);
                return;
            }
        };

        // 07 §2.1: ALWAYS check error BEFORE any success shape.
        if let Some(err_msg) = extract_json_error(&val) {
            self.explicit_stop = Some(StopReason::ProviderError { message: err_msg });
            return;
        }
        if frame.event.as_deref() == Some("error") {
            self.explicit_stop = Some(StopReason::ProviderError {
                message: "provider emitted SSE error event".into(),
            });
            return;
        }

        let Some(kind) = val.get("type").and_then(Value::as_str) else {
            return;
        };

        match kind {
            "message_start" => {
                if let Some(msg) = val.get("message") {
                    if let Some(actual_model) = msg.get("model").and_then(Value::as_str) {
                        if !actual_model.is_empty() && actual_model != self.model {
                            self.used_fallback = true;
                            self.model = actual_model.to_string();
                            on_event(StreamEvent::FallbackUsed {
                                model: actual_model.to_string(),
                            });
                        }
                    }
                    if let Some(u) = msg.get("usage") {
                        self.usage.input_tokens = u
                            .get("input_tokens")
                            .and_then(Value::as_u64)
                            .unwrap_or(self.usage.input_tokens);
                        self.usage.cache_read_tokens = u
                            .get("cache_read_input_tokens")
                            .and_then(Value::as_u64)
                            .unwrap_or(self.usage.cache_read_tokens);
                        self.usage.cache_creation_tokens = u
                            .get("cache_creation_input_tokens")
                            .and_then(Value::as_u64)
                            .unwrap_or(self.usage.cache_creation_tokens);
                    }
                }
            }
            "content_block_start" => {
                let idx = val.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                if let Some(cb) = val.get("content_block") {
                    if cb.get("type").and_then(Value::as_str) == Some("tool_use") {
                        let id = cb
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        let name = cb
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        self.tools.insert(
                            idx,
                            ToolBlockAcc {
                                id,
                                name,
                                partial_json: String::new(),
                            },
                        );
                    }
                }
            }
            "content_block_delta" => {
                let idx = val.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                if let Some(delta) = val.get("delta") {
                    match delta.get("type").and_then(Value::as_str) {
                        Some("text_delta") => {
                            if let Some(s) = delta.get("text").and_then(Value::as_str) {
                                self.text.push_str(s);
                                on_event(StreamEvent::TextDelta(s.to_string()));
                            }
                        }
                        Some("thinking_delta") => {
                            if let Some(s) = delta.get("thinking").and_then(Value::as_str) {
                                self.thinking.push_str(s);
                                on_event(StreamEvent::ThinkingDelta(s.to_string()));
                            }
                        }
                        Some("input_json_delta") => {
                            if let Some(part) = delta.get("partial_json").and_then(Value::as_str) {
                                if let Some(acc) = self.tools.get_mut(&idx) {
                                    acc.partial_json.push_str(part);
                                    on_event(StreamEvent::ToolCallDelta {
                                        id: acc.id.clone(),
                                        name: acc.name.clone(),
                                        partial_json: part.to_string(),
                                    });
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            "message_delta" => {
                if let Some(delta) = val.get("delta") {
                    let details = delta
                        .get("stop_details")
                        .and_then(|d| d.get("category"))
                        .and_then(Value::as_str);
                    if let Some(sr) = delta.get("stop_reason").and_then(Value::as_str) {
                        self.explicit_stop = Some(Self::map_stop_reason(sr, details));
                    }
                }
                if let Some(u) = val.get("usage") {
                    self.usage.output_tokens = u
                        .get("output_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(self.usage.output_tokens);
                }
            }
            "message_stop" => {
                self.saw_message_stop = true;
            }
            _ => {}
        }
    }

    pub fn finish(mut self, on_event: &mut dyn FnMut(StreamEvent)) -> GenerateOutcome {
        let mut eof_truncation: Option<String> = None;
        match self.sse.finish() {
            SseFinish::Clean => {}
            SseFinish::FinalFrame(frame) => {
                let raw = frame.data.trim().to_string();
                if !raw.is_empty() && raw != "[DONE]" {
                    match parse_json_object_frame(&raw) {
                        Ok(_) => self.process_frame(&frame, on_event),
                        Err(e) => {
                            eof_truncation = Some(e);
                        }
                    }
                }
            }
            SseFinish::TruncatedLine(raw) => {
                eof_truncation = Some(format!("stream terminated mid-line: `{raw}`"));
            }
        }

        let stop_reason = if let Some(trunc) = eof_truncation {
            StopReason::UnexpectedEof { detail: trunc }
        } else if let Some(sr) = self.explicit_stop {
            sr
        } else {
            StopReason::UnexpectedEof {
                detail: if self.saw_message_stop {
                    "stream ended with message_stop but no stop_reason".into()
                } else {
                    "stream closed without an explicit stop_reason".into()
                },
            }
        };

        let tool_calls = self
            .tools
            .into_values()
            .filter_map(|acc| {
                let args: Value = if acc.partial_json.trim().is_empty() {
                    json!({})
                } else {
                    serde_json::from_str(&acc.partial_json).ok()?
                };
                Some(ToolCall {
                    id: acc.id,
                    name: acc.name,
                    arguments: args,
                })
            })
            .collect();

        GenerateOutcome {
            text: self.text,
            thinking: self.thinking,
            tool_calls,
            stop_reason,
            usage: self.usage,
            model: self.model,
            used_fallback: self.used_fallback,
            warnings: self.warnings,
        }
    }
}

pub struct AnthropicProvider<'a> {
    http: &'a HttpClient,
    api_key: String,
    base_url: String,
    model: String,
}

impl<'a> AnthropicProvider<'a> {
    pub fn new(http: &'a HttpClient, api_key: String, model: String) -> Self {
        Self {
            http,
            api_key,
            base_url: DEFAULT_ANTHROPIC_BASE_URL.to_string(),
            model,
        }
    }

    pub fn with_base_url(mut self, base_url: String) -> Self {
        self.base_url = base_url.trim_end_matches('/').to_string();
        self
    }
}

impl<'a> Provider for AnthropicProvider<'a> {
    fn id(&self) -> &str {
        "anthropic"
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            streaming: true,
            tools: true,
            structured_output: true,
            vision: true,
            prompt_caching: true,
            context_window: 200_000,
            max_output: 64_000,
            is_local: false,
            cost: cost_model_for_model(&self.model, false),
        }
    }

    fn generate(
        &self,
        req: &GenerateRequest,
        on_event: &mut dyn FnMut(StreamEvent),
        cancel: &CancellationToken,
    ) -> Result<GenerateOutcome, ProviderError> {
        if cancel.is_cancelled() {
            return Ok(GenerateOutcome {
                text: String::new(),
                thinking: String::new(),
                tool_calls: Vec::new(),
                stop_reason: StopReason::Cancelled,
                usage: Usage::default(),
                model: req.model.clone(),
                used_fallback: false,
                warnings: Vec::new(),
            });
        }

        let payload = build_anthropic_request_json(req)?;
        let body = serde_json::to_string(&payload)
            .map_err(|e| ProviderError::InvalidRequest(e.to_string()))?;
        let url = format!("{}/v1/messages", self.base_url);

        let mut headers = vec![
            ("x-api-key", self.api_key.as_str()),
            ("anthropic-version", ANTHROPIC_VERSION),
        ];
        if req.server_side_fallbacks {
            headers.push(("anthropic-beta", FALLBACKS_BETA_HEADER));
        }

        let mut decoder = AnthropicStreamDecoder::new(&req.model);
        self.http
            .post_sse_stream(&url, &headers, &body, |line| {
                if cancel.is_cancelled() {
                    return false;
                }
                decoder.feed_line(line, on_event);
                true
            })
            .map_err(ProviderError::from)?;

        if cancel.is_cancelled() {
            return Ok(GenerateOutcome {
                text: String::new(),
                thinking: String::new(),
                tool_calls: Vec::new(),
                stop_reason: StopReason::Cancelled,
                usage: decoder.usage,
                model: decoder.model,
                used_fallback: decoder.used_fallback,
                warnings: decoder.warnings,
            });
        }

        Ok(decoder.finish(on_event))
    }

    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, ProviderError> {
        // 07 §8.3: embeddings run locally; hosted Anthropic has no embedding endpoint.
        Ok(texts
            .iter()
            .map(|t| crate::embeddings::embed_text(t))
            .collect())
    }

    fn health(&self) -> ProviderHealth {
        if self.api_key.trim().is_empty() {
            ProviderHealth {
                ok: false,
                detail: "Anthropic API key is not configured".into(),
            }
        } else {
            ProviderHealth {
                ok: true,
                detail: format!("Configured ({})", self.model),
            }
        }
    }
}
