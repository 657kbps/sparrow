//! Sparrow's internal UI/state model, not an external wire protocol.
//! ACP types and serialization stay in the `acp` adapter.
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentState {
    pub session_id: String,
    #[serde(default)]
    pub session_title: String,
    pub cwd: String,
    #[serde(default)]
    pub restored_input: Option<String>,
    pub revision: u64,
    pub busy: bool,
    pub items: Vec<ConversationItem>,
    pub model_name: String,
    pub thinking_level: String,
    /// User-facing name; the level above remains a canonical effort value.
    #[serde(default)]
    pub thinking_label: String,
    pub context_window: u64,
    pub context_tokens: Option<u64>,
    /// Latest usable assistant request's cached input / total input, as a percentage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_hit_rate: Option<f64>,
    pub error: Option<String>,
    #[serde(default)]
    pub permission_request: Option<PermissionRequest>,
    #[serde(default)]
    pub mcp_servers: Vec<McpServerState>,
    #[serde(default)]
    pub prompts: Vec<PromptCommand>,
    /// Skills exposed as `/skill:<name>` commands in the candidate menu.
    #[serde(default)]
    pub skills: Vec<PromptCommand>,
    #[serde(default)]
    pub background_tasks: Vec<BackgroundTask>,
    /// Durable subagent board summary, available to TUI/ACP consumers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collaboration: Option<serde_json::Value>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BackgroundTask {
    pub id: String,
    pub kind: String,
    pub status: String,
    pub description: String,
    pub output: String,
    /// Observable phase/counters; the same bounded progress object returned by view_agent or view_background.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<serde_json::Value>,
}

/// A prompt template or skill exposed as a slash command in the candidate menu.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptCommand {
    /// Command name including the leading `/`.
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub argument_hint: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerState {
    pub name: String,
    pub enabled: bool,
    pub status: McpStatus,
    pub tools_known: bool,
    pub tools: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum McpStatus {
    Disabled,
    Connecting,
    Connected,
    Failed,
    #[serde(other)]
    NotConnected,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionRequest {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    pub tool: String,
    pub input: String,
    pub rules: Vec<String>,
    #[serde(default)]
    pub surface: Option<String>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub full_command: Option<String>,
    #[serde(default)]
    pub session_scope: PermissionScope,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionScope {
    #[default]
    Rules,
    Request,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionDecision {
    AllowOnce,
    AllowSession,
    Deny,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum FilePreview {
    Content {
        text: String,
        #[serde(rename = "startLine")]
        start_line: usize,
    },
    Diff {
        text: String,
    },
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
    #[serde(
        default,
        rename = "filePreview",
        skip_serializing_if = "Option::is_none"
    )]
    pub file_preview: Option<FilePreview>,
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
