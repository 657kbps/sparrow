//! Session-owned background shell jobs. Only the foreground coordinator
//! approves a shell launch; detaching never bypasses that gate.
use super::Service;
use crate::core::tools::{self, ToolOutput};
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
mod tests;

const MAX_TASKS: usize = 64;
const MAX_RETAINED_SHELLS: usize = 256;

#[derive(Default)]
pub(super) struct Tasks(
    Mutex<BTreeMap<String, Arc<Task>>>,
    Mutex<std::collections::VecDeque<String>>,
);
struct Task {
    /// Shell command shown by the task viewer.
    name: String,
    /// One-line description shown in the activity menu.
    description: String,
    cancel: CancellationToken,
    result: watch::Receiver<Option<Arc<ToolOutput>>>,
    job: Mutex<Option<tokio::task::JoinHandle<()>>>,
}
impl Tasks {
    fn insert(&self, id: String, task: Arc<Task>) -> Result<()> {
        let mut tasks = self.0.lock().unwrap_or_else(|e| e.into_inner());
        ensure!(
            tasks
                .values()
                .filter(|task| task.result.borrow().is_none())
                .count()
                < MAX_TASKS,
            "Running background command limit reached; wait for or stop a running command"
        );
        // Results remain queryable without occupying execution capacity.
        // Bound retained memory independently; never evict running work.
        while tasks.len() >= MAX_RETAINED_SHELLS {
            let completed = tasks
                .iter()
                .find_map(|(id, task)| task.result.borrow().is_some().then(|| id.clone()));
            let Some(id) = completed else {
                break;
            };
            tasks.remove(&id);
            let mut evicted = self.1.lock().unwrap_or_else(|e| e.into_inner());
            if evicted.len() == MAX_RETAINED_SHELLS {
                evicted.pop_front();
            }
            evicted.push_back(id);
        }
        tasks.insert(id, task);
        Ok(())
    }
    fn get(&self, id: &str) -> Result<Arc<Task>> {
        if let Some(task) = self
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .cloned()
        {
            return Ok(task);
        }
        ensure!(
            !self
                .1
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .any(|expired| expired == id),
            "Completed background result was evicted by the 256-result retention limit; it was NOT cancelled or restarted. Retain required outputs in workspace artifacts."
        );
        bail!("Unknown id (ids are scoped to this live session)")
    }
    pub(super) fn cancel_all(&self, _exiting: bool) {
        for task in self.0.lock().unwrap_or_else(|e| e.into_inner()).values() {
            task.cancel.cancel();
        }
    }
}
impl Task {
    async fn join(&self) -> Result<()> {
        // Every caller must wait for process cleanup, even if another
        // concurrent closer already owns the JoinHandle.
        let mut result = self.result.clone();
        let _ = result.wait_for(|output| output.is_some()).await;
        let job = self.job.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(job) = job {
            job.await.context("Background command task failed")?;
        }
        Ok(())
    }
    async fn snapshot(&self, id: &str) -> Result<Value> {
        let output = self.result.borrow().clone();
        let status = match &output {
            None => "running",
            Some(_) if self.cancel.is_cancelled() => "cancelled",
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

pub(crate) fn is_tool(name: &str) -> bool {
    matches!(
        name,
        "wait_background" | "view_background" | "stop_background"
    )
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
fn default_wait() -> u64 {
    10_000
}
struct WaitOptions {
    wait_ms: u64,
    mode: WaitMode,
    until_done: bool,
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
pub(crate) fn validate(name: &str, args: &Value) -> Result<()> {
    match name {
        "stop_background" => valid_id(&serde_json::from_value::<IdArgs>(args.clone())?.id)?,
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
        "view_background" => {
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
            "wait_background",
            "Wait for background commands. Returns compact status/output previews and log paths, not paged output. Cancelling the wait leaves commands running. Publishes a state heartbeat every second, not intermediate model tool results. Continue independent work before waiting; use view_background for immediate status or paged output.",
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
            "Immediately inspect background commands without waiting. Output becomes available when execution finishes. At most 256 live/retained command records are kept; completed records may be evicted. Persist important results as workspace artifacts. No wait parameters are accepted; use wait_background for completion.",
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
            "Stop a background command, terminate its process group, await cleanup and remove it from the background list.",
            json!({
                "id":{"type":"string","description":"ID of the background command to stop."}
            }),
            vec!["id"],
        ),
    ];
    specs.into_iter().map(|(name, description, properties, required)| {
        json!({"type":"function","function":{
            "name":name,"description":description,"parameters":{"type":"object","properties":properties,"required":required,"additionalProperties":false}
        }})
    }).collect()
}
fn output(mut value: Value) -> ToolOutput {
    // Bound list length before compacting individual entries so the fallback
    // itself cannot exceed the output budget.
    if let Some(tasks) = value.get_mut("backgrounds").and_then(Value::as_array_mut)
        && tasks.len() > MAX_TASKS
    {
        let total = tasks.len();
        tasks.truncate(MAX_TASKS);
        let offset = value["offset"].as_u64().unwrap_or(0);
        value["offset"] = json!(offset);
        value["total_count"] = json!(offset.saturating_add(total as u64));
        value["next_offset"] = json!(offset.saturating_add(MAX_TASKS as u64));
    }
    // Preserve valid JSON even for oversized summaries.
    if value.to_string().len() > tools::OUTPUT_LIMIT {
        if value["backgrounds"].is_array() {
            for task in value["backgrounds"].as_array_mut().unwrap() {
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
    /// Route the TUI activity picker through the shell cleanup path.
    pub(super) async fn stop_activity(&self, id: &str) -> Result<ToolOutput> {
        self.background_tool(
            "stop_background",
            json!({"id":id}),
            &CancellationToken::new(),
        )
        .await
    }

    /// Render retained shell output without changing the foreground session.
    pub(crate) async fn task_state(&self, id: &str) -> Result<crate::protocol::AgentState> {
        let task = self.shared.background.get(id)?;
        let snapshot = task.snapshot(id).await?;
        let retained = task
            .result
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
            cancel: cancel.clone(),
            result,
            job: Mutex::new(None),
        });
        // Task-local scopes do not cross `tokio::spawn`; capture the launch-time
        // sandbox context and enter it inside the detached job instead. Direct
        // service entry points still inherit the active session's configured sandbox.
        let shell_context = match crate::core::sandbox::shell_context() {
            Some(context) => context,
            None => {
                let sandbox = match self.shared.data.lock().await.as_ref() {
                    Some(active) => active.permissions.sandbox.clone(),
                    None => crate::core::sandbox::Sandbox::new(cwd)?,
                };
                (sandbox, false)
            }
        };
        // Publish the task with its handle lock held: a concurrent user cancel
        // must not miss a shell whose JoinHandle is still being installed.
        let mut handle = task.job.lock().unwrap_or_else(|e| e.into_inner());
        self.shared.background.insert(id.clone(), task.clone())?;
        let cwd = cwd.to_owned();
        let home = self.shared.home.clone();
        let service = self.clone();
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

    async fn stop_task(&self, id: &str, task: &Arc<Task>, before: Value) -> Result<(Value, bool)> {
        task.cancel.cancel();
        let cleanup_error = task.join().await.err();
        let mut snapshot = if before["status"] == "running" {
            task.snapshot(id).await?
        } else {
            before
        };
        let failed = cleanup_error.is_some();
        if let Some(error) = cleanup_error {
            snapshot["cleanup_error"] = json!(format!(
                "Background command stopped; cleanup reported: {error}"
            ));
        }
        {
            let mut tasks = self
                .shared
                .background
                .0
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            // Session replacement may already have removed this task.
            if tasks
                .get(id)
                .is_some_and(|current| Arc::ptr_eq(current, task))
            {
                tasks.remove(id);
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
            match name {
                "stop_background" => {
                    let id = serde_json::from_value::<IdArgs>(args)?.id;
                    let task = self.shared.background.get(&id)?;
                    let before = task.snapshot(&id).await?;
                    let (snapshot, failed) = self.stop_task(&id, &task, before).await?;
                    let mut result = output(snapshot);
                    result.is_error = failed;
                    Ok(result)
                }
                "wait_background" => {
                    let args: BackgroundWaitArgs = serde_json::from_value(args)?;
                    let ids = args.ids.unwrap_or_else(|| args.id.into_iter().collect());
                    let tasks = ids
                        .into_iter()
                        .map(|id| {
                            let task = self.shared.background.get(&id)?;
                            Ok((id, task))
                        })
                        .collect::<Result<Vec<_>>>()?;
                    self.wait_activity(
                        tasks,
                        WaitOptions {
                            wait_ms: args.timeout_ms,
                            mode: args.mode,
                            until_done: args.until_done,
                        },
                        cancel,
                    )
                    .await
                }
                "view_background" => {
                    let args: OutputArgs = serde_json::from_value(args)?;
                    if args.view != OutputView::Summary {
                        return self.activity_page(args).await;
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
                            .unwrap_or_else(|e| e.into_inner())
                            .iter()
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
                    Ok(output(json!({"backgrounds":snapshots,"offset":args.offset,
                        "total_count":total,"next_offset":(next < total).then_some(next)})))
                }
                _ => bail!("Unknown background tool"),
            }
        })
    }
    async fn activity_page(&self, args: OutputArgs) -> Result<ToolOutput> {
        let id = args.id.context("Missing id")?;
        let task = self.shared.background.get(&id)?;
        let text = task
            .result
            .borrow()
            .as_ref()
            .map(|o| o.text.clone())
            .unwrap_or_default();
        Ok(output(
            json!({"id":id,"kind":tools::SHELL_TOOL,"snapshot":true,
            "view":"output","page":page(&text, args.offset, args.limit)}),
        ))
    }
    async fn activity_snapshots(&self, tasks: &[(String, Arc<Task>)]) -> Result<Vec<Value>> {
        let mut snapshots = Vec::with_capacity(tasks.len());
        for (id, task) in tasks {
            snapshots.push(task.snapshot(id).await?);
        }
        Ok(snapshots)
    }
    async fn wait_activity(
        &self,
        tasks: Vec<(String, Arc<Task>)>,
        options: WaitOptions,
        cancel: &CancellationToken,
    ) -> Result<ToolOutput> {
        let WaitOptions {
            wait_ms,
            mode,
            until_done,
        } = options;
        let deadline = tokio::time::Instant::now() + Duration::from_millis(wait_ms);
        let mut heartbeat = tokio::time::Instant::now() + Duration::from_secs(1);
        // Subscribe before observing state to close the completion-before-wait race.
        let mut changes = self.shared.task_changes.subscribe();
        loop {
            ensure!(
                !cancel.is_cancelled(),
                "Wait cancelled; selected work continues"
            );
            let snapshots = self.activity_snapshots(&tasks).await?;
            let finished = match mode {
                WaitMode::Any => snapshots.iter().any(|s| s["status"] != "running"),
                WaitMode::All => snapshots.iter().all(|s| s["status"] != "running"),
            };
            let now = tokio::time::Instant::now();
            if finished || snapshots.is_empty() || (!until_done && now >= deadline) {
                return Ok(output(
                    json!({"backgrounds":snapshots,"timed_out":!finished && !tasks.is_empty()}),
                ));
            }
            if now >= heartbeat {
                self.changed();
                heartbeat = now + Duration::from_secs(1);
            }
            tokio::select! {
                _ = cancel.cancelled() => bail!("Wait cancelled; selected work continues"),
                result = changes.changed() => { result.context("Task registry closed")?; },
                _ = tokio::time::sleep_until(if until_done { heartbeat } else { deadline.min(heartbeat) }) => {},
            }
        }
    }
    pub(super) fn stop_background(&self) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
        Box::pin(async move {
            self.shared.background.cancel_all(false);
            let tasks: Vec<_> = self
                .shared
                .background
                .0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .values()
                .cloned()
                .collect();
            let mut error = None;
            for task in tasks {
                if let Err(failure) = task.join().await {
                    error.get_or_insert(failure);
                }
            }
            self.shared
                .background
                .0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
            self.changed();
            if let Some(error) = error {
                return Err(error);
            }
            Ok(())
        })
    }
}
