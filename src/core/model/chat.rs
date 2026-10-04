//! OpenAI-compatible Chat Completions, including explicit vendor compatibility options.
use super::{protocol::*, types::*};
use anyhow::{Context, Result, ensure};
use async_openai::types::chat::{
    ChatCompletionTool, ChatCompletionTools, CreateChatCompletionRequest, FunctionObject,
};
use serde_json::{Value, json};

pub struct ChatCompletions;
impl ProtocolAdapter for ChatCompletions {
    fn id(&self) -> &'static str {
        "openai-completions"
    }
    fn endpoint(&self, provider: &crate::core::config::Provider) -> Result<reqwest::Url> {
        super::adapter::endpoint(&provider.base_url, "/chat/completions")
    }
    fn capabilities(&self, compat: &crate::core::config::Compat) -> Capabilities {
        Capabilities {
            context_updates: compat.supports_mid_convo_system_messages == Some(true),
            ..Capabilities::default()
        }
    }
    fn prepare(
        &self,
        request: &CompletionRequest,
        options: &DecoderOptions,
    ) -> Result<PreparedRequest> {
        let compat = &request.compat;
        let mid = self.capabilities(compat).context_updates;
        let role = if compat.supports_developer_role == Some(true) {
            "developer"
        } else {
            "system"
        };
        let mut messages = Vec::new();
        if !mid {
            messages.push(json!({"role":role,"content":request.instructions()}));
        }
        for input in &request.inputs {
            match input {
                Input::Instructions { text, .. } if mid && !text.is_empty() => {
                    messages.push(json!({"role":role,"content":text}))
                }
                Input::User(parts) => {
                    let content = if let [Content::Text(text)] = parts.as_slice() {
                        json!(text)
                    } else {
                        json!(parts.iter().map(|part| match part {
                            Content::Text(text) => json!({"type":"text","text":text}),
                            Content::Image { url, detail } => json!({"type":"image_url","image_url":{"url":url,"detail":detail}}),
                        }).collect::<Vec<_>>())
                    };
                    messages.push(json!({"role":"user","content":content}));
                }
                Input::Assistant {
                    text,
                    reasoning,
                    calls,
                    ..
                } => {
                    let mut message = json!({"role":"assistant","content":text});
                    if compat.requires_reasoning_content_on_assistant_messages == Some(true) {
                        message["reasoning_content"] = json!(reasoning);
                    }
                    if !calls.is_empty() {
                        message["tool_calls"] = json!(calls.iter().map(|call| json!({"id":call.id,"type":"function","function":{"name":call.name,"arguments":call.arguments}})).collect::<Vec<_>>());
                    }
                    messages.push(message);
                }
                Input::ToolResult { id, text: output } => {
                    messages.push(json!({"role":"tool","tool_call_id":id,"content":output}))
                }
                _ => {}
            }
        }
        let mut body = serde_json::to_value(CreateChatCompletionRequest {
            model: request.model.clone(),
            stream: Some(true),
            ..Default::default()
        })?;
        // Preserve vendor fields and conversation data without SDK re-serialization.
        body["messages"] = json!(messages);
        body[compat
            .max_tokens_field
            .as_deref()
            .unwrap_or("max_completion_tokens")] = json!(request.max_output_tokens);
        if compat.supports_usage_in_streaming != Some(false) {
            body["stream_options"] = json!({"include_usage":true});
        }
        if compat.supports_store != Some(false) {
            body["store"] = json!(false);
        }
        let tools = request.current_tools();
        if !tools.is_empty() {
            body["tools"] = json!(
                tools
                    .iter()
                    .map(|tool| ChatCompletionTools::Function(ChatCompletionTool {
                        function: FunctionObject {
                            name: tool.name.clone(),
                            description: Some(tool.description.clone()),
                            parameters: Some(tool.parameters.clone()),
                            strict: None
                        }
                    }))
                    .collect::<Vec<_>>()
            );
        }
        if let Some(effort) = request.reasoning.as_deref() {
            match compat.thinking_format.as_deref().unwrap_or("openai") {
                "deepseek" => {
                    body["thinking"] =
                        json!({"type":if effort == "off" { "disabled" } else { "enabled" }});
                    if effort != "off" && compat.supports_reasoning_effort != Some(false) {
                        body["reasoning_effort"] = json!(if effort == "max" || effort == "xhigh" {
                            "max"
                        } else {
                            "high"
                        });
                    }
                }
                "qwen" => body["enable_thinking"] = json!(effort != "off"),
                "qwen-chat-template" => {
                    body["chat_template_kwargs"] = json!({"enable_thinking":effort != "off"})
                }
                _ if compat.supports_reasoning_effort != Some(false) => {
                    body["reasoning_effort"] = json!(if effort == "off" { "none" } else { effort })
                }
                _ => {}
            }
        }
        for (key, value) in &request.extensions {
            ensure!(
                !body.as_object().unwrap().contains_key(key),
                "Extension overrides a protocol field"
            );
            body[key] = value.clone();
        }
        Ok(PreparedRequest {
            protocol: self.id(),
            model: request.model.clone(),
            body,
            decoder: options.clone(),
        })
    }
    fn decoder(&self, _: DecoderOptions) -> Box<dyn StreamDecoder> {
        Box::new(ChatDecoder::default())
    }
}
#[derive(Default)]
pub struct ChatDecoder {
    completed: bool,
}
impl ChatDecoder {
    pub fn delta(value: &Value, streaming: bool) -> Result<Vec<StreamEvent>> {
        let mut events = Vec::new();
        let choice = &value["choices"][0];
        let delta = if streaming {
            &choice["delta"]
        } else {
            &choice["message"]
        };
        if !streaming {
            ensure!(delta.is_object(), "Model returned no assistant message");
        }
        if let Some(text) = delta["reasoning_content"]
            .as_str()
            .or_else(|| delta["reasoning"].as_str())
        {
            events.push(StreamEvent::Reasoning(text.into()));
        }
        let mut standard = if delta.is_null() {
            json!({})
        } else {
            delta.clone()
        };
        if let Some(calls) = standard["tool_calls"].as_array_mut() {
            for (position, call) in calls.iter_mut().enumerate() {
                if call.get("index").is_none() {
                    call["index"] = json!(position);
                }
            }
        }
        let standard: async_openai::types::chat::ChatCompletionStreamResponseDelta =
            serde_json::from_value(standard)
                .map_err(|_| anyhow::anyhow!("Invalid model assistant delta or tool call"))?;
        ensure!(
            standard
                .role
                .is_none_or(|role| role == async_openai::types::chat::Role::Assistant),
            "Invalid model assistant role"
        );
        if let Some(text) = standard.content.or(standard.refusal) {
            events.push(StreamEvent::Text(text));
        }
        for call in standard.tool_calls.into_iter().flatten() {
            let index = call.index as usize;
            ensure!(index < 128, "Too many tool calls");
            let (name, arguments) = call
                .function
                .map(|function| {
                    (
                        function.name.unwrap_or_default(),
                        function.arguments.unwrap_or_default(),
                    )
                })
                .unwrap_or_default();
            events.push(StreamEvent::ToolCall {
                index,
                id: call.id.unwrap_or_default(),
                name,
                arguments,
            });
        }
        // Never silently accept a legacy function_call in a tool-free title/summary.
        if delta["function_call"].is_object() {
            events.push(StreamEvent::ToolCall {
                index: 0,
                name: delta["function_call"]["name"]
                    .as_str()
                    .unwrap_or_default()
                    .into(),
                id: String::new(),
                arguments: delta["function_call"]["arguments"]
                    .as_str()
                    .unwrap_or_default()
                    .into(),
            });
        }
        if let Some(usage) = value.get("usage").filter(|usage| usage.is_object()) {
            events.push(StreamEvent::Usage(Usage {
                input_tokens: usage["prompt_tokens"].as_u64(),
                output_tokens: usage["completion_tokens"].as_u64(),
                total_tokens: usage["total_tokens"].as_u64(),
                cached_input_tokens: usage["prompt_tokens_details"]["cached_tokens"].as_u64(),
                reasoning_tokens: usage["completion_tokens_details"]["reasoning_tokens"].as_u64(),
            }));
        }
        if !choice["finish_reason"].is_null() {
            let reason = choice["finish_reason"]
                .as_str()
                .filter(|reason| !reason.is_empty())
                .context("Invalid model finish reason")?;
            events.push(StreamEvent::Finish(FinishReason::from_wire(reason)));
        }
        Ok(events)
    }
}
impl StreamDecoder for ChatDecoder {
    fn decode(&mut self, value: Value) -> Result<Vec<StreamEvent>> {
        let events = Self::delta(&value, true)?;
        ensure!(
            !self.completed
                || events
                    .iter()
                    .all(|event| matches!(event, StreamEvent::Usage(_))),
            "Model emitted output after completion"
        );
        self.completed |= events
            .iter()
            .any(|event| matches!(event, StreamEvent::Finish(_)));
        Ok(events)
    }
    fn response(&mut self, value: Value) -> Result<Vec<StreamEvent>> {
        let events = Self::delta(&value, false)?;
        self.completed = events
            .iter()
            .any(|event| matches!(event, StreamEvent::Finish(_)));
        Ok(events)
    }
    fn finish(&mut self) -> Result<()> {
        ensure!(self.completed, "Model stream ended before completion");
        Ok(())
    }
}
