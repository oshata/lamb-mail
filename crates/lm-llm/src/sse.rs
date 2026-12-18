use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseFrame {
    pub event: Option<String>,
    pub data: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SseFinish {
    Clean,
    FinalFrame(SseFrame),
    TruncatedLine(String),
}

/// Incremental SSE line parser enforcing 07 §2.1 end-of-stream invariants:
/// - Clean terminator (trailing blank line) yields frames on `feed_line`.
/// - Trailing `data:` with no blank line yields `SseFinish::FinalFrame` so
///   complete JSON objects are still recovered, while truncated JSON is caught.
/// - Any dangling `event:`/`id:`/`retry:` or unrecognized partial line at EOF
///   with no `data:` yields `SseFinish::TruncatedLine`.
#[derive(Debug, Default)]
pub struct SseParser {
    event: Option<String>,
    data_lines: Vec<String>,
    dangling_meta: bool,
}

impl SseParser {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn feed_line(&mut self, line: &str) -> Option<SseFrame> {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            return self.flush_frame();
        }
        if trimmed.starts_with(':') {
            // SSE comment / keep-alive
            return None;
        }
        if let Some(rest) = trimmed.strip_prefix("event:") {
            self.event = Some(rest.trim_start().to_string());
            self.dangling_meta = true;
            return None;
        }
        if let Some(rest) = trimmed.strip_prefix("data:") {
            let val = rest.strip_prefix(' ').unwrap_or(rest);
            self.data_lines.push(val.to_string());
            self.dangling_meta = false;
            return None;
        }
        if trimmed.starts_with("id:") || trimmed.starts_with("retry:") {
            self.dangling_meta = true;
            return None;
        }
        // Raw partial/unexpected non-SSE line (e.g. connection cut mid-frame).
        self.data_lines.push(trimmed.to_string());
        self.dangling_meta = true;
        None
    }

    fn flush_frame(&mut self) -> Option<SseFrame> {
        if self.data_lines.is_empty() {
            self.event = None;
            self.dangling_meta = false;
            return None;
        }
        let data = self.data_lines.join("\n");
        self.data_lines.clear();
        let event = self.event.take();
        self.dangling_meta = false;
        Some(SseFrame { event, data })
    }

    pub fn finish(&mut self) -> SseFinish {
        if !self.data_lines.is_empty() {
            if let Some(frame) = self.flush_frame() {
                return SseFinish::FinalFrame(frame);
            }
        }
        if self.dangling_meta || self.event.is_some() {
            let raw = self.event.take().unwrap_or_default();
            self.dangling_meta = false;
            return SseFinish::TruncatedLine(raw);
        }
        SseFinish::Clean
    }
}

/// Check `error` BEFORE reading any success shape (07 §2.1 symmetry rule).
/// Handles `{"error":{"message":"..."}}`, `{"error":"..."}`, and message-less
/// `{"error":{}}`.
pub fn extract_json_error(val: &Value) -> Option<String> {
    let err = val.get("error")?;
    if err.is_null() {
        return None;
    }
    if let Some(s) = err.as_str() {
        let msg = s.trim();
        return Some(if msg.is_empty() {
            "provider returned an error frame with no message".into()
        } else {
            msg.to_string()
        });
    }
    if let Some(obj) = err.as_object() {
        if let Some(msg) = obj.get("message").and_then(Value::as_str) {
            let trimmed = msg.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        if let Some(ty) = obj.get("type").and_then(Value::as_str) {
            if !ty.trim().is_empty() {
                return Some(format!("provider error ({ty})"));
            }
        }
        return Some("provider returned an error frame with no message".into());
    }
    Some(format!("provider error frame: {err}"))
}

/// Parse an SSE JSON frame and ensure it is a JSON Object (rejecting `null`,
/// bare strings, numbers, booleans, and arrays cleanly with an error naming the
/// offending frame so adapters never panic or hang).
pub fn parse_json_object_frame(raw: &str) -> Result<Value, String> {
    let val: Value = serde_json::from_str(raw)
        .map_err(|e| format!("malformed JSON SSE frame ({raw}): {e}"))?;
    if !val.is_object() {
        return Err(format!("unexpected non-object SSE frame: {raw}"));
    }
    Ok(val)
}
