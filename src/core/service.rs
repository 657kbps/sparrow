use super::{
    compaction,
    config::{self, Config, Models, Selection},
    mcp::{self, Manager},
    model, permissions,
    prompts::{self, PromptTemplate},
    registry,
    session::{Message, Session, Store, ToolCall, item, now, repair_calls},
    title,
    tools::{self, ToolOutput},
    worktree,
};
use crate::{
    logging::{self, Level, log},
    protocol::{AgentState, ItemKind, PermissionRequest, PermissionScope, PromptCommand},
};
use anyhow::{Context, Result, bail, ensure};
use futures_util::{StreamExt, stream::FuturesUnordered};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, oneshot, watch};
use tokio_util::sync::CancellationToken;

enum Job {
    Prompt(String),
    Compact,
}

/// One prepared compaction: the summary requests to run and what to persist.
struct CompactionPlan {
    history: Option<model::CompletionRequest>,
    turn_prefix: Option<model::CompletionRequest>,
    initial_history: String,
    first_kept: usize,
    files: compaction::FileOperations,
    notice_index: usize,
    at: usize,
}

/// Upper bound on tool calls executing at the same time within one batch.
const MAX_PARALLEL_TOOLS: usize = 8;

/// Outcome of preparing one tool call, before any host side effect.
enum PreparedToolCall {
    /// Validated and approved arguments, ready to execute.
    Ready(PreparedTool),
    /// Failed validation or permissions; recorded as an error result instead of running.
    Rejected(ToolOutput),
}

struct PreparedTool {
    cwd: PathBuf,
    name: String,
    args: Value,
    permission: ToolPermission,
    declaration: Option<Box<registry::Declaration>>,
}
impl PreparedTool {
    fn file_target(&self) -> Option<&Path> {
        self.permission
            .target
            .as_deref()
            .filter(|_| matches!(self.name.as_str(), "read" | "write" | "edit"))
    }
}

#[derive(PartialEq, Eq)]
struct ToolPermission {
    checks: Vec<permissions::Check>,
    target: Option<PathBuf>,
    /// The session approvals in force when the call was prepared. Carried here
    /// so the execution-time recheck never acquires the coordinator's data lock,
    /// which is held while tool futures are polled concurrently.
    session: permissions::Ruleset,
}

// Opaque host tools may have arbitrary side effects. Keep them apart from file
// tools; dependencies between opaque calls must be split into separate turns.
fn tool_calls_conflict(
    left: &(ToolCall, PreparedToolCall),
    right: &(ToolCall, PreparedToolCall),
) -> bool {
    let (PreparedToolCall::Ready(left_tool), PreparedToolCall::Ready(right_tool)) =
        (&left.1, &right.1)
    else {
        return false;
    };
    match (left_tool.file_target(), right_tool.file_target()) {
        (Some(left), Some(right)) => left.starts_with(right) || right.starts_with(left),
        (None, None) => false,
        _ => true,
    }
}

struct PermissionReply {
    decision: String,
    reason: Option<String>,
}
struct PendingPermission {
    request: PermissionRequest,
    rule: permissions::Rule,
    reply: oneshot::Sender<PermissionReply>,
}
struct Active {
    config: Config,
    models: Models,
    prompts: Vec<PromptTemplate>,
    selection: Selection,
    session: Session,
    store: Store,
    mcp: Arc<Manager>,
    busy: bool,
    error: Option<String>,
    // Display-only notices: excluded from Session, saved history, and model inputs.
    retry_notices: Vec<(usize, crate::protocol::ConversationItem)>,
    permission: Option<PendingPermission>,
    /// Session approvals, recorded as rules and appended after the config ones.
    session_rules: permissions::Ruleset,
    cancel: CancellationToken,
    job: Option<tokio::task::JoinHandle<()>>,
    job_done: watch::Receiver<bool>,
    directory_error: Option<String>,
}
struct TitleJob {
    id: String,
    store: Store,
    selection: Selection,
    provider: config::Provider,
    user: String,
    timeouts: config::Timeouts,
}

struct Shared {
    home: PathBuf,
    cwd: PathBuf,
    data: Mutex<Option<Active>>,
    operations: Arc<Mutex<()>>,
    changes: watch::Sender<u64>,
    catalog_changes: watch::Sender<u64>,
    closing: AtomicBool,
    title_cancel: CancellationToken,
    job_cancel: std::sync::Mutex<CancellationToken>,
    title_jobs: Mutex<HashMap<String, tokio::task::JoinHandle<()>>>,
    client: reqwest::Client,
}
#[derive(Clone)]
pub struct Service {
    shared: Arc<Shared>,
}
#[derive(serde::Serialize)]
#[serde(untagged)]
pub enum Response {
    State(Box<AgentState>),
    Sessions(Vec<crate::protocol::SessionSummary>),
}
impl Service {
    pub fn new(home: PathBuf, cwd: PathBuf) -> Result<Self> {
        let cwd = std::fs::canonicalize(cwd).context("Cannot resolve project directory")?;
        let (changes, _) = watch::channel(0);
        Ok(Self {
            shared: Arc::new(Shared {
                home,
                cwd,
                data: Mutex::new(None),
                operations: Arc::new(Mutex::new(())),
                changes,
                catalog_changes: watch::channel(0).0,
                closing: AtomicBool::new(false),
                title_cancel: CancellationToken::new(),
                job_cancel: std::sync::Mutex::new(CancellationToken::new()),
                title_jobs: Mutex::new(HashMap::new()),
                client: reqwest::Client::builder()
                    .no_proxy()
                    .pool_max_idle_per_host(1)
                    .connect_timeout(Duration::from_secs(15))
                    .build()?,
            }),
        })
    }
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.shared.changes.subscribe()
    }
    pub fn subscribe_catalog(&self) -> watch::Receiver<u64> {
        self.shared.catalog_changes.subscribe()
    }
    fn changed(&self) {
        mcp::changed(&self.shared.changes);
    }
    pub async fn state(&self) -> Result<AgentState> {
        let data = self.shared.data.lock().await;
        let active = data.as_ref().context("Initialize the agent first")?;
        Ok(AgentState {
            session_id: active.session.id.clone(),
            session_title: active.session.title(),
            cwd: active.session.cwd.clone(),
            restored_input: active.session.restored_input.clone(),
            revision: *self.shared.changes.borrow(),
            busy: active.busy,
            items: if active.retry_notices.is_empty() {
                active.session.items()
            } else {
                active.session.items_with_notices(&active.retry_notices)
            },
            model_name: active.selection.model.name.clone(),
            thinking_level: active.selection.thinking.clone(),
            context_window: active.selection.model.context_window,
            context_tokens: active.session.tokens(),
            error: active
                .error
                .clone()
                .or_else(|| active.directory_error.clone()),
            permission_request: active.permission.as_ref().map(|p| p.request.clone()),
            mcp_servers: active.mcp.snapshots(),
            prompts: active
                .prompts
                .iter()
                .map(|template| PromptCommand {
                    name: template.command.clone(),
                    description: template.description.clone(),
                    argument_hint: template.argument_hint.clone(),
                })
                .collect(),
        })
    }
    // The same command boundary is used by in-process TUI and authenticated RPC.
    pub async fn call(&self, method: &str, params: Value) -> Result<Response> {
        ensure!(
            !self.shared.closing.load(Ordering::Relaxed),
            "Core is shutting down"
        );
        if method == "agent.state" {
            return Ok(Response::State(Box::new(self.state().await?)));
        }
        if method == "session.list" {
            let store = self
                .shared
                .data
                .lock()
                .await
                .as_ref()
                .context("Initialize the agent first")?
                .store
                .clone();
            return Ok(Response::Sessions(store.list().await?));
        }
        if method == "agent.reload" {
            let operation = self
                .shared
                .operations
                .clone()
                .try_lock_owned()
                .context("Wait for the active operation to finish")?;
            let service = self.clone();
            // The commit owns the operation lock even if an RPC client disconnects.
            // Shutdown waits for it; dropping the caller cannot leave MCP half replaced.
            return tokio::spawn(async move {
                let _operation = operation;
                service.reload().await?;
                Ok(Response::State(Box::new(service.state().await?)))
            })
            .await
            .context("Configuration reload task failed")?;
        }
        let _operation = self
            .shared
            .operations
            .try_lock()
            .context("Wait for the active operation to finish")?;
        match method {
            "agent.initialize" => {
                self.initialize(params["resume"].as_bool().unwrap_or(false))
                    .await?
            }
            "agent.prompt" => {
                self.start_job(Job::Prompt(
                    params["text"]
                        .as_str()
                        .context("Missing prompt text")?
                        .into(),
                ))
                .await?
            }
            "agent.compact" => self.start_job(Job::Compact).await?,
            "agent.cancel" => self.cancel().await?,
            "session.new" => self.replace(None).await?,
            "session.resume" => {
                self.replace(Some(params["id"].as_str().context("Missing session ID")?))
                    .await?
            }
            "model.cycle" => self.cycle_model().await?,
            "thinking.cycle" => self.cycle_thinking().await?,
            "permission.respond" => self.respond(&params).await?,
            "mcp.setEnabled" => {
                let data = self.shared.data.lock().await;
                let active = data.as_ref().context("Initialize the agent first")?;
                ensure!(
                    active.session.worktree_attempt.is_none(),
                    "Wait for worktree creation to finish"
                );
                ensure!(
                    active.directory_error.is_none(),
                    "Working directory is unavailable"
                );
                active
                    .mcp
                    .set_enabled(
                        params["server"].as_str().context("Missing MCP server")?,
                        params["enabled"]
                            .as_bool()
                            .context("Missing enabled flag")?,
                    )
                    .await?;
            }
            "mcp.discover" => {
                let data = self.shared.data.lock().await;
                let active = data.as_ref().context("Initialize the agent first")?;
                ensure!(
                    active.session.worktree_attempt.is_none(),
                    "Wait for worktree creation to finish"
                );
                ensure!(
                    active.directory_error.is_none(),
                    "Working directory is unavailable"
                );
                active
                    .mcp
                    .discover(params["server"].as_str().context("Missing MCP server")?)?;
            }
            _ => bail!("Unknown method"),
        }
        Ok(Response::State(Box::new(self.state().await?)))
    }
    async fn initialize(&self, resume: bool) -> Result<()> {
        ensure!(
            self.shared.data.lock().await.is_none(),
            "Agent is already initialized"
        );
        let (config, models) = config::load(&self.shared.home).await?;
        let mut selection = models.default_selection(&config)?;
        let owner = worktree::owner(&self.shared.home, &self.shared.cwd).await?;
        let store = Store::new(&self.shared.home, &owner);
        let mut session = if resume {
            store.load(None).await?
        } else {
            None
        }
        .unwrap_or_else(|| Session::new(&self.shared.cwd, &selection, String::new()));
        session.owner = owner.to_string_lossy().into_owned();
        selection = restored_selection(&config, &models, &session)?;
        session.select(&selection);
        let (mcp, directory_error) = self.prepare_environment(&mut session).await?;
        mcp.restore_declarations(&session.current_tools())?;
        session.sync_tools(available_tools(&config, &mcp)?);
        if resume {
            store.save(&session).await?;
        }
        let prompts = prompts::load(&self.shared.home, Path::new(&session.cwd)).await?;
        let mut data = self.shared.data.lock().await;
        *data = Some(Active {
            config,
            models,
            prompts,
            selection,
            session,
            store,
            mcp,
            busy: false,
            error: None,
            retry_notices: Vec::new(),
            permission: None,
            session_rules: Vec::new(),
            cancel: CancellationToken::new(),
            job: None,
            job_done: watch::channel(true).1,
            directory_error,
        });
        if resume {
            self.schedule_title(data.as_ref().unwrap()).await;
        }
        self.changed();
        log(Level::Info, "Agent initialized", json!({"resume":resume}));
        Ok(())
    }
    async fn start_job(&self, job: Job) -> Result<()> {
        let mut data = self.shared.data.lock().await;
        let active = data.as_mut().context("Initialize the agent first")?;
        ensure!(!active.busy, "Wait for the active operation to finish");
        ensure!(
            active.directory_error.is_none(),
            "Working directory is unavailable; restore it or start a new session"
        );
        let manual_compaction = matches!(job, Job::Compact);
        let first_prompt = matches!(job, Job::Prompt(_))
            && !active.session.messages.iter().any(|m| m.role == "user");
        let worktree_input = match &job {
            Job::Prompt(text) if worktree::requirement(text).is_some() => {
                ensure!(
                    !worktree::requirement(text).unwrap().trim().is_empty(),
                    "Missing requirement description after /worktree"
                );
                Some(text.clone())
            }
            _ => None,
        };
        if worktree_input.is_none() {
            worktree::available(
                Path::new(&active.session.cwd),
                active.session.worktree_identity.as_deref(),
            )
            .await?;
            if active.session.worktree_identity.is_some() {
                active.session.git_branch = Some(
                    worktree::branch(Path::new(&active.session.cwd), &CancellationToken::new())
                        .await?,
                );
            }
        }
        let previous_input = active.session.restored_input.clone();
        if !manual_compaction {
            active.session.restored_input = None;
        }
        match job {
            Job::Prompt(text) => {
                ensure!(!text.trim().is_empty(), "Prompt text is empty");
                if worktree_input.is_some() {
                    let mut notice = item(ItemKind::Notice, "Creating worktree".into());
                    notice.status = Some("creatingWorktree".into());
                    notice.started_at = Some(now());
                    let notice_index = active.session.notices.len();
                    active
                        .session
                        .notices
                        .push((active.session.messages.len(), notice));
                    active.session.worktree_attempt = Some(super::session::WorktreeAttempt {
                        input: text,
                        original_cwd: active.session.cwd.clone(),
                        notice_index,
                        ..Default::default()
                    });
                } else {
                    // Prompt templates expand before their text enters the agent.
                    let expanded = prompts::expand(&active.prompts, &text);
                    let body = expanded.as_deref().unwrap_or(&text);
                    ensure!(
                        !body.trim().is_empty(),
                        "Prompt template expands to empty text"
                    );
                    let mut message = Message::user(body.to_owned());
                    if expanded.is_some() {
                        message.display_text = Some(text);
                    }
                    active.session.messages.push(message);
                }
            }
            Job::Compact => ensure!(
                active
                    .session
                    .messages
                    .len()
                    .saturating_sub(active.session.first_kept)
                    > 1,
                "No conversation to compact"
            ),
        }
        active.session.select(&active.selection);
        // Acknowledging a prompt must not depend on the whole tool turn finishing.
        if let Err(error) = active.store.save(&active.session).await {
            if worktree_input.is_some() {
                active.session.notices.pop();
                active.session.worktree_attempt = None;
            } else if !manual_compaction {
                active.session.messages.pop();
            }
            active.session.restored_input = previous_input;
            return Err(error).context("Cannot save session before starting generation");
        }
        if first_prompt && worktree_input.is_none() {
            // The title only needs the first user message, so it starts with the turn.
            self.schedule_title(active).await;
        }
        active.busy = true;
        active.error = None;
        active.cancel = CancellationToken::new();
        *self.shared.job_cancel.lock().unwrap() = active.cancel.clone();
        let selection = active.selection.clone();
        let service = self.clone();
        let cancel = active.cancel.clone();
        let (done, completion) = watch::channel(false);
        active.job_done = completion;
        let job = tokio::spawn(async move {
            let started = Instant::now();
            use futures_util::FutureExt;
            let result = std::panic::AssertUnwindSafe(async {
                if let Some(input) = worktree_input {
                    service.create_worktree(&input, &cancel).await?;
                }
                service.run_job(selection, manual_compaction, &cancel).await
            })
            .catch_unwind()
            .await
            .unwrap_or_else(|_| Err(anyhow::anyhow!("Generation task panicked")));
            let mut data = service.shared.data.lock().await;
            if let Some(active) = data.as_mut() {
                let worktree_failed = active.session.worktree_attempt.is_some();
                if worktree_failed {
                    service.fail_worktree(active, &result, cancel.is_cancelled());
                }
                if let Err(error) = &result
                    && !cancel.is_cancelled()
                    && !worktree_failed
                {
                    let error = logging::error(error);
                    log(
                        Level::Warn,
                        "Generation failed",
                        json!({"sessionId":active.session.id,"error":error}),
                    );
                    active.error = Some(error);
                }
                active.permission = None;
                let finished_at = now();
                for (_, notice) in &mut active.retry_notices {
                    if notice.status.as_deref() == Some("retrying") {
                        notice.status = Some("retryError".into());
                        notice.finished_at = Some(finished_at);
                    }
                }
                // A failure before creating an assistant message still has an end time.
                if !manual_compaction
                    && !worktree_failed
                    && let Some(message) = active.session.messages.last_mut()
                    && message.role == "user"
                {
                    message.finished_at = Some(finished_at);
                }
                for message in &mut active.session.messages {
                    if message.role != "user" && message.finished_at.is_none() {
                        message.tokens = None;
                        message.context_usage = None;
                        message.finished_at = Some(finished_at);
                        if message.role == "tool" {
                            message.text = "Tool execution interrupted".into();
                            message.is_error = true;
                        }
                    }
                }
                repair_calls(&mut active.session, finished_at);
                for (_, notice) in &mut active.session.notices {
                    if notice.status.as_deref() == Some("compacting") {
                        notice.status = Some("compactionError".into());
                        notice.text = "Context compaction interrupted".into();
                        notice.finished_at = Some(finished_at);
                    }
                }
                active.session.select(&active.selection);
                if let Err(error) = active.store.save(&active.session).await {
                    active.error = Some(format!("Cannot save session: {error}"));
                }
                active.busy = false;
            }
            service.changed();
            log(
                Level::Info,
                "Generation finished",
                json!({"durationMs":started.elapsed().as_millis(),"cancelled":cancel.is_cancelled(),"manualCompaction":manual_compaction}),
            );
            let _ = done.send(true);
        });
        active.job = Some(job);
        self.changed();
        Ok(())
    }
    // Called with data locked: session saves, replacements and title commits share
    // that lock, so neither a stale snapshot nor another session can be overwritten.
    async fn schedule_title(&self, active: &Active) {
        if self.shared.closing.load(Ordering::Relaxed) || active.session.title.is_some() {
            return;
        }
        let Some(user) = active.session.first_user_message() else {
            return;
        };
        let selection = match active.models.auxiliary_selection(&active.config) {
            Ok(Some(selection)) => selection,
            Ok(None) => return,
            Err(error) => {
                log(
                    Level::Warn,
                    "Cannot select title model",
                    json!({"error":error.to_string()}),
                );
                return;
            }
        };
        let mut jobs = self.shared.title_jobs.lock().await;
        if jobs.contains_key(&active.session.id) || self.shared.closing.load(Ordering::Relaxed) {
            return;
        }
        let work = TitleJob {
            id: active.session.id.clone(),
            store: active.store.clone(),
            provider: active.models.providers[&selection.provider].clone(),
            selection,
            user: user.into(),
            timeouts: active.config.agent.timeouts(),
        };
        let service = self.clone();
        let id = work.id.clone();
        let handle = tokio::spawn(async move {
            use futures_util::FutureExt;
            let result = std::panic::AssertUnwindSafe(service.run_title(work))
                .catch_unwind()
                .await
                .unwrap_or_else(|_| Err(anyhow::anyhow!("Title generation task panicked")));
            if let Err(error) = result
                && !service.shared.title_cancel.is_cancelled()
            {
                log(
                    Level::Warn,
                    "Session title generation failed",
                    json!({"sessionId":id,"error":error.to_string()}),
                );
            }
            service.shared.title_jobs.lock().await.remove(&id);
        });
        jobs.insert(active.session.id.clone(), handle);
    }
    async fn run_title(&self, work: TitleJob) -> Result<()> {
        let title = title::generate(
            &self.shared.client,
            &work.provider,
            &work.selection,
            &work.user,
            work.timeouts,
            &self.shared.title_cancel,
        )
        .await?;
        let mut data = self.shared.data.lock().await;
        ensure!(
            !self.shared.title_cancel.is_cancelled(),
            "Title generation cancelled"
        );
        let active = data.as_mut().context("Agent unavailable")?;
        if active.session.id == work.id {
            if active.session.title.is_none() {
                active.session.title = Some(title);
                if let Err(error) = active.store.save(&active.session).await {
                    active.session.title = None;
                    return Err(error);
                }
            }
        } else {
            work.store.set_title(&work.id, title).await?;
        }
        self.changed();
        mcp::changed(&self.shared.catalog_changes);
        Ok(())
    }

    async fn run_job(
        &self,
        selection: Selection,
        manual_compaction: bool,
        cancel: &CancellationToken,
    ) -> Result<()> {
        // Fixed for this entire turn, including tools and compaction; live selection may change.
        let (provider, config, manager) = {
            let data = self.shared.data.lock().await;
            let active = data.as_ref().context("Agent unavailable")?;
            (
                active.models.providers[&selection.provider].clone(),
                active.config.clone(),
                active.mcp.clone(),
            )
        };
        let timeouts = config.agent.timeouts();
        if manual_compaction {
            return self
                .compact(&selection, &provider, &config, cancel, true)
                .await;
        }
        loop {
            ensure!(!cancel.is_cancelled(), "Generation cancelled");
            {
                let mut data = self.shared.data.lock().await;
                let active = data.as_mut().context("Agent unavailable")?;
                if active
                    .session
                    .sync_tools(available_tools(&config, &manager)?)
                {
                    active
                        .store
                        .save(&active.session)
                        .await
                        .context("Cannot save tool declaration changes")?;
                }
            }
            self.compact(&selection, &provider, &config, cancel, false)
                .await?;
            let (body, message_index) = {
                let mut data = self.shared.data.lock().await;
                let active = data.as_mut().context("Agent unavailable")?;
                let estimate = model::ContextEstimate::new(&active.session, &selection, &provider);
                ensure!(
                    estimate.tokens() < selection.model.context_window,
                    "Context is full; start a new session or enable compaction"
                );
                let body = model::request(&active.session, &selection, &provider);
                let mut message = Message::assistant();
                message.context_usage = Some(estimate.measurement());
                let message_index = active.session.messages.len();
                active.session.messages.push(message);
                log(
                    Level::Info,
                    "Model turn requested",
                    json!({
                        "sessionId":active.session.id,"messageIndex":active.session.messages.len()-1,
                        "provider":selection.provider,"model":selection.model.id,"protocol":provider.api,
                    }),
                );
                (body, message_index)
            };
            let finish_reason = self
                .retry_model(message_index, cancel, || {
                    // Replay the identical request, not a continuation containing
                    // failed text, usage, provider state or partial tool calls.
                    let body = body.clone();
                    let provider = &provider;
                    async move {
                        let mut last_update = Instant::now();
                        model::stream(
                            &self.shared.client,
                            provider,
                            body,
                            timeouts,
                            cancel,
                            |chunk| {
                                let service = self.clone();
                                let refresh = last_update.elapsed() >= Duration::from_millis(33);
                                if refresh {
                                    last_update = Instant::now();
                                }
                                async move {
                                    let mut data = service.shared.data.lock().await;
                                    let active = data.as_mut().context("Agent unavailable")?;
                                    let cleared_retries = if !active.retry_notices.is_empty() {
                                        let before = active.retry_notices.len();
                                        active
                                            .retry_notices
                                            .retain(|(index, _)| *index != message_index);
                                        active.retry_notices.len() < before
                                    } else {
                                        false
                                    };
                                    model::apply_event(
                                        &mut active.session.messages[message_index],
                                        &chunk,
                                    )?;
                                    if refresh || cleared_retries {
                                        service.changed();
                                    }
                                    Ok(())
                                }
                            },
                        )
                        .await
                    }
                })
                .await?;
            match finish_reason {
                model::FinishReason::Stop | model::FinishReason::ToolCalls => {}
                model::FinishReason::Length => bail!(
                    "Model response reached the output token limit; tool calls were not executed"
                ),
                model::FinishReason::ContentFilter => bail!(
                    "Model response was blocked by content filtering; tool calls were not executed"
                ),
                _ => {
                    bail!("Model response did not complete normally; tool calls were not executed")
                }
            }
            let calls = {
                let mut data = self.shared.data.lock().await;
                let active = data.as_mut().context("Agent unavailable")?;
                let message = active
                    .session
                    .messages
                    .last_mut()
                    .context("Missing assistant message")?;
                message.finished_at = Some(now());
                let calls = message.calls.clone();
                log(
                    Level::Info,
                    "Model turn completed before tool checkpoint",
                    json!({
                        "sessionId":active.session.id,"messageIndex":active.session.messages.len()-1,
                        "toolCount":calls.len(),
                        "toolArgumentBytes":calls.iter().map(|call| call.arguments.len()).collect::<Vec<_>>(),
                    }),
                );
                // Persist every tool intention before permission waits or side effects.
                active.session.select(&active.selection);
                active
                    .store
                    .save(&active.session)
                    .await
                    .context("Cannot save model response before executing tools")?;
                self.changed();
                log(
                    Level::Info,
                    "Model tool intentions saved",
                    json!({
                        "sessionId":active.session.id,"toolCount":calls.len(),
                    }),
                );
                calls
            };
            if calls.is_empty() {
                return Ok(());
            }
            self.execute_tools(calls, &config, &manager, cancel, &selection.model)
                .await?;
        }
    }
    /// Execute one assistant message's tool calls.
    ///
    /// Permissions are settled serially before execution. Independent calls execute
    /// concurrently; conflicting file accesses retain call order. One coordinator
    /// persists completed results before starting more calls, and drains in-flight
    /// operations safely if persistence fails. Message indices fix transcript order.
    async fn execute_tools(
        &self,
        calls: Vec<ToolCall>,
        config: &Config,
        manager: &Arc<Manager>,
        cancel: &CancellationToken,
        model: &super::config::Model,
    ) -> Result<()> {
        let images = model.input.iter().any(|v| v == "image");
        let resize = model
            .input_limits
            .as_ref()
            .and_then(|limits| limits.images.as_ref())
            .and_then(|limits| limits.resize.as_ref())
            .cloned()
            .unwrap_or_default();
        let mut ids = HashSet::new();
        for call in &calls {
            ensure!(!call.id.is_empty(), "Tool call ID is empty");
            ensure!(ids.insert(&call.id), "Duplicate tool call ID: {}", call.id);
        }
        let mut prepared = Vec::with_capacity(calls.len());
        for call in calls {
            ensure!(!cancel.is_cancelled(), "Generation cancelled");
            let outcome = self.prepare_tool(&call, config, manager, cancel).await;
            prepared.push((call, outcome));
        }
        ensure!(!cancel.is_cancelled(), "Generation cancelled");
        let first_message = {
            let mut data = self.shared.data.lock().await;
            let active = data.as_mut().context("Agent unavailable")?;
            let first_message = active.session.messages.len();
            // Persist every tool intention before any side effect runs. Save failures
            // abort the turn, rather than becoming tool errors that could allow later
            // tools to run without durable records.
            for (call, _) in &prepared {
                active.session.messages.push(Message {
                    role: "tool".into(),
                    tool_call_id: call.id.clone(),
                    tool_name: call.name.clone(),
                    started_at: now(),
                    ..Message::default()
                });
            }
            active.session.select(&active.selection);
            active
                .store
                .save(&active.session)
                .await
                .context("Cannot save session before executing tools")?;
            self.changed();
            first_message
        };
        let dependencies: Vec<Vec<usize>> = prepared
            .iter()
            .enumerate()
            .map(|(index, current)| {
                (0..index)
                    .filter(|&previous| tool_calls_conflict(current, &prepared[previous]))
                    .collect()
            })
            .collect();
        let mut pending: VecDeque<_> = prepared.into_iter().enumerate().collect();
        let mut completed = vec![false; dependencies.len()];
        let batch_cancel = cancel.child_token();
        let run_cancel = &batch_cancel;
        let mut running = FuturesUnordered::new();
        let mut failure = None;
        loop {
            if failure.is_none() && !cancel.is_cancelled() {
                while running.len() < MAX_PARALLEL_TOOLS {
                    let Some(position) = pending.iter().position(|(index, _)| {
                        dependencies[*index].iter().all(|&prior| completed[prior])
                    }) else {
                        break;
                    };
                    let (index, (call, outcome)) = pending.remove(position).unwrap();
                    running.push(async move {
                        let output = match outcome {
                            PreparedToolCall::Ready(prepared) => {
                                self.run_tool(&call, prepared, config, manager, run_cancel, images)
                                    .await
                            }
                            PreparedToolCall::Rejected(output) => output,
                        };
                        (index, call, output)
                    });
                }
            }
            let Some((index, call, output)) = running.next().await else {
                break;
            };
            let output = if images {
                super::images::prepare(
                    output,
                    resize.clone(),
                    config.images.auto_resize,
                    run_cancel.clone(),
                )
                .await
            } else {
                output
            };
            if let Err(error) = self
                .record_tool_result(first_message + index, &call, output, images)
                .await
                && failure.is_none()
            {
                failure = Some(error);
                // Never drop in-flight filesystem writes. Cancel cancellable tools
                // and continue polling every started call to its safe completion.
                batch_cancel.cancel();
            }
            completed[index] = true;
        }
        if let Some(error) = failure {
            return Err(error);
        }
        ensure!(!cancel.is_cancelled(), "Generation cancelled");
        Ok(())
    }
    /// Validate a call and settle its permissions without touching the host.
    async fn prepare_tool(
        &self,
        call: &ToolCall,
        config: &Config,
        manager: &Manager,
        cancel: &CancellationToken,
    ) -> PreparedToolCall {
        let started = Instant::now();
        log(
            Level::Info,
            "Tool preparation started",
            json!({
                "callId":call.id,"toolName":call.name,"argumentBytes":call.arguments.len(),
            }),
        );
        let result = async {
            let (cwd, session) = {
                let data = self.shared.data.lock().await;
                let active = data.as_ref().context("Agent unavailable")?;
                (
                    PathBuf::from(active.session.cwd.clone()),
                    active.session_rules.clone(),
                )
            };
            let original: Value =
                serde_json::from_str(&call.arguments).context("Invalid tool arguments JSON")?;
            let (name, args, declaration) = if matches!(
                call.name.as_str(),
                "read" | "write" | "edit" | "bash" | "mcp"
            ) {
                (call.name.clone(), original, None)
            } else {
                let (declaration, args) = manager.resolve_call(&call.name, &original)?;
                ("mcp".into(), args, Some(Box::new(declaration)))
            };
            let execution_call = ToolCall {
                name: name.clone(),
                ..call.clone()
            };
            tools::validate(&name, &args)?;
            let mut approved = HashSet::new();
            for attempt in 0..16 {
                let permission = self
                    .tool_permission(&execution_call, &args, config, manager, &cwd, &session)
                    .await?;
                // The gates arrive deny-first, and a denial outranks every
                // approval, including a session grant.
                let target = permission
                    .target
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let mut confirmed = false;
                for check in &permission.checks {
                    match check.state {
                        permissions::State::Allow => {}
                        permissions::State::Deny => bail!(
                            "Permission denied: {}{}",
                            check.rule,
                            check
                                .reason
                                .as_ref()
                                .map(|r| format!(" ({r})"))
                                .unwrap_or_default()
                        ),
                        permissions::State::Ask => {
                            let key = format!(
                                "{}:{}:{}:{target}",
                                check.surface,
                                check.rule,
                                check.command.as_deref().unwrap_or("")
                            );
                            if approved.contains(&key) {
                                continue;
                            }
                            self.authorize(&execution_call, &args, check.clone(), cancel)
                                .await?;
                            approved.insert(key);
                            confirmed = true;
                        }
                    }
                }
                // Re-evaluate after waiting: the target or its symlinks may have changed.
                if !confirmed {
                    ensure!(!cancel.is_cancelled(), "Tool execution cancelled");
                    return Ok(PreparedTool {
                        cwd,
                        name,
                        args,
                        permission,
                        declaration,
                    });
                }
                ensure!(attempt < 15, "Permission targets kept changing; try again");
            }
            bail!("Permission targets kept changing; try again")
        }
        .await;
        log(
            Level::Info,
            "Tool preparation finished",
            json!({
                "callId":call.id,"toolName":call.name,"durationMs":started.elapsed().as_millis(),
                "approved":result.is_ok(),"cancelled":cancel.is_cancelled(),
            }),
        );
        match result {
            Ok(args) => PreparedToolCall::Ready(args),
            // Validation and permission failures become model-visible results.
            // The coordinator handles cancellation and persistence failures.
            Err(error) => PreparedToolCall::Rejected(ToolOutput {
                text: logging::redact(&error.to_string()),
                is_error: true,
                images: vec![],
            }),
        }
    }
    async fn tool_permission(
        &self,
        call: &ToolCall,
        args: &Value,
        config: &Config,
        manager: &Manager,
        cwd: &Path,
        session: &permissions::Ruleset,
    ) -> Result<ToolPermission> {
        let target = args["path"]
            .as_str()
            .or_else(|| args["args"]["path"].as_str())
            .map(|path| permissions::canonical(&permissions::resolve(path, cwd, &self.shared.home)))
            .transpose()?;
        Ok(ToolPermission {
            checks: self.tool_checks(config, manager, &call.name, args, cwd, session)?,
            // MCP may affect more than its optional path argument; it stays opaque
            // for scheduling, but the path is still part of permission verification.
            target,
            session: session.to_vec(),
        })
    }
    /// Run one prepared call against the host.
    async fn run_tool(
        &self,
        call: &ToolCall,
        prepared: PreparedTool,
        config: &Config,
        manager: &Arc<Manager>,
        cancel: &CancellationToken,
        images: bool,
    ) -> ToolOutput {
        let started = Instant::now();
        log(
            Level::Info,
            "Tool scheduled",
            json!({"callId":call.id,"toolName":call.name}),
        );
        let result = async {
            // The session directory is fixed for this prepared call. Do not acquire
            // the coordinator's data lock inside concurrently polled tool futures.
            let cwd = &prepared.cwd;
            ensure!(!cancel.is_cancelled(), "Tool execution cancelled");
            let _file_guard = match prepared.file_target() {
                Some(path) => Some(tools::lock_file(path, cancel).await?),
                None => None,
            };
            // Recheck after all permission waits, scheduling and file-lock waits.
            // Changed targets are rejected rather than prompting concurrently. This
            // narrows the check/use window; host tools are not a filesystem sandbox.
            let execution_call = ToolCall {
                name: prepared.name.clone(),
                ..call.clone()
            };
            if let Some(declaration) = &prepared.declaration {
                let (current, _) = manager.resolve_call(&call.name, &prepared.args["args"])?;
                ensure!(
                    current == **declaration,
                    "MCP declaration changed before execution; load the tool again"
                );
            }
            ensure!(
                self.tool_permission(
                    &execution_call,
                    &prepared.args,
                    config,
                    manager,
                    cwd,
                    &prepared.permission.session,
                )
                .await?
                    == prepared.permission,
                "Permission target or rules changed before execution; submit a new call"
            );
            ensure!(!cancel.is_cancelled(), "Tool execution cancelled");
            log(
                Level::Info,
                "Tool host execution started",
                json!({
                    "callId":call.id,"toolName":call.name,"waitMs":started.elapsed().as_millis(),
                }),
            );
            if prepared.name == "mcp" {
                match prepared.declaration.as_deref() {
                    Some(expected) => {
                        manager
                            .execute_checked(prepared.args, cancel, Some(expected))
                            .await
                    }
                    None => manager.execute(prepared.args, cancel).await,
                }
            } else if prepared.name == "bash" {
                tools::execute(
                    &prepared.name,
                    prepared.args,
                    cwd,
                    &self.shared.home,
                    cancel,
                    images,
                )
                .await
            } else {
                tools::execute_unlocked(
                    &prepared.name,
                    prepared.args,
                    cwd,
                    &self.shared.home,
                    cancel,
                    images,
                )
                .await
            }
        }
        .await;
        log(
            Level::Info,
            "Tool host execution finished",
            json!({
                "callId":call.id,"toolName":call.name,"durationMs":started.elapsed().as_millis(),
                "isError":match &result { Ok(output) => output.is_error, Err(_) => true },
                "cancelled":cancel.is_cancelled(),
            }),
        );
        match result {
            Ok(output) => output,
            Err(error) => ToolOutput {
                text: logging::redact(&error.to_string()),
                is_error: true,
                images: vec![],
            },
        }
    }
    /// Write one result into its placeholder and persist it.
    async fn record_tool_result(
        &self,
        message_index: usize,
        call: &ToolCall,
        output: ToolOutput,
        images: bool,
    ) -> Result<()> {
        log(
            Level::Info,
            "Tool result checkpoint started",
            json!({
                "callId":call.id,"messageIndex":message_index,"resultBytes":output.text.len(),
                "isError":output.is_error,
            }),
        );
        let mut data = self.shared.data.lock().await;
        let active = data.as_mut().context("Agent unavailable")?;
        let message = active
            .session
            .messages
            .get_mut(message_index)
            .context("Missing tool result placeholder")?;
        ensure!(
            message.role == "tool"
                && message.tool_call_id == call.id
                && message.tool_name == call.name
                && message.finished_at.is_none(),
            "Invalid tool result placeholder"
        );
        message.text = if message.tool_name == "bash" {
            output.text
        } else {
            tools::truncate(output.text)
        };
        message.images = if images { output.images } else { vec![] };
        message.is_error = output.is_error;
        message.finished_at = Some(now());
        active.session.select(&active.selection);
        active
            .store
            .save(&active.session)
            .await
            .context("Cannot save tool result")?;
        self.changed();
        log(
            Level::Info,
            "Tool result checkpoint saved",
            json!({
                "sessionId":active.session.id,"callId":call.id,"messageIndex":message_index,
            }),
        );
        Ok(())
    }
    fn tool_checks(
        &self,
        config: &Config,
        manager: &Manager,
        tool: &str,
        args: &Value,
        cwd: &Path,
        session: &permissions::Ruleset,
    ) -> Result<Vec<permissions::Check>> {
        let servers: Vec<String> = manager
            .snapshots()
            .into_iter()
            .filter(|server| server.enabled)
            .map(|server| server.name)
            .collect();
        let policy = permissions::Policy::new(&config.permission, cwd, &self.shared.home, servers)?
            .with_session(session.clone());
        policy.gates(tool, args)
    }
    async fn authorize(
        &self,
        call: &ToolCall,
        args: &Value,
        check: permissions::Check,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let rule = {
            let data = self.shared.data.lock().await;
            let active = data.as_ref().context("Agent unavailable")?;
            let policy = permissions::Policy::new(
                &active.config.permission,
                &PathBuf::from(active.session.cwd.clone()),
                &self.shared.home,
                Vec::new(),
            )?;
            policy.session_rule(&check)
        };
        let id = uuid::Uuid::new_v4().to_string();
        let (send, mut receive) = oneshot::channel();
        let timeout_ms = {
            let mut data = self.shared.data.lock().await;
            let active = data.as_mut().context("Agent unavailable")?;
            active.permission = Some(PendingPermission {
                request: PermissionRequest {
                    id: id.clone(),
                    tool: call.name.clone(),
                    input: args.to_string(),
                    rules: vec![check.rule],
                    surface: Some(check.surface),
                    command: check.command,
                    full_command: args["command"].as_str().map(String::from),
                    session_scope: if check.request_only {
                        PermissionScope::Request
                    } else {
                        PermissionScope::Rules
                    },
                },
                rule,
                reply: send,
            });
            self.changed();
            active.config.permission_timeout_ms
        };
        let response = tokio::select! {
            biased;
            _ = cancel.cancelled() => bail!("Permission confirmation cancelled"),
            reply = &mut receive => reply.context("Permission confirmation interrupted")?,
            _ = tokio::time::sleep(Duration::from_millis(timeout_ms)) => {
                let mut data = self.shared.data.lock().await;
                let active = data.as_mut().context("Agent unavailable")?;
                if active.permission.as_ref().is_some_and(|pending| pending.request.id == id) {
                    active.permission = None;
                    self.changed();
                    log(Level::Warn, "Permission confirmation timed out", json!({"id":id,"tool":call.name,"timeoutMs":timeout_ms}));
                    bail!("Permission confirmation timed out after {timeout_ms} ms; automatically denied");
                }
                // A reply may have won the lock while this deadline was being polled.
                // Respect that reply rather than discarding a submitted approval.
                drop(data);
                receive.await.context("Permission confirmation interrupted")?
            },
        };
        if response.decision == "deny" {
            bail!(
                "Permission denied by user{}",
                response
                    .reason
                    .map(|r| format!(": {r}"))
                    .unwrap_or_default()
            );
        }
        Ok(())
    }
    async fn respond(&self, params: &Value) -> Result<()> {
        let mut data = self.shared.data.lock().await;
        let active = data.as_mut().context("Initialize the agent first")?;
        ensure!(
            active
                .permission
                .as_ref()
                .is_some_and(|p| p.request.id == params["id"].as_str().unwrap_or("")),
            "Permission request is no longer active"
        );
        let decision = params["decision"].as_str().context("Missing decision")?;
        let pending = active.permission.take().unwrap();
        pending
            .reply
            .send(PermissionReply {
                decision: decision.into(),
                reason: params["reason"].as_str().map(|r| r.trim().to_owned()),
            })
            .map_err(|_| anyhow::anyhow!("Permission request is no longer active"))?;
        // Commit the session rule under the same lock as the reply, before any
        // later authorization can publish another request for this rule.
        if decision == "allow_session" {
            active.session_rules.push(pending.rule);
        }
        self.changed();
        Ok(())
    }
    async fn cancel(&self) -> Result<()> {
        // Signal immediately, even while the job holds the session lock to save a checkpoint.
        self.shared.job_cancel.lock().unwrap().cancel();
        let mut completion = {
            let mut data = self.shared.data.lock().await;
            let active = data.as_mut().context("Initialize the agent first")?;
            active.cancel.cancel();
            active.permission = None;
            active.job_done.clone()
        };
        // Keep the join handle owned by core while waiting. Dropping an HTTP/UI
        // cancellation future must not detach the task before shutdown can await it.
        let _ = completion.wait_for(|done| *done).await;
        let job = self
            .shared
            .data
            .lock()
            .await
            .as_mut()
            .context("Agent unavailable")?
            .job
            .take();
        if let Some(job) = job {
            job.await.context("Generation task failed")?;
        }
        let mut data = self.shared.data.lock().await;
        let active = data.as_mut().context("Agent unavailable")?;
        active.session.select(&active.selection);
        active.store.save(&active.session).await?;
        self.changed();
        Ok(())
    }
    async fn replace(&self, id: Option<&str>) -> Result<()> {
        let mut data = self.shared.data.lock().await;
        let active = data.as_mut().context("Initialize the agent first")?;
        ensure!(!active.busy, "Wait for the active operation to finish");
        active.session.select(&active.selection);
        active.store.save(&active.session).await?;
        let mut next = match id {
            Some(id) => active
                .store
                .load(Some(id))
                .await?
                .context("Session does not exist")?,
            None => {
                // A new session continues in the current session's working
                // directory instead of the program startup directory. When the
                // current directory cannot host a session, fall back to the
                // startup directory so /new still escapes a missing workspace.
                let mut cwd = PathBuf::from(&active.session.cwd);
                if !usable_directory(&self.shared.home, &cwd).await {
                    cwd.clone_from(&self.shared.cwd);
                    worktree::available(&cwd, None).await?;
                }
                let mut session = Session::new(&cwd, &active.selection, String::new());
                session.owner.clone_from(&active.session.owner);
                session
            }
        };
        let selection = if id.is_some() {
            restored_selection(&active.config, &active.models, &next)?
        } else {
            active.selection.clone()
        };
        next.select(&selection);
        let (manager, directory_error) = self.prepare_environment(&mut next).await?;
        let prompts = prompts::load(&self.shared.home, Path::new(&next.cwd)).await?;
        manager.restore_declarations(&next.current_tools())?;
        next.sync_tools(available_tools(&active.config, &manager)?);
        if id.is_some() {
            active.store.save(&next).await?;
        }
        active.mcp.close().await;
        active.mcp = manager;
        active.session = next;
        active.retry_notices.clear();
        active.prompts = prompts;
        active.selection = selection;
        active.session_rules.clear();
        active.error = None;
        active.directory_error = directory_error;
        active.permission = None;
        if id.is_some() {
            self.schedule_title(active).await;
        }
        self.changed();
        Ok(())
    }
    async fn reload(&self) -> Result<()> {
        {
            let data = self.shared.data.lock().await;
            ensure!(
                !data.as_ref().context("Initialize the agent first")?.busy,
                "Wait for the active operation to finish"
            );
        }
        // Prepare everything before touching the current manager, settings or history.
        let (config, models) = config::reload(&self.shared.home).await?;
        let cwd = PathBuf::from(
            self.shared
                .data
                .lock()
                .await
                .as_ref()
                .context("Initialize the agent first")?
                .session
                .cwd
                .clone(),
        );
        worktree::available(&cwd, None).await?;
        let instructions = instructions(&self.shared.home, &cwd).await?;
        let prompts = prompts::load(&self.shared.home, &cwd).await?;
        let manager = Manager::load(&self.shared.home, &cwd, self.shared.changes.clone()).await?;
        let mut data = self.shared.data.lock().await;
        let active = data.as_mut().context("Initialize the agent first")?;
        ensure!(
            !self.shared.closing.load(Ordering::Relaxed),
            "Core is shutting down"
        );
        let selection = models.fallback_selection(&config, Some(&active.selection))?;
        let model_fallback = selection.provider != active.selection.provider
            || selection.model.id != active.selection.model.id;
        let thinking_fallback = selection.thinking != active.selection.thinking;
        let previous = (
            active.session.provider.clone(),
            active.session.model.clone(),
            active.session.thinking_level.clone(),
        );
        let declarations = available_tools(&config, &manager)?;
        let previous_context = (
            active.session.instructions.clone(),
            active.session.initial_instructions.clone(),
            active.session.initial_tools.clone(),
            active.session.context_changes.clone(),
        );
        active.session.sync_instructions(instructions);
        active.session.sync_tools(declarations);
        active.session.select(&selection);
        if let Err(error) = active.store.save(&active.session).await {
            (
                active.session.provider,
                active.session.model,
                active.session.thinking_level,
            ) = previous;
            (
                active.session.instructions,
                active.session.initial_instructions,
                active.session.initial_tools,
                active.session.context_changes,
            ) = previous_context;
            return Err(error).context("Cannot save reloaded session configuration");
        }
        active.mcp.close().await;
        active.config = config;
        active.models = models;
        active.prompts = prompts;
        active.selection = selection;
        active.mcp = manager;
        active.session_rules.clear();
        // A newly enabled auxiliary model can title a session whose first user message is already saved.
        self.schedule_title(active).await;
        self.changed();
        log(
            Level::Info,
            "Configuration reloaded",
            json!({"modelFallback":model_fallback,"thinkingFallback":thinking_fallback}),
        );
        Ok(())
    }

    async fn cycle_model(&self) -> Result<()> {
        let mut data = self.shared.data.lock().await;
        let active = data.as_mut().context("Initialize the agent first")?;
        ensure!(
            active.session.worktree_attempt.is_none(),
            "Wait for worktree creation to finish"
        );
        let choices: Vec<_> = active
            .models
            .providers
            .iter()
            .flat_map(|(provider, p)| {
                p.models
                    .iter()
                    .map(move |m| (provider.as_str(), m.id.as_str()))
            })
            .collect();
        let index = choices
            .iter()
            .position(|(p, m)| *p == active.selection.provider && *m == active.selection.model.id)
            .unwrap_or(0);
        let (provider, model) = choices[(index + 1) % choices.len()];
        active.selection = active
            .models
            .select(&active.config, provider, model, None)?;
        self.changed();
        Ok(())
    }
    async fn cycle_thinking(&self) -> Result<()> {
        let mut data = self.shared.data.lock().await;
        let active = data.as_mut().context("Initialize the agent first")?;
        ensure!(
            active.session.worktree_attempt.is_none(),
            "Wait for worktree creation to finish"
        );
        let levels = active.selection.model.levels();
        let index = levels
            .iter()
            .position(|v| *v == active.selection.thinking)
            .unwrap_or(0);
        active.selection.thinking = levels[(index + 1) % levels.len()].clone();
        self.changed();
        Ok(())
    }
    async fn compact(
        &self,
        selection: &Selection,
        provider: &config::Provider,
        config: &Config,
        cancel: &CancellationToken,
        force: bool,
    ) -> Result<()> {
        if !force && !config.compaction.enabled {
            return Ok(());
        }
        let plan = {
            let mut data = self.shared.data.lock().await;
            let active = data.as_mut().context("Agent unavailable")?;
            let estimate = model::ContextEstimate::new(&active.session, selection, provider);
            let threshold = selection
                .model
                .context_window
                .saturating_sub(config.compaction.reserve_tokens);
            if !force && (selection.model.context_window == 0 || estimate.tokens() <= threshold) {
                return Ok(());
            }
            // pi cuts at the closest user/assistant message at or after the
            // message that exceeded the recent-token budget, splitting a long
            // user-message span instead of keeping it whole.
            let cut =
                compaction::find_cut_point(&active.session, config.compaction.keep_recent_tokens);
            if cut.first_kept <= active.session.first_kept {
                ensure!(!force, "No conversation to compact");
                return Ok(());
            }
            let first_kept = active.session.first_kept;
            let history_end = cut.turn_start.unwrap_or(cut.first_kept);
            let history_messages = &active.session.messages[first_kept..history_end];
            let turn_prefix_messages = cut
                .turn_start
                .map(|start| &active.session.messages[start..cut.first_kept]);
            let previous = active.session.summary.clone();
            let history = (!history_messages.is_empty()).then(|| {
                let conversation = compaction::serialize_conversation(history_messages);
                let prompt = if previous.is_empty() {
                    compaction::initial_summary_prompt(&conversation)
                } else {
                    compaction::update_summary_prompt(&previous, &conversation)
                };
                model::summarization_request(
                    selection,
                    provider,
                    compaction::SUMMARY_SYSTEM_PROMPT,
                    prompt,
                    compaction::summary_max_tokens(
                        config.compaction.reserve_tokens,
                        selection.model.max_tokens,
                    ),
                )
            });
            let initial_history = if previous.is_empty() {
                compaction::NO_PRIOR_HISTORY.to_owned()
            } else {
                previous
            };
            let turn_prefix = turn_prefix_messages.map(|messages| {
                model::summarization_request(
                    selection,
                    provider,
                    compaction::SUMMARY_SYSTEM_PROMPT,
                    compaction::turn_prefix_prompt(&compaction::serialize_conversation(messages)),
                    compaction::turn_prefix_max_tokens(
                        config.compaction.reserve_tokens,
                        selection.model.max_tokens,
                    ),
                )
            });
            let mut files = compaction::FileOperations::from_details(
                active.session.compaction_details.as_ref(),
            );
            files.extract(history_messages);
            if let Some(messages) = turn_prefix_messages {
                files.extract(messages);
            }
            let mut notice = item(ItemKind::Notice, "Compacting context".into());
            notice.status = Some("compacting".into());
            notice.started_at = Some(now());
            let at = active.session.messages.len();
            active.session.notices.push((at, notice));
            active.session.select(&active.selection);
            active
                .store
                .save(&active.session)
                .await
                .context("Cannot save session before compacting context")?;
            self.changed();
            CompactionPlan {
                history,
                turn_prefix,
                initial_history,
                first_kept: cut.first_kept,
                files,
                notice_index: active.session.notices.len() - 1,
                at,
            }
        };
        let timeouts = config.agent.timeouts();
        let result: Result<String> = async {
            let mut summary = plan.initial_history;
            if let Some(request) = plan.history {
                summary = self
                    .retry_model(plan.at, cancel, || {
                        model::summarize(
                            &self.shared.client,
                            provider,
                            request.clone(),
                            timeouts,
                            cancel,
                        )
                    })
                    .await?;
            }
            if let Some(request) = plan.turn_prefix {
                let turn_prefix = self
                    .retry_model(plan.at, cancel, || {
                        model::summarize(
                            &self.shared.client,
                            provider,
                            request.clone(),
                            timeouts,
                            cancel,
                        )
                    })
                    .await?;
                summary = compaction::merge_split_summary(&summary, &turn_prefix);
            }
            Ok(summary)
        }
        .await;
        let mut data = self.shared.data.lock().await;
        let active = data.as_mut().context("Agent unavailable")?;
        let notice = &mut active.session.notices[plan.notice_index].1;
        notice.finished_at = Some(now());
        match result {
            Ok(summary) if !cancel.is_cancelled() => {
                let details = plan.files.lists();
                active.session.summary =
                    format!("{summary}{}", compaction::format_file_operations(&details));
                active.session.first_kept = plan.first_kept;
                active.session.compaction_details = Some(details);
                notice.status = Some("compacted".into());
                notice.text = "Context compacted".into();
                // Old image payloads are no longer model context; retain text but free attachment memory.
                for message in &mut active.session.messages[..plan.first_kept] {
                    message.images.clear();
                }
            }
            result => {
                notice.status = Some("compactionError".into());
                notice.text = if cancel.is_cancelled() {
                    "Context compaction cancelled"
                } else {
                    "Context compaction failed"
                }
                .into();
                self.changed();
                result?;
                bail!("Compaction cancelled");
            }
        }
        active.session.select(&active.selection);
        active
            .store
            .save(&active.session)
            .await
            .context("Cannot save compacted context")?;
        self.changed();
        Ok(())
    }
    pub async fn close(&self) -> Result<()> {
        self.shared.closing.store(true, Ordering::Relaxed);
        self.shared.title_cancel.cancel();
        let _operation = self.shared.operations.lock().await;
        let result = if self.shared.data.lock().await.is_some() {
            let result = self.cancel().await;
            let manager = self.shared.data.lock().await.as_ref().unwrap().mcp.clone();
            manager.close().await;
            result
        } else {
            Ok(())
        };
        let jobs: Vec<_> = self
            .shared
            .title_jobs
            .lock()
            .await
            .drain()
            .map(|(_, job)| job)
            .collect();
        for job in jobs {
            job.await.context("Title generation task failed")?;
        }
        result
    }
}
fn available_tools(config: &Config, manager: &Manager) -> Result<Vec<registry::Declaration>> {
    let mut declarations = tools::definitions();
    declarations.extend(manager.declarations());
    registry::configured(declarations, config)
}
#[path = "model_retry.rs"]
mod model_retry;
#[path = "worktree_service.rs"]
mod worktree_service;

fn restored_selection(config: &Config, models: &Models, session: &Session) -> Result<Selection> {
    if models.find(&session.provider, &session.model).is_some() {
        models.select(
            config,
            &session.provider,
            &session.model,
            Some(&session.thinking_level),
        )
    } else {
        models.default_selection(config)
    }
}
// Mirrors the directory checks of prepare_environment: a new session may only
// inherit the current directory when its preparation would not report a
// directory error.
async fn usable_directory(home: &Path, cwd: &Path) -> bool {
    let Ok(identity) = worktree::origin_identity(home, cwd).await else {
        return false;
    };
    worktree::available(cwd, identity.as_deref()).await.is_ok()
        && instructions(home, cwd).await.is_ok()
}
async fn instructions(home: &Path, cwd: &Path) -> Result<String> {
    let mut sections = vec![];
    for file in [
        home.join(".config/sparrow/AGENTS.md"),
        cwd.join("AGENTS.md"),
    ] {
        match tokio::fs::read_to_string(&file).await {
            Ok(text) if !text.trim().is_empty() => {
                sections.push(format!("Instructions from {}:\n{text}", file.display()))
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(e)
                    .with_context(|| format!("Cannot read instructions: {}", file.display()));
            }
        }
    }
    Ok(sections.join("\n\n"))
}

#[cfg(test)]
#[path = "title_test.rs"]
mod title_test;

#[cfg(test)]
mod permission_grant_tests {
    use super::*;

    /// A config-rule-driven ask on the bash surface.
    fn check(request_only: bool, command: &str) -> permissions::Check {
        let rule = permissions::Rule::new("bash", "git commit *", permissions::State::Ask);
        let mut check =
            permissions::Check::from_rule("bash", "bash", &rule, Some(command.to_string()));
        check.request_only = request_only;
        check.with_command(Some(command.to_string()))
    }

    #[tokio::test]
    async fn session_grants_are_recorded_before_the_confirmation_waiter_resumes() {
        for request_only in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let service = Service::new(root.path().into(), root.path().into()).unwrap();
            service
                .call("agent.initialize", json!({"resume":false}))
                .await
                .unwrap();
            let cancel = CancellationToken::new();
            let call = ToolCall {
                id: "first".into(),
                name: "bash".into(),
                arguments: String::new(),
            };
            let first_args = json!({"command":"git commit -m first"});
            let mut first = Box::pin(service.authorize(
                &call,
                &first_args,
                check(request_only, "git commit -m first"),
                &cancel,
            ));
            assert!(futures_util::poll!(first.as_mut()).is_pending());
            let request = service.state().await.unwrap().permission_request.unwrap();
            service
                .call(
                    "permission.respond",
                    json!({"id":request.id,"decision":"allow_session"}),
                )
                .await
                .unwrap();

            // Do not poll the first waiter again: accepting the response must
            // already have recorded the session rule, so a policy rebuilt from
            // the recorded rules resolves the next call without asking.
            let next_args = if request_only {
                first_args.clone()
            } else {
                json!({"command":"git commit -m second"})
            };
            let session = service
                .shared
                .data
                .lock()
                .await
                .as_ref()
                .unwrap()
                .session_rules
                .clone();
            assert_eq!(session.len(), 1);
            let policy =
                permissions::Policy::new(&json!({}), root.path(), &service.shared.home, Vec::new())
                    .unwrap()
                    .with_session(session);
            let gates = policy.gates("bash", &next_args).unwrap();
            assert!(
                gates
                    .iter()
                    .all(|gate| gate.state == permissions::State::Allow),
                "{gates:?}"
            );
            assert!(first.await.is_ok());
            service.close().await.unwrap();
        }
    }

    #[tokio::test]
    async fn interrupted_confirmations_do_not_create_session_grants() {
        let root = tempfile::tempdir().unwrap();
        let service = Service::new(root.path().into(), root.path().into()).unwrap();
        service
            .call("agent.initialize", json!({"resume":false}))
            .await
            .unwrap();
        let cancel = CancellationToken::new();
        let call = ToolCall {
            id: "first".into(),
            name: "bash".into(),
            arguments: String::new(),
        };
        let args = json!({"command":"git commit -m first"});
        let mut first =
            Box::pin(service.authorize(&call, &args, check(false, "git commit -m first"), &cancel));
        assert!(futures_util::poll!(first.as_mut()).is_pending());
        let request = service.state().await.unwrap().permission_request.unwrap();
        drop(first);
        assert!(
            service
                .call(
                    "permission.respond",
                    json!({"id":request.id,"decision":"allow_session"})
                )
                .await
                .is_err()
        );
        assert!(
            service
                .shared
                .data
                .lock()
                .await
                .as_ref()
                .unwrap()
                .session_rules
                .is_empty()
        );
        service.close().await.unwrap();
    }

    #[tokio::test]
    async fn once_denials_and_exact_request_grants_do_not_approve_other_requests() {
        for (decision, request_only) in [
            ("allow_once", false),
            ("deny", false),
            ("allow_session", true),
        ] {
            let root = tempfile::tempdir().unwrap();
            let service = Service::new(root.path().into(), root.path().into()).unwrap();
            service
                .call("agent.initialize", json!({"resume":false}))
                .await
                .unwrap();
            let cancel = CancellationToken::new();
            let call = ToolCall {
                id: "first".into(),
                name: "bash".into(),
                arguments: String::new(),
            };
            let first_args = json!({"command":"git commit -m first"});
            let mut first = Box::pin(service.authorize(
                &call,
                &first_args,
                check(request_only, "git commit -m first"),
                &cancel,
            ));
            assert!(futures_util::poll!(first.as_mut()).is_pending());
            let request = service.state().await.unwrap().permission_request.unwrap();
            service
                .call(
                    "permission.respond",
                    json!({"id":request.id,"decision":decision}),
                )
                .await
                .unwrap();
            assert_eq!(first.await.is_err(), decision == "deny");

            let next_args = json!({"command":"git commit -m second"});
            let mut next = Box::pin(service.authorize(
                &call,
                &next_args,
                check(request_only, "git commit -m second"),
                &cancel,
            ));
            assert!(futures_util::poll!(next.as_mut()).is_pending());
            let request = service.state().await.unwrap().permission_request.unwrap();
            service
                .call(
                    "permission.respond",
                    json!({"id":request.id,"decision":"deny"}),
                )
                .await
                .unwrap();
            assert!(next.await.is_err());
            service.close().await.unwrap();
        }
    }
}

#[cfg(test)]
mod tool_result_tests {
    use super::*;

    #[tokio::test]
    async fn results_use_exact_slots_and_invalid_slots_never_append_messages() {
        let root = tempfile::tempdir().unwrap();
        let service = Service::new(root.path().into(), root.path().into()).unwrap();
        service
            .call("agent.initialize", json!({"resume":false}))
            .await
            .unwrap();
        let first = ToolCall {
            id: "same".into(),
            name: "bash".into(),
            arguments: "{}".into(),
        };
        let second = ToolCall {
            id: "same".into(),
            name: "read".into(),
            arguments: "{}".into(),
        };
        {
            let mut data = service.shared.data.lock().await;
            let active = data.as_mut().unwrap();
            active.session.messages.push(Message::user("test".into()));
            for call in [&first, &second] {
                active.session.messages.push(Message {
                    role: "tool".into(),
                    tool_call_id: call.id.clone(),
                    tool_name: call.name.clone(),
                    started_at: now(),
                    ..Message::default()
                });
            }
        }
        // Even if validation were bypassed, duplicate IDs cannot swap internal
        // results or cause truncation according to the other tool's name.
        service
            .record_tool_result(1, &first, ToolOutput::text("bash-result".into()), false)
            .await
            .unwrap();
        service
            .record_tool_result(2, &second, ToolOutput::text("read-result".into()), false)
            .await
            .unwrap();
        for index in [0, 1, 3, usize::MAX] {
            assert!(
                service
                    .record_tool_result(index, &first, ToolOutput::text("bad".into()), false)
                    .await
                    .is_err()
            );
        }
        let data = service.shared.data.lock().await;
        let messages = &data.as_ref().unwrap().session.messages;
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[1].text, "bash-result");
        assert_eq!(messages[2].text, "read-result");
        drop(data);
        service.close().await.unwrap();
    }
}
