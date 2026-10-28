//! Version 3 disk codec. Runtime fields are projections, not additional records.
//! Native JSON is encoded reversibly; Rig still owns all provider replay rules.
use super::{ContextUsage, Message, Session, SessionRecord, ToolCall};
use crate::core::{
    compaction::{CheckpointRecord, ContextCheckpoint},
    model::{ProviderState, Usage},
};
use anyhow::{Context, Result, bail, ensure};
use rig_core::message::{AssistantContent, AssistantMessage};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::HashMap, hash::BuildHasher};

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StoredSession {
    payloads: Vec<String>,
    record: SessionRecord<StoredMessage, CheckpointRecord<ContextEntry>>,
}

/// Indices are local to a snapshot. A fresh encoder collects only live payloads.
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
struct Payload(usize);

// An object node adds three JSON containers (tag, entries, key/value pair).
// Bound inline codec depth and literal depth separately, leaving room for the
// session/checkpoint envelopes within serde_json's 128-level reader limit.
const MAX_INLINE_DEPTH: usize = 24;

#[derive(Default)]
struct Encoder {
    payloads: Vec<String>,
    indices: HashMap<u64, Vec<usize>>,
}
impl Encoder {
    fn text(&mut self, text: &str) -> Payload {
        let hash = self.indices.hasher().hash_one(text);
        if let Some(indices) = self.indices.get(&hash)
            && let Some(index) = indices.iter().find(|index| self.payloads[**index] == text)
        {
            return Payload(*index);
        }
        let index = self.payloads.len();
        self.payloads.push(text.into());
        self.indices.entry(hash).or_default().push(index);
        Payload(index)
    }
    fn value(&mut self, value: &Value) -> EncodedValue {
        self.value_at_depth(value, 0)
    }
    fn value_at_depth(&mut self, value: &Value, depth: usize) -> EncodedValue {
        if depth >= MAX_INLINE_DEPTH || exceeds_inline_depth(value, MAX_INLINE_DEPTH) {
            return EncodedValue::Json(self.text(&value.to_string()));
        }
        // Numeric/boolean JSON subtrees need no references. Keep them compact
        // rather than wrapping every number in its own codec node.
        if !contains_string(value) {
            return EncodedValue::Literal(value.clone());
        }
        match value {
            Value::String(text) => {
                // Tool arguments often occur as both JSON and a JSON string in
                // native items. Share their leaves without normalizing bytes.
                if let Ok(parsed @ (Value::Object(_) | Value::Array(_))) =
                    serde_json::from_str::<Value>(text)
                    && contains_string(&parsed)
                    && serde_json::to_string(&parsed).ok().as_deref() == Some(text)
                {
                    return EncodedValue::JsonString(Box::new(
                        self.value_at_depth(&parsed, depth + 1),
                    ));
                }
                EncodedValue::Ref(self.text(text))
            }
            Value::Array(values) => EncodedValue::Array(
                values
                    .iter()
                    .map(|value| self.value_at_depth(value, depth + 1))
                    .collect(),
            ),
            Value::Object(values) => EncodedValue::Object(
                values
                    .iter()
                    .map(|(key, value)| (key.clone(), self.value_at_depth(value, depth + 1)))
                    .collect(),
            ),
            primitive => EncodedValue::Literal(primitive.clone()),
        }
    }
}

fn exceeds_inline_depth(value: &Value, remaining: usize) -> bool {
    match value {
        Value::Array(values) => {
            remaining == 0
                || values
                    .iter()
                    .any(|value| exceeds_inline_depth(value, remaining - 1))
        }
        Value::Object(values) => {
            remaining == 0
                || values
                    .values()
                    .any(|value| exceeds_inline_depth(value, remaining - 1))
        }
        _ => false,
    }
}

fn contains_string(value: &Value) -> bool {
    match value {
        Value::String(_) => true,
        Value::Array(values) => values.iter().any(contains_string),
        Value::Object(values) => values.values().any(contains_string),
        _ => false,
    }
}

/// Explicit tags prevent a provider's literal {"ref": 1} from becoming a reference.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
enum EncodedValue {
    Literal(Value),
    Ref(Payload),
    // Deep subtrees retain their JSON value without expanding disk nesting.
    Json(Payload),
    Array(Vec<EncodedValue>),
    Object(Vec<(String, EncodedValue)>),
    JsonString(Box<EncodedValue>),
}
impl Payload {
    fn decode(self, payloads: &[String]) -> Result<String> {
        payloads
            .get(self.0)
            .cloned()
            .context("Invalid session payload reference")
    }
}
impl EncodedValue {
    fn decode(self, payloads: &[String]) -> Result<Value> {
        Ok(match self {
            Self::Literal(value) => {
                ensure!(
                    !contains_string(&value),
                    "Invalid literal in session payload"
                );
                value
            }
            Self::Ref(reference) => Value::String(reference.decode(payloads)?),
            Self::Json(reference) => serde_json::from_str(&reference.decode(payloads)?)
                .context("Invalid JSON session payload")?,
            Self::Array(values) => Value::Array(
                values
                    .into_iter()
                    .map(|value| value.decode(payloads))
                    .collect::<Result<_>>()?,
            ),
            Self::Object(values) => {
                let mut object = serde_json::Map::new();
                for (key, value) in values {
                    ensure!(
                        object.insert(key, value.decode(payloads)?).is_none(),
                        "Duplicate key in stored native object"
                    );
                }
                Value::Object(object)
            }
            Self::JsonString(value) => {
                Value::String(serde_json::to_string(&value.decode(payloads)?)?)
            }
        })
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Metadata {
    id: String,
    started_at: u64,
    finished_at: Option<u64>,
    reasoning_started_at: Option<u64>,
    reasoning_finished_at: Option<u64>,
    tokens: Option<u64>,
    context_usage: Option<ContextUsage>,
    usage: Option<Usage>,
}
impl Metadata {
    fn encode(message: &Message) -> Self {
        Self {
            id: message.id.clone(),
            started_at: message.started_at,
            finished_at: message.finished_at,
            reasoning_started_at: message.reasoning_started_at,
            reasoning_finished_at: message.reasoning_finished_at,
            tokens: message.tokens,
            context_usage: message.context_usage.clone(),
            usage: message.usage.clone(),
        }
    }
    fn decode(self) -> Message {
        Message {
            id: self.id,
            started_at: self.started_at,
            finished_at: self.finished_at,
            reasoning_started_at: self.reasoning_started_at,
            reasoning_finished_at: self.reasoning_finished_at,
            tokens: self.tokens,
            context_usage: self.context_usage,
            usage: self.usage,
            ..Message::default()
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredMessage {
    metadata: Metadata,
    body: Body,
}
#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "role", rename_all = "snake_case", deny_unknown_fields)]
enum Body {
    User {
        text: Payload,
        display_text: Option<Payload>,
        images: EncodedValue,
    },
    Assistant {
        content: AssistantBody,
        #[serde(skip_serializing_if = "Option::is_none")]
        images: Option<EncodedValue>,
        #[serde(skip_serializing_if = "Option::is_none")]
        display_text: Option<Payload>,
    },
    Tool {
        call_id: String,
        name: String,
        text: Payload,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        line_ranges: Vec<(usize, usize)>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file_preview: Option<EncodedValue>,
        structured: Option<EncodedValue>,
        images: EncodedValue,
        is_error: bool,
    },
}
#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum AssistantBody {
    Canonical {
        text: Payload,
        reasoning: Payload,
        calls: Vec<StoredCall>,
    },
    Native {
        protocol: String,
        model: String,
        source: String,
        head: EncodedValue,
        // Only actual differences (including interrupted event delivery) are
        // stored. Ordinary finalized messages have no flattened body at all.
        #[serde(skip_serializing_if = "Option::is_none")]
        view: Option<AssistantView>,
    },
}
#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct AssistantView {
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<Payload>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning: Option<Payload>,
    #[serde(skip_serializing_if = "Option::is_none")]
    calls: Option<Vec<StoredCall>>,
}
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredCall {
    id: String,
    name: String,
    arguments: EncodedValue,
}
impl StoredCall {
    fn encode(call: &ToolCall, encoder: &mut Encoder) -> Self {
        Self {
            id: call.id.clone(),
            name: call.name.clone(),
            arguments: encoder.value(&Value::String(call.arguments.clone())),
        }
    }
    fn decode(self, payloads: &[String]) -> Result<ToolCall> {
        let arguments = self.arguments.decode(payloads)?;
        Ok(ToolCall {
            id: self.id,
            name: self.name,
            arguments: arguments
                .as_str()
                .context("Invalid stored tool arguments")?
                .into(),
        })
    }
}

fn assistant_view(head: &AssistantMessage) -> Result<(String, String, Vec<ToolCall>)> {
    let text = head
        .content
        .iter()
        .filter_map(|part| match part {
            AssistantContent::Text(text) => Some(text.text.as_str()),
            _ => None,
        })
        .collect();
    let reasoning = head
        .content
        .iter()
        .filter_map(|part| match part {
            AssistantContent::Reasoning(reasoning) => Some(reasoning.text.as_str()),
            _ => None,
        })
        .collect();
    let calls = head
        .tool_calls()
        .map(|call| {
            Ok(ToolCall {
                id: call.id.to_string(),
                name: call.function.name.to_string(),
                arguments: serde_json::to_string(&call.function.arguments)?,
            })
        })
        .collect::<Result<_>>()?;
    Ok((text, reasoning, calls))
}

impl StoredMessage {
    fn encode(message: &Message, encoder: &mut Encoder) -> Result<Self> {
        let images = |encoder: &mut Encoder| encoder.value(&Value::Array(message.images.clone()));
        let body = match message.role.as_str() {
            "user" => Body::User {
                text: encoder.text(&message.text),
                display_text: message
                    .display_text
                    .as_deref()
                    .map(|text| encoder.text(text)),
                images: images(encoder),
            },
            "tool" => Body::Tool {
                call_id: message.tool_call_id.clone(),
                name: message.tool_name.clone(),
                text: encoder.text(&message.text),
                line_ranges: message.tool_line_ranges.clone(),
                file_preview: message
                    .tool_file_preview
                    .as_ref()
                    .map(|preview| serde_json::to_value(preview).map(|value| encoder.value(&value)))
                    .transpose()?,
                structured: message
                    .structured
                    .as_ref()
                    .map(|value| encoder.value(value)),
                images: images(encoder),
                is_error: message.is_error,
            },
            "assistant" => {
                let content = if let Some(state) = &message.provider_state {
                    ensure!(
                        state.format_version == 1 && state.items.len() == 1,
                        "Unsupported provider state; start a new session"
                    );
                    let head: AssistantMessage = serde_json::from_value(state.items[0].clone())
                        .context("Invalid provider state")?;
                    let (text, reasoning, calls) = assistant_view(&head)?;
                    let view = AssistantView {
                        text: (message.text != text).then(|| encoder.text(&message.text)),
                        reasoning: (message.reasoning != reasoning)
                            .then(|| encoder.text(&message.reasoning)),
                        calls: (message.calls != calls).then(|| {
                            message
                                .calls
                                .iter()
                                .map(|call| StoredCall::encode(call, encoder))
                                .collect()
                        }),
                    };
                    let view =
                        (view.text.is_some() || view.reasoning.is_some() || view.calls.is_some())
                            .then_some(view);
                    AssistantBody::Native {
                        protocol: state.protocol.clone(),
                        model: state.model.clone(),
                        source: state.source.clone(),
                        head: encoder.value(&state.items[0]),
                        view,
                    }
                } else {
                    AssistantBody::Canonical {
                        text: encoder.text(&message.text),
                        reasoning: encoder.text(&message.reasoning),
                        calls: message
                            .calls
                            .iter()
                            .map(|call| StoredCall::encode(call, encoder))
                            .collect(),
                    }
                };
                Body::Assistant {
                    content,
                    images: (!message.images.is_empty()).then(|| images(encoder)),
                    display_text: message
                        .display_text
                        .as_deref()
                        .map(|text| encoder.text(text)),
                }
            }
            role => bail!("Unsupported session message role: {role}"),
        };
        Ok(Self {
            metadata: Metadata::encode(message),
            body,
        })
    }
    fn decode(self, payloads: &[String]) -> Result<Message> {
        let mut message = self.metadata.decode();
        match self.body {
            Body::User {
                text,
                display_text,
                images,
            } => {
                message.role = "user".into();
                message.text = text.decode(payloads)?;
                message.display_text =
                    display_text.map(|text| text.decode(payloads)).transpose()?;
                message.images = decode_images(images, payloads)?;
            }
            Body::Tool {
                call_id,
                name,
                text,
                line_ranges,
                file_preview,
                structured,
                images,
                is_error,
            } => {
                message.role = "tool".into();
                message.tool_call_id = call_id;
                message.tool_name = name;
                message.tool_line_ranges = line_ranges;
                message.tool_file_preview = file_preview
                    .map(|value| {
                        value
                            .decode(payloads)
                            .and_then(|value| Ok(serde_json::from_value(value)?))
                    })
                    .transpose()?;
                message.text = text.decode(payloads)?;
                message.structured = structured.map(|value| value.decode(payloads)).transpose()?;
                message.images = decode_images(images, payloads)?;
                message.is_error = is_error;
            }
            Body::Assistant {
                content,
                images,
                display_text,
            } => {
                message.role = "assistant".into();
                message.images = images
                    .map(|images| decode_images(images, payloads))
                    .transpose()?
                    .unwrap_or_default();
                message.display_text =
                    display_text.map(|text| text.decode(payloads)).transpose()?;
                match content {
                    AssistantBody::Canonical {
                        text,
                        reasoning,
                        calls,
                    } => {
                        message.text = text.decode(payloads)?;
                        message.reasoning = reasoning.decode(payloads)?;
                        message.calls = calls
                            .into_iter()
                            .map(|call| call.decode(payloads))
                            .collect::<Result<_>>()?;
                    }
                    AssistantBody::Native {
                        protocol,
                        model,
                        source,
                        head,
                        view,
                    } => {
                        let head = head.decode(payloads)?;
                        let typed: AssistantMessage = serde_json::from_value(head.clone())
                            .context("Invalid stored assistant head")?;
                        (message.text, message.reasoning, message.calls) = assistant_view(&typed)?;
                        if let Some(view) = view {
                            if let Some(text) = view.text {
                                message.text = text.decode(payloads)?;
                            }
                            if let Some(reasoning) = view.reasoning {
                                message.reasoning = reasoning.decode(payloads)?;
                            }
                            if let Some(calls) = view.calls {
                                message.calls = calls
                                    .into_iter()
                                    .map(|call| call.decode(payloads))
                                    .collect::<Result<_>>()?;
                            }
                        }
                        message.provider_state = Some(ProviderState {
                            format_version: 1,
                            protocol,
                            model,
                            source,
                            items: vec![head],
                        });
                    }
                }
            }
        }
        Ok(message)
    }
}
fn decode_images(images: EncodedValue, payloads: &[String]) -> Result<Vec<Value>> {
    match images.decode(payloads)? {
        Value::Array(images) => Ok(images),
        _ => bail!("Invalid stored images"),
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum ContextEntry {
    UserRef {
        message_id: String,
        metadata: Metadata,
        #[serde(skip_serializing_if = "Option::is_none")]
        text: Option<Payload>,
        #[serde(skip_serializing_if = "Option::is_none")]
        images: Option<EncodedValue>,
        display_text: Option<Payload>,
    },
    New {
        message: StoredMessage,
    },
}
impl ContextEntry {
    fn encode(
        message: &Message,
        history: &HashMap<&str, &Message>,
        encoder: &mut Encoder,
    ) -> Result<Self> {
        if message.role == "user"
            && let Some(original) = history.get(message.id.as_str())
        {
            ensure!(original.role == "user", "Invalid checkpoint user reference");
            return Ok(Self::UserRef {
                message_id: message.id.clone(),
                metadata: Metadata::encode(message),
                text: (message.text != original.text).then(|| encoder.text(&message.text)),
                images: (message.images != original.images)
                    .then(|| encoder.value(&Value::Array(message.images.clone()))),
                display_text: message
                    .display_text
                    .as_deref()
                    .map(|text| encoder.text(text)),
            });
        }
        Ok(Self::New {
            message: StoredMessage::encode(message, encoder)?,
        })
    }
    fn decode(self, history: &HashMap<&str, &Message>, payloads: &[String]) -> Result<Message> {
        match self {
            Self::New { message } => message.decode(payloads),
            Self::UserRef {
                message_id,
                metadata,
                text,
                images,
                display_text,
            } => {
                let original = history
                    .get(message_id.as_str())
                    .context("Missing checkpoint message reference")?;
                ensure!(
                    original.role == "user" && metadata.id == message_id,
                    "Invalid checkpoint user reference"
                );
                let mut message = metadata.decode();
                message.role = "user".into();
                message.text = text
                    .map(|text| text.decode(payloads))
                    .transpose()?
                    .unwrap_or_else(|| original.text.clone());
                message.images = images
                    .map(|images| decode_images(images, payloads))
                    .transpose()?
                    .unwrap_or_else(|| original.images.clone());
                message.display_text =
                    display_text.map(|text| text.decode(payloads)).transpose()?;
                Ok(message)
            }
        }
    }
}

impl StoredSession {
    pub(super) fn encode(mut session: Session) -> Result<Self> {
        let mut encoder = Encoder::default();
        let messages = session
            .messages
            .iter()
            .map(|message| StoredMessage::encode(message, &mut encoder))
            .collect::<Result<Vec<_>>>()?;
        let mut checkpoints = Vec::with_capacity(session.checkpoints.len());
        for checkpoint in std::mem::take(&mut session.checkpoints) {
            let boundary = checkpoint.boundary(&session)?;
            let history = session
                .messages
                .iter()
                .take(boundary)
                .map(|message| (message.id.as_str(), message))
                .collect();
            let replacement = checkpoint
                .replacement
                .iter()
                .map(|message| ContextEntry::encode(message, &history, &mut encoder))
                .collect::<Result<_>>()?;
            checkpoints.push(checkpoint.with_replacement(replacement));
        }
        Ok(Self {
            payloads: encoder.payloads,
            record: session.with_history(messages, checkpoints),
        })
    }
    pub(super) fn decode(mut self) -> Result<Session> {
        let messages = std::mem::take(&mut self.record.messages)
            .into_unique()
            .map(|message| message?.decode(&self.payloads))
            .collect::<Result<Vec<_>>>()?;
        let mut checkpoints: Vec<ContextCheckpoint> =
            Vec::with_capacity(self.record.checkpoints.len());
        for checkpoint in std::mem::take(&mut self.record.checkpoints) {
            let boundary = messages
                .iter()
                .position(|message| message.id == checkpoint.covers_through_message_id)
                .context("Invalid checkpoint message boundary")?
                + 1;
            let history = messages[..boundary]
                .iter()
                .map(|message| (message.id.as_str(), message))
                .collect();
            let replacement = checkpoint
                .replacement
                .into_iter()
                .map(|entry| entry.decode(&history, &self.payloads))
                .collect::<Result<_>>()?;
            // Move the metadata after taking the entries without cloning payloads.
            checkpoints.push(CheckpointRecord {
                replacement,
                format_version: checkpoint.format_version,
                id: checkpoint.id,
                generation: checkpoint.generation,
                created_at: checkpoint.created_at,
                strategy: checkpoint.strategy,
                source: checkpoint.source,
                covers_through_message_id: checkpoint.covers_through_message_id,
                estimated_context_tokens: checkpoint.estimated_context_tokens,
                reference_context_revision: checkpoint.reference_context_revision,
                reference_commit: checkpoint.reference_commit,
            });
        }
        Ok(self.record.with_history(messages, checkpoints))
    }
}

impl<M, C> SessionRecord<M, C> {
    fn with_history<N, D>(self, messages: Vec<N>, checkpoints: Vec<D>) -> SessionRecord<N, D> {
        SessionRecord {
            messages: messages.into(),
            checkpoints,
            id: self.id,
            parent_session_id: self.parent_session_id,
            collaboration_task: self.collaboration_task,
            subagent_turn: self.subagent_turn,
            subagent_turn_start: self.subagent_turn_start,
            cwd: self.cwd,
            owner: self.owner,
            worktree_identity: self.worktree_identity,
            git_branch: self.git_branch,
            workspace_changes: self.workspace_changes,
            worktree_attempt: self.worktree_attempt,
            restored_input: self.restored_input,
            provider: self.provider,
            model: self.model,
            thinking_level: self.thinking_level,
            title: self.title,
            instructions: self.instructions,
            initial_instructions: self.initial_instructions,
            initial_workspace: self.initial_workspace,
            initial_mcp_catalog: self.initial_mcp_catalog,
            initial_tools: self.initial_tools,
            context_changes: self.context_changes,
            collaboration_review_notice: self.collaboration_review_notice,
            summary: self.summary,
            first_kept: self.first_kept,
            compaction_details: self.compaction_details,
            context_generation: self.context_generation,
            notices: self.notices,
            projection: super::projection::Projection::default(),
        }
    }
}
impl<M> CheckpointRecord<M> {
    fn with_replacement<N>(self, replacement: Vec<N>) -> CheckpointRecord<N> {
        CheckpointRecord {
            replacement,
            format_version: self.format_version,
            id: self.id,
            generation: self.generation,
            created_at: self.created_at,
            strategy: self.strategy,
            source: self.source,
            covers_through_message_id: self.covers_through_message_id,
            estimated_context_tokens: self.estimated_context_tokens,
            reference_context_revision: self.reference_context_revision,
            reference_commit: self.reference_commit,
        }
    }
}

#[cfg(test)]
mod tests;
