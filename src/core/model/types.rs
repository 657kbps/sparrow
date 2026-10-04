//! Protocol-neutral input and output. No HTTP paths or provider wire envelopes belong here.
use crate::core::{
    config::{Compat, Provider, Selection},
    registry::Declaration,
    session::{Message, ToolCall},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ProviderState {
    pub protocol: String,
    pub model: String,
    // A fingerprint, never a persisted URL, API key or authorization header.
    pub source: String,
    pub items: Vec<Value>,
}
#[derive(Clone, Debug, Serialize)]
pub enum Content {
    Text(String),
    Image { url: String, detail: String },
}
#[derive(Clone, Debug, Serialize)]
pub enum Input {
    Instructions {
        text: String,
        added: Vec<Declaration>,
        removed: Vec<String>,
    },
    User(Vec<Content>),
    Assistant {
        text: String,
        reasoning: String,
        calls: Vec<ToolCall>,
        state: Option<ProviderState>,
    },
    ToolResult {
        id: String,
        text: String,
    },
}
#[derive(Clone, Debug)]
pub struct CompletionRequest {
    pub model: String,
    pub inputs: Vec<Input>,
    pub tools: Vec<Declaration>,
    pub max_output_tokens: u64,
    pub reasoning: Option<String>,
    pub compat: Compat,
    pub cache_key: Option<String>,
    // Explicit provider extensions, isolated from the neutral conversation.
    pub extensions: BTreeMap<String, Value>,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub total_tokens: Option<u64>,
    pub cached_input_tokens: Option<u64>,
    pub reasoning_tokens: Option<u64>,
}
impl Usage {
    pub fn merge(&mut self, latest: &Self) {
        self.input_tokens = latest.input_tokens.or(self.input_tokens);
        self.output_tokens = latest.output_tokens.or(self.output_tokens);
        self.total_tokens = latest.total_tokens.or(self.total_tokens);
        self.cached_input_tokens = latest.cached_input_tokens.or(self.cached_input_tokens);
        self.reasoning_tokens = latest.reasoning_tokens.or(self.reasoning_tokens);
    }
    pub fn total(&self) -> Option<u64> {
        self.total_tokens
            .or_else(|| Some(self.input_tokens?.saturating_add(self.output_tokens?)))
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FinishReason {
    Stop,
    ToolCalls,
    Length,
    ContentFilter,
    Other(String),
}
impl FinishReason {
    pub fn from_wire(value: &str) -> Self {
        match value {
            "stop" => Self::Stop,
            "tool_calls" => Self::ToolCalls,
            "length" => Self::Length,
            "content_filter" => Self::ContentFilter,
            value => Self::Other(value.into()),
        }
    }
    pub fn is_success(&self) -> bool {
        matches!(self, Self::Stop | Self::ToolCalls)
    }
    #[cfg(test)]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Stop => "stop",
            Self::ToolCalls => "tool_calls",
            Self::Length => "length",
            Self::ContentFilter => "content_filter",
            Self::Other(value) => value,
        }
    }
}
#[derive(Clone, Debug)]
pub enum StreamEvent {
    Text(String),
    Reasoning(String),
    ToolCall {
        index: usize,
        id: String,
        name: String,
        arguments: String,
    },
    Usage(Usage),
    State(ProviderState),
    Finish(FinishReason),
}
#[derive(Clone, Copy, Debug, Default)]
pub struct Capabilities {
    pub replay: bool,
    pub context_updates: bool,
    pub grammar_tools: bool,
    pub additional_tools: bool,
    pub tool_search: bool,
}
// Decoder configuration is not serialized into the HTTP request body.
#[derive(Clone, Debug, Default)]
pub struct DecoderOptions {
    pub grammar_properties: BTreeMap<String, String>,
    pub protocol: String,
    pub model: String,
    pub source: String,
}
#[derive(Clone, Debug)]
pub struct PreparedRequest {
    pub protocol: &'static str,
    pub model: String,
    pub body: Value,
    pub decoder: DecoderOptions,
}

impl Input {
    pub fn instructions(text: String) -> Self {
        Self::Instructions {
            text,
            added: Vec::new(),
            removed: Vec::new(),
        }
    }
    pub fn user(text: String) -> Self {
        Self::User(vec![Content::Text(text)])
    }
    pub fn from_message(message: &Message) -> Self {
        match message.role.as_str() {
            "assistant" => Self::Assistant {
                text: message.text.clone(),
                reasoning: message.reasoning.clone(),
                calls: message.calls.clone(),
                state: message.provider_state.clone(),
            },
            "tool" => Self::ToolResult {
                id: message.tool_call_id.clone(),
                text: message.text.clone(),
            },
            _ => Self::user(message.text.clone()),
        }
    }
}
impl CompletionRequest {
    pub fn new(selection: &Selection, provider: &Provider, max_output_tokens: u64) -> Self {
        Self {
            model: selection.model.id.clone(),
            inputs: Vec::new(),
            tools: Vec::new(),
            max_output_tokens,
            reasoning: selection.model.reasoning.then(|| {
                if selection.thinking == "off" {
                    "off".into()
                } else {
                    selection.model.effort(&selection.thinking).into()
                }
            }),
            compat: provider.compat.merged(&selection.model.compat),
            cache_key: None,
            extensions: BTreeMap::new(),
        }
    }
    pub fn instructions(&self) -> &str {
        self.inputs
            .iter()
            .rev()
            .find_map(|input| match input {
                Input::Instructions { text, .. } if !text.is_empty() => Some(text.as_str()),
                _ => None,
            })
            .unwrap_or_default()
    }
    pub fn current_tools(&self) -> Vec<Declaration> {
        let mut tools = self.tools.clone();
        for input in &self.inputs {
            if let Input::Instructions { added, removed, .. } = input {
                tools.retain(|tool| {
                    !removed.contains(&tool.name)
                        && !added.iter().any(|added| added.name == tool.name)
                });
                tools.extend(added.iter().cloned());
            }
        }
        tools
    }
}
