use super::{config::Selection, registry::Target};
use crate::protocol::{ConversationItem, ItemKind, SessionSummary};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use tokio_util::sync::CancellationToken;

pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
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
}
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Message {
    pub role: String,
    pub text: String,
    pub display_text: Option<String>,
    pub reasoning: String,
    pub calls: Vec<ToolCall>,
    pub tool_call_id: String,
    pub tool_name: String,
    pub is_error: bool,
    pub images: Vec<Value>,
    pub started_at: u64,
    pub finished_at: Option<u64>,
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
    pub fn user(text: String) -> Self {
        Self {
            role: "user".into(),
            text,
            started_at: now(),
            ..Self::default()
        }
    }
    pub fn assistant() -> Self {
        Self {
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
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Session {
    pub id: String,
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
    pub messages: Vec<Message>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub instructions: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_instructions: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub initial_mcp_catalog: Vec<super::mcp::PromptServer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_tools: Option<Vec<super::registry::Declaration>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context_changes: Vec<super::context::Change>,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub first_kept: usize,
    /// File lists carried cumulatively across compactions (pi's `CompactionDetails`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction_details: Option<super::compaction::CompactionDetails>,
    #[serde(default)]
    pub notices: Vec<(usize, ConversationItem)>,
}
impl Session {
    pub fn new(cwd: &Path, selection: &Selection, instructions: String) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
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
            messages: vec![],
            title: None,
            instructions,
            initial_instructions: None,
            initial_mcp_catalog: vec![],
            initial_tools: None,
            context_changes: vec![],
            summary: String::new(),
            first_kept: 0,
            compaction_details: None,
            notices: vec![],
        }
    }
    pub fn cwd_at(&self, index: usize) -> &str {
        self.workspace_changes
            .iter()
            .rev()
            .find(|change| change.at <= index)
            .map(|change| change.to.as_str())
            .or_else(|| {
                self.workspace_changes
                    .first()
                    .map(|change| change.from.as_str())
            })
            .unwrap_or(&self.cwd)
    }
    pub fn workspace_context(&self) -> String {
        if self.workspace_changes.is_empty() {
            return String::new();
        }
        let changes = self.workspace_changes.iter().map(|change| format!(
            "Before message {}: working directory changed from {} to {}; baseline commit {}.",
            change.at, change.from, change.to, change.baseline
        )).collect::<Vec<_>>().join("\n");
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
    pub fn items(&self) -> Vec<ConversationItem> {
        self.items_with_notices(&[])
    }

    /// Merge runtime-only notices for display without changing persisted history.
    pub fn items_with_notices(
        &self,
        transient: &[(usize, ConversationItem)],
    ) -> Vec<ConversationItem> {
        let mut items = Vec::with_capacity(self.messages.len() + transient.len());
        for (index, message) in self.messages.iter().enumerate() {
            for (_, notice) in self
                .notices
                .iter()
                .chain(transient)
                .filter(|(at, _)| *at == index)
            {
                items.push(notice.clone());
            }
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
                        thinking.started_at = Some(message.started_at);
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
                        tool.output = result.map(|m| m.text.clone());
                        items.push(tool);
                    }
                }
                _ => {}
            }
        }
        for (_, notice) in self
            .notices
            .iter()
            .chain(transient)
            .filter(|(at, _)| *at == self.messages.len())
        {
            items.push(notice.clone());
        }
        items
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
    }
}
pub fn tool_command(name: &str, args: &Value) -> String {
    match name {
        "read" | "write" | "edit" => args["path"].as_str().unwrap_or("").into(),
        "bash" => args["command"].as_str().unwrap_or("").into(),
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
        _ => args.to_string(),
    }
}
#[derive(Clone)]
pub struct Store {
    directory: PathBuf,
    cwd: String,
}
impl Store {
    pub fn new(home: &Path, cwd: &Path) -> Self {
        let cwd = cwd.to_string_lossy().into_owned();
        let hash = format!("{:x}", Sha256::digest(cwd.as_bytes()));
        Self {
            directory: home.join(".local/share/sparrow/sessions").join(&hash[..24]),
            cwd,
        }
    }
    pub async fn save(&self, session: &Session) -> Result<()> {
        self.save_inner(session, None).await
    }
    pub async fn save_cancellable(
        &self,
        session: &Session,
        cancel: &CancellationToken,
    ) -> Result<()> {
        self.save_inner(session, Some(cancel)).await
    }
    async fn save_inner(
        &self,
        session: &Session,
        cancel: Option<&CancellationToken>,
    ) -> Result<()> {
        if !session.messages.iter().any(|m| m.role == "user") && session.notices.is_empty() {
            return Ok(());
        }
        ensure!(
            session.owner == self.cwd || (session.owner.is_empty() && session.cwd == self.cwd),
            "Session ownership directory mismatch"
        );
        tokio::fs::create_dir_all(&self.directory).await?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            tokio::fs::set_permissions(&self.directory, std::fs::Permissions::from_mode(0o700))
                .await?;
        }
        let pointer = self.directory.join("latest.json");
        if cancel.is_some() {
            // A worktree switch uses the snapshot as its commit point: no fallible
            // pointer write may follow it. Its pending snapshot already exists.
            atomic_json(&pointer, &session.id).await?;
        }
        atomic_json_guarded(
            &self.directory.join(format!("{}.json", session.id)),
            session,
            cancel,
        )
        .await?;
        if cancel.is_none() {
            // Preserve the existing pointer on ordinary snapshot-write failures.
            atomic_json(&pointer, &session.id).await?;
        }
        Ok(())
    }
    // Caller serializes this with active-session saves. Updating an inactive session
    // must preserve its current history and must not move the latest-session pointer.
    pub async fn set_title(&self, id: &str, title: String) -> Result<()> {
        let mut session = self.read(id).await?;
        if session.title.is_some() {
            return Ok(());
        }
        session.title = Some(title);
        atomic_json(&self.directory.join(format!("{id}.json")), &session).await
    }
    pub async fn load(&self, id: Option<&str>) -> Result<Option<Session>> {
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
        let mut session = self.read(&id).await?;
        // A restore is not new conversation activity. Repaired records retain the
        // last persisted timestamp instead of moving the session to the current date.
        let interrupted_at = session.last_activity_at();
        for message in &mut session.messages {
            if message.finished_at.is_none() && message.role != "user" {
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
        Ok(Some(session))
    }
    async fn read(&self, id: &str) -> Result<Session> {
        uuid::Uuid::parse_str(id).context("Invalid session ID")?;
        let path = self.directory.join(format!("{id}.json"));
        // Keep one typed snapshot resident, without a full-file buffer or Value tree.
        let mut session = tokio::task::spawn_blocking(move || read_snapshot(&path))
            .await
            .context("Session reader failed")??;
        if session.owner.is_empty() {
            session.owner.clone_from(&self.cwd);
        }
        ensure!(
            session.id == id && session.owner == self.cwd,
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
                attempt.original_cwd == session.cwd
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
    pub async fn list(&self) -> Result<Vec<SessionSummary>> {
        let mut entries = match tokio::fs::read_dir(&self.directory).await {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
            Err(e) => return Err(e.into()),
        };
        let mut summaries = vec![];
        while let Some(entry) = entries.next_entry().await? {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(id) = name
                .strip_suffix(".json")
                .filter(|id| uuid::Uuid::parse_str(id).is_ok())
            else {
                continue;
            };
            // Only one snapshot is resident at a time; no transcript cache for the catalog.
            if let Ok(session) = self.read(id).await {
                let updated_at = session.last_activity_at() as f64;
                summaries.push(SessionSummary {
                    id: id.into(),
                    title: session.title(),
                    updated_at,
                });
            }
        }
        summaries.sort_by(|a, b| b.updated_at.total_cmp(&a.updated_at).then(a.id.cmp(&b.id)));
        Ok(summaries)
    }
}
// Stream JSON straight into a private temporary file instead of allocating a second full snapshot.
pub async fn atomic_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    atomic_json_guarded(path, value, None).await
}
async fn atomic_json_guarded<T: Serialize>(
    path: &Path,
    value: &T,
    cancel: Option<&CancellationToken>,
) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().context("Missing parent")?)?;
    serde_json::to_writer(&mut file, value)?;
    file.as_file().sync_all()?;
    // A cancelled worktree operation must not rename a completed snapshot over its pending one.
    ensure!(
        cancel.is_none_or(|token| !token.is_cancelled()),
        "Worktree creation cancelled before session commit"
    );
    file.persist(path).map_err(|e| e.error)?;
    Ok(())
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
fn read_snapshot(path: &Path) -> Result<Session> {
    let file = std::fs::File::open(path).context("Cannot read saved session")?;
    serde_json::from_reader(std::io::BufReader::new(file)).context("Invalid session snapshot")
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::config;
    #[tokio::test]
    async fn saves_only_nonempty_sessions_and_skips_corruption() {
        let home = tempfile::tempdir().unwrap();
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
                .join(format!("{}.json", uuid::Uuid::new_v4())),
            b"bad",
        )
        .await
        .unwrap();
        assert_eq!(store.list().await.unwrap().len(), 1);
        assert!(store.load(Some("../etc")).await.is_err());
    }
    #[tokio::test]
    async fn round_trips_messages_summary_and_notices_without_a_version() {
        let home = tempfile::tempdir().unwrap();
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
        let path = store.directory.join(format!("{}.json", session.id));
        let before = std::fs::read(&path).unwrap();
        let value: Value = serde_json::from_slice(&before).unwrap();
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
    async fn context_usage_ignores_retained_pre_compaction_replies_until_successful_new_usage() {
        let home = tempfile::tempdir().unwrap();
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
    async fn rejects_obsolete_message_layout_without_rewriting_it() {
        let home = tempfile::tempdir().unwrap();
        let store = Store::new(home.path(), home.path());
        std::fs::create_dir_all(&store.directory).unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let document = json!({"id":id,"cwd":home.path().to_string_lossy(),"provider":"test","model":"model","thinkingLevel":"off","messages":[{"role":"user","content":"hello","timestamp":1}]});
        let bytes = serde_json::to_vec(&document).unwrap();
        let path = store.directory.join(format!("{id}.json"));
        std::fs::write(&path, &bytes).unwrap();
        assert!(store.load(Some(&id)).await.is_err());
        assert!(store.list().await.unwrap().is_empty());
        assert_eq!(std::fs::read(path).unwrap(), bytes);
    }
    #[tokio::test]
    async fn session_dates_and_order_use_recorded_activity_not_file_mtime_or_reopening() {
        let home = tempfile::tempdir().unwrap();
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
        ];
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
        ];
        let mut notice = item(ItemKind::Notice, "Context compaction failed".into());
        notice.status = Some("compactionError".into());
        notice.started_at = Some(1000);
        notice.finished_at = Some(1200);
        newer.notices.push((2, notice));
        store.save(&newer).await.unwrap();
        store.save(&older).await.unwrap();
        let path = store.directory.join(format!("{}.json", older.id));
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
        let home = tempfile::tempdir().unwrap();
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
        ];
        let mut notice = item(ItemKind::Notice, "Compacting context".into());
        notice.status = Some("compacting".into());
        notice.started_at = Some(1200);
        session.notices.push((2, notice));
        store.save(&session).await.unwrap();
        let path = store.directory.join(format!("{}.json", session.id));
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
        let home = tempfile::tempdir().unwrap();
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
        ];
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
        let home = tempfile::tempdir().unwrap();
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
        }];
        repair_calls(&mut session, 100);
        assert_eq!(session.messages[1].tool_call_id, "one");
        assert!(session.messages[1].is_error);
        assert_eq!(session.first_kept, 0);
    }
}
