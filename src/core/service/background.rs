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
    collections::{BTreeMap, BTreeSet},
    future::Future,
    path::Path,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

#[cfg(test)]
mod tests;

const MAX_TASKS: usize = 64;
const MAX_RETAINED_SHELLS: usize = 256;
const MAX_AGENTS: usize = 6;

#[derive(Default)]
pub(super) struct Tasks(
    Mutex<BTreeMap<String, Arc<Task>>>,
    Mutex<std::collections::VecDeque<String>>,
);
struct Task {
    /// Short name a viewer shows for the task: a subagent's profile, a shell's command.
    name: String,
    /// Longer one-line description the activity menu lists the task under.
    description: String,
    kind: Kind,
}
/// Closed agents retain a read-only transcript and summary, not a running service.
struct ClosedAgent {
    state: crate::protocol::AgentState,
    snapshot: Value,
}
enum Kind {
    Agent(Service),
    ClosedAgent(Box<ClosedAgent>),
    Shell {
        cancel: CancellationToken,
        result: watch::Receiver<Option<Arc<ToolOutput>>>,
        job: Mutex<Option<tokio::task::JoinHandle<()>>>,
    },
}
/// The registry and TUI are shared internally; public tool IDs are type-checked.
#[derive(Clone, Copy, PartialEq)]
enum Group {
    Agent,
    Background,
}
impl Group {
    fn accepts(self, kind: &Kind) -> bool {
        match self {
            Self::Agent => matches!(kind, Kind::Agent(_) | Kind::ClosedAgent(_)),
            Self::Background => matches!(kind, Kind::Shell { .. }),
        }
    }
    fn key(self) -> &'static str {
        match self {
            Self::Agent => "agents",
            Self::Background => "backgrounds",
        }
    }
}
impl Tasks {
    fn get_for(&self, id: &str, group: Group) -> Result<Arc<Task>> {
        let task = self.get(id)?;
        ensure!(
            group.accepts(&task.kind),
            "ID belongs to {}; use {} tools instead",
            if group == Group::Agent {
                "a background command"
            } else {
                "a subagent"
            },
            if group == Group::Agent {
                "background"
            } else {
                "agent"
            },
        );
        Ok(task)
    }
    fn insert(&self, id: String, task: Arc<Task>) -> Result<()> {
        let mut tasks = self.0.lock().unwrap();
        if matches!(task.kind, Kind::Shell { .. }) {
            ensure!(
                tasks
                    .values()
                    .filter(|task| matches!(&task.kind, Kind::Shell { result, .. } if result.borrow().is_none()))
                    .count()
                    < MAX_TASKS,
                "Running background command limit reached; wait for or stop a running command"
            );
            // Results remain queryable without occupying execution capacity.
            // Bound retained memory independently; never evict running work.
            while tasks
                .values()
                .filter(|task| matches!(task.kind, Kind::Shell { .. }))
                .count()
                >= MAX_RETAINED_SHELLS
            {
                let completed = tasks.iter().find_map(|(id, task)| {
                    matches!(&task.kind, Kind::Shell { result, .. } if result.borrow().is_some()).then(|| id.clone())
                });
                let Some(id) = completed else {
                    break;
                };
                tasks.remove(&id);
                let mut evicted = self.1.lock().unwrap();
                if evicted.len() == MAX_RETAINED_SHELLS {
                    evicted.pop_front();
                }
                evicted.push_back(id);
            }
        }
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
        if let Some(task) = self.0.lock().unwrap().get(id).cloned() {
            return Ok(task);
        }
        ensure!(
            !self.1.lock().unwrap().iter().any(|expired| expired == id),
            "Completed background result was evicted by the 256-result retention limit; it was NOT cancelled or restarted. Retain required outputs in workspace artifacts."
        );
        bail!("Unknown id (ids are scoped to this live session)")
    }
    pub(super) fn cancel_all(&self, exiting: bool) {
        for task in self.0.lock().unwrap().values() {
            task.cancel(exiting);
        }
    }

    pub(super) fn agent_services(&self) -> Vec<Service> {
        self.0
            .lock()
            .unwrap()
            .values()
            .filter_map(|task| match &task.kind {
                Kind::Agent(agent) => Some(agent.clone()),
                _ => None,
            })
            .collect()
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
            Kind::ClosedAgent(_) => {}
            Kind::Shell { cancel, .. } => cancel.cancel(),
        }
    }
    async fn join(&self) -> Result<()> {
        match &self.kind {
            Kind::Agent(agent) => agent.cancel().await,
            Kind::ClosedAgent(_) => Ok(()),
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
    async fn summary(&self, id: &str) -> Result<Value> {
        if let Kind::Agent(agent) = &self.kind {
            return match agent.shared.data.try_lock() {
                Ok(data) => Ok(runtime_agent_snapshot(
                    agent,
                    data.as_ref().context("Agent unavailable")?,
                )),
                Err(_) => Ok(
                    json!({"id":id,"kind":"agent","status":"running","progress":{"phase":"checkpoint"}}),
                ),
            };
        }
        self.snapshot(id).await
    }

    async fn snapshot(&self, id: &str) -> Result<Value> {
        match &self.kind {
            Kind::Agent(agent) => {
                let data = agent.shared.data.lock().await;
                let active = data.as_ref().context("Agent unavailable")?;
                Ok(runtime_agent_snapshot(agent, active))
            }
            Kind::ClosedAgent(agent) => Ok(agent.snapshot.clone()),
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
                Ok(json!({"id":id,"kind":tools::SHELL_TOOL,"status":status,
                    "output":preview(text),"output_chars":text.chars().count(),
                    "output_truncated":preview(text) != text,"full_output_path":full_output_path}))
            }
        }
    }
}

pub(crate) fn is_tool(name: &str) -> bool {
    matches!(
        name,
        "agent_collab"
            | "spawn_agent"
            | "prompt_agent"
            | "wait_agent"
            | "view_agent"
            | "close_agent"
            | "wait_background"
            | "view_background"
            | "stop_background"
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
    task_id: Option<String>,
    #[serde(default)]
    budget: super::budget::Limits,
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
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CloseArgs {
    id: Option<String>,
    ids: Option<Vec<String>>,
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
    /// Opt in to returning on parent-directed questions/blockers after this cursor.
    collaboration_since: Option<u64>,
    #[serde(default = "default_wait")]
    timeout_ms: u64,
    #[serde(default)]
    mode: WaitMode,
    #[serde(default = "wait_for_turn_end")]
    until_done: bool,
}
fn wait_for_turn_end() -> bool {
    true
}
fn default_wait() -> u64 {
    10_000
}
struct WaitOptions {
    wait_ms: u64,
    mode: WaitMode,
    until_done: bool,
    collaboration_since: Option<u64>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BackgroundWaitArgs {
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
    Output,
}
fn default_page() -> usize {
    4096
}
// Bound the JSON-encoded preview, not just its source text: escaping can expand
// control characters sixfold. Even a full 64-task listing must remain valid JSON.
fn preview(text: &str) -> String {
    bounded_preview(text, 512)
}
fn bounded_preview(text: &str, max_bytes: usize) -> String {
    let mut result = String::new();
    let mut bytes = 2;
    for ch in text.chars() {
        bytes += serde_json::to_string(&ch.to_string()).unwrap().len() - 2;
        if bytes > max_bytes {
            break;
        }
        result.push(ch);
    }
    result
}
fn reply(session: &Session) -> &str {
    session.messages[session.agent_turn_start()..]
        .iter()
        .rev()
        .take_while(|m| m.role != "user")
        .find(|m| m.role == "assistant" && !m.text.is_empty())
        .map(|m| m.text.as_str())
        .unwrap_or_default()
}
fn runtime_agent_snapshot(agent: &Service, active: &Active) -> Value {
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
    // Provider diagnostics belong to the user, never to the parent model.
    snapshot["error"] = json!(
        active
            .error
            .as_ref()
            .map(|_| "Agent execution failed; details are available in the user interface")
    );
    if let Some(budget) = &agent.shared.budget {
        snapshot["budget"] = json!({"limits":budget.limits,"elapsed_seconds":budget.started.elapsed().as_secs(),"output_tokens":super::budget::output_tokens(&active.session)});
    }
    snapshot
}

fn agent_snapshot(session: &Session, store: &crate::core::session::Store, status: &str) -> Value {
    let turn = session.agent_turn();
    let start = session.agent_turn_start();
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
    let finished: BTreeSet<_> = current
        .iter()
        .filter(|message| message.role == "tool" && message.finished_at.is_some())
        .map(|message| &message.tool_call_id)
        .collect();
    let pending: Vec<_> = current
        .iter()
        .flat_map(|m| &m.calls)
        .filter(|call| !finished.contains(&call.id))
        .map(|call| call.name.as_str())
        .collect();
    let (reply_path, transcript_path) = store.subagent_artifacts(&session.id, turn);
    let text = reply(session);
    let reported = session
        .messages
        .iter()
        .filter_map(|message| message.usage.as_ref())
        .collect::<Vec<_>>();
    let sum = |field: fn(&crate::core::model::Usage) -> Option<u64>| {
        reported
            .iter()
            .filter_map(|usage| field(usage))
            .fold(0u64, u64::saturating_add)
    };
    let usage = json!({"reported_messages":reported.len(),"input_tokens":sum(|usage| usage.input_tokens),
        "cached_input_tokens":sum(|usage| usage.cached_input_tokens),"output_tokens":sum(|usage| usage.output_tokens)});
    json!({"id":session.id,"kind":"agent","collaboration_task":session.collaboration_task,
        "status":status,"turn":turn,"output":preview(text),"output_chars":text.chars().count(),
        "output_truncated":preview(text) != text,
        "reply_path":(status != "running").then(|| reply_path.to_string_lossy().into_owned()),
        "transcript_path":(status != "running").then(|| transcript_path.to_string_lossy().into_owned()),
        "tool_calls":counts,"reported_usage":usage,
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
        "agent_collab" => {
            crate::core::collaboration::Command::parse(args.clone())?;
        }
        "spawn_agent" => {
            let args: SpawnArgs = serde_json::from_value(args.clone())?;
            valid_message(&args.message)?;
            args.budget.validate()?;
            if let Some(id) = &args.task_id {
                valid_id(id)?;
                ensure!(
                    args.tools.as_ref().is_none_or(|tools| tools
                        .iter()
                        .any(|tool| tool == crate::core::collaboration::TOOL)),
                    "Task-bound workers must include agent_collab in an explicit tool allowlist"
                );
            }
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
        "prompt_agent" => {
            let args: InputArgs = serde_json::from_value(args.clone())?;
            valid_id(&args.id)?;
            valid_message(&args.message)?;
        }
        "close_agent" => {
            let args: CloseArgs = serde_json::from_value(args.clone())?;
            ensure!(
                args.id.is_none() || args.ids.is_none(),
                "Use id or ids, not both"
            );
            let ids = args.ids.unwrap_or_else(|| args.id.into_iter().collect());
            ensure!(
                !ids.is_empty() && ids.len() <= MAX_TASKS,
                "Select between 1 and {MAX_TASKS} subagents to close"
            );
            ensure!(
                ids.iter().collect::<BTreeSet<_>>().len() == ids.len(),
                "Duplicate subagent ids"
            );
            for id in ids {
                valid_id(&id)?;
            }
        }
        "stop_background" => valid_id(&serde_json::from_value::<IdArgs>(args.clone())?.id)?,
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
        "wait_background" => {
            let args: BackgroundWaitArgs = serde_json::from_value(args.clone())?;
            ensure!(
                args.id.is_none() || args.ids.is_none(),
                "Use id or ids, not both"
            );
            let ids = args.ids.unwrap_or_else(|| args.id.into_iter().collect());
            ensure!(
                !ids.is_empty() && ids.len() <= MAX_TASKS && args.timeout_ms <= 86_400_000,
                "Invalid background wait parameters"
            );
            for id in ids {
                valid_id(&id)?;
            }
        }
        "view_agent" | "view_background" => {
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
            ensure!(ids.len() <= MAX_TASKS, "Invalid selection");
            ensure!(args.limit > 0 && args.limit <= 4096, "Invalid page size");
            ensure!(
                args.view == OutputView::Summary || args.id.is_some(),
                "Pages require one id"
            );
            ensure!(
                match name {
                    "view_agent" => matches!(
                        args.view,
                        OutputView::Summary | OutputView::Reply | OutputView::Transcript
                    ),
                    _ => matches!(args.view, OutputView::Summary | OutputView::Output),
                },
                "Unsupported view for {name}"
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
            "Start a subagent and immediately return its id (not a background-command id). Default to doing the work yourself; never use subagents when prohibited by the user. Use independent review, independent research/context isolation, or genuinely independent parallel execution only when their value exceeds handoff, validation, integration and rework costs. Large code searches, logs and independent diff reviews are strong candidates even without parallelism. Do not assume a worker is as capable as the parent; prefer bounded evidence gathering over high-risk implementation. Handle small local changes and known-cause fixes directly; no routine subagent review unless explicitly requested. Keep the main work with the parent. The subagent inherits instructions, cwd, the session write sandbox and Full Access state, but not conversation history. At most six agents; nesting is disabled. Use wait_agent for results rather than polling; continue useful independent work while it runs. Close agents to release slots. Full replies and transcripts are automatically exported per turn; wait_agent/view_agent returns a short preview and artifact paths; the parent owns synthesis, integration, conflict resolution and final validation.",
            json!({
                "message":{"type":"string","description":"Task instructions and relevant context for the subagent."},
                "agent_type":{"type":"string","description":"Subagent specialization to use."},
                "task_id":{"type":"string","description":"ID of the pending collaboration task to assign to the subagent. Use accepted dependencies for actual interface prerequisites; do not create a board for one-shot work."},
                "budget":{"type":"object","additionalProperties":false,"description":"Cumulative worker stop-loss limits across followups. Defaults: 128 tool calls, 64000 output tokens, 900 seconds. Exhaustion retains partial artifacts; no automatic restart.","properties":{"max_tool_calls":{"type":"integer","minimum":1,"maximum":4096,"description":"Maximum cumulative tool calls."},"max_output_tokens":{"type":"integer","minimum":1,"maximum":1000000,"description":"Maximum cumulative reported output tokens, checked at model boundaries."},"timeout_seconds":{"type":"integer","minimum":1,"maximum":86400,"description":"Maximum worker lifetime in seconds, including idle time."}}},
                "tools":{"type":"array","items":{"type":"string","minLength":1,"description":"Tool name."},"maxItems":256,"description":"Tools the subagent may use. Omit to inherit; an empty list allows none."},
                "writable_paths":{"type":"array","items":{"type":"string","minLength":1,"description":"File or directory path."},"maxItems":256,"description":"Allowed write/edit paths, NOT a shell/exec/MCP sandbox. Omit to inherit; [] denies write/edit. For read-only work allow only read/search and no MCP servers."},
                "mcp_servers":{"type":"array","items":{"type":"string","minLength":1,"description":"MCP server name."},"maxItems":256,"description":"MCP servers the subagent may access. Omit to inherit; an empty list allows none."}
            }),
            vec!["message"],
        ),
        (
            "prompt_agent",
            "Continue the SAME subagent conversation with its existing history and remaining cumulative budget. Unbound cancelled turns may continue. For a task-bound worker, interrupt=true revokes the attempt and does not send a followup: inspect partial artifacts, close, explicitly reopen the task, then spawn a new attempt. Returns immediately; use wait_agent for completion.",
            json!({
                "id":{"type":"string","description":"ID of the subagent to continue."},
                "message":{"type":"string","description":"Follow-up instructions for the subagent."},
                "interrupt":{"type":"boolean","default":false,"description":"Cancel the running turn before sending the follow-up message."}
            }),
            vec!["id", "message"],
        ),
        (
            "wait_agent",
            "Wait only for subagents; use wait_background for background commands. Returns compact previews, artifact paths, progress and tool-call counts, never full reports. Publishes a status heartbeat each second to session observers, not intermediate tool results. Cancelling the wait does not cancel work, and coordination does not imply completion.",
            json!({
                "collaboration_since":{"type":"integer","minimum":0,"description":"History cursor after which relevant collaboration events may end the wait early."},
                "ids":{"type":"array","items":{"type":"string","description":"Subagent ID returned by spawn_agent."},"minItems":1,"maxItems":6,"description":"IDs of the subagents to wait for."},
                "timeout_ms":{"type":"integer","minimum":0,"maximum":86400000,"default":10000,"description":"Maximum wait in milliseconds when until_done is false."},
                "mode":{"type":"string","enum":["any","all"],"default":"any","description":"Whether to wait for any or all selected subagents to finish."},
                "until_done":{"type":"boolean","default":true,"description":"Wait without a timeout for the selected subagents to finish their current turns."}
            }),
            vec!["ids"],
        ),
        (
            "close_agent",
            "Close one or more subagents, await cleanup and release their slots. All selected IDs are checked before any agent is stopped; background-command and unknown IDs are rejected. Closed agents remain listed with status closed and a read-only transcript; artifact paths are returned. The archived conversation remains readable via view_agent; prompt_agent cannot restart a closed agent.",
            json!({
                "id":{"type":"string","description":"ID of one subagent to close; use instead of ids."},
                "ids":{"type":"array","items":{"type":"string","description":"Subagent ID to close."},"minItems":1,"maxItems":64,"uniqueItems":true,"description":"IDs of subagents to close together; use instead of id."}
            }),
            vec![],
        ),
        (
            "view_agent",
            "Immediately inspect subagents without waiting; background-command IDs are rejected. Includes closed agents, which remain read-only and are readable within the same parent session after resume. No wait parameters are accepted; use wait_agent for completion.",
            json!({
                "id":{"type":"string","description":"ID of one subagent to inspect; required for reply or transcript pages."},
                "ids":{"type":"array","items":{"type":"string","description":"Subagent ID to summarize."},"minItems":1,"maxItems":64,"description":"IDs of subagents to summarize; use instead of id. Omit both to list all."},
                "view":{"type":"string","enum":["summary","reply","transcript"],"default":"summary","description":"Content to inspect: status summary, latest reply, or full transcript."},
                "offset":{"type":"integer","minimum":0,"default":0,"description":"Zero-based starting entry for summaries, or Unicode-character position for reply and transcript pages."},
                "limit":{"type":"integer","minimum":1,"maximum":4096,"default":4096,"description":"Maximum Unicode characters to return per reply or transcript page."}
            }),
            vec![],
        ),
        (
            "wait_background",
            "Wait only for background commands; subagent IDs are rejected. Returns compact status/output previews and log paths, not paged output. Cancelling the wait leaves commands running. Publishes a state heartbeat every second, not intermediate model tool results. Continue independent work before waiting; use view_background for immediate status or paged output.",
            json!({
                "id":{"type":"string","description":"ID of one background command to wait for; use instead of ids."},
                "ids":{"type":"array","items":{"type":"string","description":"Background-command ID returned by a shell tool started with background=true."},"minItems":1,"maxItems":64,"description":"IDs of background commands to wait for; use instead of id."},
                "timeout_ms":{"type":"integer","minimum":0,"maximum":86400000,"default":10000,"description":"Maximum wait in milliseconds when until_done is false."},
                "mode":{"type":"string","enum":["any","all"],"default":"any","description":"Whether to wait for any or all selected commands to finish."},
                "until_done":{"type":"boolean","default":false,"description":"Wait without a timeout for the selected commands to finish."}
            }),
            vec![],
        ),
        (
            "view_background",
            "Immediately inspect background commands without waiting; subagent IDs are rejected. Output becomes available when execution finishes. At most 256 live/retained command records are kept; completed records may be evicted. Persist important results as workspace artifacts. No wait parameters are accepted; use wait_background for completion.",
            json!({
                "id":{"type":"string","description":"ID of one background command to inspect; required for output pages."},
                "ids":{"type":"array","items":{"type":"string","description":"Background-command ID returned when a shell tool ran with background=true."},"minItems":1,"maxItems":64,"description":"IDs of background commands to summarize; use instead of id. Omit both to list all."},
                "view":{"type":"string","enum":["summary","output"],"default":"summary","description":"Content to inspect: status summary or retained command output."},
                "offset":{"type":"integer","minimum":0,"default":0,"description":"Zero-based starting entry for summaries, or Unicode-character position for output pages."},
                "limit":{"type":"integer","minimum":1,"maximum":4096,"default":4096,"description":"Maximum Unicode characters to return per output page."}
            }),
            vec![],
        ),
        (
            "stop_background",
            "Stop a background command, terminate its process group, await cleanup and remove it from the background list. Subagent IDs are rejected; use close_agent for subagents.",
            json!({
                "id":{"type":"string","description":"ID of the background command to stop."}
            }),
            vec!["id"],
        ),
    ];
    let mut declarations: Vec<_> = specs
        .into_iter()
        .map(|(name, description, properties, required)| {
            let mut declaration = json!({"type":"function","function":{
                "name":name,"description":description,"parameters":{"type":"object","properties":properties,"required":required,"additionalProperties":false}
            }});
            if name == "close_agent" {
                declaration["function"]["parameters"]["oneOf"] =
                    json!([{"required":["id"]},{"required":["ids"]}]);
            }
            declaration
        })
        .collect();
    declarations.push(crate::core::collaboration::declaration());
    declarations
}
fn output(mut value: Value) -> ToolOutput {
    // Closed agents have no registry cap. Bound list length before compacting
    // individual entries so the fallback itself cannot exceed the output budget.
    for key in ["agents", "backgrounds"] {
        if let Some(tasks) = value.get_mut(key).and_then(Value::as_array_mut)
            && tasks.len() > MAX_TASKS
        {
            let total = tasks.len();
            tasks.truncate(MAX_TASKS);
            let offset = value["offset"].as_u64().unwrap_or(0);
            value["offset"] = json!(offset);
            value["total_count"] = json!(offset.saturating_add(total as u64));
            value["next_offset"] = json!(offset.saturating_add(MAX_TASKS as u64));
        }
    }
    // Preserve valid JSON even for pathological tool names or very large catalogs.
    // Full audit details are still available in paged transcripts and artifacts.
    if value.to_string().len() > tools::OUTPUT_LIMIT {
        if let Some(key) = ["agents", "backgrounds"]
            .into_iter()
            .find(|key| value[*key].is_array())
        {
            for task in value[key].as_array_mut().unwrap() {
                let mut summary = json!({"id":task["id"],"kind":task["kind"],"status":task["status"],
                    "details_omitted":true,"hint":"Query one id for details or paged output"});
                for field in ["error", "cleanup_error"] {
                    if let Some(error) = task[field].as_str() {
                        summary[field] = json!(bounded_preview(error, 128));
                    }
                }
                *task = summary;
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
    /// TUI-only routing preserves the shared picker without exposing a generic
    /// stop tool to models or external clients.
    pub(super) async fn stop_activity(&self, id: &str) -> Result<ToolOutput> {
        let task = self.shared.background.get(id)?;
        let name = if Group::Agent.accepts(&task.kind) {
            "close_agent"
        } else {
            "stop_background"
        };
        self.background_tool(name, json!({"id":id}), &CancellationToken::new())
            .await
    }

    /// Inspect live or closed child conversations without changing the foreground session
    /// or its job. Shell results use the same transcript renderer in the UI.
    pub(crate) async fn task_state(&self, id: &str) -> Result<crate::protocol::AgentState> {
        let task = self.shared.background.get(id)?;
        match &task.kind {
            Kind::Agent(agent) => {
                let mut state = agent.state().await?;
                state.session_title = task.name.clone();
                Ok(state)
            }
            Kind::ClosedAgent(agent) => Ok(agent.state.clone()),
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
                item.tool_name = Some(tools::SHELL_TOOL.into());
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
            // Presentation must never wait behind a worker's disk checkpoint.
            // A busy lock is conservatively shown as running, never completed.
            let snapshot = task.summary(&id).await?;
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
        let shell_context =
            crate::core::sandbox::shell_context().context("Missing shell sandbox context")?;
        let job = tokio::spawn(self.shared.processes.clone().scope(async move {
            use futures_util::FutureExt;
            let result = std::panic::AssertUnwindSafe(crate::core::sandbox::scope(
                shell_context.0,
                shell_context.1,
                tools::execute(tools::SHELL_TOOL, args, &cwd, &home, &cancel, false),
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
            service.task_changed();
        }));
        *handle = Some(job);
        drop(handle);
        self.changed();
        Ok(output(
            json!({"id":id,"kind":tools::SHELL_TOOL,"status":"running"}),
        ))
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
                task_id,
                budget,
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
            instructions.push_str(&format!("\n\nCumulative worker budget: {}. Limits apply across followups; return concise partial evidence and handoff rather than restarting to bypass them.", serde_json::to_string(&budget)?));
            if tools.is_some() || writable_paths.is_some() || mcp_servers.is_some() {
                instructions.push_str(&format!(
                    "\n\nSubagent task limits (null inherits; empty arrays deny all): {}. These ceilings cannot be widened by permission approvals. Writable paths constrain built-in write/edit, not shell or MCP side effects.",
                    json!({"tools":&tools,"writable_paths":&writable_paths,"mcp_servers":&mcp_servers})
                ));
            }
            // Worker safety/reporting rules are supplied by model::system_prompt,
            // after choosing the profile, including replace_prompt profiles.
            let collaboration = parent.collaboration.clone();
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
            shared.budget = Some(super::budget::Budget {
                limits: budget,
                started: std::time::Instant::now(),
            });
            shared.permission_parent = Some(Arc::downgrade(&self.shared));
            shared.tool_scope = scope;
            shared.permission_gate = self.shared.permission_gate.clone();
            shared.processes = self.shared.processes.clone();
            shared.worker_model_slots = self.shared.worker_model_slots.clone();
            shared.exit = self.shared.exit.child_token();
            shared.client = self.shared.client.clone();
            // Bubble child revisions up to the parent so its permission dialog
            // and background task UI refresh even when the foreground is idle.
            shared.changes = self.shared.changes.clone();
            shared.task_changes = self.shared.task_changes.clone();
            let mut session = Session::new(cwd, &selection, instructions);
            // Advertise collaboration before binding, but do all fallible model/
            // tool preparation before granting a durable execution capability.
            session.collaboration_task =
                task_id
                    .as_ref()
                    .map(|id| crate::core::collaboration::Binding {
                        task_id: id.clone(),
                        attempt_id: String::new(),
                    });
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
            if let Some(task_id) = task_id {
                let binding = collaboration
                    .bind(task_id, session.id.clone(), session.cwd.clone())
                    .await?;
                shared.collaboration_worker = Some(super::collaboration::Worker {
                    paused: std::sync::atomic::AtomicBool::new(false),
                    hub: collaboration.clone(),
                    actor: crate::core::collaboration::Actor {
                        id: session.id.clone(),
                        binding: Some(binding.clone()),
                    },
                });
                session.collaboration_task = Some(binding);
            }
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
                collaboration,
                mcp: manager,
                busy: false,
                error: None,
                retry_notices: vec![],
                permissions: PermissionState {
                    pending: None,
                    sandbox: parent.permissions.sandbox.clone(),
                },
                cancel: CancellationToken::new(),
                job: None,
                job_done: watch::channel(true).1,
                directory_error: None,
            });
            drop(data);
            if self
                .shared
                .closing
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                child
                    .revoke_collaboration("Parent closed before launch")
                    .await?;
                bail!("Core is shutting down");
            }
            let task = Arc::new(Task {
                name: label.clone(),
                description: format!("{label}: {}", message.chars().take(200).collect::<String>()),
                kind: Kind::Agent(child.clone()),
            });
            if let Err(error) = self.shared.background.insert(id.clone(), task) {
                child
                    .revoke_collaboration("Subagent registry rejected launch")
                    .await?;
                return Err(error);
            }
            if let Err(error) = child.start_job(Job::Prompt(message)).await {
                self.shared.background.0.lock().unwrap().remove(&id);
                child
                    .revoke_collaboration("Subagent launch failed before execution")
                    .await?;
                return Err(error);
            }
            child.arm_budget_deadline();
            self.changed();
            Ok(output(
                json!({"id":id,"kind":"agent","status":"running","turn":1}),
            ))
        })
    }

    /// Shared single-task cleanup keeps batch closes on the same lifecycle path
    /// as the existing single-id tool and the TUI activity picker.
    async fn stop_task(
        &self,
        id: &str,
        task: &Arc<Task>,
        group: Group,
        before: Value,
    ) -> Result<(Value, bool)> {
        if matches!(task.kind, Kind::ClosedAgent(_)) {
            return Ok((before, false));
        }
        task.cancel(false);
        let mut cleanup_error = None;
        if let Kind::Agent(agent) = &task.kind
            && let Err(error) = agent
                .revoke_collaboration("Worker permanently closed")
                .await
        {
            cleanup_error.get_or_insert(error);
        }
        if let Err(error) = task.join().await {
            cleanup_error.get_or_insert(error);
        }
        if let Kind::Agent(agent) = &task.kind {
            agent.shared.titles.cancel();
            if let Err(error) = agent.stop_background().await {
                cleanup_error.get_or_insert(error);
            }
            if let Err(error) = agent.shared.titles.join().await {
                cleanup_error.get_or_insert(error);
            }
        }
        let mut snapshot = if before["status"] == "running" {
            task.snapshot(id).await?
        } else {
            before
        };
        if group == Group::Agent {
            snapshot["last_turn_status"] = snapshot["status"].clone();
            snapshot["status"] = json!("closed");
        }
        let failed = cleanup_error.is_some();
        if let Some(error) = cleanup_error {
            snapshot["cleanup_error"] = json!(format!(
                "Worker stopped; cleanup/checkpoint reported: {error}"
            ));
        }
        let retained = if let Kind::Agent(agent) = &task.kind {
            let mut state = agent.state().await?;
            state.session_title = task.name.clone();
            state.busy = false;
            Some(Arc::new(Task {
                name: task.name.clone(),
                description: task.description.clone(),
                kind: Kind::ClosedAgent(Box::new(ClosedAgent {
                    state,
                    snapshot: snapshot.clone(),
                })),
            }))
        } else {
            None
        };
        {
            let mut tasks = self.shared.background.0.lock().unwrap();
            // Session replacement may already have removed this task.
            // Never leak a closed child into the next parent session.
            if tasks
                .get(id)
                .is_some_and(|current| Arc::ptr_eq(current, task))
            {
                if let Some(retained) = retained {
                    tasks.insert(id.to_owned(), retained);
                } else {
                    tasks.remove(id);
                }
            }
        }
        self.changed();
        Ok((snapshot, failed))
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
                "agent_collab" => self.collaboration_tool(args, cancel).await,
                "spawn_agent" => {
                    let args: SpawnArgs = serde_json::from_value(args)?;
                    self.spawn_subagent(args).await
                }
                "prompt_agent" => {
                    let args: InputArgs = serde_json::from_value(args)?;
                    let task = self.shared.background.get_for(&args.id, Group::Agent)?;
                    let Kind::Agent(agent) = &task.kind else {
                        bail!(if matches!(task.kind, Kind::ClosedAgent(_)) {
                            "Subagent is closed"
                        } else {
                            "Not a subagent ID"
                        })
                    };
                    if args.interrupt {
                        // Revoke even idle attempts: no generation will run its
                        // normal finish path to revoke/drain them for us.
                        if agent.shared.collaboration_worker.is_some() {
                            agent.interrupt_worker("Parent interrupted worker").await?;
                            let snapshot = task.snapshot(&args.id).await?;
                            return Ok(output(
                                json!({"id":args.id,"status":snapshot["status"],"interrupted":true,"followup_sent":false,"next_action":"Inspect partial artifacts, close this worker, explicitly reopen its task, then spawn a new attempt.","snapshot":snapshot}),
                            ));
                        }
                        agent.cancel().await?;
                    }
                    agent.start_job(Job::Prompt(args.message)).await?;
                    self.changed();
                    let snapshot = task.snapshot(&args.id).await?;
                    Ok(output(json!({"id":args.id,"status":"running",
                        "conversation":"continued","turn":snapshot["turn"],"interrupted":args.interrupt})))
                }
                "close_agent" => {
                    let args: CloseArgs = serde_json::from_value(args)?;
                    let batch = args.ids.is_some();
                    let ids = args.ids.unwrap_or_else(|| args.id.into_iter().collect());
                    // Resolve the entire selection before stopping anything. A bad
                    // id must not leave an otherwise valid batch partially closed.
                    let tasks = ids
                        .into_iter()
                        .map(|id| {
                            let task = self.shared.background.get_for(&id, Group::Agent)?;
                            Ok((id, task))
                        })
                        .collect::<Result<Vec<_>>>()?;
                    if !batch {
                        let (id, task) = &tasks[0];
                        let before = task.snapshot(id).await?;
                        let (snapshot, failed) =
                            self.stop_task(id, task, Group::Agent, before).await?;
                        let mut result = output(snapshot);
                        result.is_error = failed;
                        return Ok(result);
                    }
                    // Preserve completed turn statuses before cancellation changes
                    // their tokens, then signal every worker before awaiting cleanup.
                    let mut selected = Vec::with_capacity(tasks.len());
                    for (id, task) in tasks {
                        let before = task.snapshot(&id).await?;
                        selected.push((id, task, before));
                    }
                    for (_, task, _) in &selected {
                        task.cancel(false);
                    }
                    let mut agents = Vec::with_capacity(selected.len());
                    let mut failed = false;
                    for (id, task, before) in selected {
                        match self.stop_task(&id, &task, Group::Agent, before).await {
                            Ok((snapshot, cleanup_failed)) => {
                                agents.push(snapshot);
                                failed |= cleanup_failed;
                            }
                            Err(error) => {
                                failed = true;
                                agents.push(json!({"id":id,"kind":"agent","error":crate::logging::error(&error)}));
                            }
                        }
                    }
                    let mut result = output(json!({"agents":agents}));
                    result.is_error = failed;
                    Ok(result)
                }
                "stop_background" => {
                    let id = serde_json::from_value::<IdArgs>(args)?.id;
                    let task = self.shared.background.get_for(&id, Group::Background)?;
                    let before = task.snapshot(&id).await?;
                    let (snapshot, failed) = self
                        .stop_task(&id, &task, Group::Background, before)
                        .await?;
                    let mut result = output(snapshot);
                    result.is_error = failed;
                    Ok(result)
                }
                "wait_agent" => {
                    let args: WaitArgs = serde_json::from_value(args)?;
                    let tasks = args
                        .ids
                        .into_iter()
                        .map(|id| {
                            let task = self.shared.background.get_for(&id, Group::Agent)?;
                            Ok((id, task))
                        })
                        .collect::<Result<Vec<_>>>()?;
                    self.wait_activity(
                        tasks,
                        Group::Agent,
                        WaitOptions {
                            wait_ms: args.timeout_ms,
                            mode: args.mode,
                            until_done: args.until_done,
                            collaboration_since: args.collaboration_since,
                        },
                        cancel,
                    )
                    .await
                }
                "wait_background" => {
                    let args: BackgroundWaitArgs = serde_json::from_value(args)?;
                    let ids = args.ids.unwrap_or_else(|| args.id.into_iter().collect());
                    let tasks = ids
                        .into_iter()
                        .map(|id| {
                            let task = self.shared.background.get_for(&id, Group::Background)?;
                            Ok((id, task))
                        })
                        .collect::<Result<Vec<_>>>()?;
                    self.wait_activity(
                        tasks,
                        Group::Background,
                        WaitOptions {
                            wait_ms: args.timeout_ms,
                            mode: args.mode,
                            until_done: args.until_done,
                            collaboration_since: None,
                        },
                        cancel,
                    )
                    .await
                }
                "view_agent" | "view_background" => {
                    let args: OutputArgs = serde_json::from_value(args)?;
                    let group = if name == "view_agent" {
                        Group::Agent
                    } else {
                        Group::Background
                    };
                    if args.view != OutputView::Summary
                        || (group == Group::Agent
                            && args
                                .id
                                .as_ref()
                                .is_some_and(|id| self.shared.background.get(id).is_err()))
                    {
                        return self.activity_page(args, group).await;
                    }
                    let selected = args.ids.or_else(|| args.id.map(|id| vec![id]));
                    let tasks = if let Some(ids) = selected {
                        ids.into_iter()
                            .map(|id| {
                                let task = self.shared.background.get_for(&id, group)?;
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
                            .filter(|(_, task)| group.accepts(&task.kind))
                            .map(|(id, task)| (id.clone(), task.clone()))
                            .collect()
                    };
                    let total = tasks.len();
                    let tasks: Vec<_> = tasks
                        .into_iter()
                        .skip(args.offset)
                        .take(MAX_TASKS)
                        .collect();
                    let snapshots = self.activity_snapshots(&tasks).await?;
                    let next = args.offset.saturating_add(snapshots.len());
                    Ok(output(json!({(group.key()):snapshots,"offset":args.offset,
                        "total_count":total,"next_offset":(next < total).then_some(next)})))
                }
                _ => bail!("Unknown background tool"),
            }
        })
    }
    async fn activity_page(&self, args: OutputArgs, group: Group) -> Result<ToolOutput> {
        let id = args.id.context("Missing id")?;
        let task = match self.shared.background.get(&id) {
            Ok(_) => Some(self.shared.background.get_for(&id, group)?),
            Err(error) => {
                ensure!(group == Group::Agent, "{error}");
                None
            }
        };
        let (text, mut metadata) = if let Some(task) = task
            .as_ref()
            .filter(|task| !matches!(task.kind, Kind::ClosedAgent(_)))
        {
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
                        args.view == OutputView::Output,
                        "Background commands support view=output only"
                    );
                    let text = result
                        .borrow()
                        .as_ref()
                        .map(|o| o.text.clone())
                        .unwrap_or_default();
                    (
                        text,
                        json!({"id":id,"kind":tools::SHELL_TOOL,"snapshot":true}),
                    )
                }
                Kind::ClosedAgent(_) => unreachable!("Closed agents read their archive"),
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
            let metadata = if let Some(task) = task {
                task.snapshot(&id).await?
            } else {
                agent_snapshot(&session, &store, "archived")
            };
            (text, metadata)
        };
        if args.view == OutputView::Summary {
            let snapshots = if args.offset == 0 {
                vec![metadata]
            } else {
                vec![]
            };
            return Ok(output(json!({(group.key()):snapshots,"offset":args.offset,
                "total_count":1,"next_offset":null})));
        }
        metadata["view"] = json!(match args.view {
            OutputView::Transcript => "transcript",
            OutputView::Output => "output",
            _ => "reply",
        });
        metadata["page"] = page(&text, args.offset, args.limit);
        // A page response must not repeat the summary preview.
        metadata.as_object_mut().unwrap().remove("output");
        Ok(output(metadata))
    }
    async fn activity_snapshots(&self, tasks: &[(String, Arc<Task>)]) -> Result<Vec<Value>> {
        let mut snapshots = Vec::with_capacity(tasks.len());
        for (id, task) in tasks {
            snapshots.push(task.summary(id).await?);
        }
        // Child approvals are queued on the parent, not the child session.
        // Never hold a child data lock while inspecting the parent.
        if let Ok(data) = self.shared.data.try_lock()
            && let Some(pending) = data.as_ref().and_then(|a| a.permissions.pending.as_ref())
        {
            for snapshot in &mut snapshots {
                if pending.request.agent_id.as_deref() == snapshot["id"].as_str() {
                    snapshot["progress"]["phase"] = json!("awaiting_permission");
                    snapshot["progress"]["permission_tool"] = json!(pending.request.tool);
                }
            }
        }
        Ok(snapshots)
    }
    async fn wait_activity(
        &self,
        tasks: Vec<(String, Arc<Task>)>,
        group: Group,
        options: WaitOptions,
        cancel: &CancellationToken,
    ) -> Result<ToolOutput> {
        let WaitOptions {
            wait_ms,
            mode,
            until_done,
            collaboration_since,
        } = options;
        let deadline = tokio::time::Instant::now() + Duration::from_millis(wait_ms);
        let mut heartbeat = tokio::time::Instant::now() + Duration::from_secs(1);
        // Subscribe before observing state to close the completion-before-wait race.
        let mut changes = self.shared.task_changes.subscribe();
        let hub = self
            .shared
            .data
            .lock()
            .await
            .as_ref()
            .context("Agent unavailable")?
            .collaboration
            .clone();
        let mut collaboration_changes = hub.subscribe();
        loop {
            ensure!(
                !cancel.is_cancelled(),
                "Wait cancelled; selected work continues"
            );
            let snapshots = self.activity_snapshots(&tasks).await?;
            if let Some(since) = collaboration_since {
                let signals = hub.signals(since).await?;
                if !signals["cursor_reset"].is_null()
                    || signals["events"]
                        .as_array()
                        .is_some_and(|events| !events.is_empty())
                {
                    return Ok(output(
                        json!({"agents":snapshots,"timed_out":false,"reason":"collaboration_event","collaboration":signals}),
                    ));
                }
            }
            // A streamed assistant message or a finished model/tool request is
            // not a finished agent turn. Agent snapshots stay `running` until
            // start_job's finalization (including artifacts/cleanup) completes.
            let finished = match mode {
                WaitMode::Any => snapshots.iter().any(|s| s["status"] != "running"),
                WaitMode::All => snapshots.iter().all(|s| s["status"] != "running"),
            };
            let now = tokio::time::Instant::now();
            if finished || snapshots.is_empty() || (!until_done && now >= deadline) {
                return Ok(output(
                    json!({(group.key()):snapshots,"timed_out":!finished && !tasks.is_empty()}),
                ));
            }
            if now >= heartbeat {
                self.changed();
                heartbeat = now + Duration::from_secs(1);
            }
            tokio::select! {
                _ = cancel.cancelled() => bail!("Wait cancelled; selected work continues"),
                result = changes.changed() => { result.context("Task registry closed")?; },
                result = collaboration_changes.changed(), if collaboration_since.is_some() => { result.context("Collaboration space closed")?; },
                _ = tokio::time::sleep_until(if until_done { heartbeat } else { deadline.min(heartbeat) }) => {},
            }
        }
    }
    /// Interrupt running subagents. Task-bound workers are revoked even while
    /// idle, and their detached work is drained so messages cannot revive them.
    /// Unbound idle conversations and the parent's detached shell jobs remain.
    pub(super) fn stop_agents(&self) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
        Box::pin(async move {
            let mut running = Vec::new();
            let mut error = None;
            for task in self.shared.background.agents() {
                let Kind::Agent(agent) = &task.kind else {
                    unreachable!()
                };
                if let Err(failure) = agent
                    .revoke_collaboration("Parent explicitly stopped subagent work")
                    .await
                {
                    error.get_or_insert(failure);
                }
                let data = agent.shared.data.lock().await;
                if data.as_ref().is_some_and(|active| active.busy)
                    || agent.shared.collaboration_worker.is_some()
                {
                    agent.shared.job_cancel.lock().unwrap().cancel();
                    agent.shared.background.cancel_all(false);
                    running.push(task.clone());
                }
            }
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
                if let Kind::Agent(agent) = &task.kind
                    && let Err(failure) = agent
                        .revoke_collaboration("Parent session stopped or replaced")
                        .await
                {
                    error.get_or_insert(failure);
                }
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
