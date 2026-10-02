use serde::{Deserialize, Serialize};

pub(crate) const PROTOCOL_VERSION: u32 = 3;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UiOptions {
    pub thinking_max_lines: u16,
    pub tool_max_lines: u16,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentState {
    pub session_id: String,
    pub cwd: String,
    pub ui: UiOptions,
    pub revision: u64,
    pub busy: bool,
    pub items: Vec<ConversationItem>,
    pub model_name: String,
    pub thinking_level: String,
    pub context_window: u64,
    pub context_tokens: u64,
    pub context_estimated: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct ConversationItem {
    pub kind: ItemKind,
    pub text: String,
    #[serde(default, rename = "toolName")]
    pub tool_name: Option<String>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub output: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default, rename = "startedAt")]
    pub started_at: Option<u64>,
    #[serde(default, rename = "finishedAt")]
    pub finished_at: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSummary {
    pub id: String,
    pub title: String,
    pub updated_at: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ItemKind {
    User,
    Assistant,
    Thinking,
    ToolCall,
    ToolResult,
    #[serde(other)]
    Notice,
}
