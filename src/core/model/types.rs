//! Protocol-neutral input and output. No HTTP paths or provider wire envelopes belong here.
use crate::core::{
    config::{Provider, Selection},
    registry::Declaration,
    session::{Message, ToolCall},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ProviderState {
    #[serde(default)]
    pub format_version: u32,
    pub protocol: String,
    pub model: String,
    // A fingerprint, never a persisted URL, API key or authorization header.
    pub source: String,
    pub items: Vec<Value>,
}
#[derive(Clone, Debug, Serialize)]
pub struct Image {
    pub url: String,
    pub detail: String,
}
impl Image {
    fn from_part(part: &Value) -> Option<Self> {
        Some(Self {
            url: part["image_url"]["url"].as_str()?.into(),
            detail: part["image_url"]["detail"]
                .as_str()
                .unwrap_or("auto")
                .into(),
        })
    }
}
#[derive(Clone, Debug, Serialize)]
pub enum Content {
    Text(String),
    Image(Image),
}
#[derive(Clone, Debug, Serialize)]
pub enum Input {
    Instructions {
        text: String,
        added: Vec<Declaration>,
        removed: Vec<String>,
    },
    User(Vec<Content>),
    /// Ephemeral, source-labelled runtime context at the request tail. This is
    /// not a user turn or system instruction; never fold it into Instructions.
    RuntimeNotice {
        text: String,
    },
    Assistant {
        text: String,
        reasoning: String,
        calls: Vec<ToolCall>,
        state: Option<ProviderState>,
    },
    ToolResult {
        id: String,
        text: String,
        structured: Option<Value>,
        images: Vec<Image>,
        is_error: bool,
    },
}
#[derive(Clone, Debug)]
pub struct CompletionRequest {
    pub model: String,
    pub provider_name: String,
    pub inputs: Vec<Input>,
    pub tools: Vec<Declaration>,
    pub max_output_tokens: u64,
    /// Resolved Sparrow catalog/config capability, not Rig's model-name guess.
    pub supports_images: bool,
    pub reasoning: Option<String>,
    pub cache_key: Option<String>,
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
    /// Input totals already include cached tokens. Return a percentage, not a
    /// fraction. An unreported cache counter is unknown, not a measured miss;
    /// missing/zero input also has no measurable rate. Keep raw Options intact.
    pub fn cache_hit_rate(&self) -> Option<f64> {
        let input = self.input_tokens?;
        let cached = self.cached_input_tokens?;
        (input > 0 && cached <= input).then(|| cached as f64 / input as f64 * 100.0)
    }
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
pub use rig_core::completion::FinishReason;
#[derive(Clone, Debug)]
pub enum StreamEvent {
    Text(String),
    Reasoning(String),
    /// Authoritative completed content, replacing provisional deltas.
    Content {
        text: String,
        reasoning: String,
    },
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
                structured: message.structured.clone(),
                images: message.images.iter().filter_map(Image::from_part).collect(),
                is_error: message.is_error,
            },
            _ => Self::User(
                std::iter::once(Content::Text(message.text.clone()))
                    .chain(
                        message
                            .images
                            .iter()
                            .filter_map(Image::from_part)
                            .map(Content::Image),
                    )
                    .collect(),
            ),
        }
    }
}
impl CompletionRequest {
    pub fn new(selection: &Selection, _provider: &Provider, max_output_tokens: u64) -> Self {
        Self {
            model: selection.model.id.clone(),
            provider_name: selection.provider.clone(),
            inputs: Vec::new(),
            tools: Vec::new(),
            max_output_tokens,
            supports_images: selection.model.input.iter().any(|input| input == "image"),
            reasoning: selection
                .model
                .reasoning_effort(&selection.thinking)
                .map(String::from),
            cache_key: None,
        }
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
