//! Standard OpenAI Responses. Native output items are retained as opaque state,
//! but emitted events and tool arguments use the application-independent model.
use super::{protocol::*, transport::EVENT_LIMIT, types::*};
use crate::core::registry::Declaration;
use crate::core::{config::Compat, session::ToolCall};
use crate::logging::{Level, log};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

#[path = "responses_request.rs"]
mod request_builder;

pub const API: &str = "openai-responses";
pub struct Responses;
impl ProtocolAdapter for Responses {
    fn id(&self) -> &'static str {
        API
    }
    fn endpoint(&self, provider: &crate::core::config::Provider) -> Result<reqwest::Url> {
        super::adapter::endpoint(&provider.base_url, "/responses")
    }
    fn capabilities(&self, compat: &Compat) -> Capabilities {
        Capabilities {
            grammar_tools: compat.supports_open_ai_grammar_tools == Some(true),
            additional_tools: compat.supports_additional_tools == Some(true),
            tool_search: compat.supports_tool_search == Some(true),
            context_updates: compat.supports_mid_convo_system_messages == Some(true),
            replay: true,
        }
    }
    fn prepare(
        &self,
        request: &CompletionRequest,
        context: &DecoderOptions,
    ) -> Result<PreparedRequest> {
        request_builder::build(request, context, self.capabilities(&request.compat))
    }
    fn decoder(&self, context: DecoderOptions) -> Box<dyn StreamDecoder> {
        Box::new(Decoder::new(context))
    }
}
#[derive(Default)]
struct Slot {
    item: Value,
    text: String,
    reasoning: String,
    arguments: String,
    tool_index: Option<usize>,
    summary_index: Option<u64>,
    done: bool,
    input_done: bool,
    custom: Option<CustomInput>,
}
struct CustomInput {
    input: String,
    closed: bool,
}
pub(super) struct Decoder {
    slots: BTreeMap<usize, Slot>,
    tool_count: usize,
    context: DecoderOptions,
    finished: bool,
}
fn suffix(previous: &mut String, complete: &str) -> Result<String> {
    ensure!(
        complete.starts_with(previous.as_str()),
        "Inconsistent Responses output"
    );
    let delta = complete[previous.len()..].into();
    *previous = complete.into();
    Ok(delta)
}
fn tool_delta(index: usize, arguments: String) -> StreamEvent {
    StreamEvent::ToolCall {
        index,
        arguments,
        id: String::new(),
        name: String::new(),
    }
}
impl Decoder {
    pub(super) fn new(context: DecoderOptions) -> Self {
        Self {
            slots: BTreeMap::new(),
            tool_count: 0,
            context,
            finished: false,
        }
    }
    fn custom_input(slot: &mut Slot, input: &str, close: bool) -> Result<StreamEvent> {
        let custom = slot
            .custom
            .as_mut()
            .context("Missing Responses custom tool input")?;
        ensure!(input.len() <= EVENT_LIMIT, "Tool input too large");
        ensure!(
            input.starts_with(&custom.input) && (!custom.closed || input == custom.input),
            "Inconsistent Responses custom tool input"
        );
        let escaped = serde_json::to_string(&input[custom.input.len()..])?;
        let mut delta = escaped[1..escaped.len() - 1].to_owned();
        if close && !custom.closed {
            delta.push_str("\"}");
        }
        custom.input = input.into();
        custom.closed |= close;
        Ok(tool_delta(
            slot.tool_index.context("Missing Responses tool call")?,
            delta,
        ))
    }
    fn item(&mut self, index: usize, item: &Value, done: bool) -> Result<Vec<StreamEvent>> {
        ensure!(index < 1024, "Too many Responses output items");
        if item["type"] == "message" {
            ensure!(
                item["role"].is_null() || item["role"] == "assistant",
                "Invalid Responses assistant message role"
            );
        }
        if matches!(
            item["type"].as_str(),
            Some("function_call" | "custom_tool_call")
        ) {
            ensure!(!self.slots.iter().any(|(other, slot)| *other != index && slot.item["call_id"] == item["call_id"]), "Duplicate Responses tool call ID");
            if done {
                ensure!(
                    item[if item["type"] == "function_call" {
                        "arguments"
                    } else {
                        "input"
                    }]
                    .is_string(),
                    "Missing Responses tool input"
                );
            }
        }
        let slot = self.slots.entry(index).or_default();
        for key in ["type", "id", "call_id", "name"] {
            if let (Some(previous), Some(current)) = (slot.item.get(key), item.get(key)) {
                ensure!(
                    previous == current,
                    "Inconsistent Responses output item identity"
                );
            }
        }
        let mut events = Vec::new();
        match item["type"].as_str() {
            Some("function_call" | "custom_tool_call") => {
                if slot.tool_index.is_none() {
                    ensure!(self.tool_count < 128, "Too many tool calls");
                    let id = item["call_id"]
                        .as_str()
                        .filter(|id| !id.is_empty())
                        .context("Invalid Responses tool call")?;
                    let name = item["name"]
                        .as_str()
                        .filter(|name| !name.is_empty())
                        .context("Invalid Responses tool name")?;
                    let mut arguments = String::new();
                    if item["type"] == "custom_tool_call" {
                        let property = self
                            .context
                            .grammar_properties
                            .get(name)
                            .context("Undeclared Responses custom tool")?;
                        arguments = format!("{{{}:\"", serde_json::to_string(property)?);
                        slot.custom = Some(CustomInput {
                            input: String::new(),
                            closed: false,
                        });
                    }
                    slot.tool_index = Some(self.tool_count);
                    self.tool_count += 1;
                    events.push(StreamEvent::ToolCall {
                        index: slot.tool_index.unwrap(),
                        id: id.into(),
                        name: name.into(),
                        arguments,
                    });
                }
                if item["type"] == "custom_tool_call" {
                    let input = item["input"].as_str().unwrap_or_default();
                    if done || !input.is_empty() {
                        events.push(Self::custom_input(slot, input, done)?);
                    }
                } else if let Some(arguments) = item["arguments"]
                    .as_str()
                    .filter(|text| done || !text.is_empty())
                {
                    ensure!(arguments.len() <= EVENT_LIMIT, "Tool arguments too large");
                    ensure!(
                        !slot.input_done || arguments == slot.arguments,
                        "Tool arguments changed after completion"
                    );
                    events.push(tool_delta(
                        slot.tool_index.unwrap(),
                        suffix(&mut slot.arguments, arguments)?,
                    ));
                }
            }
            Some("message") if done => {
                let text = item["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|part| part["text"].as_str().or_else(|| part["refusal"].as_str()))
                    .collect::<String>();
                events.push(StreamEvent::Text(suffix(&mut slot.text, &text)?));
            }
            Some("reasoning") if done => {
                let parts = item["summary"]
                    .as_array()
                    .filter(|parts| !parts.is_empty())
                    .or_else(|| item["content"].as_array());
                let text = parts
                    .into_iter()
                    .flatten()
                    .filter_map(|part| part["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n\n");
                if !text.is_empty() {
                    events.push(StreamEvent::Reasoning(suffix(&mut slot.reasoning, &text)?));
                }
            }
            Some("message" | "reasoning") => {}
            _ => bail!("Unsupported Responses output item"),
        }
        let encrypted = slot.item.get("encrypted_content").cloned();
        let phase = slot.item.get("phase").cloned();
        slot.item = item.clone();
        if item["type"] == "message" {
            if slot.item["role"].is_null() {
                slot.item["role"] = json!("assistant");
            }
            if slot.item["phase"].is_null()
                && let Some(phase) = phase
            {
                slot.item["phase"] = phase;
            }
        }
        if item["type"] == "reasoning"
            && slot.item["encrypted_content"].is_null()
            && let Some(encrypted) = encrypted
        {
            slot.item["encrypted_content"] = encrypted;
        }
        slot.input_done |= done;
        slot.done |= done;
        Ok(events)
    }
    fn completion_diagnostics(&self, kind: &str, response: &Value) -> Value {
        // Whitelist structural fields: never log text, arguments or encrypted reasoning.
        let metadata = |index: usize, item: &Value| {
            json!({
                "index": index,
                "type": item["type"].as_str(),
                "id": item["id"].as_str(),
                "callId": item["call_id"].as_str(),
                "status": item["status"].as_str(),
            })
        };
        let final_entries = response["output"].as_array();
        json!({
            "protocol": self.context.protocol,
            "model": self.context.model,
            "eventType": kind,
            "responseId": response["id"].as_str(),
            "responseStatus": response["status"].as_str(),
            "receivedCount": self.slots.len(),
            "receivedMaxIndex": self.slots.keys().next_back(),
            "finalCount": final_entries.map(Vec::len),
            "receivedEntries": self.slots.iter().take(64).map(|(index, slot)| {
                let mut entry = metadata(*index, &slot.item);
                entry["done"] = json!(slot.done);
                entry
            }).collect::<Vec<_>>(),
            "finalEntries": final_entries.into_iter().flatten().take(64)
                .enumerate().map(|(index, item)| metadata(index, item)).collect::<Vec<_>>(),
        })
    }
    fn index(value: &Value) -> Result<usize> {
        Ok(usize::try_from(
            value["output_index"]
                .as_u64()
                .context("Missing Responses output index")?,
        )?)
    }
}
impl StreamDecoder for Decoder {
    fn decode(&mut self, event: Value) -> Result<Vec<StreamEvent>> {
        ensure!(!self.finished, "Responses stream already completed");
        let kind = event["type"]
            .as_str()
            .context("Invalid Responses event type")?;
        match kind {
            "error" | "response.failed" => bail!("Model API returned a Responses stream error"),
            "response.output_item.added" | "response.output_item.done" => self.item(
                Self::index(&event)?,
                &event["item"],
                kind.ends_with(".done"),
            ),
            "response.output_text.delta"
            | "response.refusal.delta"
            | "response.reasoning_summary_text.delta"
            | "response.reasoning_text.delta"
            | "response.function_call_arguments.delta" => {
                let slot = self
                    .slots
                    .get_mut(&Self::index(&event)?)
                    .context("Missing Responses output item")?;
                ensure!(!slot.done, "Responses output item already completed");
                let delta = event["delta"].as_str().context("Invalid Responses delta")?;
                let result = match kind {
                    "response.function_call_arguments.delta" => {
                        ensure!(
                            slot.item["type"] == "function_call" && !slot.input_done,
                            "Invalid Responses function argument delta"
                        );
                        slot.arguments.push_str(delta);
                        ensure!(
                            slot.arguments.len() <= EVENT_LIMIT,
                            "Tool arguments too large"
                        );
                        tool_delta(
                            slot.tool_index.context("Missing Responses tool call")?,
                            delta.into(),
                        )
                    }
                    "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                        ensure!(
                            slot.item["type"] == "reasoning",
                            "Invalid Responses reasoning delta"
                        );
                        let part = event["summary_index"]
                            .as_u64()
                            .or_else(|| event["content_index"].as_u64())
                            .unwrap_or(0);
                        let separator = slot.summary_index.is_some_and(|previous| previous != part);
                        slot.summary_index = Some(part);
                        let delta = if separator {
                            format!("\n\n{delta}")
                        } else {
                            delta.into()
                        };
                        slot.reasoning.push_str(&delta);
                        StreamEvent::Reasoning(delta)
                    }
                    _ => {
                        ensure!(
                            slot.item["type"] == "message",
                            "Invalid Responses message delta"
                        );
                        slot.text.push_str(delta);
                        StreamEvent::Text(delta.into())
                    }
                };
                Ok(vec![result])
            }
            "response.custom_tool_call_input.delta" | "response.custom_tool_call_input.done" => {
                let slot = self
                    .slots
                    .get_mut(&Self::index(&event)?)
                    .context("Missing Responses output item")?;
                let close = kind.ends_with(".done");
                ensure!(
                    close || (!slot.done && !slot.input_done),
                    "Custom tool input already completed"
                );
                slot.input_done |= close;
                let input = if close {
                    event["input"]
                        .as_str()
                        .context("Invalid Responses custom input")?
                        .into()
                } else {
                    format!(
                        "{}{}",
                        slot.custom
                            .as_ref()
                            .context("Missing Responses custom input")?
                            .input,
                        event["delta"]
                            .as_str()
                            .context("Invalid Responses custom delta")?
                    )
                };
                Ok(vec![Self::custom_input(slot, &input, close)?])
            }
            "response.function_call_arguments.done" => {
                let slot = self
                    .slots
                    .get_mut(&Self::index(&event)?)
                    .context("Missing Responses output item")?;
                ensure!(
                    slot.item["type"] == "function_call",
                    "Invalid Responses function arguments"
                );
                let arguments = event["arguments"]
                    .as_str()
                    .context("Invalid Responses arguments")?;
                ensure!(
                    !slot.input_done || arguments == slot.arguments,
                    "Tool arguments changed after completion"
                );
                slot.input_done = true;
                ensure!(arguments.len() <= EVENT_LIMIT, "Tool arguments too large");
                Ok(vec![tool_delta(
                    slot.tool_index.context("Missing Responses tool call")?,
                    suffix(&mut slot.arguments, arguments)?,
                )])
            }
            "response.done" | "response.completed" | "response.incomplete" => {
                let response = &event["response"];
                ensure!(
                    response["error"].is_null(),
                    "Model API returned a Responses error"
                );
                let mut reason = match response["status"].as_str() {
                    Some("completed") if kind != "response.incomplete" => FinishReason::Stop,
                    Some("incomplete")
                        if response["incomplete_details"]["reason"] == "content_filter" =>
                    {
                        FinishReason::ContentFilter
                    }
                    Some("incomplete")
                        if response["incomplete_details"]["reason"] == "max_output_tokens" =>
                    {
                        FinishReason::Length
                    }
                    Some("incomplete") => FinishReason::Other("incomplete".into()),
                    _ => bail!("Responses response did not complete normally"),
                };
                let mut events = Vec::new();
                if let Some(items) = response["output"].as_array() {
                    // Some gateways send an empty final output array after streaming every item.
                    // Trust only finalized items with contiguous indices, never a partial array.
                    let finalized_stream =
                        items.is_empty()
                            && !self.slots.is_empty()
                            && self.slots.iter().enumerate().all(
                                |(index, (output_index, slot))| index == *output_index && slot.done,
                            );
                    let complete = !reason.is_success()
                        || finalized_stream
                        || self.slots.keys().all(|index| *index < items.len());
                    if !complete {
                        log(
                            Level::Warn,
                            "Responses completion output mismatch",
                            self.completion_diagnostics(kind, response),
                        );
                    }
                    ensure!(complete, "Responses completion omitted output items");
                    for (index, item) in items.iter().enumerate() {
                        events.extend(self.item(index, item, true)?);
                    }
                }
                if reason.is_success() {
                    ensure!(
                        self.slots.values().all(|slot| slot.done),
                        "Responses response contains unfinished output items"
                    );
                    if self.tool_count > 0 {
                        reason = FinishReason::ToolCalls;
                    }
                    events.push(StreamEvent::State(ProviderState {
                        protocol: self.context.protocol.clone(),
                        model: self.context.model.clone(),
                        source: self.context.source.clone(),
                        items: self.slots.values().map(|slot| slot.item.clone()).collect(),
                    }));
                }
                let usage = &response["usage"];
                if usage.is_object() {
                    events.push(StreamEvent::Usage(Usage {
                        input_tokens: usage["input_tokens"].as_u64(),
                        output_tokens: usage["output_tokens"].as_u64(),
                        total_tokens: usage["total_tokens"].as_u64(),
                        cached_input_tokens: usage["input_tokens_details"]["cached_tokens"]
                            .as_u64(),
                        reasoning_tokens: usage["output_tokens_details"]["reasoning_tokens"]
                            .as_u64(),
                    }));
                }
                events.push(StreamEvent::Finish(reason));
                self.finished = true;
                Ok(events)
            }
            _ => Ok(vec![]), // Ignore additive transport/diagnostic events, not output items.
        }
    }
    fn response(&mut self, value: Value) -> Result<Vec<StreamEvent>> {
        self.decode(json!({"type":"response.completed","response":value}))
    }
    fn finish(&mut self) -> Result<()> {
        ensure!(self.finished, "Model stream ended before completion");
        Ok(())
    }
    fn terminal(&self) -> bool {
        self.finished
    }
}

#[cfg(test)]
use super::protocol::source;
#[cfg(test)]
use crate::core::{
    config::{Provider, Selection},
    session::{Message, Session},
};
#[cfg(test)]
impl Default for Decoder {
    fn default() -> Self {
        Self::new(DecoderOptions::default())
    }
}
#[cfg(test)]
impl Decoder {
    fn event(
        &mut self,
        event: Value,
        model: &str,
        provider: &Provider,
    ) -> Result<Vec<StreamEvent>> {
        self.context.protocol = provider.api.clone();
        self.context.model = model.into();
        self.context.source = source(provider);
        self.decode(event)
    }
}
#[cfg(test)]
#[path = "responses_edge_test.rs"]
mod edge_tests;
#[cfg(test)]
#[path = "../model_features_test.rs"]
mod feature_tests;
#[cfg(test)]
#[path = "../model_responses_test.rs"]
mod tests;
