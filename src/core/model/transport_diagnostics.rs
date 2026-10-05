//! Metadata-only stream diagnostics. Never retain wire bodies or generated text.
use super::super::types::{FinishReason, StreamEvent};
use crate::logging::{Level, log};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Instant,
};

#[derive(Clone)]
pub(super) struct Diagnostics(Arc<Mutex<Progress>>);
struct Progress {
    request_id: String,
    protocol: &'static str,
    model: String,
    started: Instant,
    phase: &'static str,
    http_status: Option<u16>,
    gateway_request_id: Option<String>,
    response_id: Option<String>,
    last_byte: Option<Instant>,
    last_event: Option<Instant>,
    last_wire_event: &'static str,
    wire_events: usize,
    bytes: usize,
    text_bytes: usize,
    reasoning_bytes: usize,
    tool_bytes: BTreeMap<usize, usize>,
    finish: Option<&'static str>,
    transport_end: Option<&'static str>,
}
impl Diagnostics {
    pub fn new(protocol: &'static str, model: String) -> Self {
        Self(Arc::new(Mutex::new(Progress {
            request_id: uuid::Uuid::new_v4().to_string(),
            protocol,
            model,
            started: Instant::now(),
            phase: "preparing",
            http_status: None,
            gateway_request_id: None,
            response_id: None,
            last_byte: None,
            last_event: None,
            last_wire_event: "none",
            wire_events: 0,
            bytes: 0,
            text_bytes: 0,
            reasoning_bytes: 0,
            tool_bytes: BTreeMap::new(),
            finish: None,
            transport_end: None,
        })))
    }
    pub fn phase(&self, phase: &'static str) {
        self.0.lock().unwrap().phase = phase;
    }
    pub fn headers(&self, status: u16, request_id: Option<&str>) {
        let mut progress = self.0.lock().unwrap();
        progress.http_status = Some(status);
        progress.gateway_request_id = Self::identifier(request_id);
    }
    fn identifier(value: Option<&str>) -> Option<String> {
        value
            .filter(|value| {
                !value.is_empty()
                    && value.len() <= 256
                    && value
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
            })
            .map(str::to_owned)
    }
    pub fn bytes(&self, count: usize) {
        let mut progress = self.0.lock().unwrap();
        progress.bytes += count;
        progress.last_byte = Some(Instant::now());
    }
    pub fn wire_event(&self, value: &Value) {
        let mut progress = self.0.lock().unwrap();
        progress.wire_events += 1;
        progress.last_event = Some(Instant::now());
        // Only known protocol names, never an arbitrary server-supplied string.
        progress.last_wire_event = match value["type"].as_str() {
            Some("response.created") => "response.created",
            Some("response.in_progress") => "response.in_progress",
            Some("response.output_item.added") => "response.output_item.added",
            Some("response.output_item.done") => "response.output_item.done",
            Some("response.function_call_arguments.delta") => {
                "response.function_call_arguments.delta"
            }
            Some("response.function_call_arguments.done") => {
                "response.function_call_arguments.done"
            }
            Some("response.custom_tool_call_input.delta") => {
                "response.custom_tool_call_input.delta"
            }
            Some("response.custom_tool_call_input.done") => "response.custom_tool_call_input.done",
            Some("response.output_text.delta") => "response.output_text.delta",
            Some("response.reasoning_summary_text.delta") => {
                "response.reasoning_summary_text.delta"
            }
            Some("response.reasoning_text.delta") => "response.reasoning_text.delta",
            Some("response.completed") => "response.completed",
            Some("response.done") => "response.done",
            Some("response.incomplete") => "response.incomplete",
            Some("response.failed") => "response.failed",
            Some("error") => "error",
            None if value.get("choices").is_some() => "chat.chunk",
            _ => "other",
        };
        if progress.last_wire_event != "other"
            && let Some(id) = Self::identifier(value["response"]["id"].as_str())
        {
            progress.response_id = Some(id);
        }
        let milestone = progress.wire_events == 1
            || matches!(
                progress.last_wire_event,
                "response.output_item.added"
                    | "response.output_item.done"
                    | "response.function_call_arguments.done"
                    | "response.custom_tool_call_input.done"
                    | "response.completed"
                    | "response.done"
                    | "response.incomplete"
                    | "response.failed"
                    | "error"
            );
        drop(progress);
        if milestone {
            self.log(Level::Info, "Model stream milestone");
        }
    }
    pub fn event(&self, event: &StreamEvent) {
        let mut progress = self.0.lock().unwrap();
        let new_tool = matches!(event, StreamEvent::ToolCall { index, .. }
            if !progress.tool_bytes.contains_key(index));
        match event {
            StreamEvent::Text(text) => progress.text_bytes += text.len(),
            StreamEvent::Reasoning(text) => progress.reasoning_bytes += text.len(),
            StreamEvent::ToolCall {
                index, arguments, ..
            } => {
                *progress.tool_bytes.entry(*index).or_default() += arguments.len();
            }
            StreamEvent::Finish(reason) => {
                progress.finish = Some(match reason {
                    FinishReason::Stop => "stop",
                    FinishReason::ToolCalls => "tool_calls",
                    FinishReason::Length => "length",
                    FinishReason::ContentFilter => "content_filter",
                    FinishReason::Other(_) => "other",
                });
            }
            _ => {}
        }
        drop(progress);
        if new_tool {
            self.log(Level::Info, "Model tool call started streaming");
        }
        if matches!(event, StreamEvent::Finish(_)) {
            self.log(Level::Info, "Model protocol completion received");
        }
    }
    pub fn http_eof_if_unset(&self) {
        self.0
            .lock()
            .unwrap()
            .transport_end
            .get_or_insert("http_eof");
    }
    pub fn transport_end(&self, end: &'static str) {
        self.0.lock().unwrap().transport_end = Some(end);
    }
    fn snapshot(&self) -> Value {
        let progress = self.0.lock().unwrap();
        json!({
            "requestId":progress.request_id, "protocol":progress.protocol, "model":progress.model,
            "phase":progress.phase, "elapsedMs":progress.started.elapsed().as_millis(),
            "httpStatus":progress.http_status, "gatewayRequestId":progress.gateway_request_id,
            "responseId":progress.response_id,
            "sinceLastByteMs":progress.last_byte.map(|time| time.elapsed().as_millis()),
            "sinceLastEventMs":progress.last_event.map(|time| time.elapsed().as_millis()),
            "lastWireEvent":progress.last_wire_event, "wireEvents":progress.wire_events,
            "receivedBytes":progress.bytes, "textBytes":progress.text_bytes,
            "reasoningBytes":progress.reasoning_bytes, "toolCount":progress.tool_bytes.len(),
            "toolArgumentBytes":progress.tool_bytes.iter().map(|(index, bytes)|
                json!({"index":index,"bytes":bytes})).collect::<Vec<_>>(),
            "finishReason":progress.finish, "transportEnd":progress.transport_end,
        })
    }
    pub fn log(&self, level: Level, message: &str) {
        log(level, message, self.snapshot());
    }
    fn error_snapshot(&self, error: &anyhow::Error) -> Value {
        let mut fields = self.snapshot();
        fields["error"] = json!(crate::logging::error(error));
        fields
    }
    pub fn log_error(&self, message: &str, error: &anyhow::Error) {
        log(Level::Warn, message, self.error_snapshot(error));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interruption_diagnostics_include_causes_and_request_metadata() {
        let diagnostics = Diagnostics::new("openai-completions", "test-model".into());
        diagnostics.headers(200, Some("gateway-123"));
        diagnostics.phase("reading_body");
        diagnostics.bytes(512);
        let error = anyhow::anyhow!("Connection reset by peer")
            .context("Failed to read model response body")
            .context("Invalid model event stream");
        let snapshot = diagnostics.error_snapshot(&error);
        assert_eq!(snapshot["error"], crate::logging::error(&error));
        assert_eq!(snapshot["phase"], "reading_body");
        assert_eq!(snapshot["httpStatus"], 200);
        assert_eq!(snapshot["gatewayRequestId"], "gateway-123");
        assert_eq!(snapshot["receivedBytes"], 512);
        assert!(snapshot["requestId"].as_str().is_some());
    }

    #[test]
    fn diagnostics_count_fragments_without_retaining_sensitive_data() {
        let diagnostics = Diagnostics::new("openai-responses", "test-model".into());
        diagnostics.headers(200, Some("gateway-123"));
        diagnostics.wire_event(&json!({"type":"response.created","response":{"id":"resp_123"}}));
        diagnostics.bytes(512);
        diagnostics.wire_event(&json!({"type":"response.function_call_arguments.delta",
            "delta":"private-arguments", "authorization":"private-key"}));
        diagnostics.event(&StreamEvent::Reasoning("private-reasoning".into()));
        diagnostics.event(&StreamEvent::Text("private-text".into()));
        for arguments in ["private-", "arguments"] {
            diagnostics.event(&StreamEvent::ToolCall {
                index: 0,
                id: "private-call-id".into(),
                name: "private-tool".into(),
                arguments: arguments.into(),
            });
        }
        diagnostics.event(&StreamEvent::Finish(FinishReason::Other(
            "private-reason".into(),
        )));
        diagnostics.phase("draining");
        diagnostics.transport_end("cleanup_timeout");
        let snapshot = diagnostics.snapshot();
        assert_eq!(snapshot["receivedBytes"], 512);
        assert_eq!(snapshot["wireEvents"], 2);
        assert_eq!(snapshot["httpStatus"], 200);
        assert_eq!(snapshot["gatewayRequestId"], "gateway-123");
        assert_eq!(snapshot["responseId"], "resp_123");
        assert_eq!(snapshot["toolArgumentBytes"][0]["bytes"], 17);
        assert_eq!(snapshot["textBytes"], 12);
        assert_eq!(snapshot["reasoningBytes"], 17);
        assert_eq!(snapshot["finishReason"], "other");
        assert_eq!(snapshot["transportEnd"], "cleanup_timeout");
        assert_eq!(snapshot["phase"], "draining");
        assert!(!snapshot.to_string().contains("private"));
        diagnostics.wire_event(&json!({"type":"private-event-type"}));
        assert_eq!(diagnostics.snapshot()["lastWireEvent"], "other");
        assert!(Diagnostics::identifier(Some("private header\nvalue")).is_none());
        assert!(Diagnostics::identifier(Some(&"a".repeat(257))).is_none());
    }
}
