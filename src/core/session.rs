use super::{config::Selection, registry::Target};
use crate::protocol::{ConversationItem, ItemKind, SessionSummary};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    io::{BufRead, Write},
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio_util::sync::CancellationToken;

pub(crate) mod history;
mod inspect;
mod journal;
mod projection;
mod storage;
mod writer;
pub(crate) use inspect::inspect;
#[cfg(test)]
mod performance_test;

pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}
// The input measured by a main conversation request, not a title or summary request.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ContextUsage {
    pub key: String,
    pub input_bytes: u64,
    pub prompt_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_context_window: Option<u64>,
}
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Message {
    /// Stable timeline identity. Older snapshots use adapter-generated legacy IDs.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub role: String,
    pub text: String,
    pub display_text: Option<String>,
    pub reasoning: String,
    pub calls: Vec<ToolCall>,
    pub tool_call_id: String,
    pub tool_name: String,
    /// Read ranges or edited ranges in the original file, for transcript headings.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tool_line_ranges: Vec<(usize, usize)>,
    /// Presentation-only snapshots, excluded from provider tool results.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_file_preview: Option<crate::protocol::FilePreview>,
    pub is_error: bool,
    pub images: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub structured: Option<Value>,
    pub started_at: u64,
    pub finished_at: Option<u64>,
    pub reasoning_started_at: Option<u64>,
    pub reasoning_finished_at: Option<u64>,
    pub tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_usage: Option<ContextUsage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_state: Option<super::model::ProviderState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<super::model::Usage>,
}
impl Message {
    /// Human-readable tool output for UI, protocol adapters and compression.
    pub fn result_text(&self) -> String {
        match &self.structured {
            Some(value) if self.text.is_empty() => value.to_string(),
            Some(value) => format!("{}\n{}", self.text, value),
            None => self.text.clone(),
        }
    }
    pub fn user(text: String) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            role: "user".into(),
            text,
            started_at: now(),
            ..Self::default()
        }
    }
    pub fn assistant() -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            role: "assistant".into(),
            started_at: now(),
            ..Self::default()
        }
    }
}
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct WorktreeAttempt {
    pub input: String,
    pub original_cwd: String,
    pub baseline: Option<String>,
    pub branch: Option<String>,
    pub path: Option<String>,
    pub notice_index: usize,
}
impl WorktreeAttempt {
    pub fn residuals(&self) -> String {
        match (&self.branch, &self.path) {
            (Some(branch), Some(path)) => format!(
                "Possible retained branch: {branch}; worktree: {path}. Nothing is automatically cleaned up."
            ),
            _ => "Residual branch/worktree status is unknown. Nothing is automatically cleaned up."
                .into(),
        }
    }
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct WorkspaceChange {
    pub at: usize,
    pub from: String,
    pub to: String,
    pub baseline: String,
}
pub type Session = SessionRecord<Message, super::compaction::ContextCheckpoint>;

/// Runtime history is a view; the store substitutes its single-body disk types.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(bound(deserialize = "M: Deserialize<'de>, C: Deserialize<'de>"))]
pub struct SessionRecord<M, C> {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collaboration_task: Option<super::collaboration::Binding>,
    /// Counts actual child generation jobs, including message-driven continuations.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub subagent_turn: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_turn_start: Option<usize>,
    pub cwd: String,
    #[serde(default)]
    pub owner: String,
    #[serde(default)]
    pub worktree_identity: Option<String>,
    #[serde(default)]
    pub git_branch: Option<String>,
    #[serde(default)]
    pub workspace_changes: Vec<WorkspaceChange>,
    #[serde(default)]
    pub worktree_attempt: Option<WorktreeAttempt>,
    #[serde(default)]
    pub restored_input: Option<String>,
    pub provider: String,
    pub model: String,
    #[serde(rename = "thinkingLevel")]
    pub thinking_level: String,
    pub messages: history::History<M>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub instructions: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_instructions: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_workspace: Option<super::context::Workspace>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub initial_mcp_catalog: Vec<super::mcp::PromptServer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_tools: Option<Vec<super::registry::Declaration>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context_changes: Vec<super::context::Change>,
    /// Trusted, derived review guard input. Rebuilt from the live board; never
    /// serialized, displayed, archived in a summary, or restored as user text.
    #[serde(skip)]
    pub collaboration_review_notice: Option<String>,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub first_kept: usize,
    /// File lists carried cumulatively across compactions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction_details: Option<super::compaction::CompactionDetails>,
    /// The last checkpoint is the sole authority; earlier versions support rewind.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checkpoints: Vec<C>,
    #[serde(default)]
    pub context_generation: u64,
    #[serde(default)]
    pub notices: Vec<(usize, ConversationItem)>,
    #[serde(skip)]
    pub projection: projection::Projection,
}
fn is_zero(value: &usize) -> bool {
    *value == 0
}

impl Session {
    pub fn agent_turn(&self) -> usize {
        self.subagent_turn
            .max(self.messages.iter().filter(|m| m.role == "user").count())
    }
    pub fn agent_turn_start(&self) -> usize {
        self.subagent_turn_start
            .unwrap_or_else(|| {
                self.messages
                    .iter()
                    .rposition(|m| m.role == "user")
                    .unwrap_or(0)
            })
            .min(self.messages.len())
    }
    pub fn collaboration_context(&self) -> Option<&super::context::CollaborationContext> {
        self.context_changes
            .iter()
            .rev()
            .find_map(|change| change.collaboration.as_ref())
    }
    pub fn ensure_message_ids(&mut self) {
        for index in 0..self.messages.len() {
            if self.messages[index].id.is_empty() {
                self.messages[index].id = format!("{}-legacy-{index}", self.id);
            }
        }
    }
    pub fn active_checkpoint(&self) -> Option<&super::compaction::ContextCheckpoint> {
        self.checkpoints.last()
    }
    pub fn new(cwd: &Path, selection: &Selection, instructions: String) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            parent_session_id: None,
            collaboration_task: None,
            subagent_turn: 0,
            subagent_turn_start: None,
            cwd: cwd.to_string_lossy().into_owned(),
            owner: cwd.to_string_lossy().into_owned(),
            worktree_identity: None,
            git_branch: None,
            workspace_changes: vec![],
            worktree_attempt: None,
            restored_input: None,
            provider: selection.provider.clone(),
            model: selection.model.id.clone(),
            thinking_level: selection.thinking.clone(),
            messages: history::History::default(),
            title: None,
            instructions,
            initial_instructions: None,
            initial_workspace: None,
            initial_mcp_catalog: vec![],
            initial_tools: None,
            context_changes: vec![],
            collaboration_review_notice: None,
            summary: String::new(),
            first_kept: 0,
            compaction_details: None,
            checkpoints: vec![],
            context_generation: 0,
            notices: vec![],
            projection: projection::Projection::default(),
        }
    }
    fn workspace_at(&self, index: usize) -> Option<(usize, &super::context::Workspace)> {
        self.context_changes
            .iter()
            .rev()
            .find(|change| change.at <= index && change.workspace.is_some())
            .and_then(|change| {
                change
                    .workspace
                    .as_ref()
                    .map(|workspace| (change.at, workspace))
            })
            .or_else(|| {
                self.initial_workspace
                    .as_ref()
                    .map(|workspace| (0, workspace))
            })
    }
    pub fn cwd_at(&self, index: usize) -> &str {
        let transition = self
            .workspace_changes
            .iter()
            .rev()
            .find(|change| change.at <= index);
        if let Some((at, workspace)) = self.workspace_at(index)
            && transition.is_none_or(|change| change.at <= at)
        {
            return &workspace.cwd;
        }
        transition
            .map(|change| change.to.as_str())
            .or_else(|| {
                self.workspace_changes
                    .first()
                    .map(|change| change.from.as_str())
            })
            .unwrap_or(&self.cwd)
    }
    pub fn git_branch_at(&self, index: usize) -> Option<&str> {
        let transition = self
            .workspace_changes
            .iter()
            .rev()
            .find(|change| change.at <= index);
        if let Some((at, workspace)) = self.workspace_at(index) {
            return if transition.is_none_or(|change| change.at <= at) {
                workspace.git_branch.as_deref()
            } else {
                None // Legacy directory transitions do not record their branch.
            };
        }
        if self.workspace_changes.is_empty() {
            self.git_branch.as_deref()
        } else {
            None // Do not project the current branch into unknown legacy history.
        }
    }
    pub fn workspace_context_at(&self, index: usize) -> String {
        let changes = self.workspace_changes.iter().filter(|change| change.at <= index).map(|change| format!(
            "Before message {}: working directory changed from {} to {}; baseline commit {}.",
            change.at, change.from, change.to, change.baseline
        )).collect::<Vec<_>>().join("\n");
        if changes.is_empty() {
            return String::new();
        }
        format!(
            "Workspace history (original stored message indices are zero-based; retained transcript starts at message {} in {}):\n{changes}\nEarlier file contents, tool output, uncommitted changes and workspace state in summaries belong to their working directories at the time. Do not assume they describe the current workspace; inspect it again.",
            self.first_kept,
            self.cwd_at(self.first_kept)
        )
    }
    pub fn select(&mut self, selection: &Selection) {
        self.provider.clone_from(&selection.provider);
        self.model.clone_from(&selection.model.id);
        self.thinking_level.clone_from(&selection.thinking);
    }
    pub fn first_user_message(&self) -> Option<&str> {
        self.messages
            .iter()
            .find(|m| m.role == "user")
            .map(|m| m.text.trim())
            .filter(|text| !text.is_empty())
    }
    pub fn title(&self) -> String {
        if let Some(title) = self
            .title
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            return title.chars().take(200).collect();
        }
        self.first_user_message()
            .map(|text| text.chars().take(200).collect())
            .unwrap_or_else(|| "New session".into())
    }
    pub fn last_activity_at(&self) -> u64 {
        self.messages
            .iter()
            .map(|message| {
                message
                    .started_at
                    .max(message.finished_at.unwrap_or(0))
                    .max(message.reasoning_finished_at.unwrap_or(0))
            })
            .chain(self.notices.iter().map(|(_, notice)| {
                notice
                    .started_at
                    .unwrap_or(0)
                    .max(notice.finished_at.unwrap_or(0))
            }))
            .max()
            .unwrap_or(0)
    }
    pub fn tokens(&self) -> Option<u64> {
        // Compaction changes the model input without measuring the resulting context.
        // Its saved notice marks the next message index; retained pre-compaction
        // replies (and the summary request's usage) must not count as current usage.
        let boundary = self.notices.iter().rev().find_map(|(index, notice)| {
            (notice.status.as_deref() == Some("compacted")).then_some(*index)
        });
        self.messages[boundary.unwrap_or(0).min(self.messages.len())..]
            .iter()
            .rev()
            .filter(|m| m.role == "assistant" && m.finished_at.is_some())
            .find_map(|m| m.tokens)
            .or_else(|| boundary.is_none().then_some(0))
    }
    pub fn cache_hit_rate(&self) -> Option<f64> {
        // Only show a rate once the session has seen cache
        // activity. The rate belongs to the latest assistant request with
        // usable usage data, not a session average. Keep the last known rate
        // visible while a newer request has not reported usable usage yet.
        if !self.messages.iter().any(|message| {
            message.role == "assistant"
                && message
                    .usage
                    .as_ref()
                    .is_some_and(|usage| usage.cached_input_tokens.is_some_and(|tokens| tokens > 0))
        }) {
            return None;
        }
        self.messages
            .iter()
            .rev()
            .filter(|message| message.role == "assistant")
            .filter_map(|message| message.usage.as_ref())
            .find(|usage| usage.input_tokens.is_some_and(|input| input > 0))
            .and_then(super::model::Usage::cache_hit_rate)
    }
    #[cfg(test)]
    pub fn items(&self) -> Vec<ConversationItem> {
        self.items_with_notices(&[])
    }

    /// Merge runtime-only notices for display without changing persisted history.
    #[cfg(test)]
    pub fn items_with_notices(
        &self,
        transient: &[(usize, ConversationItem)],
    ) -> Vec<ConversationItem> {
        self.projected(transient, None).2
    }
    fn render_range(&self, start: usize, end: usize) -> Vec<ConversationItem> {
        let mut items = Vec::new();
        for (index, message) in self.messages.iter().enumerate().take(end).skip(start) {
            match message.role.as_str() {
                "user" => items.push(item(
                    ItemKind::User,
                    message
                        .display_text
                        .as_ref()
                        .unwrap_or(&message.text)
                        .clone(),
                )),
                "assistant" => {
                    if !message.reasoning.is_empty() {
                        let mut thinking = item(ItemKind::Thinking, message.reasoning.clone());
                        // The duration covers thinking only, timed from when its
                        // content returned. Rounds without a recorded thinking
                        // clock show no duration instead of a wrong one.
                        thinking.started_at = message.reasoning_started_at;
                        thinking.finished_at =
                            message.reasoning_finished_at.or(message.finished_at);
                        thinking.status = Some(
                            if thinking.finished_at.is_some() {
                                "success"
                            } else {
                                "running"
                            }
                            .into(),
                        );
                        items.push(thinking);
                    }
                    if !message.text.is_empty() {
                        items.push(item(ItemKind::Assistant, message.text.clone()));
                    }
                    for call in &message.calls {
                        let args: Value =
                            serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
                        let (name, command) = match self
                            .tool_declaration_at(&call.name, index)
                            .map(|declaration| &declaration.target)
                        {
                            Some(Target::Mcp { server, tool, .. }) => {
                                ("mcp".into(), format!("{server}:{tool}"))
                            }
                            _ => (call.name.clone(), tool_command(&call.name, &args)),
                        };
                        let mut tool = item(ItemKind::ToolCall, command.clone());
                        tool.tool_name = Some(name);
                        tool.command = Some(command);
                        let result = self.messages[index + 1..]
                            .iter()
                            .take_while(|m| m.role == "tool")
                            .find(|m| m.tool_call_id == call.id);
                        if matches!(call.name.as_str(), "read" | "edit")
                            && !(call.name == "read"
                                && super::skills::loaded_skill(&tool.text).is_some())
                            && let Some(result) = result.filter(|m| !m.is_error)
                        {
                            let ranges = result
                                .tool_line_ranges
                                .iter()
                                .map(|(start, end)| format!("L{start}-{end}"))
                                .collect::<Vec<_>>()
                                .join(",");
                            if !ranges.is_empty() {
                                tool.text.push(':');
                                tool.text.push_str(&ranges);
                                tool.command = Some(tool.text.clone());
                            }
                        }
                        tool.status = Some(
                            result
                                .map(|m| {
                                    if m.finished_at.is_none() {
                                        "running"
                                    } else if m.is_error {
                                        "error"
                                    } else {
                                        "success"
                                    }
                                })
                                .unwrap_or("pending")
                                .into(),
                        );
                        tool.started_at = result.map(|m| m.started_at);
                        tool.finished_at = result.and_then(|m| m.finished_at);
                        tool.output = result.map(|message| message.result_text());
                        tool.file_preview = result
                            .filter(|message| !message.is_error)
                            .and_then(|message| message.tool_file_preview.clone())
                            .or_else(|| {
                                let result = result.filter(|message| {
                                    !message.is_error && message.finished_at.is_some()
                                })?;
                                match call.name.as_str() {
                                    "write" => Some(crate::protocol::FilePreview::Content {
                                        text: args["content"].as_str()?.to_owned(),
                                        start_line: 1,
                                    }),
                                    "read" if !result.tool_line_ranges.is_empty() => {
                                        Some(crate::protocol::FilePreview::Content {
                                            text: result
                                                .text
                                                .split_inclusive('\n')
                                                .take(
                                                    result.tool_line_ranges[0].1.saturating_sub(
                                                        result.tool_line_ranges[0].0,
                                                    ) + 1,
                                                )
                                                .collect(),
                                            start_line: result.tool_line_ranges[0].0,
                                        })
                                    }
                                    _ => None,
                                }
                            });
                        items.push(tool);
                    }
                }
                _ => {}
            }
        }
        items
    }

    /// Roll the conversation back to everything before message `cut`: the
    /// selected message and all later turns leave the record. Only recorded
    /// conversation state is rewound; the workspace and files stay as they are.
    pub fn rewind_to(&mut self, cut: usize) {
        self.messages.truncate(cut);
        let ids: std::collections::HashSet<&str> = self
            .messages
            .iter()
            .map(|message| message.id.as_str())
            .collect();
        let had_checkpoint = !self.checkpoints.is_empty();
        self.checkpoints
            .retain(|checkpoint| ids.contains(checkpoint.covers_through_message_id.as_str()));
        self.context_generation = self.context_generation.saturating_add(1);
        if had_checkpoint {
            self.summary.clear();
            self.compaction_details = None;
            self.first_kept = self
                .checkpoints
                .last()
                .and_then(|checkpoint| checkpoint.boundary(self).ok())
                .unwrap_or(0);
        }
        // Records anchored after the cut described the removed turns. Anchors at
        // the cut stay: they rendered before the selected message and keep that
        // position when its turn returns.
        self.notices.retain(|(at, _)| *at <= cut);
        self.context_changes.retain(|change| change.at <= cut);
        // Rewind the transcript, not the loaded project rules. Re-anchor any
        // removed instruction update so future requests use the current rules
        // while retained messages keep their historical instructions.
        if self.instructions_at(self.messages.len()) != self.instructions {
            self.context_changes.push(super::context::Change {
                at: self.messages.len(),
                instructions: Some(self.instructions.clone()),
                ..Default::default()
            });
        }
        self.workspace_changes.retain(|change| change.at <= cut);
        if self.initial_workspace.is_some() {
            // The actual workspace stays put even if its recorded transition was removed.
            self.sync_workspace(self.cwd.clone(), self.git_branch.clone());
        }
        if self.checkpoints.is_empty() && cut <= self.first_kept {
            // The summary would otherwise describe the rewound conversation.
            self.first_kept = 0;
            self.summary.clear();
            self.compaction_details = None;
        }
    }
}
pub fn item(kind: ItemKind, text: String) -> ConversationItem {
    ConversationItem {
        kind,
        text,
        tool_name: None,
        command: None,
        output: None,
        status: None,
        started_at: None,
        finished_at: None,
        file_preview: None,
    }
}
pub fn tool_command(name: &str, args: &Value) -> String {
    match name {
        "read" | "write" | "edit" => args["path"].as_str().unwrap_or("").into(),
        "bash" | "pwsh" => args["command"].as_str().unwrap_or("").into(),
        "exec" => format!(
            "{} {}",
            args["program"].as_str().unwrap_or(""),
            args["args"]
                .as_array()
                .map(|args| args
                    .iter()
                    .map(Value::to_string)
                    .collect::<Vec<_>>()
                    .join(" "))
                .unwrap_or_default()
        ),
        "search" => format!(
            "{}: {}",
            args["path"].as_str().unwrap_or(""),
            args["pattern"].as_str().unwrap_or("")
        ),
        "web_search" => args["query"].as_str().unwrap_or("").into(),
        "web_fetch" => args["url"].as_str().unwrap_or("").into(),
        "mcp" => {
            for (action, field) in [
                ("search", "search"),
                ("describe", "describe"),
                ("tool", "tool"),
                ("connect", "connect"),
                ("list", "server"),
            ] {
                if let Some(value) = args[field].as_str() {
                    return format!("{action}::{value}");
                }
            }
            "status::all".into()
        }
        "agent_collab" => format!(
            "{}::{}",
            args["action"].as_str().unwrap_or("sync"),
            args["task_id"]
                .as_str()
                .or_else(|| args["to"].as_str())
                .unwrap_or("board")
        ),
        // Control tools keep the `action::target` shape the mcp titles use, so
        // the handle stays readable when a narrow heading cuts the tail.
        "spawn_agent" => format!(
            "spawn::{} >> {}",
            args["agent_type"]
                .as_str()
                .filter(|kind| !kind.is_empty())
                .unwrap_or("general"),
            readable(args["message"].as_str().unwrap_or_default())
        ),
        "prompt_agent" => format!(
            "{}::{} >> {}",
            if args["interrupt"].as_bool().unwrap_or(false) {
                "interrupt"
            } else {
                "prompt"
            },
            args["id"].as_str().unwrap_or_default(),
            readable(args["message"].as_str().unwrap_or_default())
        ),
        "wait_agent" | "wait_background" | "close_agent" => {
            let action = if name == "close_agent" {
                "close"
            } else {
                "wait"
            };
            if let Some(id) = args["id"].as_str() {
                return format!("{action}::{id}");
            }
            let ids = args["ids"]
                .as_array()
                .map(|ids| ids.iter().filter_map(Value::as_str).collect::<Vec<_>>())
                .unwrap_or_default();
            match ids.as_slice() {
                [] => format!("{action}::?"),
                [id] => format!("{action}::{id}"),
                ids => format!("{action}::[{}]", ids.join(", ")),
            }
        }
        "view_agent" | "view_background" => {
            let selected = args["ids"].as_array().map(|ids| {
                ids.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            });
            let target = args["id"]
                .as_str()
                .filter(|id| !id.is_empty())
                .or(selected.as_deref())
                .unwrap_or("all");
            format!("view::{target}")
        }
        "stop_background" => format!("stop::{}", args["id"].as_str().unwrap_or_default()),
        _ => args.to_string(),
    }
}

/// Control tools take prompts, not paths or commands: the heading shows them on
/// one line, without the escapes a raw JSON argument would carry.
fn readable(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}
type WritePermit = Arc<tokio::sync::OwnedMutexGuard<()>>;

/// Saved sessions are JSON-lines files: a summary header on the first line and
/// the whole session snapshot on the second. Listing reads only the headers, so
/// it never parses conversation history. Retired versions/extensions are left
/// untouched and excluded from the catalog.
const SESSION_FORMAT_VERSION: u32 = 4;
const SESSION_EXTENSION: &str = "jsonl";
const SESSION_FILE_SUFFIX: &str = ".jsonl";

/// Listing metadata for one snapshot: the resolved title and last activity, plus
/// the identity needed to route the session to its store. The snapshot line
/// stays the source of truth for `Session`, whose `title` is only set when a
/// title was explicitly assigned.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionHeader {
    format_version: u32,
    id: String,
    cwd: String,
    #[serde(default)]
    owner: String,
    title: String,
    updated_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    journal_epoch: Option<String>,
}
impl SessionHeader {
    /// Derived from the same snapshot written behind it, so a header can never
    /// disagree with the record it summarizes.
    fn of(session: &Session) -> Self {
        Self {
            format_version: SESSION_FORMAT_VERSION,
            id: session.id.clone(),
            cwd: session.cwd.clone(),
            owner: session.owner.clone(),
            title: session.title(),
            updated_at: session.last_activity_at(),
            journal_epoch: None,
        }
    }
    fn summary(&self) -> SessionSummary {
        SessionSummary {
            id: self.id.clone(),
            title: self.title.clone(),
            updated_at: self.updated_at as f64,
        }
    }
    /// Sessions saved before ownership tracking belong to the directory they live in.
    fn owner_or_cwd(&self) -> &str {
        if self.owner.is_empty() {
            &self.cwd
        } else {
            &self.owner
        }
    }
}

#[cfg(any(windows, test))]
fn normalize_windows_directory_str(path: &str) -> String {
    let mut s = path.replace('/', "\\");
    if s.starts_with(r"\\?\") || s.starts_with(r"\??\") {
        let rest = &s[4..];
        if rest
            .get(..4)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("UNC\\"))
        {
            s = format!(r"\\{}", &rest[4..]);
        } else if rest
            .as_bytes()
            .get(..2)
            .is_some_and(|prefix| prefix[0].is_ascii_alphabetic() && prefix[1] == b':')
        {
            s = rest.to_owned();
        }
    }
    let bytes = s.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let drive = (bytes[0] as char).to_ascii_uppercase();
        s = format!("{drive}{}", &s[1..]);
    }
    let is_drive_root = s.len() == 3
        && s.as_bytes()[0].is_ascii_alphabetic()
        && s.as_bytes()[1] == b':'
        && s.as_bytes()[2] == b'\\';
    if !is_drive_root {
        while s.len() > 1 && s.ends_with('\\') {
            if s == r"\\" {
                break;
            }
            s.pop();
        }
    }
    s
}

#[cfg(windows)]
fn normalize_store_directory_str(path: &str) -> String {
    normalize_windows_directory_str(path)
}

#[cfg(not(windows))]
fn normalize_store_directory_str(path: &str) -> String {
    path.to_owned()
}

fn normalize_store_directory(path: &Path) -> String {
    normalize_store_directory_str(&path.to_string_lossy())
}

fn same_store_directory(a: &str, b: &str) -> bool {
    #[cfg(windows)]
    {
        let a = normalize_windows_directory_str(a);
        let b = normalize_windows_directory_str(b);
        a.eq_ignore_ascii_case(&b)
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

#[derive(Clone)]
pub struct Store {
    directory: PathBuf,
    cwd: String,
    shutdown: Option<CancellationToken>,
    writer_order: Arc<tokio::sync::Mutex<()>>,
    track_latest: bool,
    journal: Arc<journal::Journal>,
    writer: Arc<writer::Writer>,
}
impl Store {
    pub fn new(home: &Path, cwd: &Path) -> Self {
        let cwd = normalize_store_directory(cwd);
        // Case-equivalent Windows spellings must share the hash as well as the
        // ownership comparison; preserve display casing in `cwd` itself.
        #[cfg(windows)]
        let hash_input = cwd.to_ascii_lowercase();
        #[cfg(not(windows))]
        let hash_input = &cwd;
        let hash = format!("{:x}", Sha256::digest(hash_input.as_bytes()));
        Self {
            directory: home.join(".local/share/sparrow/sessions").join(&hash[..24]),
            cwd,
            shutdown: None,
            writer_order: Arc::new(tokio::sync::Mutex::new(())),
            track_latest: true,
            journal: Arc::default(),
            writer: Arc::default(),
        }
    }
    #[cfg(test)]
    pub(super) fn snapshot_path_for_test(&self, id: &str) -> PathBuf {
        self.directory.join(format!("{id}.jsonl"))
    }

    /// Child transcripts do not change the parent's latest-session pointer or
    /// appear in the normal session picker. They remain available for auditing.
    pub(super) fn for_subagent(mut self, parent: &str) -> Self {
        self.directory = self.directory.join("agents").join(parent);
        // A worker's history cannot overwrite its parent's history. Do not
        // serialize unrelated transcripts behind the parent's fsync queue.
        // Clones of this worker Store still share its own write ordering.
        self.writer_order = Arc::new(tokio::sync::Mutex::new(()));
        // Children are reopened by explicit ID, never via a directory-wide
        // latest pointer shared with their siblings. Avoid a redundant fsync
        // and an inter-writer last-pointer race for every child checkpoint.
        self.track_latest = false;
        self.journal = Arc::default();
        self.writer = Arc::default();
        self
    }
    /// Immutable per-turn exports, separate from the resumable session snapshot.
    pub(super) fn collaboration_path(&self, id: &str) -> PathBuf {
        self.directory
            .join("collaboration")
            .join(format!("{id}.json"))
    }
    pub(super) fn subagent_artifacts(&self, id: &str, turn: usize) -> (PathBuf, PathBuf) {
        let directory = self.directory.join("exports");
        (
            directory.join(format!("{id}-{turn}.md")),
            directory.join(format!("{id}-{turn}.json")),
        )
    }
    pub(super) async fn export_subagent(&self, session: &Session) -> Result<()> {
        let turn = session.agent_turn();
        let (reply_path, transcript_path) = self.subagent_artifacts(&session.id, turn);
        tokio::fs::create_dir_all(reply_path.parent().unwrap()).await?;
        let permit = self.write_permit().await?;
        let reply = session.messages[session.agent_turn_start()..]
            .iter()
            .rev()
            .take_while(|m| m.role != "user")
            .find(|m| m.role == "assistant" && !m.text.is_empty())
            .map(|m| m.text.clone())
            .unwrap_or_default();
        atomic_write_guarded(
            &reply_path,
            None,
            self.shutdown.as_ref(),
            Some(permit.clone()),
            move |writer| {
                writer.write_all(reply.as_bytes())?;
                Ok(())
            },
        )
        .await?;
        atomic_json_guarded(
            &transcript_path,
            session.clone(),
            None,
            self.shutdown.as_ref(),
            Some(permit),
        )
        .await
    }
    pub(super) fn with_shutdown(mut self, shutdown: CancellationToken) -> Self {
        self.shutdown = Some(shutdown);
        self
    }
    // One permit spans the entire save (snapshot + latest pointer), or a title's
    // read/modify/write. Each worker owns a clone until its disk operation finishes,
    // so abandoning the request cannot release write ordering prematurely.
    async fn write_permit(&self) -> Result<WritePermit> {
        let started = std::time::Instant::now();
        let lock = self.writer_order.clone().lock_owned();
        let permit = match &self.shutdown {
            Some(shutdown) => tokio::select! {
                biased;
                _ = shutdown.cancelled() => anyhow::bail!("Session writer stopped for exit"),
                permit = lock => permit,
            },
            None => lock.await,
        };
        crate::logging::log(
            crate::logging::Level::Debug,
            "Session writer acquired",
            serde_json::json!({"queueMs":started.elapsed().as_millis()}),
        );
        Ok(Arc::new(permit))
    }
    pub async fn save(&self, session: &Session) -> Result<()> {
        self.save_inner(session, None, false).await
    }
    pub async fn save_cancellable(
        &self,
        session: &Session,
        cancel: &CancellationToken,
    ) -> Result<()> {
        self.save_inner(session, Some(cancel), false).await
    }
    /// Explicitly created external sessions must be loadable before the first prompt.
    pub async fn save_created(&self, session: &Session) -> Result<()> {
        self.save_inner(session, None, true).await
    }
    /// A rewind persists its truncated record even when it emptied the
    /// conversation: the saved snapshot must not outlive the rolled-back history.
    pub async fn save_rewound(&self, session: &Session) -> Result<()> {
        self.save_inner(session, None, true).await
    }
    pub(super) fn checkpoint(&self, session: &Session) -> writer::Checkpoint {
        self.enqueue(session, None, false)
    }
    fn enqueue(
        &self,
        session: &Session,
        cancel: Option<&CancellationToken>,
        force: bool,
    ) -> writer::Checkpoint {
        let (store, snapshot, cancel, shutdown) = (
            self.clone(),
            session.clone(),
            cancel.cloned(),
            self.shutdown.clone(),
        );
        self.writer.enqueue(shutdown, async move {
            store
                .save_direct(&snapshot, cancel.as_ref(), force, None)
                .await
        })
    }
    async fn save_inner(
        &self,
        session: &Session,
        cancel: Option<&CancellationToken>,
        force: bool,
    ) -> Result<()> {
        self.enqueue(session, cancel, force).wait().await
    }
    async fn save_direct(
        &self,
        session: &Session,
        cancel: Option<&CancellationToken>,
        force: bool,
        permit: Option<WritePermit>,
    ) -> Result<()> {
        ensure!(
            self.shutdown
                .as_ref()
                .is_none_or(|token| !token.is_cancelled()),
            "Session writer stopped for exit"
        );
        if !force
            && !session.messages.iter().any(|m| m.role == "user")
            && session.notices.is_empty()
        {
            return Ok(());
        }
        ensure!(
            same_store_directory(&session.owner, &self.cwd)
                || (session.owner.is_empty() && same_store_directory(&session.cwd, &self.cwd)),
            "Session ownership directory mismatch"
        );
        let permit = match permit {
            Some(permit) => permit,
            None => self.write_permit().await?,
        };
        tokio::fs::create_dir_all(&self.directory).await?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            tokio::fs::set_permissions(&self.directory, std::fs::Permissions::from_mode(0o700))
                .await?;
        }
        let pointer = self.directory.join("latest.json");
        let pointer_needs_update = if self.track_latest {
            tokio::fs::read(&pointer)
                .await
                .ok()
                .and_then(|bytes| serde_json::from_slice::<String>(&bytes).ok())
                .as_deref()
                != Some(session.id.as_str())
        } else {
            false
        };
        if cancel.is_some() && pointer_needs_update {
            // A worktree switch uses the snapshot as its commit point: no fallible
            // pointer write may follow it. Its pending snapshot already exists.
            atomic_json_guarded(
                &pointer,
                session.id.clone(),
                None,
                self.shutdown.as_ref(),
                Some(permit.clone()),
            )
            .await?;
        }
        let (journal, path, snapshot, commit_cancel, shutdown, owned_permit) = (
            self.journal.clone(),
            self.directory
                .join(format!("{}.{SESSION_EXTENSION}", session.id)),
            session.clone(),
            cancel.cloned(),
            self.shutdown.clone(),
            permit.clone(),
        );
        tokio::task::spawn_blocking(move || {
            let _permit = owned_permit;
            journal.commit(
                &path,
                snapshot,
                force || commit_cancel.is_some(),
                commit_cancel.as_ref(),
                shutdown.as_ref(),
            )
        })
        .await
        .context("Session WAL writer failed")??;
        if cancel.is_none() && pointer_needs_update {
            // Preserve the existing pointer on ordinary snapshot-write failures.
            atomic_json_guarded(
                &pointer,
                session.id.clone(),
                None,
                self.shutdown.as_ref(),
                Some(permit),
            )
            .await?;
        }
        Ok(())
    }
    // Order the read with saves too: an abandoned worker may still be committing
    // history. Updating a title must preserve it and not move the latest pointer.
    pub async fn set_title(&self, id: &str, title: String) -> Result<()> {
        let (store, id, shutdown) = (self.clone(), id.to_owned(), self.shutdown.clone());
        self.writer
            .enqueue(
                shutdown,
                async move { store.set_title_direct(&id, title).await },
            )
            .wait()
            .await
    }
    async fn set_title_direct(&self, id: &str, title: String) -> Result<()> {
        ensure!(
            self.shutdown
                .as_ref()
                .is_none_or(|token| !token.is_cancelled()),
            "Session writer stopped for exit"
        );
        let permit = self.write_permit().await?;
        let mut session = self.read(id).await?;
        if session.title.is_some() {
            return Ok(());
        }
        session.title = Some(title);
        let mut store = self.clone();
        store.track_latest = false;
        store.save_direct(&session, None, true, Some(permit)).await
    }
    /// Removes one snapshot and any latest pointer naming it. A missing file
    /// is not an error: deleting twice stays quiet.
    pub async fn delete(&self, id: &str) -> Result<()> {
        let (store, id, shutdown) = (self.clone(), id.to_owned(), self.shutdown.clone());
        self.writer
            .enqueue(shutdown, async move { store.delete_direct(&id).await })
            .wait()
            .await
    }
    async fn delete_direct(&self, id: &str) -> Result<()> {
        ensure!(
            self.shutdown
                .as_ref()
                .is_none_or(|token| !token.is_cancelled()),
            "Session writer stopped for exit"
        );
        uuid::Uuid::parse_str(id).context("Invalid session ID")?;
        // Order with saves so an in-flight writer cannot land in the middle.
        let permit = self.write_permit().await?;
        let pointer = self.directory.join("latest.json");
        let latest: Option<String> = match tokio::fs::read(&pointer).await {
            Ok(bytes) => serde_json::from_slice(&bytes).ok(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        self.journal.forget(id);
        remove_if_present(&self.directory.join(format!("{id}.{SESSION_EXTENSION}"))).await?;
        remove_if_present(&self.directory.join(format!("{id}.wal"))).await?;
        remove_if_present(&self.directory.join(format!("{id}.lock"))).await?;
        remove_if_present(&self.directory.join("runs").join(format!("{id}.json"))).await?;
        remove_if_present(&self.collaboration_path(id)).await?;
        if latest.as_deref() == Some(id) {
            remove_if_present(&pointer).await?;
        }
        drop(permit);
        Ok(())
    }
    pub async fn load(&self, id: Option<&str>) -> Result<Option<Session>> {
        let explicit = id.is_some();
        let id = match id {
            Some(id) => id.to_owned(),
            None => match tokio::fs::read(self.directory.join("latest.json")).await {
                Ok(bytes) => {
                    serde_json::from_slice(&bytes).context("Invalid latest session pointer")?
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(e) => return Err(e.into()),
            },
        };
        let mut session = match self.read(&id).await {
            Ok(session) => session,
            // The latest pointer can outlive its snapshot: a removed session, or
            // one stored in a retired format. There is simply nothing to resume.
            Err(error) if !explicit && is_missing_file(&error) => return Ok(None),
            Err(error) => return Err(error),
        };
        // A restore is not new conversation activity. Repaired records retain the
        // last persisted timestamp instead of moving the session to the current date.
        let interrupted_at = session.last_activity_at();
        for index in 0..session.messages.len() {
            if session.messages[index].finished_at.is_none()
                && session.messages[index].role != "user"
            {
                let message = &mut session.messages[index];
                message.tokens = None;
                message.context_usage = None;
                message.finished_at = Some(interrupted_at);
                if message.role == "tool" {
                    message.is_error = true;
                    message.text = "Interrupted tool execution".into();
                }
            }
        }
        for (_, notice) in &mut session.notices {
            if notice.status.as_deref() == Some("compacting") {
                notice.status = Some("compactionError".into());
                notice.text = "Context compaction interrupted".into();
                notice.finished_at = Some(interrupted_at);
            }
        }
        if let Some(attempt) = session.worktree_attempt.take() {
            crate::logging::log(
                crate::logging::Level::Warn,
                "Worktree creation interrupted",
                json!({
                    "sessionId":session.id,"cwd":attempt.original_cwd,"baseline":attempt.baseline,"branch":attempt.branch,"path":attempt.path
                }),
            );
            if let Some((_, notice)) = session.notices.get_mut(attempt.notice_index) {
                notice.status = Some("worktreeError".into());
                notice.text = "Worktree creation interrupted".into();
                // The transcript renders the output as one error message; the
                // reason stays visible without a separate status divider.
                notice.output = Some(format!("{}\n{}", notice.text, attempt.residuals()));
                notice.finished_at = Some(interrupted_at);
            }
            session.cwd = attempt.original_cwd;
            session.restored_input = Some(attempt.input);
        }
        repair_calls(&mut session, interrupted_at);
        session.ensure_message_ids();
        for checkpoint in &session.checkpoints {
            checkpoint.validate(&session)?;
        }
        if let Some(checkpoint) = session.checkpoints.last() {
            session.first_kept = checkpoint.boundary(&session)?;
        }
        Ok(Some(session))
    }
    async fn read(&self, id: &str) -> Result<Session> {
        uuid::Uuid::parse_str(id).context("Invalid session ID")?;
        let path = self.directory.join(format!("{id}.{SESSION_EXTENSION}"));
        // Keep one typed snapshot resident, without a full-file buffer or Value tree.
        let mut session = tokio::task::spawn_blocking(move || read_snapshot(&path))
            .await
            .context("Session reader failed")??;
        if session.owner.is_empty() {
            session.owner.clone_from(&self.cwd);
        }
        session.ensure_message_ids();
        let ids = session
            .messages
            .iter()
            .map(|message| message.id.as_str())
            .collect::<std::collections::HashSet<_>>();
        ensure!(
            ids.len() == session.messages.len(),
            "Duplicate session message IDs"
        );
        for checkpoint in &session.checkpoints {
            checkpoint.validate(&session)?;
        }
        ensure!(
            session
                .checkpoints
                .windows(2)
                .all(|pair| pair[0].generation < pair[1].generation),
            "Invalid checkpoint generation order"
        );
        if let Some(checkpoint) = session.active_checkpoint() {
            session.first_kept = checkpoint.boundary(&session)?;
        }
        ensure!(
            session.id == id && same_store_directory(&session.owner, &self.cwd),
            "Invalid session identity"
        );
        ensure!(
            session.first_kept <= session.messages.len()
                && session
                    .messages
                    .get(session.first_kept)
                    .is_none_or(|m| m.role != "tool"),
            "Invalid compaction boundary"
        );
        ensure!(
            session
                .notices
                .iter()
                .all(|(index, _)| *index <= session.messages.len())
                && session
                    .notices
                    .windows(2)
                    .all(|pair| pair[0].0 <= pair[1].0),
            "Invalid compaction notice position"
        );
        ensure!(
            session
                .context_changes
                .iter()
                .all(|change| change.at <= session.messages.len())
                && session
                    .context_changes
                    .windows(2)
                    .all(|pair| pair[0].at <= pair[1].at),
            "Invalid context change position"
        );
        ensure!(
            session
                .workspace_changes
                .iter()
                .all(|change| change.at <= session.messages.len())
                && session
                    .workspace_changes
                    .windows(2)
                    .all(|pair| pair[0].at <= pair[1].at),
            "Invalid workspace history position"
        );
        if let Some(attempt) = &session.worktree_attempt {
            ensure!(
                same_store_directory(&attempt.original_cwd, &session.cwd)
                    && session
                        .notices
                        .get(attempt.notice_index)
                        .is_some_and(|(at, notice)| *at == session.messages.len()
                            && notice.status.as_deref() == Some("creatingWorktree")),
                "Invalid pending worktree state"
            );
        }
        ensure!(
            session
                .messages
                .iter()
                .all(|m| matches!(m.role.as_str(), "user" | "assistant" | "tool")),
            "Invalid message role"
        );
        Ok(session)
    }
    /// Read catalog metadata across project stores without restoring or running a session.
    pub async fn catalog(home: &Path) -> Result<Vec<(SessionSummary, PathBuf, PathBuf)>> {
        let root = home.join(".local/share/sparrow/sessions");
        let mut directories = match tokio::fs::read_dir(root).await {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
            Err(error) => return Err(error.into()),
        };
        let mut catalog = vec![];
        while let Some(entry) = directories.next_entry().await? {
            if !entry.file_type().await?.is_dir() {
                continue;
            }
            let directory = entry.path();
            let scan = {
                let directory = directory.clone();
                tokio::task::spawn_blocking(move || scan_headers(&directory))
            };
            let headers = scan.await.context("Session reader failed")??;
            // A store owns the directory whose name hashes from its working directory.
            let Some(owner) = headers
                .iter()
                .map(SessionHeader::owner_or_cwd)
                .find(|owner| Self::new(home, Path::new(owner)).directory == directory)
            else {
                continue;
            };
            for header in &headers {
                if !same_store_directory(header.owner_or_cwd(), owner) {
                    continue;
                }
                catalog.push((
                    header.summary(),
                    PathBuf::from(&header.cwd),
                    PathBuf::from(owner),
                ));
            }
        }
        catalog.sort_by(|a, b| {
            b.0.updated_at
                .total_cmp(&a.0.updated_at)
                .then(a.0.id.cmp(&b.0.id))
        });
        Ok(catalog)
    }
    pub async fn list(&self) -> Result<Vec<SessionSummary>> {
        let directory = self.directory.clone();
        let headers = tokio::task::spawn_blocking(move || scan_headers(&directory))
            .await
            .context("Session reader failed")??;
        let mut summaries = headers
            .into_iter()
            .filter(|header| {
                header.owner.is_empty() || same_store_directory(header.owner_or_cwd(), &self.cwd)
            })
            .map(|header| header.summary())
            .collect::<Vec<_>>();
        summaries.sort_by(|a, b| b.updated_at.total_cmp(&a.updated_at).then(a.id.cmp(&b.id)));
        Ok(summaries)
    }
}
// The worker owns a stable snapshot. Stream it into a private temporary file rather
// than allocating a full JSON buffer, and keep serialization and disk I/O off Tokio's
// event-loop thread. Running blocking tasks cannot be aborted; an exiting store
// cancels its commit instead of waiting for the worker.
async fn remove_if_present(path: &Path) -> Result<()> {
    match tokio::fs::remove_file(path).await {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}
pub async fn atomic_json<T: Serialize + Send + 'static>(path: &Path, value: T) -> Result<()> {
    atomic_json_guarded(path, value, None, None, None).await
}
async fn atomic_json_guarded<T: Serialize + Send + 'static>(
    path: &Path,
    value: T,
    cancel: Option<&CancellationToken>,
    shutdown: Option<&CancellationToken>,
    permit: Option<WritePermit>,
) -> Result<()> {
    atomic_write_guarded(path, cancel, shutdown, permit, move |writer| {
        serde_json::to_writer(writer, &value)?;
        Ok(())
    })
    .await
}
/// One JSON value per line: the summary header, then the session snapshot.
/// The header stays small and independent so listing never decodes history.
#[cfg(test)]
async fn atomic_session_guarded<T: FnOnce() -> Result<Session> + Send + 'static>(
    path: &Path,
    header: SessionHeader,
    snapshot: T,
    cancel: Option<&CancellationToken>,
    shutdown: Option<&CancellationToken>,
    permit: Option<WritePermit>,
) -> Result<()> {
    atomic_write_guarded(path, cancel, shutdown, permit, move |writer| {
        serde_json::to_writer(&mut *writer, &header)?;
        writer.write_all(b"\n")?;
        let snapshot = storage::StoredSession::encode(snapshot()?)?;
        serde_json::to_writer(&mut *writer, &snapshot)?;
        writer.write_all(b"\n")?;
        Ok(())
    })
    .await
}
async fn atomic_write_guarded<F>(
    path: &Path,
    cancel: Option<&CancellationToken>,
    shutdown: Option<&CancellationToken>,
    permit: Option<WritePermit>,
    write: F,
) -> Result<()>
where
    F: FnOnce(&mut dyn Write) -> Result<()> + Send + 'static,
{
    ensure!(
        shutdown.is_none_or(|token| !token.is_cancelled()),
        "Session writer stopped for exit"
    );
    let path = path.to_owned();
    let cancel = cancel.cloned();
    let shutdown = shutdown.cloned();
    let queued = std::time::Instant::now();
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let started = std::time::Instant::now();
        let queue_ms = queued.elapsed().as_millis();
        let mut file = tempfile::NamedTempFile::new_in(path.parent().context("Missing parent")?)?;
        {
            let mut writer = std::io::BufWriter::new(&mut file);
            write(&mut writer)?;
            writer.flush()?;
        }
        let encode_write_ms = started.elapsed().as_millis();
        let syncing = std::time::Instant::now();
        file.as_file().sync_all()?;
        crate::logging::log(crate::logging::Level::Debug, "Session snapshot written", serde_json::json!({"workerQueueMs":queue_ms,"encodeWriteMs":encode_write_ms,"fsyncMs":syncing.elapsed().as_millis()}));
        ensure!(
            shutdown.as_ref().is_none_or(|token| !token.is_cancelled()),
            "Session writer stopped for exit"
        );
        // Check in the worker after fsync, not before scheduling it: cancellation
        // during serialization or disk I/O must leave the pending snapshot intact.
        ensure!(
            cancel.as_ref().is_none_or(|token| !token.is_cancelled()),
            "Operation cancelled before session commit"
        );
        file.persist(&path).map_err(|e| e.error)?;
        Ok(())
    })
    .await
    .context("Session writer failed")?
}
pub fn repair_calls(session: &mut Session, interrupted_at: u64) {
    let messages = &mut session.messages;
    let mut index = 0;
    while index < messages.len() {
        if messages[index].role == "assistant" {
            let calls = messages[index].calls.clone();
            let mut insert = index + 1;
            for call in calls {
                if !messages[index + 1..]
                    .iter()
                    .take_while(|m| m.role == "tool")
                    .any(|m| m.tool_call_id == call.id)
                {
                    messages.insert(
                        insert,
                        Message {
                            role: "tool".into(),
                            text: "Tool execution interrupted".into(),
                            tool_call_id: call.id,
                            tool_name: call.name,
                            is_error: true,
                            started_at: interrupted_at,
                            finished_at: Some(interrupted_at),
                            ..Message::default()
                        },
                    );
                    // Boundaries refer to positions in the original transcript. Keep
                    // them after repaired results, never in the middle of a tool turn.
                    if session.first_kept >= insert {
                        session.first_kept += 1;
                    }
                    for change in &mut session.context_changes {
                        if change.at >= insert {
                            change.at += 1;
                        }
                    }
                    for (position, _) in &mut session.notices {
                        if *position >= insert {
                            *position += 1;
                        }
                    }
                    for change in &mut session.workspace_changes {
                        if change.at >= insert {
                            change.at += 1;
                        }
                    }
                    insert += 1;
                }
            }
        }
        index += 1;
    }
}
pub(super) fn read_snapshot(path: &Path) -> Result<Session> {
    journal::consistent_read(path, |reader, header| {
        ensure!(
            matches!(header.format_version, 3 | SESSION_FORMAT_VERSION),
            "Unsupported session format version; start a new session"
        );
        let snapshot: storage::StoredSession =
            serde_json::from_reader(reader).context("Invalid session snapshot")?;
        let session = snapshot.decode().context("Invalid session snapshot")?;
        ensure!(session.id == header.id, "Invalid session identity");
        journal::replay(path, header, session)
    })
}
/// Read only the summary line, never the snapshot behind it.
fn read_header(path: &Path) -> Result<SessionHeader> {
    let file = std::fs::File::open(path).context("Cannot read saved session")?;
    let mut reader = std::io::BufReader::new(file);
    read_header_line(&mut reader)
}
fn read_header_line(reader: &mut impl BufRead) -> Result<SessionHeader> {
    let mut line = Vec::new();
    let read = reader
        .read_until(b'\n', &mut line)
        .context("Cannot read saved session")?;
    ensure!(read > 0, "Empty session file");
    if line.last() == Some(&b'\n') {
        line.pop();
    }
    serde_json::from_slice(&line).context("Invalid session header")
}
/// Summary lines of every current-format snapshot in one store directory.
/// Malformed files are skipped: one broken session must not break the list.
fn scan_headers(directory: &Path) -> Result<Vec<SessionHeader>> {
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(error) => return Err(error.into()),
    };
    let mut headers = vec![];
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let Some(id) = name
            .strip_suffix(SESSION_FILE_SUFFIX)
            .filter(|id| uuid::Uuid::parse_str(id).is_ok())
        else {
            continue;
        };
        let Ok(header) = journal::catalog_header(&entry.path()) else {
            continue;
        };
        if header.id == id && matches!(header.format_version, 3 | SESSION_FORMAT_VERSION) {
            headers.push(header);
        }
    }
    Ok(headers)
}
fn is_missing_file(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::config;
    use crate::core::test_support::configured_home;

    #[tokio::test]
    async fn worker_writers_are_independent_but_clones_keep_ordering() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::new(directory.path(), directory.path());
        let child = store.clone().for_subagent("parent");
        let clone = child.clone();
        let _parent_permit = store.writer_order.lock().await;
        let _child_permit = child
            .writer_order
            .try_lock()
            .expect("worker blocked behind parent fsync");
        assert!(clone.writer_order.try_lock().is_err());
    }

    #[tokio::test]
    async fn child_checkpoints_do_not_write_a_shared_latest_pointer() {
        let home = configured_home();
        let (config, models) = config::load(home.path()).await.unwrap();
        let mut parent = Session::new(
            home.path(),
            &models.default_selection(&config).unwrap(),
            String::new(),
        );
        parent.messages.push(Message::user("parent".into()));
        let store = Store::new(home.path(), home.path());
        store.save(&parent).await.unwrap();
        let child_store = store.clone().for_subagent(&parent.id);
        let mut child = parent.clone();
        child.parent_session_id = Some(parent.id.clone());
        child.id = uuid::Uuid::new_v4().to_string();
        child_store.save(&child).await.unwrap();
        assert!(!child_store.directory.join("latest.json").exists());
        assert_eq!(
            child_store.load(Some(&child.id)).await.unwrap().unwrap().id,
            child.id
        );
        assert_eq!(store.load(None).await.unwrap().unwrap().id, parent.id);
    }

    #[test]
    fn shell_tool_titles_use_the_command() {
        for name in ["bash", "pwsh"] {
            assert_eq!(
                tool_command(name, &json!({"command":"echo hello"})),
                "echo hello"
            );
        }
    }

    #[test]
    fn control_tool_titles_lead_with_action_and_target_before_the_prompt() {
        let title = |name: &str, args: Value| tool_command(name, &args);
        assert_eq!(
            title(
                "spawn_agent",
                json!({"message":"Review\nsrc/ui/render.rs  and report dead code.","agent_type":"reviewer"})
            ),
            "spawn::reviewer >> Review src/ui/render.rs and report dead code."
        );
        assert_eq!(
            title("spawn_agent", json!({"message":"Fix the failing test."})),
            "spawn::general >> Fix the failing test."
        );
        assert_eq!(
            title(
                "prompt_agent",
                json!({"id":"0e6a1c1e","message":"Also check the picker.","interrupt":false})
            ),
            "prompt::0e6a1c1e >> Also check the picker."
        );
        assert_eq!(
            title(
                "prompt_agent",
                json!({"id":"0e6a1c1e","message":"Stop now.","interrupt":true})
            ),
            "interrupt::0e6a1c1e >> Stop now."
        );
        assert_eq!(
            title(
                "wait_agent",
                json!({"ids":["0e6a1c1e","3b1f","a1c9"],"timeout_ms":10000})
            ),
            "wait::[0e6a1c1e, 3b1f, a1c9]"
        );
        assert_eq!(
            title("wait_agent", json!({"ids":["0e6a1c1e"],"timeout_ms":10000})),
            "wait::0e6a1c1e"
        );
        assert_eq!(title("wait_agent", json!({"ids":[]})), "wait::?");
        assert_eq!(title("wait_background", json!({"id":"3b1f"})), "wait::3b1f");
        assert_eq!(
            title(
                "wait_background",
                json!({"ids":["3b1f","a1c9"],"mode":"all","until_done":true})
            ),
            "wait::[3b1f, a1c9]"
        );
        assert_eq!(
            title("close_agent", json!({"id":"0e6a1c1e"})),
            "close::0e6a1c1e"
        );
        assert_eq!(
            title("close_agent", json!({"ids":["0e6a1c1e"]})),
            "close::0e6a1c1e"
        );
        assert_eq!(
            title("close_agent", json!({"ids":["0e6a1c1e","3b1f","a1c9"]})),
            "close::[0e6a1c1e, 3b1f, a1c9]"
        );
        assert_eq!(title("close_agent", json!({"ids":[]})), "close::?");
        assert_eq!(title("view_agent", json!({})), "view::all");
        assert_eq!(
            title("view_agent", json!({"id":"0e6a1c1e"})),
            "view::0e6a1c1e"
        );
        assert_eq!(title("view_background", json!({})), "view::all");
        assert_eq!(title("view_background", json!({"id":"3b1f"})), "view::3b1f");
        assert_eq!(
            title("view_background", json!({"ids":["3b1f","a1c9"]})),
            "view::3b1f, a1c9"
        );
        assert_eq!(title("stop_background", json!({"id":"3b1f"})), "stop::3b1f");
    }

    #[tokio::test]
    async fn cache_rate_keeps_the_latest_usable_assistant_usage_and_survives_persistence() {
        use crate::core::model::Usage;
        let home = configured_home();
        let (config, models) = config::load(home.path()).await.unwrap();
        let mut session = Session::new(
            home.path(),
            &models.default_selection(&config).unwrap(),
            String::new(),
        );
        assert_eq!(session.cache_hit_rate(), None);
        session.messages.push(Message::user("first".into()));
        let mut reply = Message::assistant();
        reply.usage = Some(Usage {
            input_tokens: Some(1000),
            cached_input_tokens: Some(0),
            ..Usage::default()
        });
        session.messages.push(reply);
        assert_eq!(
            session.cache_hit_rate(),
            None,
            "the footer rate stays hidden before cache activity"
        );
        session
            .messages
            .last_mut()
            .unwrap()
            .usage
            .as_mut()
            .unwrap()
            .cached_input_tokens = Some(921);
        assert!((session.cache_hit_rate().unwrap() - 92.1).abs() < 1e-8);
        let restored: Session =
            serde_json::from_value(serde_json::to_value(&session).unwrap()).unwrap();
        assert_eq!(restored.cache_hit_rate(), session.cache_hit_rate());
        session.messages.push(Message::user("next".into()));
        session.messages.push(Message::assistant());
        assert!(
            (session.cache_hit_rate().unwrap() - 92.1).abs() < 1e-8,
            "keep the last known rate while a new request has not reported usage"
        );
        session.messages.last_mut().unwrap().usage = Some(Usage {
            input_tokens: Some(100),
            cached_input_tokens: Some(0),
            output_tokens: Some(900),
            ..Usage::default()
        });
        assert_eq!(
            session.cache_hit_rate(),
            Some(0.0),
            "not a session average, and output is not in the denominator"
        );
        session
            .messages
            .last_mut()
            .unwrap()
            .usage
            .as_mut()
            .unwrap()
            .cached_input_tokens = None;
        assert_eq!(
            session.cache_hit_rate(),
            None,
            "an unreported cache counter is unknown, not a measured miss"
        );
        session
            .messages
            .last_mut()
            .unwrap()
            .usage
            .as_mut()
            .unwrap()
            .input_tokens = Some(0);
        assert!(
            (session.cache_hit_rate().unwrap() - 92.1).abs() < 1e-8,
            "zero input is not usable, so keep the last known rate"
        );
        session.messages.last_mut().unwrap().usage = None;
        assert!(
            (session.cache_hit_rate().unwrap() - 92.1).abs() < 1e-8,
            "a missing usage block keeps the last known rate visible"
        );
        session.messages.clear();
        assert_eq!(session.cache_hit_rate(), None);
    }

    struct GatedJson<T> {
        started: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<std::thread::ThreadId>>>,
        release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
        value: T,
    }
    impl<T: Serialize> Serialize for GatedJson<T> {
        fn serialize<S: serde::Serializer>(
            &self,
            serializer: S,
        ) -> std::result::Result<S::Ok, S::Error> {
            self.started
                .lock()
                .unwrap()
                .take()
                .unwrap()
                .send(std::thread::current().id())
                .unwrap();
            self.release
                .lock()
                .unwrap()
                .recv_timeout(std::time::Duration::from_secs(5))
                .map_err(serde::ser::Error::custom)?;
            self.value.serialize(serializer)
        }
    }

    async fn abandon_store_write<T: Serialize + Send + 'static>(
        store: &Store,
        path: &Path,
        value: T,
    ) -> std::sync::mpsc::Sender<()> {
        let (started, receiver) = tokio::sync::oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let value = GatedJson {
            started: std::sync::Mutex::new(Some(started)),
            release: std::sync::Mutex::new(wait),
            value,
        };
        let permit = store.write_permit().await.unwrap();
        let mut writer = Box::pin(atomic_json_guarded(
            path,
            value,
            None,
            store.shutdown.as_ref(),
            Some(permit),
        ));
        assert!(futures_util::poll!(&mut writer).is_pending());
        receiver.await.unwrap();
        drop(writer);
        assert!(
            store.writer_order.try_lock().is_err(),
            "Worker lost its write permit"
        );
        release
    }

    async fn abandon_session_write(
        store: &Store,
        session: &Session,
    ) -> std::sync::mpsc::Sender<()> {
        let path = store.directory.join(format!("{}.jsonl", session.id));
        let (started, receiver) = tokio::sync::oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let snapshot = GatedJson {
            started: std::sync::Mutex::new(Some(started)),
            release: std::sync::Mutex::new(wait),
            value: session.clone(),
        };
        let permit = store.write_permit().await.unwrap();
        let mut writer = Box::pin(atomic_session_guarded(
            &path,
            SessionHeader::of(session),
            move || {
                snapshot
                    .started
                    .lock()
                    .unwrap()
                    .take()
                    .unwrap()
                    .send(std::thread::current().id())
                    .unwrap();
                snapshot
                    .release
                    .lock()
                    .unwrap()
                    .recv_timeout(std::time::Duration::from_secs(5))?;
                Ok(snapshot.value)
            },
            None,
            store.shutdown.as_ref(),
            Some(permit),
        ));
        assert!(futures_util::poll!(&mut writer).is_pending());
        receiver.await.unwrap();
        drop(writer);
        assert!(
            store.writer_order.try_lock().is_err(),
            "Worker lost its write permit"
        );
        release
    }

    async fn store_fixture(home: &Path) -> (Store, Session) {
        let (config, models) = config::load(home).await.unwrap();
        let mut session = Session::new(
            home,
            &models.default_selection(&config).unwrap(),
            String::new(),
        );
        session.messages.push(Message::user("original".into()));
        let store = Store::new(home, home);
        store.save(&session).await.unwrap();
        (store, session)
    }

    #[tokio::test(flavor = "current_thread")]
    async fn abandoned_store_writers_cannot_overwrite_newer_snapshots_or_latest_pointers() {
        for pointer in [false, true] {
            let home = configured_home();
            let (store, mut older) = store_fixture(home.path()).await;
            older
                .messages
                .push(Message::user("older checkpoint".into()));
            // Simulate a disconnected request while its writer is serializing.
            // No exit token is cancelled: the worker must finish in write order.
            let release = if pointer {
                abandon_store_write(
                    &store,
                    &store.directory.join("latest.json"),
                    json!(older.id.clone()),
                )
                .await
            } else {
                abandon_session_write(&store, &older).await
            };
            let mut newer = older.clone();
            if pointer {
                newer.id = uuid::Uuid::new_v4().to_string();
            }
            newer
                .messages
                .push(Message::user("newest checkpoint".into()));
            let next_store = store.clone();
            let mut next = Box::pin(next_store.save(&newer));
            assert!(futures_util::poll!(&mut next).is_pending());
            assert_eq!(store.read(&older.id).await.unwrap().messages.len(), 1);

            release.send(()).unwrap();
            tokio::time::timeout(std::time::Duration::from_secs(5), &mut next)
                .await
                .unwrap()
                .unwrap();
            let saved = store.load(None).await.unwrap().unwrap();
            assert_eq!(saved.id, newer.id);
            assert_eq!(saved.messages.len(), 3);
            assert_eq!(saved.messages[2].text, "newest checkpoint");
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn title_update_reads_history_after_an_abandoned_writer_finishes() {
        let home = configured_home();
        let (store, mut older) = store_fixture(home.path()).await;
        let mut latest = older.clone();
        latest.id = uuid::Uuid::new_v4().to_string();
        store.save(&latest).await.unwrap();
        older
            .messages
            .push(Message::user("committed before title".into()));
        let release = abandon_session_write(&store, &older).await;
        let next_store = store.clone();
        let mut title = Box::pin(next_store.set_title(&older.id, "new title".into()));
        assert!(futures_util::poll!(&mut title).is_pending());
        release.send(()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), &mut title)
            .await
            .unwrap()
            .unwrap();

        let saved = store.read(&older.id).await.unwrap();
        assert_eq!(saved.messages.len(), 2);
        assert_eq!(saved.messages[1].text, "committed before title");
        assert_eq!(saved.title.as_deref(), Some("new title"));
        assert_eq!(store.load(None).await.unwrap().unwrap().id, latest.id);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn exit_cancels_waiting_writers_without_waiting_for_the_order_permit() {
        let home = configured_home();
        let (store, mut older) = store_fixture(home.path()).await;
        let shutdown = CancellationToken::new();
        let store = store.with_shutdown(shutdown.clone());
        older
            .messages
            .push(Message::user("abandoned checkpoint".into()));
        let path = store.directory.join(format!("{}.jsonl", older.id));
        let release = abandon_session_write(&store, &older).await;
        let next_store = store.clone();
        let mut next = Box::pin(next_store.save(&older));
        assert!(futures_util::poll!(&mut next).is_pending());
        shutdown.cancel();
        let error = tokio::time::timeout(std::time::Duration::from_secs(1), &mut next)
            .await
            .unwrap()
            .unwrap_err();
        assert!(error.to_string().contains("stopped for exit"));

        // The old serializer is still blocked. Exit rejects queued saves without
        // waiting for it, and its eventual commit must also be cancelled.
        assert_eq!(read_snapshot(&path).unwrap().messages.len(), 1);
        release.send(()).unwrap();
        let permit = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            store.writer_order.clone().lock_owned(),
        )
        .await
        .unwrap();
        drop(permit);
        assert_eq!(read_snapshot(&path).unwrap().messages.len(), 1);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn atomic_writer_keeps_event_loop_live_and_checks_cancellation_after_serializing() {
        for cancelled in [false, true] {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("snapshot.json");
            std::fs::write(&path, b"\"original\"").unwrap();
            let cancel = CancellationToken::new();
            let (started, receiver) = tokio::sync::oneshot::channel();
            let (release, wait) = std::sync::mpsc::channel();
            let text = "large snapshot\n".repeat(10_000);
            let value = GatedJson {
                started: std::sync::Mutex::new(Some(started)),
                release: std::sync::Mutex::new(wait),
                value: text.clone(),
            };
            let event_thread = std::thread::current().id();
            let (saved, ()) = tokio::join!(
                atomic_json_guarded(&path, value, Some(&cancel), None, None),
                async {
                    let worker_thread = receiver.await.unwrap();
                    assert_ne!(worker_thread, event_thread);
                    // A timer must fire while the serializer is blocked on another thread.
                    tokio::time::sleep(std::time::Duration::from_millis(1)).await;
                    assert_eq!(std::fs::read(&path).unwrap(), b"\"original\"");
                    if cancelled {
                        cancel.cancel();
                    }
                    release.send(()).unwrap();
                }
            );
            let bytes = std::fs::read(&path).unwrap();
            if cancelled {
                assert!(
                    saved
                        .unwrap_err()
                        .to_string()
                        .contains("cancelled before session commit")
                );
                assert_eq!(bytes, b"\"original\"");
            } else {
                saved.unwrap();
                assert_eq!(serde_json::from_slice::<String>(&bytes).unwrap(), text);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    assert_eq!(
                        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                        0o600
                    );
                }
            }
            assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn exiting_store_prevents_an_abandoned_writer_from_committing() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("snapshot.json");
        std::fs::write(&path, b"\"original\"").unwrap();
        let shutdown = CancellationToken::new();
        let (started, receiver) = tokio::sync::oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let value = GatedJson {
            started: std::sync::Mutex::new(Some(started)),
            release: std::sync::Mutex::new(wait),
            value: "abandoned snapshot".to_owned(),
        };
        let mut writer = Box::pin(atomic_json_guarded(
            &path,
            value,
            None,
            Some(&shutdown),
            None,
        ));
        assert!(futures_util::poll!(&mut writer).is_pending());
        receiver.await.unwrap();
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 2);

        // Exit does not await the blocked serializer. Its token still prevents
        // the detached worker from replacing a snapshot once it is released.
        shutdown.cancel();
        drop(writer);
        assert_eq!(std::fs::read(&path).unwrap(), b"\"original\"");
        release.send(()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while std::fs::read_dir(directory.path()).unwrap().count() != 1 {
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"\"original\"");
    }

    #[tokio::test]
    async fn failed_serialization_preserves_snapshot_and_removes_temporary_file() {
        struct InvalidJson;
        impl Serialize for InvalidJson {
            fn serialize<S: serde::Serializer>(
                &self,
                serializer: S,
            ) -> std::result::Result<S::Ok, S::Error> {
                use serde::ser::SerializeSeq;
                let mut sequence = serializer.serialize_seq(None)?;
                sequence.serialize_element(&"partial output")?;
                Err(serde::ser::Error::custom("serialization failed"))
            }
        }
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("snapshot.json");
        std::fs::write(&path, b"\"original\"").unwrap();
        let error = atomic_json(&path, InvalidJson).await.unwrap_err();
        assert!(error.to_string().contains("serialization failed"));
        assert_eq!(std::fs::read(&path).unwrap(), b"\"original\"");
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn atomic_writer_reports_worker_panics() {
        struct PanickingJson;
        impl Serialize for PanickingJson {
            fn serialize<S: serde::Serializer>(
                &self,
                _: S,
            ) -> std::result::Result<S::Ok, S::Error> {
                panic!("serializer panicked");
            }
        }
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("snapshot.json");
        let error = atomic_json(&path, PanickingJson).await.unwrap_err();
        assert_eq!(error.to_string(), "Session writer failed");
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn saves_only_nonempty_sessions_and_skips_corruption() {
        let home = configured_home();
        let (config, models) = config::load(home.path()).await.unwrap();
        let mut session = Session::new(
            home.path(),
            &models.default_selection(&config).unwrap(),
            String::new(),
        );
        let store = Store::new(home.path(), home.path());
        store.save(&session).await.unwrap();
        assert!(store.list().await.unwrap().is_empty());
        session.messages.push(Message::user("hello".into()));
        store.save(&session).await.unwrap();
        assert_eq!(store.load(None).await.unwrap().unwrap().title(), "hello");
        tokio::fs::write(
            store
                .directory
                .join(format!("{}.jsonl", uuid::Uuid::new_v4())),
            b"bad",
        )
        .await
        .unwrap();
        assert_eq!(store.list().await.unwrap().len(), 1);
        assert!(store.load(Some("../etc")).await.is_err());
    }
    #[tokio::test]
    async fn listing_reads_only_the_summary_line() {
        let home = configured_home();
        let (store, mut session) = store_fixture(home.path()).await;
        session.messages.push(Message::user("second".into()));
        session.title = Some("summarized".into());
        store.save(&session).await.unwrap();
        // Damage the history line: listing must not depend on it at all.
        let path = store.directory.join(format!("{}.jsonl", session.id));
        let text = std::fs::read_to_string(&path).unwrap();
        let (header, _) = text.split_once('\n').unwrap();
        std::fs::write(&path, format!("{header}\n{{ truncated")).unwrap();
        let listed = store.list().await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].title, "summarized");
        assert_eq!(listed[0].updated_at, session.last_activity_at() as f64);
        assert!(store.load(Some(&session.id)).await.is_err());
    }
    #[tokio::test]
    async fn a_pointer_without_its_snapshot_has_nothing_to_resume() {
        let home = configured_home();
        let (store, session) = store_fixture(home.path()).await;
        // A session stored in a retired format leaves its latest pointer behind.
        tokio::fs::remove_file(store.directory.join(format!("{}.jsonl", session.id)))
            .await
            .unwrap();
        assert!(store.load(None).await.unwrap().is_none());
        assert!(store.load(Some(&session.id)).await.is_err());
    }
    #[tokio::test]
    async fn catalog_summarizes_every_store_from_its_headers() {
        let home = configured_home();
        let (config, models) = config::load(home.path()).await.unwrap();
        let selection = models.default_selection(&config).unwrap();
        let first = home.path().join("first");
        let second = home.path().join("second");
        let mut ids = vec![];
        for (index, directory) in [&first, &second].into_iter().enumerate() {
            std::fs::create_dir_all(directory).unwrap();
            let mut session = Session::new(home.path(), &selection, String::new());
            session.cwd = directory.to_string_lossy().into_owned();
            session.owner = session.cwd.clone();
            session
                .messages
                .push(Message::user(format!("task {index}")));
            Store::new(home.path(), directory)
                .save(&session)
                .await
                .unwrap();
            ids.push(session.id);
        }
        let catalog = Store::catalog(home.path()).await.unwrap();
        assert_eq!(catalog.len(), 2);
        for (index, directory) in [&first, &second].into_iter().enumerate() {
            let (summary, cwd, owner) = catalog
                .iter()
                .find(|(summary, _, _)| summary.id == ids[index])
                .unwrap();
            assert_eq!(summary.title, format!("task {index}"));
            assert_eq!(cwd, directory);
            assert_eq!(owner, directory);
        }
    }
    #[tokio::test]
    async fn delete_removes_the_snapshot_and_the_matching_latest_pointer() {
        let home = configured_home();
        let (config, models) = config::load(home.path()).await.unwrap();
        let selection = models.default_selection(&config).unwrap();
        let store = Store::new(home.path(), home.path());
        let mut first = Session::new(home.path(), &selection, String::new());
        first.messages.push(Message::user("first".into()));
        store.save(&first).await.unwrap();
        let checkpoint = store
            .directory
            .join("runs")
            .join(format!("{}.json", first.id));
        assert!(
            !checkpoint.exists(),
            "Runtime history must not be saved a second time"
        );
        assert!(store.delete("../unsafe").await.is_err());
        let mut second = Session::new(home.path(), &selection, String::new());
        second.messages.push(Message::user("second".into()));
        store.save(&second).await.unwrap();
        assert_eq!(store.list().await.unwrap().len(), 2);

        // The inactive snapshot goes away while the latest pointer stays.
        store.delete(&first.id).await.unwrap();
        assert!(!checkpoint.exists());
        let listed = store.list().await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, second.id);
        assert!(store.load(Some(&first.id)).await.is_err());
        assert_eq!(store.load(None).await.unwrap().unwrap().id, second.id);

        // A repeated delete stays quiet, and an unknown ID is not an error.
        store.delete(&first.id).await.unwrap();
        store
            .delete(&uuid::Uuid::new_v4().to_string())
            .await
            .unwrap();

        // Deleting the snapshot the pointer names clears the pointer too.
        store.delete(&second.id).await.unwrap();
        assert!(store.list().await.unwrap().is_empty());
        assert!(store.load(None).await.unwrap().is_none());
        assert!(store.delete("../etc").await.is_err());
    }
    #[tokio::test]
    async fn delete_preserves_the_snapshot_when_the_latest_pointer_cannot_be_read() {
        let home = configured_home();
        let (store, session) = store_fixture(home.path()).await;
        let snapshot = store.directory.join(format!("{}.jsonl", session.id));
        let before = tokio::fs::read(&snapshot).await.unwrap();
        let pointer = store.directory.join("latest.json");
        let pointer_bytes = tokio::fs::read(&pointer).await.unwrap();
        // A directory produces a non-NotFound read error without relying on
        // permission restrictions that privileged test runners can bypass.
        tokio::fs::remove_file(&pointer).await.unwrap();
        tokio::fs::create_dir(&pointer).await.unwrap();

        let error = store.delete(&session.id).await.unwrap_err();
        assert_ne!(
            error.downcast_ref::<std::io::Error>().unwrap().kind(),
            std::io::ErrorKind::NotFound
        );
        assert_eq!(tokio::fs::read(&snapshot).await.unwrap(), before);

        tokio::fs::remove_dir(&pointer).await.unwrap();
        tokio::fs::write(&pointer, pointer_bytes).await.unwrap();
        assert_eq!(store.load(None).await.unwrap().unwrap().id, session.id);
        store.delete(&session.id).await.unwrap();
        assert!(store.load(None).await.unwrap().is_none());
    }
    #[tokio::test]
    async fn delete_removes_the_snapshot_when_the_latest_pointer_is_missing() {
        let home = configured_home();
        let (store, session) = store_fixture(home.path()).await;
        tokio::fs::remove_file(store.directory.join("latest.json"))
            .await
            .unwrap();

        store.delete(&session.id).await.unwrap();
        assert!(store.list().await.unwrap().is_empty());
        assert!(store.load(None).await.unwrap().is_none());
        store.delete(&session.id).await.unwrap();
    }
    #[tokio::test]
    async fn invalid_provider_state_is_rejected_without_overwriting_history() {
        let home = configured_home();
        let (store, mut session) = store_fixture(home.path()).await;
        let path = store.directory.join(format!("{}.jsonl", session.id));
        let before = tokio::fs::read(&path).await.unwrap();
        let mut assistant = Message::assistant();
        assistant.finished_at = Some(now());
        assistant.provider_state = Some(crate::core::model::ProviderState {
            format_version: 0,
            protocol: "openai-responses".into(),
            model: "old-model".into(),
            source: "legacy".into(),
            items: vec![json!({"type":"reasoning","encrypted_content":"old-private-state"})],
        });
        session.messages.push(assistant);
        assert!(
            store
                .save(&session)
                .await
                .unwrap_err()
                .to_string()
                .contains("Unsupported provider state")
        );
        assert_eq!(tokio::fs::read(path).await.unwrap(), before);
    }

    #[tokio::test]
    async fn round_trips_messages_summary_and_notices_with_a_summary_header() {
        let home = configured_home();
        let (config, models) = config::load(home.path()).await.unwrap();
        let store = Store::new(home.path(), home.path());
        let mut session = Session::new(
            home.path(),
            &models.default_selection(&config).unwrap(),
            "instructions".into(),
        );
        session.messages.push(Message::user("hello".into()));
        session.messages.push(Message {
            text: "reply".into(),
            reasoning: "think".into(),
            finished_at: Some(now()),
            tokens: Some(10),
            ..Message::assistant()
        });
        session.summary = "summary".into();
        session.first_kept = 1;
        let mut notice = item(ItemKind::Notice, "Context compacted".into());
        notice.status = Some("compacted".into());
        session.notices.push((2, notice));
        store.save(&session).await.unwrap();
        let path = store.directory.join(format!("{}.jsonl", session.id));
        let before = std::fs::read(&path).unwrap();
        let text = std::str::from_utf8(&before).unwrap();
        let (header, snapshot) = text.split_once('\n').unwrap();
        let header: Value = serde_json::from_str(header).unwrap();
        assert_eq!(header["formatVersion"], SESSION_FORMAT_VERSION);
        assert_eq!(header["title"], "hello");
        assert_eq!(header["updatedAt"], session.last_activity_at());
        let value: Value = serde_json::from_str(snapshot).unwrap();
        assert!(value.get("version").is_none());
        let restored = store.load(None).await.unwrap().unwrap();
        assert_eq!(restored.summary, "summary");
        assert_eq!(restored.first_kept, 1);
        assert_eq!(restored.instructions, "instructions");
        assert_eq!(restored.tokens(), None);
        assert_eq!(restored.items(), session.items());
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[tokio::test]
    async fn thinking_items_time_thinking_from_the_first_returned_content() {
        let home = configured_home();
        let (config, models) = config::load(home.path()).await.unwrap();
        let mut session = Session::new(
            home.path(),
            &models.default_selection(&config).unwrap(),
            String::new(),
        );
        session.messages.push(Message {
            role: "assistant".into(),
            text: "answer".into(),
            reasoning: "hmm".into(),
            started_at: 200,
            reasoning_started_at: Some(300),
            reasoning_finished_at: Some(500),
            finished_at: Some(600),
            ..Message::default()
        });
        let thinking = session
            .items()
            .into_iter()
            .find(|item| item.kind == ItemKind::Thinking)
            .unwrap();
        assert_eq!(
            thinking.started_at,
            Some(300),
            "the timer starts when thinking returned, not at request dispatch"
        );
        assert_eq!(thinking.finished_at, Some(500));
        assert_eq!(thinking.status.as_deref(), Some("success"));
        // Rounds without a recorded thinking clock (fold-only thinking, or
        // recorded before the clock existed) show no duration at all.
        session.messages[0].reasoning_started_at = None;
        session.messages[0].reasoning_finished_at = None;
        let thinking = session
            .items()
            .into_iter()
            .find(|item| item.kind == ItemKind::Thinking)
            .unwrap();
        assert_eq!(thinking.started_at, None);
        assert_eq!(thinking.finished_at, Some(600));
        // A thinking round still running shows its live clock from the same start.
        session.messages[0].reasoning_started_at = Some(300);
        session.messages[0].reasoning_finished_at = None;
        session.messages[0].finished_at = None;
        let thinking = session
            .items()
            .into_iter()
            .find(|item| item.kind == ItemKind::Thinking)
            .unwrap();
        assert_eq!(thinking.started_at, Some(300));
        assert_eq!(thinking.finished_at, None);
        assert_eq!(thinking.status.as_deref(), Some("running"));
    }
    #[tokio::test]
    async fn context_usage_ignores_retained_pre_compaction_replies_until_successful_new_usage() {
        let home = configured_home();
        let (config, models) = config::load(home.path()).await.unwrap();
        let mut session = Session::new(
            home.path(),
            &models.default_selection(&config).unwrap(),
            String::new(),
        );
        assert_eq!(session.tokens(), Some(0));
        session.messages.push(Message::user("goal".into()));
        session.messages.push(Message {
            finished_at: Some(now()),
            tokens: Some(100),
            ..Message::assistant()
        });
        assert_eq!(session.tokens(), Some(100));
        let mut notice = item(ItemKind::Notice, "Context compacted".into());
        notice.status = Some("compacted".into());
        session
            .notices
            .push((session.messages.len(), notice.clone()));
        assert_eq!(session.tokens(), None);
        // Receiving usage before stream completion does not make a failed/unfinished
        // request authoritative. Missing usage must not resurrect the old count.
        session.messages.push(Message {
            tokens: Some(20),
            ..Message::assistant()
        });
        assert_eq!(session.tokens(), None);
        session.messages.last_mut().unwrap().tokens = None;
        session.messages.last_mut().unwrap().finished_at = Some(now());
        assert_eq!(session.tokens(), None);
        session.messages.push(Message {
            tokens: Some(30),
            finished_at: Some(now()),
            ..Message::assistant()
        });
        assert_eq!(session.tokens(), Some(30));
        let mut failure = item(ItemKind::Notice, "Compaction failed".into());
        failure.status = Some("compactionError".into());
        session.notices.push((session.messages.len(), failure));
        assert_eq!(session.tokens(), Some(30));
        session.notices.push((session.messages.len(), notice));
        assert_eq!(session.tokens(), None);
        let store = Store::new(home.path(), home.path());
        store.save(&session).await.unwrap();
        let mut restored = store.load(None).await.unwrap().unwrap();
        assert_eq!(restored.tokens(), None);
        restored.messages.push(Message {
            tokens: Some(0),
            finished_at: Some(now()),
            ..Message::assistant()
        });
        assert_eq!(
            restored.tokens(),
            Some(0),
            "zero is a real report, not unknown"
        );
    }

    #[tokio::test]
    async fn rejects_both_retired_jsonl_versions_without_listing_or_rewriting_them() {
        let home = configured_home();
        let (store, session) = store_fixture(home.path()).await;
        let path = store.directory.join(format!("{}.jsonl", session.id));
        for version in [1, 2] {
            let mut header = SessionHeader::of(&session);
            header.format_version = version;
            let bytes = format!(
                "{}\n{}\n",
                serde_json::to_string(&header).unwrap(),
                serde_json::to_string(&session).unwrap()
            )
            .into_bytes();
            std::fs::write(&path, &bytes).unwrap();
            let error = store.load(Some(&session.id)).await.unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("Unsupported session format version")
            );
            assert!(store.list().await.unwrap().is_empty());
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        }
    }

    #[tokio::test]
    async fn rejects_snapshots_in_retired_formats_without_rewriting_them() {
        let home = tempfile::tempdir().unwrap();
        let store = Store::new(home.path(), home.path());
        std::fs::create_dir_all(&store.directory).unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let document = json!({"id":id,"cwd":home.path().to_string_lossy(),"provider":"test","model":"model","thinkingLevel":"off","messages":[{"role":"user","content":"hello","timestamp":1}]});
        let bytes = serde_json::to_vec(&document).unwrap();
        // The old single-JSON file is neither listed nor loaded, but it stays put.
        let path = store.directory.join(format!("{id}.json"));
        std::fs::write(&path, &bytes).unwrap();
        assert!(store.load(Some(&id)).await.is_err());
        assert!(store.list().await.unwrap().is_empty());
        assert_eq!(std::fs::read(path).unwrap(), bytes);
    }
    #[tokio::test]
    async fn session_dates_and_order_use_recorded_activity_not_file_mtime_or_reopening() {
        let home = configured_home();
        let (config, models) = config::load(home.path()).await.unwrap();
        let selection = models.default_selection(&config).unwrap();
        let store = Store::new(home.path(), home.path());
        let mut older = Session::new(home.path(), &selection, String::new());
        older.messages = vec![
            Message {
                role: "user".into(),
                text: "older".into(),
                started_at: 100,
                ..Message::default()
            },
            Message {
                role: "assistant".into(),
                text: "reply".into(),
                started_at: 200,
                reasoning_finished_at: Some(300),
                finished_at: Some(500),
                ..Message::default()
            },
        ]
        .into();
        let mut newer = Session::new(home.path(), &selection, String::new());
        newer.messages = vec![
            Message {
                role: "user".into(),
                text: "newer".into(),
                started_at: 600,
                ..Message::default()
            },
            Message {
                role: "assistant".into(),
                started_at: 700,
                finished_at: Some(900),
                ..Message::default()
            },
        ]
        .into();
        let mut notice = item(ItemKind::Notice, "Context compaction failed".into());
        notice.status = Some("compactionError".into());
        notice.started_at = Some(1000);
        notice.finished_at = Some(1200);
        newer.notices.push((2, notice));
        store.save(&newer).await.unwrap();
        store.save(&older).await.unwrap();
        let path = store.directory.join(format!("{}.jsonl", older.id));
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(
                std::fs::FileTimes::new().set_modified(
                    std::time::SystemTime::now() + std::time::Duration::from_secs(86400),
                ),
            )
            .unwrap();
        let first = store.list().await.unwrap();
        assert_eq!(
            first.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            [newer.id.as_str(), older.id.as_str()]
        );
        assert_eq!(first[0].updated_at, 1200.0);
        assert_eq!(first[1].updated_at, 500.0);
        let restored = store.load(Some(&older.id)).await.unwrap().unwrap();
        store.save(&restored).await.unwrap();
        let after = store.list().await.unwrap();
        assert_eq!(after[0].id, newer.id);
        assert_eq!(after[1].updated_at, 500.0);
    }

    #[tokio::test]
    async fn listing_and_repairing_interrupted_sessions_do_not_invent_new_activity_times() {
        let home = configured_home();
        let (config, models) = config::load(home.path()).await.unwrap();
        let store = Store::new(home.path(), home.path());
        let mut session = Session::new(
            home.path(),
            &models.default_selection(&config).unwrap(),
            String::new(),
        );
        session.messages = vec![
            Message {
                role: "user".into(),
                text: "goal".into(),
                started_at: 1000,
                ..Message::default()
            },
            Message {
                role: "assistant".into(),
                started_at: 1100,
                calls: vec![ToolCall {
                    id: "pending".into(),
                    name: "bash".into(),
                    arguments: "{}".into(),
                }],
                ..Message::default()
            },
        ]
        .into();
        let mut notice = item(ItemKind::Notice, "Compacting context".into());
        notice.status = Some("compacting".into());
        notice.started_at = Some(1200);
        session.notices.push((2, notice));
        store.save(&session).await.unwrap();
        let path = store.directory.join(format!("{}.jsonl", session.id));
        let original = std::fs::read(&path).unwrap();
        for _ in 0..2 {
            assert_eq!(store.list().await.unwrap()[0].updated_at, 1200.0);
            assert_eq!(std::fs::read(&path).unwrap(), original);
        }
        let restored = store.load(Some(&session.id)).await.unwrap().unwrap();
        assert_eq!(restored.messages[1].finished_at, Some(1200));
        assert_eq!(restored.messages[2].finished_at, Some(1200));
        assert!(restored.messages[2].is_error);
        assert_eq!(restored.notices[0].1.finished_at, Some(1200));
        assert_eq!(restored.last_activity_at(), 1200);
        store.save(&restored).await.unwrap();
        assert_eq!(store.list().await.unwrap()[0].updated_at, 1200.0);
    }

    #[tokio::test]
    async fn recovery_keeps_compaction_boundaries_and_notices_attached_to_original_messages() {
        let home = configured_home();
        let (config, models) = config::load(home.path()).await.unwrap();
        let store = Store::new(home.path(), home.path());
        let mut session = Session::new(
            home.path(),
            &models.default_selection(&config).unwrap(),
            String::new(),
        );
        session.messages = vec![
            Message::user("old goal".into()),
            Message {
                calls: vec![ToolCall {
                    id: "pending".into(),
                    name: "write".into(),
                    arguments: "{}".into(),
                }],
                ..Message::assistant()
            },
            Message::user("retained goal".into()),
            Message {
                text: "retained reply".into(),
                finished_at: Some(now()),
                tokens: Some(42),
                ..Message::assistant()
            },
        ]
        .into();
        session.first_kept = 2;
        session.summary = "old context".into();
        let mut notice = item(ItemKind::Notice, "Context compacted".into());
        notice.status = Some("compacted".into());
        session.notices.push((4, notice));
        store.save(&session).await.unwrap();

        let restored = store.load(None).await.unwrap().unwrap();
        assert_eq!(restored.messages.len(), 5);
        assert_eq!(restored.first_kept, 3);
        assert_eq!(restored.messages[restored.first_kept].text, "retained goal");
        assert_eq!(restored.notices[0].0, 5);
        assert_eq!(restored.tokens(), None);
        assert_eq!(restored.items().last().unwrap().text, "Context compacted");
        // A repaired snapshot must remain loadable and repair must be idempotent.
        store.save(&restored).await.unwrap();
        let again = store.load(None).await.unwrap().unwrap();
        assert_eq!(again.messages.len(), 5);
        assert_eq!(again.first_kept, 3);
        assert_eq!(again.notices[0].0, 5);
    }

    #[tokio::test]
    async fn repairs_interrupted_tool_calls() {
        let home = configured_home();
        let (config, models) = config::load(home.path()).await.unwrap();
        let mut session = Session::new(
            home.path(),
            &models.default_selection(&config).unwrap(),
            String::new(),
        );
        session.messages = vec![Message {
            calls: vec![ToolCall {
                id: "one".into(),
                name: "bash".into(),
                arguments: "{}".into(),
            }],
            ..Message::assistant()
        }]
        .into();
        repair_calls(&mut session, 100);
        assert_eq!(session.messages[1].tool_call_id, "one");
        assert!(session.messages[1].is_error);
        assert_eq!(session.first_kept, 0);
    }

    #[test]
    fn windows_directory_normalization_handles_prefixes_slashes_and_unc() {
        assert_eq!(
            normalize_windows_directory_str(r"\\?\C:\Users\User\Repo"),
            r"C:\Users\User\Repo"
        );
        assert_eq!(
            normalize_windows_directory_str(r"\??\c:\users\user\repo\"),
            r"C:\users\user\repo"
        );
        assert_eq!(
            normalize_windows_directory_str(r"c:/users/user/repo/"),
            r"C:\users\user\repo"
        );
        assert_eq!(normalize_windows_directory_str(r"c:\"), r"C:\");
        assert_eq!(normalize_windows_directory_str(r"\\?\c:\"), r"C:\");
        assert_eq!(normalize_windows_directory_str(r"C:"), r"C:");
        assert_eq!(normalize_windows_directory_str(r"\\?\中文"), r"\\?\中文");
        assert_eq!(
            normalize_windows_directory_str(r"\\?\UNC\server\share\repo"),
            r"\\server\share\repo"
        );
        assert_eq!(
            normalize_windows_directory_str(r"\??\unc\server\share\repo\"),
            r"\\server\share\repo"
        );
        assert_eq!(
            normalize_windows_directory_str(r"//server/share/repo/"),
            r"\\server\share\repo"
        );
        assert_eq!(
            normalize_windows_directory_str(r"\\server\share"),
            r"\\server\share"
        );
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_plain_and_canonical_prefixed_stores_share_identity_and_ownership() {
        let home = configured_home();
        let (config, models) = config::load(home.path()).await.unwrap();
        let selection = models.default_selection(&config).unwrap();
        let plain_cwd = home.path();
        let canonical_str = format!(r"\\?\{}", plain_cwd.display());
        let canonical_cwd = Path::new(&canonical_str);

        let store_plain = Store::new(home.path(), plain_cwd);
        let store_canonical = Store::new(home.path(), canonical_cwd);
        assert_eq!(store_plain.directory, store_canonical.directory);
        assert_eq!(store_plain.cwd, store_canonical.cwd);

        // Save with canonical-prefixed session and canonical store
        let mut session = Session::new(canonical_cwd, &selection, String::new());
        session
            .messages
            .push(Message::user("canonical task".into()));
        store_canonical.save(&session).await.unwrap();

        // Load with plain store
        let loaded = store_plain.load(Some(&session.id)).await.unwrap().unwrap();
        assert_eq!(loaded.id, session.id);
        assert_eq!(loaded.title(), "canonical task");

        // List with plain store finds the session and passes ownership filter
        let listed = store_plain.list().await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, session.id);

        // Save modification with plain store
        let mut modified = loaded.clone();
        modified.messages.push(Message {
            role: "assistant".into(),
            text: "reply".into(),
            finished_at: Some(now()),
            ..Message::default()
        });
        store_plain.save(&modified).await.unwrap();

        // Load with canonical store
        let loaded_again = store_canonical.load(None).await.unwrap().unwrap();
        assert_eq!(loaded_again.id, session.id);
        assert_eq!(loaded_again.messages.len(), 2);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_case_and_unc_literal_identity_resolution() {
        let home = tempfile::tempdir().unwrap();

        // Drive letter case and slash normalization
        let drive_upper = Path::new(r"C:\Sparrow\Workspace");
        let drive_lower = Path::new(r"c:\sparrow\workspace");
        let drive_slashes = Path::new(r"c:/sparrow/workspace/");
        let drive_verbatim = Path::new(r"\\?\c:\sparrow\workspace\");
        let drive_device = Path::new(r"\??\C:\Sparrow\Workspace");

        let store_upper = Store::new(home.path(), drive_upper);
        let store_lower = Store::new(home.path(), drive_lower);
        let store_slashes = Store::new(home.path(), drive_slashes);
        let store_verbatim = Store::new(home.path(), drive_verbatim);
        let store_device = Store::new(home.path(), drive_device);

        assert_eq!(store_upper.directory, store_device.directory);
        assert_eq!(store_upper.directory, store_lower.directory);
        assert_eq!(store_slashes.directory, store_verbatim.directory);
        assert_eq!(store_slashes.directory, store_lower.directory);
        assert!(same_store_directory(
            &drive_upper.to_string_lossy(),
            &drive_lower.to_string_lossy()
        ));
        assert!(same_store_directory(
            &drive_verbatim.to_string_lossy(),
            &drive_slashes.to_string_lossy()
        ));

        // UNC literal normalization
        let unc_plain = Path::new(r"\\server\share\repo");
        let unc_verbatim = Path::new(r"\\?\UNC\server\share\repo");
        let unc_device = Path::new(r"\??\UNC\server\share\repo\");
        let unc_slashes = Path::new(r"//server/share/repo");

        let store_unc_plain = Store::new(home.path(), unc_plain);
        let store_unc_verbatim = Store::new(home.path(), unc_verbatim);
        let store_unc_device = Store::new(home.path(), unc_device);
        let store_unc_slashes = Store::new(home.path(), unc_slashes);

        assert_eq!(store_unc_plain.directory, store_unc_verbatim.directory);
        assert_eq!(store_unc_plain.directory, store_unc_device.directory);
        assert_eq!(store_unc_plain.directory, store_unc_slashes.directory);
        assert_eq!(store_unc_plain.cwd, r"\\server\share\repo");
        assert!(same_store_directory(
            &unc_plain.to_string_lossy(),
            &unc_verbatim.to_string_lossy()
        ));
        assert!(same_store_directory(
            &unc_slashes.to_string_lossy(),
            &unc_device.to_string_lossy()
        ));
    }

    #[tokio::test]
    async fn snapshot_reader_retries_when_base_rotates_before_wal_replay() {
        let home = configured_home();
        let (config, models) = config::load(home.path()).await.unwrap();
        let selection = models.default_selection(&config).unwrap();
        let store = Store::new(home.path(), home.path());
        let mut session = Session::new(home.path(), &selection, String::new());
        session.messages.push(Message::user("base".into()));
        store.save(&session).await.unwrap();
        session.messages.push(Message::user("wal".into()));
        store.save(&session).await.unwrap();
        let path = store.snapshot_path_for_test(&session.id);
        let journal = journal::Journal::default();
        let mut attempts = 0;
        let restored = journal::consistent_read(&path, |reader, header| {
            attempts += 1;
            if attempts == 1 {
                // Reader already opened the old base; writer replaces it and
                // retires the WAL before the reader gets around to replaying it.
                journal.commit(&path, session.clone(), true, None, None)?;
            }
            let stored: storage::StoredSession = serde_json::from_reader(reader)?;
            journal::replay(&path, header, stored.decode()?)
        })
        .unwrap();
        assert_eq!(attempts, 2);
        assert_eq!(restored.messages.len(), 2);
        assert_eq!(restored.messages[1].text, "wal");
    }

    #[tokio::test]
    async fn wal_appends_deltas_compacts_at_threshold_and_recovers_torn_tail_while_failing_closed_on_corrupt_frame()
     {
        use std::io::Write as _;

        let home = configured_home();
        let (config, models) = config::load(home.path()).await.unwrap();
        let selection = models.default_selection(&config).unwrap();
        let store = Store::new(home.path(), home.path());

        let mut session = Session::new(home.path(), &selection, String::new());
        session.messages.push(Message {
            role: "user".into(),
            text: "first prompt".into(),
            started_at: 1_000,
            ..Message::default()
        });
        store.save(&session).await.unwrap();

        let base_path = store.directory.join(format!("{}.jsonl", session.id));
        let wal_path = journal::sidecar(&base_path, "wal");
        let latest_path = store.directory.join("latest.json");
        let initial_base = std::fs::read(&base_path).unwrap();
        let initial_latest = std::fs::read(&latest_path).unwrap();
        assert!(!wal_path.exists());

        // Steady-state message append writes only to .wal without rewriting base .jsonl.
        session.messages.push(Message {
            role: "assistant".into(),
            text: "first reply".into(),
            started_at: 1_100,
            finished_at: Some(1_500),
            tokens: Some(42),
            ..Message::default()
        });
        store.save(&session).await.unwrap();
        assert!(wal_path.exists());
        assert_eq!(std::fs::read(&base_path).unwrap(), initial_base);
        assert_eq!(std::fs::read(&latest_path).unwrap(), initial_latest);

        // Catalog listing and offline `sparrow inspect` both observe WAL frames.
        let listed = store.list().await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].updated_at, 1_500.0);
        let inspected = inspect::inspect(&base_path, None, 10, None).unwrap();
        assert_eq!(inspected["messages"], 2);
        assert_eq!(inspected["roles"]["assistant"], 1);

        // A torn trailing WAL line (no newline) recovers prior frames and is
        // truncated cleanly before the next append.
        {
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&wal_path)
                .unwrap();
            file.write_all(br#"{"epoch":"torn","sequence":99"#).unwrap();
            file.sync_all().unwrap();
        }
        let recovered = store.load(Some(&session.id)).await.unwrap().unwrap();
        assert_eq!(recovered.messages.len(), 2);
        assert_eq!(recovered.messages[1].text, "first reply");

        session.messages.push(Message {
            role: "user".into(),
            text: "second prompt".into(),
            started_at: 2_000,
            ..Message::default()
        });
        store.save(&session).await.unwrap();
        assert_eq!(std::fs::read(&base_path).unwrap(), initial_base);
        let reloaded = store.load(Some(&session.id)).await.unwrap().unwrap();
        assert_eq!(reloaded.messages.len(), 3);
        assert_eq!(reloaded.messages[2].text, "second prompt");

        // Fresh Store instance loads the WAL-replayed session and rotates to a new
        // base epoch on its first save, retiring the old .wal cleanly.
        let second_store = Store::new(home.path(), home.path());
        let mut from_second = second_store.load(Some(&session.id)).await.unwrap().unwrap();
        assert_eq!(from_second.messages.len(), 3);
        from_second.messages.push(Message {
            role: "assistant".into(),
            text: "second reply".into(),
            started_at: 2_100,
            finished_at: Some(2_400),
            ..Message::default()
        });
        second_store.save(&from_second).await.unwrap();
        assert!(!wal_path.exists());
        assert_ne!(std::fs::read(&base_path).unwrap(), initial_base);

        // Exceeding MAX_RECORDS (64) compacts WAL back into base .jsonl automatically.
        for step in 0..65u64 {
            from_second.messages.push(Message {
                role: "user".into(),
                text: format!("step-{step}"),
                started_at: 3_000 + step,
                ..Message::default()
            });
            second_store.save(&from_second).await.unwrap();
        }
        assert!(
            !wal_path.exists(),
            "65th frame after base epoch must compact WAL back into base"
        );
        assert_eq!(
            second_store
                .load(Some(&session.id))
                .await
                .unwrap()
                .unwrap()
                .messages
                .len(),
            69
        );

        // Append two valid WAL frames, then corrupt the first complete frame:
        // both load() and inspect_path() must fail closed rather than drop history.
        for extra in ["frame-one", "frame-two"] {
            from_second.messages.push(Message::user(extra.into()));
            second_store.save(&from_second).await.unwrap();
        }
        assert!(wal_path.exists());
        let wal_text = std::fs::read_to_string(&wal_path).unwrap();
        let mut lines: Vec<String> = wal_text.lines().map(ToOwned::to_owned).collect();
        assert_eq!(lines.len(), 2);
        lines[0] = lines[0].replacen("frame-one", "tampered!", 1);
        std::fs::write(&wal_path, format!("{}\n", lines.join("\n"))).unwrap();
        assert!(second_store.load(Some(&session.id)).await.is_err());
        assert!(inspect::inspect(&base_path, None, 10, None).is_err());
    }
}
