//! Session-owned subagents and background shell jobs. Only the foreground
//! coordinator approves a shell launch; detaching never bypasses that gate.
use super::{Active, Job, Service, permissions::PermissionState};
use crate::core::{
    session::Session,
    tools::{self, ToolOutput},
};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    future::Future,
    path::Path,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

#[cfg(test)]
#[path = "background_test.rs"]
mod tests;

const MAX_TASKS: usize = 64;
const MAX_AGENTS: usize = 6;

#[derive(Default)]
pub(super) struct Tasks(Mutex<BTreeMap<String, Arc<Task>>>);
struct Task {
    /// Short name a viewer shows for the task: a subagent's profile, a shell's command.
    name: String,
    /// Longer one-line description the activity menu lists the task under.
    description: String,
    kind: Kind,
}
enum Kind {
    Agent(Service),
    Shell {
        cancel: CancellationToken,
        result: watch::Receiver<Option<Arc<ToolOutput>>>,
        job: Mutex<Option<tokio::task::JoinHandle<()>>>,
    },
}
impl Tasks {
    fn insert(&self, id: String, task: Arc<Task>) -> Result<()> {
        let mut tasks = self.0.lock().unwrap();
        ensure!(
            tasks.len() < MAX_TASKS,
            "Background task limit reached; close agents or cancel tasks to release slots"
        );
        if matches!(task.kind, Kind::Agent(_)) {
            ensure!(
                tasks
                    .values()
                    .filter(|task| matches!(task.kind, Kind::Agent(_)))
                    .count()
                    < MAX_AGENTS,
                "Subagent limit reached; close an agent first"
            );
        }
        tasks.insert(id, task);
        Ok(())
    }
    fn get(&self, id: &str) -> Result<Arc<Task>> {
        self.0
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .context("Unknown task ID (tasks are scoped to this live session)")
    }
    pub(super) fn cancel_all(&self, exiting: bool) {
        for task in self.0.lock().unwrap().values() {
            task.cancel(exiting);
        }
    }

    fn agents(&self) -> Vec<Arc<Task>> {
        self.0
            .lock()
            .unwrap()
            .values()
            .filter(|task| matches!(task.kind, Kind::Agent(_)))
            .cloned()
            .collect()
    }
}
impl Task {
    fn cancel(&self, exiting: bool) {
        match &self.kind {
            Kind::Agent(agent) => {
                if exiting {
                    agent.request_exit();
                } else {
                    agent
                        .shared
                        .closing
                        .store(true, std::sync::atomic::Ordering::Relaxed);
                    agent.shared.job_cancel.lock().unwrap().cancel();
                    agent.shared.background.cancel_all(false);
                }
            }
            Kind::Shell { cancel, .. } => cancel.cancel(),
        }
    }
    async fn join(&self) -> Result<()> {
        match &self.kind {
            Kind::Agent(agent) => agent.cancel().await,
            Kind::Shell { job, result, .. } => {
                // Every caller must wait for process cleanup, even if another
                // concurrent closer already owns the JoinHandle.
                let mut result = result.clone();
                let _ = result.wait_for(|output| output.is_some()).await;
                let job = job.lock().unwrap().take();
                if let Some(job) = job {
                    job.await.context("Background command task failed")?;
                }
                Ok(())
            }
        }
    }
    async fn snapshot(&self, id: &str) -> Result<Value> {
        match &self.kind {
            Kind::Agent(agent) => {
                let data = agent.shared.data.lock().await;
                let active = data.as_ref().context("Agent unavailable")?;
                let status = if active.busy {
                    "running"
                } else if active.cancel.is_cancelled() {
                    "cancelled"
                } else if active.error.is_some() {
                    "failed"
                } else {
                    "completed"
                };
                let mut snapshot = agent_snapshot(&active.session, &active.store, status);
                snapshot["error"] = json!(active.error);
                Ok(snapshot)
            }
            Kind::Shell { cancel, result, .. } => {
                let output = result.borrow().clone();
                let status = match &output {
                    None => "running",
                    Some(_) if cancel.is_cancelled() => "cancelled",
                    Some(output) if output.is_error => "failed",
                    Some(_) => "completed",
                };
                let text = output
                    .as_ref()
                    .map(|output| output.text.as_str())
                    .unwrap_or("");
                let full_output_path = text
                    .rsplit_once("[Output truncated. Full output: ")
                    .and_then(|(_, tail)| tail.split_once(']').map(|(path, _)| path));
                Ok(json!({"id":id,"kind":"bash","status":status,
                    "output":preview(text),"output_chars":text.chars().count(),
                    "output_truncated":preview(text) != text,"full_output_path":full_output_path}))
            }
        }
    }
}

pub(crate) fn is_tool(name: &str) -> bool {
    matches!(
        name,
        "spawn_agent"
            | "send_input"
            | "wait_agent"
            | "close_agent"
            | "task_wait"
            | "task_output"
            | "cancel_task"
    )
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SpawnArgs {
    message: String,
    agent_type: Option<String>,
    tools: Option<Vec<String>>,
    writable_paths: Option<Vec<String>>,
    mcp_servers: Option<Vec<String>>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InputArgs {
    id: String,
    message: String,
    #[serde(default)]
    interrupt: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IdArgs {
    id: String,
}
#[derive(Clone, Copy, Default, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum WaitMode {
    #[default]
    Any,
    All,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WaitArgs {
    ids: Vec<String>,
    #[serde(default = "default_wait")]
    timeout_ms: u64,
    #[serde(default)]
    mode: WaitMode,
    #[serde(default)]
    until_done: bool,
}
fn default_wait() -> u64 {
    10_000
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskWaitArgs {
    id: Option<String>,
    ids: Option<Vec<String>>,
    #[serde(default = "default_wait")]
    timeout_ms: u64,
    #[serde(default)]
    mode: WaitMode,
    #[serde(default)]
    until_done: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OutputArgs {
    id: Option<String>,
    ids: Option<Vec<String>>,
    #[serde(default)]
    wait_ms: u64,
    #[serde(default)]
    mode: WaitMode,
    #[serde(default)]
    until_done: bool,
    #[serde(default)]
    view: OutputView,
    #[serde(default)]
    offset: usize,
    #[serde(default = "default_page")]
    limit: usize,
}
#[derive(Default, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum OutputView {
    #[default]
    Summary,
    Reply,
    Transcript,
}
fn default_page() -> usize {
    4096
}
// Bound the JSON-encoded preview, not just its source text: escaping can expand
// control characters sixfold. Even a full 64-task listing must remain valid JSON.
fn preview(text: &str) -> String {
    let mut result = String::new();
    let mut bytes = 2;
    for ch in text.chars() {
        bytes += serde_json::to_string(&ch.to_string()).unwrap().len() - 2;
        if bytes > 512 {
            break;
        }
        result.push(ch);
    }
    result
}
fn reply(session: &Session) -> &str {
    session
        .messages
        .iter()
        .rev()
        .take_while(|m| m.role != "user")
        .find(|m| m.role == "assistant" && !m.text.is_empty())
        .map(|m| m.text.as_str())
        .unwrap_or_default()
}
fn agent_snapshot(session: &Session, store: &crate::core::session::Store, status: &str) -> Value {
    let turn = session.messages.iter().filter(|m| m.role == "user").count();
    let start = session
        .messages
        .iter()
        .rposition(|m| m.role == "user")
        .unwrap_or(0);
    let mut counts = BTreeMap::<String, usize>::new();
    for call in session.messages.iter().flat_map(|m| &m.calls) {
        let name = if call.name == "mcp" {
            serde_json::from_str::<Value>(&call.arguments)
                .ok()
                .and_then(|args| {
                    args["tool"].as_str().map(|tool| {
                        let qualified = if tool.contains(':') {
                            tool.to_owned()
                        } else if let Some(server) = args["server"].as_str() {
                            format!("{server}:{tool}")
                        } else {
                            tool.to_owned()
                        };
                        format!("mcp:{qualified}")
                    })
                })
                .unwrap_or_else(|| "mcp:discovery".into())
        } else {
            call.name.clone()
        };
        *counts.entry(name).or_default() += 1;
    }
    let current = &session.messages[start..];
    let pending: Vec<_> = current
        .iter()
        .flat_map(|m| &m.calls)
        .filter(|call| {
            !current
                .iter()
                .any(|m| m.role == "tool" && m.tool_call_id == call.id && m.finished_at.is_some())
        })
        .map(|call| call.name.as_str())
        .collect();
    let (reply_path, transcript_path) = store.subagent_artifacts(&session.id, turn);
    let text = reply(session);
    json!({"id":session.id,"kind":"agent",
        "status":status,"turn":turn,"output":preview(text),"output_chars":text.chars().count(),
        "output_truncated":preview(text) != text,
        "reply_path":(status != "running").then(|| reply_path.to_string_lossy().into_owned()),
        "transcript_path":(status != "running").then(|| transcript_path.to_string_lossy().into_owned()),
        "tool_calls":counts,
        "tool_results":{"completed":session.messages.iter().filter(|m| m.role == "tool" && m.finished_at.is_some()).count(),
            "errors":session.messages.iter().filter(|m| m.role == "tool" && m.finished_at.is_some() && m.is_error).count()},
        "progress":{"phase":if status != "running" { status } else if pending.is_empty() { "generating" } else { "tool_execution" },
            "pending_tools":pending,"messages":current.len(),
            "completed_tools":current.iter().filter(|m| m.role == "tool" && m.finished_at.is_some()).count(),
            "started_at":current.first().map(|m| m.started_at),
            "last_activity_at":current.iter().map(|m| m.finished_at.unwrap_or(m.started_at)).max()}})
}
fn page(text: &str, offset: usize, limit: usize) -> Value {
    let total = text.chars().count();
    let output: String = text.chars().skip(offset).take(limit).collect();
    let next = offset.saturating_add(output.chars().count());
    json!({"output":output,"offset":offset,"next_offset":(next < total).then_some(next),
        "total_chars":total,"complete":next >= total})
}
fn valid_id(id: &str) -> Result<()> {
    uuid::Uuid::parse_str(id)?;
    Ok(())
}
fn valid_message(message: &str) -> Result<()> {
    ensure!(
        !message.trim().is_empty() && message.encode_utf16().count() <= 1_000_000,
        "Invalid agent message"
    );
    Ok(())
}
pub(crate) fn validate(name: &str, args: &Value) -> Result<()> {
    match name {
        "spawn_agent" => {
            let args: SpawnArgs = serde_json::from_value(args.clone())?;
            valid_message(&args.message)?;
            for (field, values) in [
                ("tools", &args.tools),
                ("writable_paths", &args.writable_paths),
                ("mcp_servers", &args.mcp_servers),
            ] {
                ensure!(
                    values.as_ref().is_none_or(|values| values.len() <= 256
                        && values.iter().all(|value| !value.trim().is_empty()
                            && value.len() <= 4096
                            && !value.chars().any(char::is_control))),
                    "Invalid subagent {field}"
                );
            }
            ensure!(
                args.agent_type
                    .as_ref()
                    .is_none_or(|name| !name.trim().is_empty() && name.len() <= 80),
                "Invalid agent type"
            );
        }
        "send_input" => {
            let args: InputArgs = serde_json::from_value(args.clone())?;
            valid_id(&args.id)?;
            valid_message(&args.message)?;
        }
        "close_agent" | "cancel_task" => {
            valid_id(&serde_json::from_value::<IdArgs>(args.clone())?.id)?
        }
        "wait_agent" => {
            let args: WaitArgs = serde_json::from_value(args.clone())?;
            ensure!(
                !args.ids.is_empty()
                    && args.ids.len() <= MAX_AGENTS
                    && args.timeout_ms <= 86_400_000,
                "Invalid agent wait parameters"
            );
            for id in args.ids {
                valid_id(&id)?;
            }
        }
        "task_wait" => {
            let args: TaskWaitArgs = serde_json::from_value(args.clone())?;
            ensure!(
                args.id.is_none() || args.ids.is_none(),
                "Use id or ids, not both"
            );
            let ids = args.ids.unwrap_or_else(|| args.id.into_iter().collect());
            ensure!(
                !ids.is_empty() && ids.len() <= MAX_TASKS && args.timeout_ms <= 86_400_000,
                "Invalid task wait parameters"
            );
            for id in ids {
                valid_id(&id)?;
            }
        }
        "task_output" => {
            let args: OutputArgs = serde_json::from_value(args.clone())?;
            ensure!(
                args.id.is_none() || args.ids.is_none(),
                "Use id or ids, not both"
            );
            ensure!(
                args.ids.as_ref().is_none_or(|ids| !ids.is_empty()),
                "ids must not be empty"
            );
            let ids = args
                .ids
                .unwrap_or_else(|| args.id.clone().into_iter().collect());
            ensure!(
                ids.len() <= MAX_TASKS
                    && (!ids.is_empty() || (args.wait_ms == 0 && !args.until_done)),
                "Invalid task selection"
            );
            ensure!(
                args.wait_ms <= 86_400_000 && args.limit > 0 && args.limit <= 4096,
                "Invalid wait or page size"
            );
            ensure!(
                args.view == OutputView::Summary
                    || (args.id.is_some() && args.wait_ms == 0 && !args.until_done),
                "Reply/transcript pages require one id and no wait"
            );
            for id in ids {
                valid_id(&id)?;
            }
        }
        _ => bail!("Unknown background tool"),
    }
    Ok(())
}

pub(crate) fn declarations() -> Vec<Value> {
    let specs = [
        (
            "spawn_agent",
            "Delegate an independent task to a subagent and immediately return a unified id. Uses the configured defaultSubagentModel or inherits the current model; a profile-specific model takes precedence. The default/general agent uses the thinking effort value (not a thinkingLevelMap label) in defaultSubagentModel's provider/model/thinkingLevel reference (off when omitted); custom profiles keep their own thinking/inheritance rules. Inherits instructions, cwd and permission policy, but not conversation history. Optional tools is a built-in tool allowlist (mcp also permits loaded MCP aliases); writable_paths limits built-in write/edit to the listed files or directory trees; mcp_servers limits MCP discovery and calls to listed server names. Omitted lists inherit; empty lists deny all. These restrictions never grant permissions and persist across send_input. Writable paths are not a sandbox for bash or MCP side effects; exclude those tools for file-only work. Before spawning, verify prerequisites and give an accurate self-contained message explaining what to do, why it is needed, concrete inputs/current state, owned files, expected deliverables and who runs validation. Explicitly choose the least-privileged tools, writable_paths and mcp_servers; do not rely only on prose restrictions. Agents share files; assign disjoint work and never revert another worker's changes. At most six agents; nesting is disabled. Use task_wait (or agent-only wait_agent) when you need a result instead of repeated short status polls; continue independent work in parallel without waiting otherwise. Close agents to release slots. Full replies and transcripts are automatically exported per turn; wait/task_output returns a short preview and artifact paths. Ask for a concise final summary; use task_output view=reply or transcript to page the complete content. Optional agent_type chooses a custom profile from ~/.config/sparrow/agents; general inherits the parent defaults.",
            json!({"message":{"type":"string"},"agent_type":{"type":"string"},
                "tools":{"type":"array","items":{"type":"string","minLength":1},"maxItems":256},
                "writable_paths":{"type":"array","items":{"type":"string","minLength":1},"maxItems":256},
                "mcp_servers":{"type":"array","items":{"type":"string","minLength":1},"maxItems":256}}),
            vec!["message"],
        ),
        (
            "send_input",
            "Continue the SAME subagent conversation with its existing history, including completed/failed/cancelled turns. Starts a new turn, not a new agent. Without interrupt, a running agent rejects input. interrupt=true cancels and awaits the current turn (including foreground tools) before appending your correction; completed work/files are not rolled back and detached shell jobs keep running. Prefer interruption for obsolete work, waiting when you need its result. Returns id and turn immediately.",
            json!({"id":{"type":"string"},"message":{"type":"string"},"interrupt":{"type":"boolean","default":false}}),
            vec!["id", "message"],
        ),
        (
            "wait_agent",
            "Agent-only wrapper for task_wait: ids are unified handles, restricted here to agents. Wait for any (default) or all with mode=all. Returns compact previews, artifact paths, progress and tool-call counts, never full reports. timeout_ms defaults to 10000 (maximum 86400000); until_done=true waits without a deadline, with a status heartbeat each second to session observers. Tool results are delivered only when waiting ends. Cancelling the wait does not cancel work.",
            json!({"ids":{"type":"array","items":{"type":"string"},"minItems":1,"maxItems":6},"timeout_ms":{"type":"integer","minimum":0,"maximum":86400000,"default":10000},"mode":{"type":"string","enum":["any","all"],"default":"any"},"until_done":{"type":"boolean","default":false}}),
            vec!["ids"],
        ),
        (
            "close_agent",
            "Agent-only counterpart of cancel_task: cancel, await cleanup and release the live slot. Returns artifact paths. The archived conversation remains readable via task_output id with view=reply/transcript; send_input cannot restart a closed agent.",
            json!({"id":{"type":"string"}}),
            vec!["id"],
        ),
        (
            "task_wait",
            "Passively wait for selected background bash jobs AND/OR subagents in one call. Select id or nonempty ids; mode=any (default) returns when any selected task finishes, mode=all waits for every task. timeout_ms defaults to 10000 (maximum 86400000); until_done=true waits without a deadline. Returns compact status/result previews and artifact paths, not paged reports. A heartbeat updates observers once per second, not intermediate model tool replies. Cancelling this wait leaves tasks running. Prefer this tool over repeated task_output status polling when results are needed; continue independent work without waiting otherwise. Use task_output for immediate status or paged results.",
            json!({"id":{"type":"string"},"ids":{"type":"array","items":{"type":"string"},"minItems":1,"maxItems":64},"timeout_ms":{"type":"integer","minimum":0,"maximum":86400000,"default":10000},"mode":{"type":"string","enum":["any","all"],"default":"any"},"until_done":{"type":"boolean","default":false}}),
            vec![],
        ),
        (
            "task_output",
            "Immediate result/status and paged-output interface for bash AND agents. Prefer task_wait when waiting for completion instead of repeated status polling. Legacy wait_ms/until_done waits remain supported. {} lists live tasks; id selects one, ids selects several. Summary is compact with progress, tool counts and full artifact paths. mode=any (default) or all controls waiting; wait_ms is bounded to 86400000, until_done=true waits indefinitely with one-second session-observer heartbeats (not intermediate model tool replies). Wait cancellation leaves work running. view=reply or transcript pages one id with zero-based Unicode-character offset and limit (default/max 4096); next_offset=null means end. Closed agents remain readable from the current parent session's archive, including after resume; their live work cannot restart. Shell reply pages contain retained output; full_output_path points to the complete log if bash truncated. Running shell output becomes available on completion.",
            json!({"id":{"type":"string"},"ids":{"type":"array","items":{"type":"string"},"minItems":1,"maxItems":64},"wait_ms":{"type":"integer","minimum":0,"maximum":86400000,"default":0},"mode":{"type":"string","enum":["any","all"],"default":"any"},"until_done":{"type":"boolean","default":false},"view":{"type":"string","enum":["summary","reply","transcript"],"default":"summary"},"offset":{"type":"integer","minimum":0,"default":0},"limit":{"type":"integer","minimum":1,"maximum":4096,"default":4096}}),
            vec![],
        ),
        (
            "cancel_task",
            "Cancel and remove any unified id (background bash or subagent), await cleanup, release its slot. Terminates the shell process group. Agent artifacts remain readable with task_output; this closes the agent permanently, unlike send_input interrupt=true which only stops its current turn.",
            json!({"id":{"type":"string"}}),
            vec!["id"],
        ),
    ];
    specs.into_iter().map(|(name, description, properties, required)| json!({"type":"function","function":{
        "name":name,"description":description,"parameters":{"type":"object","properties":properties,"required":required,"additionalProperties":false}
    }})).collect()
}
fn output(mut value: Value) -> ToolOutput {
    // Preserve valid JSON even for pathological tool names or very large catalogs.
    // Full audit details are still available in paged transcripts and artifacts.
    if value.to_string().len() > tools::OUTPUT_LIMIT {
        if let Some(tasks) = value["tasks"].as_array_mut() {
            for task in tasks {
                *task = json!({"id":task["id"],"kind":task["kind"],"status":task["status"],
                    "details_omitted":true,"hint":"Query one id; use view=transcript for full audit details"});
            }
        } else if value.get("page").is_some() {
            value = json!({"id":value["id"],"view":value["view"],"page":value["page"],"details_omitted":true});
        } else {
            value = json!({"id":value["id"],"status":value["status"],"details_omitted":true});
        }
    }
    // The payload is already JSON text: the model reads it as the tool result and
    // the transcript shows it once. A second, structured copy would be repeated
    // verbatim in the rendered body and in the model's own context.
    ToolOutput::text(value.to_string())
}

impl Service {
    /// Inspect live child conversations without changing the foreground session
    /// or its job. Shell results use the same transcript renderer in the UI.
    pub(crate) async fn task_state(&self, id: &str) -> Result<crate::protocol::AgentState> {
        let task = self.shared.background.get(id)?;
        match &task.kind {
            Kind::Agent(agent) => {
                let mut state = agent.state().await?;
                state.session_title = task.name.clone();
                Ok(state)
            }
            Kind::Shell { result, .. } => {
                let snapshot = task.snapshot(id).await?;
                let retained = result
                    .borrow()
                    .as_ref()
                    .map(|o| o.text.clone())
                    .unwrap_or_default();
                let mut state = self.state().await?;
                state.session_id = id.into();
                state.session_title = task.name.clone();
                state.busy = snapshot["status"] == "running";
                state.model_name = "Shell".into();
                state.thinking_level = "off".into();
                state.context_tokens = None;
                state.cache_hit_rate = None;
                state.error = None;
                state.restored_input = None;
                let mut item =
                    crate::core::session::item(crate::protocol::ItemKind::ToolCall, String::new());
                item.tool_name = Some("bash".into());
                item.command = Some(task.description.clone());
                item.status = Some(
                    if state.busy {
                        "pending"
                    } else if snapshot["status"] == "completed" {
                        "success"
                    } else {
                        "error"
                    }
                    .into(),
                );
                item.output = Some(retained);
                state.items = vec![item];
                Ok(state)
            }
        }
    }

    pub(super) async fn background_summaries(
        &self,
    ) -> Result<Vec<crate::protocol::BackgroundTask>> {
        let tasks: Vec<_> = self
            .shared
            .background
            .0
            .lock()
            .unwrap()
            .iter()
            .map(|(id, task)| (id.clone(), task.clone()))
            .collect();
        let mut summaries = Vec::with_capacity(tasks.len());
        for (id, task) in tasks {
            let snapshot = task.snapshot(&id).await?;
            summaries.push(crate::protocol::BackgroundTask {
                id,
                description: task.description.clone(),
                kind: snapshot["kind"].as_str().unwrap_or_default().into(),
                status: snapshot["status"].as_str().unwrap_or_default().into(),
                output: snapshot["output"].as_str().unwrap_or_default().into(),
                progress: snapshot.get("progress").cloned(),
            });
        }
        Ok(summaries)
    }
    pub(super) async fn background_bash(&self, mut args: Value, cwd: &Path) -> Result<ToolOutput> {
        ensure!(
            !self
                .shared
                .closing
                .load(std::sync::atomic::Ordering::Relaxed),
            "Core is shutting down"
        );
        let id = uuid::Uuid::new_v4().to_string();
        args["background"] = json!(false);
        let cancel = self.shared.exit.child_token();
        let (send, result) = watch::channel(None);
        let command: String = args["command"]
            .as_str()
            .unwrap_or_default()
            .chars()
            .take(200)
            .collect();
        let task = Arc::new(Task {
            name: command.clone(),
            description: command,
            kind: Kind::Shell {
                cancel: cancel.clone(),
                result,
                job: Mutex::new(None),
            },
        });
        // Publish the task with its handle lock held: a concurrent user cancel
        // must not miss a shell whose JoinHandle is still being installed.
        let Kind::Shell { job: handle, .. } = &task.kind else {
            unreachable!()
        };
        let mut handle = handle.lock().unwrap();
        self.shared.background.insert(id.clone(), task.clone())?;
        let cwd = cwd.to_owned();
        let home = self.shared.home.clone();
        let service = self.clone();
        let job = tokio::spawn(self.shared.processes.clone().scope(async move {
            use futures_util::FutureExt;
            let result = std::panic::AssertUnwindSafe(tools::execute(
                "bash", args, &cwd, &home, &cancel, false,
            ))
            .catch_unwind()
            .await
            .unwrap_or_else(|_| Err(anyhow::anyhow!("Background command panicked")));
            let result = result.unwrap_or_else(|error| ToolOutput {
                text: crate::logging::error(&error),
                is_error: true,
                ..Default::default()
            });
            let _ = send.send(Some(Arc::new(result)));
            service.changed();
        }));
        *handle = Some(job);
        drop(handle);
        self.changed();
        Ok(output(json!({"id":id,"kind":"bash","status":"running"})))
    }

    // Explicit boxing breaks the recursive type through run_job -> tools -> spawn.
    fn spawn_subagent<'a>(
        &'a self,
        args: SpawnArgs,
    ) -> Pin<Box<dyn Future<Output = Result<ToolOutput>> + Send + 'a>> {
        Box::pin(async move {
            let SpawnArgs {
                message,
                agent_type,
                tools,
                writable_paths,
                mcp_servers,
            } = args;
            ensure!(
                self.shared.permission_parent.is_none(),
                "Subagents cannot spawn nested agents"
            );
            let data = self.shared.data.lock().await;
            let parent = data.as_ref().context("Agent unavailable")?;
            let profile = agent_type.as_ref().and_then(|name| {
                parent
                    .agents
                    .iter()
                    .find(|agent| agent.name.eq_ignore_ascii_case(name))
            });
            ensure!(
                agent_type
                    .as_deref()
                    .is_none_or(|name| name.eq_ignore_ascii_case("general"))
                    || profile.is_some(),
                "Unknown custom agent type: {}",
                agent_type.as_deref().unwrap_or_default()
            );
            let selection = if let Some(agent) = profile {
                agent.selection(&parent.config, &parent.models, &parent.selection)?
            } else {
                super::super::agents::default_selection(
                    &parent.config,
                    &parent.models,
                    &parent.selection,
                )?
            };
            let mut instructions = profile
                .map(|agent| agent.instructions(&parent.session.instructions))
                .unwrap_or_else(|| parent.session.instructions.clone());
            if tools.is_some() || writable_paths.is_some() || mcp_servers.is_some() {
                instructions.push_str(&format!(
                    "\n\nSubagent task limits (null inherits; empty arrays deny all): {}. These ceilings cannot be widened by permission approvals. Writable paths constrain built-in write/edit, not shell or MCP side effects.",
                    json!({"tools":&tools,"writable_paths":&writable_paths,"mcp_servers":&mcp_servers})
                ));
            }
            let instructions = format!(
                "{instructions}\n\nSubagent reporting: Begin your final reply with a concise summary of findings and blockers, then include any detailed report and evidence references. Sparrow automatically exports the complete reply and transcript per turn; the parent sees only a short preview and can read the artifacts. Do not rely on self-reported tool usage as evidence; actual calls are recorded in the transcript."
            );
            let label = profile
                .map(|agent| agent.display_name.as_str())
                .unwrap_or("General")
                .to_owned();
            let cwd = Path::new(&parent.session.cwd);
            let scope = super::subagent_scope::ToolScope::new(
                tools,
                writable_paths,
                &parent.session.current_tools(),
                cwd,
                &self.shared.home,
            )?;
            let manager = parent.mcp.scoped(mcp_servers.as_deref())?;
            let mut child = Service::new(self.shared.home.clone(), cwd.to_owned())?;
            let shared = Arc::get_mut(&mut child.shared).unwrap();
            shared.permission_parent = Some(Arc::downgrade(&self.shared));
            shared.tool_scope = scope;
            shared.permission_gate = self.shared.permission_gate.clone();
            shared.processes = self.shared.processes.clone();
            shared.exit = self.shared.exit.child_token();
            shared.client = self.shared.client.clone();
            // Bubble child revisions up to the parent so its permission dialog
            // and background task UI refresh even when the foreground is idle.
            shared.changes = self.shared.changes.clone();
            let mut session = Session::new(cwd, &selection, instructions);
            session.parent_session_id = Some(parent.session.id.clone());
            session.owner = parent.session.owner.clone();
            session.worktree_identity = parent.session.worktree_identity.clone();
            session.git_branch = parent.session.git_branch.clone();
            super::sync_model_context(
                &mut session,
                &parent.config,
                &manager,
                &[],
                &shared.tool_scope,
            )?;
            let id = session.id.clone();
            let store = parent
                .store
                .clone()
                .for_subagent(&parent.session.id)
                .with_shutdown(shared.exit.clone());
            *shared.data.get_mut() = Some(Active {
                config: parent.config.clone(),
                models: parent.models.clone(),
                prompts: vec![],
                skills: parent.skills.clone(),
                agents: vec![],
                selection,
                session,
                store,
                mcp: manager,
                busy: false,
                error: None,
                retry_notices: vec![],
                permissions: PermissionState {
                    pending: None,
                    rules: parent.permissions.rules.clone(),
                },
                cancel: CancellationToken::new(),
                job: None,
                job_done: watch::channel(true).1,
                directory_error: None,
            });
            drop(data);
            ensure!(
                !self
                    .shared
                    .closing
                    .load(std::sync::atomic::Ordering::Relaxed),
                "Core is shutting down"
            );
            let task = Arc::new(Task {
                name: label.clone(),
                description: format!("{label}: {}", message.chars().take(200).collect::<String>()),
                kind: Kind::Agent(child.clone()),
            });
            self.shared.background.insert(id.clone(), task)?;
            if let Err(error) = child.start_job(Job::Prompt(message)).await {
                self.shared.background.0.lock().unwrap().remove(&id);
                return Err(error);
            }
            self.changed();
            Ok(output(
                json!({"id":id,"kind":"agent","status":"running","turn":1}),
            ))
        })
    }

    pub(super) fn background_tool<'a>(
        &'a self,
        name: &'a str,
        args: Value,
        cancel: &'a CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<ToolOutput>> + Send + 'a>> {
        Box::pin(async move {
            validate(name, &args)?;
            // Child tools may inspect/cancel their own shell jobs, never siblings.
            match name {
                "spawn_agent" => {
                    let args: SpawnArgs = serde_json::from_value(args)?;
                    self.spawn_subagent(args).await
                }
                "send_input" => {
                    let args: InputArgs = serde_json::from_value(args)?;
                    let task = self.shared.background.get(&args.id)?;
                    let Kind::Agent(agent) = &task.kind else {
                        bail!("Not a subagent ID")
                    };
                    if args.interrupt {
                        agent.cancel().await?;
                    }
                    agent.start_job(Job::Prompt(args.message)).await?;
                    self.changed();
                    let snapshot = task.snapshot(&args.id).await?;
                    Ok(output(json!({"id":args.id,"status":"running",
                        "conversation":"continued","turn":snapshot["turn"],"interrupted":args.interrupt})))
                }
                "close_agent" | "cancel_task" => {
                    let id = serde_json::from_value::<IdArgs>(args)?.id;
                    let task = self.shared.background.get(&id)?;
                    ensure!(
                        name != "close_agent" || matches!(task.kind, Kind::Agent(_)),
                        "Not a subagent ID"
                    );
                    let before = task.snapshot(&id).await?;
                    task.cancel(false);
                    task.join().await?;
                    if let Kind::Agent(agent) = &task.kind {
                        agent.stop_background().await?;
                    }
                    let mut snapshot = if before["status"] == "running" {
                        task.snapshot(&id).await?
                    } else {
                        before
                    };
                    snapshot["last_turn_status"] = snapshot["status"].clone();
                    snapshot["status"] = json!("closed");
                    self.shared.background.0.lock().unwrap().remove(&id);
                    self.changed();
                    Ok(output(snapshot))
                }
                "wait_agent" => {
                    let args: WaitArgs = serde_json::from_value(args)?;
                    let tasks = args
                        .ids
                        .into_iter()
                        .map(|id| {
                            let task = self.shared.background.get(&id)?;
                            ensure!(matches!(task.kind, Kind::Agent(_)), "Not a subagent ID");
                            Ok((id, task))
                        })
                        .collect::<Result<Vec<_>>>()?;
                    self.wait_background(tasks, args.timeout_ms, args.mode, args.until_done, cancel)
                        .await
                }
                "task_wait" => {
                    let args: TaskWaitArgs = serde_json::from_value(args)?;
                    let ids = args.ids.unwrap_or_else(|| args.id.into_iter().collect());
                    let tasks = ids
                        .into_iter()
                        .map(|id| {
                            let task = self.shared.background.get(&id)?;
                            Ok((id, task))
                        })
                        .collect::<Result<Vec<_>>>()?;
                    self.wait_background(tasks, args.timeout_ms, args.mode, args.until_done, cancel)
                        .await
                }
                "task_output" => {
                    let args: OutputArgs = serde_json::from_value(args)?;
                    if args.view != OutputView::Summary
                        || (args
                            .id
                            .as_ref()
                            .is_some_and(|id| self.shared.background.get(id).is_err())
                            && args.wait_ms == 0
                            && !args.until_done)
                    {
                        return self.background_page(args).await;
                    }
                    let selected = args.ids.or_else(|| args.id.map(|id| vec![id]));
                    let tasks = if let Some(ids) = selected {
                        ids.into_iter()
                            .map(|id| {
                                let task = self.shared.background.get(&id)?;
                                Ok((id, task))
                            })
                            .collect::<Result<Vec<_>>>()?
                    } else {
                        self.shared
                            .background
                            .0
                            .lock()
                            .unwrap()
                            .iter()
                            .map(|(id, task)| (id.clone(), task.clone()))
                            .collect()
                    };
                    self.wait_background(tasks, args.wait_ms, args.mode, args.until_done, cancel)
                        .await
                }
                _ => bail!("Unknown background tool"),
            }
        })
    }
    async fn background_page(&self, args: OutputArgs) -> Result<ToolOutput> {
        let id = args.id.context("Missing id")?;
        let task = self.shared.background.get(&id).ok();
        let (text, mut metadata) = if let Some(task) = task {
            match &task.kind {
                Kind::Agent(agent) => {
                    let data = agent.shared.data.lock().await;
                    let active = data.as_ref().context("Agent unavailable")?;
                    let text = if args.view == OutputView::Transcript {
                        serde_json::to_string(&active.session)?
                    } else {
                        reply(&active.session).to_owned()
                    };
                    (text, json!({"id":id,"kind":"agent","snapshot":true}))
                }
                Kind::Shell { result, .. } => {
                    ensure!(
                        args.view == OutputView::Reply,
                        "Shells have no agent transcript; use view=reply"
                    );
                    let text = result
                        .borrow()
                        .as_ref()
                        .map(|o| o.text.clone())
                        .unwrap_or_default();
                    (text, json!({"id":id,"kind":"bash","snapshot":true}))
                }
            }
        } else {
            let store = {
                let data = self.shared.data.lock().await;
                let active = data.as_ref().context("Agent unavailable")?;
                active.store.clone().for_subagent(&active.session.id)
            };
            let session = store
                .load(Some(&id))
                .await?
                .context("Unknown archived agent ID")?;
            let text = if args.view == OutputView::Transcript {
                serde_json::to_string(&session)?
            } else {
                reply(&session).to_owned()
            };
            (text, agent_snapshot(&session, &store, "archived"))
        };
        if args.view == OutputView::Summary {
            return Ok(output(json!({"tasks":[metadata],"timed_out":false})));
        }
        metadata["view"] = json!(if args.view == OutputView::Transcript {
            "transcript"
        } else {
            "reply"
        });
        metadata["page"] = page(&text, args.offset, args.limit);
        // A page response must not repeat the summary preview.
        metadata.as_object_mut().unwrap().remove("output");
        Ok(output(metadata))
    }
    async fn wait_background(
        &self,
        tasks: Vec<(String, Arc<Task>)>,
        wait_ms: u64,
        mode: WaitMode,
        until_done: bool,
        cancel: &CancellationToken,
    ) -> Result<ToolOutput> {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(wait_ms);
        let mut heartbeat = tokio::time::Instant::now() + Duration::from_secs(1);
        loop {
            ensure!(
                !cancel.is_cancelled(),
                "Background wait cancelled; tasks are still running"
            );
            let mut snapshots = Vec::with_capacity(tasks.len());
            for (id, task) in &tasks {
                snapshots.push(task.snapshot(id).await?);
            }
            // Child permission requests live in the parent's queue, not in the
            // child's session. Inspect it separately, never while holding a child lock.
            {
                let data = self.shared.data.lock().await;
                if let Some(pending) = data.as_ref().and_then(|a| a.permissions.pending.as_ref()) {
                    for snapshot in &mut snapshots {
                        if pending.request.agent_id.as_deref() == snapshot["id"].as_str() {
                            snapshot["progress"]["phase"] = json!("awaiting_permission");
                            snapshot["progress"]["permission_tool"] = json!(pending.request.tool);
                        }
                    }
                }
            }
            let finished = match mode {
                WaitMode::Any => snapshots.iter().any(|s| s["status"] != "running"),
                WaitMode::All => snapshots.iter().all(|s| s["status"] != "running"),
            };
            let now = tokio::time::Instant::now();
            if finished || snapshots.is_empty() || (!until_done && now >= deadline) {
                return Ok(output(
                    json!({"tasks":snapshots,"timed_out":!finished && !tasks.is_empty()}),
                ));
            }
            if now >= heartbeat {
                self.changed();
                heartbeat = now + Duration::from_secs(1);
            }
            let poll = now + Duration::from_millis(50);
            tokio::select! {
                _ = cancel.cancelled() => bail!("Background wait cancelled; tasks are still running"),
                _ = tokio::time::sleep_until(if until_done { poll } else { deadline.min(poll) }) => {},
            }
        }
    }
    /// Interrupt the current turn of every running session-owned subagent.
    /// Idle conversations and the parent's detached shell jobs are unchanged.
    /// Unlike close/cancel_task, interruption keeps agents available for follow-up.
    pub(super) fn stop_agents(&self) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
        Box::pin(async move {
            let mut running = Vec::new();
            for task in self.shared.background.agents() {
                let Kind::Agent(agent) = &task.kind else {
                    unreachable!()
                };
                let data = agent.shared.data.lock().await;
                if data.as_ref().is_some_and(|active| active.busy) {
                    agent.shared.job_cancel.lock().unwrap().cancel();
                    agent.shared.background.cancel_all(false);
                    running.push(task.clone());
                }
            }
            let mut error = None;
            for task in running {
                if let Err(failure) = task.join().await {
                    error.get_or_insert(failure);
                }
                if let Kind::Agent(agent) = &task.kind
                    && let Err(failure) = agent.stop_background().await
                {
                    error.get_or_insert(failure);
                }
            }
            self.changed();
            if let Some(error) = error {
                return Err(error);
            }
            Ok(())
        })
    }
    pub(super) fn stop_background(&self) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
        Box::pin(async move {
            self.shared.background.cancel_all(false);
            let tasks: Vec<_> = self
                .shared
                .background
                .0
                .lock()
                .unwrap()
                .values()
                .cloned()
                .collect();
            let mut error = None;
            for task in tasks {
                if let Err(failure) = task.join().await {
                    error.get_or_insert(failure);
                }
                if let Kind::Agent(agent) = &task.kind
                    && let Err(failure) = agent.stop_background().await
                {
                    error.get_or_insert(failure);
                }
            }
            self.shared.background.0.lock().unwrap().clear();
            self.changed();
            if let Some(error) = error {
                return Err(error);
            }
            Ok(())
        })
    }
}
