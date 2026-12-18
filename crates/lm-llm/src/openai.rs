use std::collections::BTreeMap;

use lm_policy::HttpClient;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use crate::pricing::cost_model_for_model;
use crate::sse::{extract_json_error, parse_json_object_frame, SseFinish, SseFrame, SseParser};
use crate::types::{
    GenerateOutcome, GenerateRequest, ProviderCapabilities, ProviderError, ProviderHealth,
    StopReason, StreamEvent, ToolCall, Usage,
};
use crate::Provider;

pub fn build_openai_request_json(req: &GenerateRequest) -> Value {
    let mut messages = Vec::new();
    let system_text: String = req
        .system
        .iter()
        .map(|s| s.text.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    if !system_text.is_empty() {
        messages.push(json!({ "role": "system", "content": system_text }));
    }
    for t in &req.messages {
        messages.push(json!({ "role": t.role.as_str(), "content": t.content }));
    }

    let mut body = serde_json::Map::new();
    body.insert("model".into(), json!(req.model));
    body.insert("messages".into(), Value::Array(messages));
    body.insert("max_tokens".into(), json!(req.max_output_tokens));
    body.insert("stream".into(), json!(true));
    body.insert("stream_options".into(), json!({ "include_usage": true }));
    if !req.tools.is_empty() {
        let tools: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "function": {
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.input_schema
                    }
                })
            })
            .collect();
        body.insert("tools".into(), Value::Array(tools));
    }
    if let Some(ref schema) = req.response_format {
        body.insert(
            "response_format".into(),
            json!({
                "type": "json_schema",
                "json_schema": {
                    "name": "output",
                    "strict": true,
                    "schema": schema
                }
            }),
        );
    }
    Value::Object(body)
}

#[derive(Default)]
struct OaiToolAcc {
    id: String,
    name: String,
    args: String,
}

/// Stateful SSE decoder implementing 07 §2.1 symmetry for `/v1/chat/completions`.
pub struct OpenAiStreamDecoder {
    sse: SseParser,
    model: String,
    text: String,
    tools: BTreeMap<usize, OaiToolAcc>,
    usage: Usage,
    explicit_stop: Option<StopReason>,
    saw_done: bool,
    warnings: Vec<String>,
}

impl OpenAiStreamDecoder {
    pub fn new(model: &str) -> Self {
        Self {
            sse: SseParser::new(),
            model: model.to_string(),
            text: String::new(),
            tools: BTreeMap::new(),
            usage: Usage::default(),
            explicit_stop: None,
            saw_done: false,
            warnings: Vec::new(),
        }
    }

    pub fn feed_line(&mut self, line: &str, on_event: &mut dyn FnMut(StreamEvent)) {
        if let Some(frame) = self.sse.feed_line(line) {
            self.process_frame(&frame, on_event);
        }
    }

    fn process_frame(&mut self, frame: &SseFrame, on_event: &mut dyn FnMut(StreamEvent)) {
        let trimmed = frame.data.trim();
        if trimmed.is_empty() {
            return;
        }
        if trimmed == "[DONE]" {
            self.saw_done = true;
            return;
        }

        let val = match parse_json_object_frame(trimmed) {
            Ok(v) => v,
            Err(msg) => {
                self.warnings.push(msg);
                return;
            }
        };

        // 07 §2.1: ALWAYS check error BEFORE checking `choices`.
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

        if let Some(u) = val.get("usage") {
            self.usage.input_tokens = u
                .get("prompt_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(self.usage.input_tokens);
            self.usage.output_tokens = u
                .get("completion_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(self.usage.output_tokens);
        }

        let Some(choices) = val.get("choices").and_then(Value::as_array) else {
            return;
        };
        let Some(first) = choices.first() else {
            return;
        };

        if let Some(delta) = first.get("delta") {
            if let Some(content) = delta.get("content").and_then(Value::as_str) {
                if !content.is_empty() {
                    self.text.push_str(content);
                    on_event(StreamEvent::TextDelta(content.to_string()));
                }
            }
            if let Some(tcs) = delta.get("tool_calls").and_then(Value::as_array) {
                for tc in tcs {
                    let idx = tc.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                    let entry = self.tools.entry(idx).or_default();
                    if let Some(id) = tc.get("id").and_then(Value::as_str) {
                        entry.id = id.to_string();
                    }
                    if let Some(fun) = tc.get("function") {
                        if let Some(name) = fun.get("name").and_then(Value::as_str) {
                            entry.name = name.to_string();
                        }
                        if let Some(args_part) = fun.get("arguments").and_then(Value::as_str) {
                            entry.args.push_str(args_part);
                            on_event(StreamEvent::ToolCallDelta {
                                id: entry.id.clone(),
                                name: entry.name.clone(),
                                partial_json: args_part.to_string(),
                            });
                        }
                    }
                }
            }
        }

        if let Some(reason) = first.get("finish_reason").and_then(Value::as_str) {
            self.explicit_stop = Some(match reason {
                "stop" => StopReason::EndTurn,
                "length" => StopReason::MaxTokens,
                "tool_calls" | "function_call" => StopReason::ToolUse,
                "content_filter" => StopReason::Refusal {
                    category: Some("content_filter".into()),
                },
                other => StopReason::ProviderError {
                    message: format!("unrecognised finish_reason `{other}`"),
                },
            });
        }
    }

    pub fn finish(mut self, on_event: &mut dyn FnMut(StreamEvent)) -> GenerateOutcome {
        let mut eof_truncation: Option<String> = None;
        match self.sse.finish() {
            SseFinish::Clean => {}
            SseFinish::FinalFrame(frame) => {
                let raw = frame.data.trim().to_string();
                if raw == "[DONE]" {
                    self.saw_done = true;
                } else if !raw.is_empty() {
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
                detail: if self.saw_done {
                    "stream ended with [DONE] but without finish_reason".into()
                } else {
                    "stream closed without finish_reason".into()
                },
            }
        };

        let tool_calls = self
            .tools
            .into_values()
            .filter_map(|acc| {
                let arguments: Value = if acc.args.trim().is_empty() {
                    json!({})
                } else {
                    serde_json::from_str(&acc.args).ok()?
                };
                Some(ToolCall {
                    id: acc.id,
                    name: acc.name,
                    arguments,
                })
            })
            .collect();

        GenerateOutcome {
            text: self.text,
            thinking: String::new(),
            tool_calls,
            stop_reason,
            usage: self.usage,
            model: self.model,
            used_fallback: false,
            warnings: self.warnings,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProbedCapabilities {
    pub models_reachable: bool,
    pub available_models: Vec<String>,
}

pub struct OpenAiCompatibleProvider<'a> {
    http: &'a HttpClient,
    base_url: String,
    api_key: Option<String>,
    model: String,
    is_local: bool,
    context_window: u32,
}

impl<'a> OpenAiCompatibleProvider<'a> {
    pub fn new(http: &'a HttpClient, base_url: String, model: String, is_local: bool) -> Self {
        Self {
            http,
            base_url: base_url.trim_end_matches('/').to_string(),
            api_key: None,
            model,
            is_local,
            context_window: 32_768,
        }
    }

    pub fn with_api_key(mut self, key: String) -> Self {
        self.api_key = Some(key);
        self
    }

    pub fn with_context_window(mut self, ctx: u32) -> Self {
        self.context_window = ctx;
        self
    }

    pub fn probe_models(&self) -> Result<ProbedCapabilities, ProviderError> {
        let url = format!("{}/v1/models", self.base_url);
        let auth = self.api_key.as_deref().map(|k| format!("Bearer {k}"));
        let headers: Vec<(&str, &str)> = match auth {
            Some(ref a) => vec![("Authorization", a.as_str())],
            None => Vec::new(),
        };
        let resp = self.http.get_json(&url, &headers)?;
        if !(200..300).contains(&resp.status) {
            return Err(ProviderError::Transport(format!(
                "GET /v1/models returned HTTP {}",
                resp.status
            )));
        }
        let val: Value = serde_json::from_str(&resp.body)
            .map_err(|e| ProviderError::Transport(format!("invalid /v1/models JSON: {e}")))?;
        let mut available_models = Vec::new();
        if let Some(arr) = val.get("data").and_then(Value::as_array) {
            for item in arr {
                if let Some(id) = item.get("id").and_then(Value::as_str) {
                    available_models.push(id.to_string());
                }
            }
        }
        Ok(ProbedCapabilities {
            models_reachable: true,
            available_models,
        })
    }
}

impl<'a> Provider for OpenAiCompatibleProvider<'a> {
    fn id(&self) -> &str {
        if self.is_local {
            "local"
        } else {
            "openai-compatible"
        }
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            streaming: true,
            tools: true,
            structured_output: true,
            vision: false,
            prompt_caching: false,
            context_window: self.context_window,
            max_output: 8192,
            is_local: self.is_local,
            cost: cost_model_for_model(&self.model, self.is_local),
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
        let payload = build_openai_request_json(req);
        let body = serde_json::to_string(&payload)
            .map_err(|e| ProviderError::InvalidRequest(e.to_string()))?;
        let url = format!("{}/v1/chat/completions", self.base_url);
        let auth = self.api_key.as_deref().map(|k| format!("Bearer {k}"));
        let headers: Vec<(&str, &str)> = match auth {
            Some(ref a) => vec![("Authorization", a.as_str())],
            None => Vec::new(),
        };

        let mut decoder = OpenAiStreamDecoder::new(&req.model);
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
                used_fallback: false,
                warnings: decoder.warnings,
            });
        }
        Ok(decoder.finish(on_event))
    }

    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, ProviderError> {
        Ok(texts
            .iter()
            .map(|t| crate::embeddings::embed_text(t))
            .collect())
    }

    fn health(&self) -> ProviderHealth {
        match self.probe_models() {
            Ok(p) if p.models_reachable => ProviderHealth {
                ok: true,
                detail: format!("Reachable ({})", self.model),
            },
            Ok(_) => ProviderHealth {
                ok: true,
                detail: "Connected".into(),
            },
            Err(e) => ProviderHealth {
                ok: false,
                detail: e.to_string(),
            },
        }
    }
}
