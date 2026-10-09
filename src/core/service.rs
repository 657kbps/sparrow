//! RPC/UI command boundary and foreground job/session lifecycle.
//! Domain modules share the session lock so durable checkpoints, replacements,
//! permission replies and background title commits retain their ordering.
#[path = "catalog_service.rs"]
mod catalog_service;
mod compaction;
mod generation;
#[path = "model_retry.rs"]
mod model_retry;
mod permissions;
mod title_manager;
mod tool_coordinator;
#[path = "worktree_service.rs"]
mod worktree_service;

use self::{permissions::PermissionState, title_manager::TitleManager};
use super::{
    config::{self, Config, Models, Selection},
    mcp::{self, Manager},
    model,
    process::ChildProcesses,
    prompts::{self, PromptTemplate},
    registry,
    session::{Message, Session, Store, item, now, repair_calls},
    tools, worktree,
};
use crate::{
    logging::{self, Level, log},
    protocol::{AgentState, ItemKind, PromptCommand},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, watch};
use tokio_util::sync::CancellationToken;

enum Job {
    Prompt(String),
    Compact,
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
    permissions: PermissionState,
    cancel: CancellationToken,
    job: Option<tokio::task::JoinHandle<()>>,
    job_done: watch::Receiver<bool>,
    directory_error: Option<String>,
}

struct Shared {
    home: PathBuf,
    cwd: PathBuf,
    data: Mutex<Option<Active>>,
    operations: Arc<Mutex<()>>,
    changes: watch::Sender<u64>,
    catalog_changes: watch::Sender<u64>,
    closing: AtomicBool,
    exit: CancellationToken,
    processes: ChildProcesses,
    titles: TitleManager,
    job_cancel: std::sync::Mutex<CancellationToken>,
    client: reqwest::Client,
    models_catalog: super::model_catalog::Catalog,
    models_catalog_task: std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    models_catalog_wake: tokio::sync::Notify,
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
        // Unit tests use local fixtures, never the public catalog. Catalog tests
        // inject an enabled coordinator and a loopback server explicitly.
        Self::with_catalog(home, cwd, super::model_catalog::Catalog::new(!cfg!(test))?)
    }
    fn with_catalog(
        home: PathBuf,
        cwd: PathBuf,
        models_catalog: super::model_catalog::Catalog,
    ) -> Result<Self> {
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
                exit: CancellationToken::new(),
                processes: ChildProcesses::default(),
                titles: TitleManager::default(),
                job_cancel: std::sync::Mutex::new(CancellationToken::new()),
                models_catalog,
                models_catalog_task: std::sync::Mutex::new(None),
                models_catalog_wake: tokio::sync::Notify::new(),
                client: reqwest::Client::builder()
                    .no_proxy()
                    .pool_max_idle_per_host(1)
                    .connect_timeout(Duration::from_secs(15))
                    .build()?,
            }),
        })
    }
    pub(crate) fn auth_home(&self) -> &Path {
        &self.shared.home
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
            cache_hit_rate: active.session.cache_hit_rate(),
            error: active
                .error
                .clone()
                .or_else(|| active.directory_error.clone()),
            permission_request: active
                .permissions
                .pending
                .as_ref()
                .map(|p| p.request.clone()),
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
        self.shared
            .processes
            .clone()
            .scope(self.call_inner(method, params))
            .await
    }

    async fn call_inner(&self, method: &str, params: Value) -> Result<Response> {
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
            return tokio::spawn(self.shared.processes.clone().scope(async move {
                let _operation = operation;
                service.reload().await?;
                Ok(Response::State(Box::new(service.state().await?)))
            }))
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
            "agent.prompt" | "agent.steer" => {
                let text = params["text"].as_str().context("Missing prompt text")?;
                ensure!(!text.trim().is_empty(), "Prompt text is empty");
                if method == "agent.steer" {
                    // Hold the operation lock across cancellation and restart. The old
                    // job repairs interrupted tool calls and saves before the new turn.
                    self.cancel().await?;
                }
                self.start_job(Job::Prompt(text.into())).await?
            }
            "agent.compact" => self.start_job(Job::Compact).await?,
            "agent.cancel" => self.cancel().await?,
            "agent.rewind" => {
                let index = params["index"].as_u64().context("Missing rewind index")? as usize;
                self.rewind(index).await?
            }
            "session.new" => self.replace(None).await?,
            "session.delete" => {
                let id = params["id"].as_str().context("Missing session ID")?;
                self.delete_session(id).await?;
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
        let store = Store::new(&self.shared.home, &owner).with_shutdown(self.shared.exit.clone());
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
            permissions: PermissionState::default(),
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
        drop(data);
        self.schedule_catalog_refresh();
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
                let branch =
                    worktree::branch(Path::new(&active.session.cwd), &CancellationToken::new())
                        .await?;
                active
                    .session
                    .sync_workspace(active.session.cwd.clone(), Some(branch));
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
        let job = tokio::spawn(self.shared.processes.clone().scope(async move {
            let started = Instant::now();
            let started_at = now();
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
                active.permissions.pending = None;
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
                if !manual_compaction && result.is_ok() && !cancel.is_cancelled() {
                    let mut worked = item(ItemKind::Notice, "Worked for".into());
                    worked.status = Some("worked".into());
                    worked.started_at = Some(started_at);
                    worked.finished_at = Some(finished_at.max(started_at));
                    active.session.notices.push((active.session.messages.len(), worked));
                }
                active.session.select(&active.selection);
                if !service.shared.exit.is_cancelled()
                    && let Err(error) = active.store.save(&active.session).await
                {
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
        }));
        active.job = Some(job);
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
            active.permissions.pending = None;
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
        if !self.shared.exit.is_cancelled() {
            active.store.save(&active.session).await?;
        }
        self.changed();
        Ok(())
    }
    /// Drop the conversation from one user message onward: the record rewinds
    /// to before it. Workspace and file state are left untouched, and the
    /// rollback is persisted immediately so it cannot be undone by a restart.
    async fn rewind(&self, user: usize) -> Result<()> {
        let busy = {
            let data = self.shared.data.lock().await;
            let active = data.as_ref().context("Initialize the agent first")?;
            ensure!(
                active.session.worktree_attempt.is_none(),
                "Wait for worktree creation to finish"
            );
            // Reject an invalid target before cancellation can interrupt tools
            // or persist repairs to an otherwise unchanged conversation.
            ensure!(
                active
                    .session
                    .messages
                    .iter()
                    .filter(|message| message.role == "user")
                    .nth(user)
                    .is_some(),
                "Message not found"
            );
            active.busy
        };
        if busy {
            // The running turn is exactly what the rewind removes, so it is
            // cancelled first and its repairs are discarded with the rest.
            self.cancel().await?;
        }
        let mut data = self.shared.data.lock().await;
        let active = data.as_mut().context("Agent unavailable")?;
        let cut = active
            .session
            .messages
            .iter()
            .enumerate()
            .filter(|(_, message)| message.role == "user")
            .nth(user)
            .map(|(index, _)| index)
            .context("Message not found")?;
        let previous = active.session.clone();
        active.session.rewind_to(cut);
        active.retry_notices.clear();
        active.permissions.pending = None;
        active.error = None;
        if let Err(error) = active.store.save_rewound(&active.session).await {
            active.session = previous;
            return Err(error).context("Cannot save rewound session");
        }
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
        active.permissions.rules.clear();
        active.error = None;
        active.directory_error = directory_error;
        active.permissions.pending = None;
        if id.is_some() {
            self.schedule_title(active).await;
        }
        self.changed();
        Ok(())
    }
    // Deleting the active session also replaces it with a fresh one. replace()
    // saves the old snapshot first, so the delete runs after it and the next
    // save cannot resurrect the removed file.
    async fn delete_session(&self, id: &str) -> Result<()> {
        let active_id = {
            let data = self.shared.data.lock().await;
            let active = data.as_ref().context("Initialize the agent first")?;
            ensure!(!active.busy, "Wait for the active operation to finish");
            active.session.id.clone()
        };
        if active_id == id {
            self.replace(None).await?;
        }
        let store = self
            .shared
            .data
            .lock()
            .await
            .as_ref()
            .context("Initialize the agent first")?
            .store
            .clone();
        store.delete(id).await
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
        let (config, _) = config::reload(&self.shared.home).await?;
        // Catalog errors are optional: keep the valid built-in/cached models.
        if let Err(error) = self
            .shared
            .models_catalog
            .refresh(
                &self.shared.home,
                &config.model_catalog,
                true,
                &self.shared.exit,
            )
            .await
        {
            self.log_catalog_failure(&error);
        }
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
            active.session.initial_mcp_catalog.clone(),
            active.session.initial_tools.clone(),
            active.session.context_changes.clone(),
        );
        active.session.sync_instructions(instructions);
        active.session.sync_mcp_catalog(manager.prompt_catalog());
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
                active.session.initial_mcp_catalog,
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
        active.permissions.rules.clear();
        // A newly enabled auxiliary model can title a session whose first user message is already saved.
        self.schedule_title(active).await;
        self.changed();
        log(
            Level::Info,
            "Configuration reloaded",
            json!({"modelFallback":model_fallback,"thinkingFallback":thinking_fallback}),
        );
        drop(data);
        self.schedule_catalog_refresh();
        Ok(())
    }

    async fn cycle_model(&self) -> Result<()> {
        let mut data = self.shared.data.lock().await;
        let active = data.as_mut().context("Initialize the agent first")?;
        ensure!(
            active.session.worktree_attempt.is_none(),
            "Wait for worktree creation to finish"
        );
        let models = &active.models;
        let config = &active.config;
        let scoped = models.scoped_selections(config)?;
        let candidates = if scoped.is_empty() {
            models
                .providers
                .iter()
                .flat_map(|(provider, value)| {
                    value
                        .models
                        .iter()
                        .map(move |model| models.select(config, provider, &model.id, None))
                })
                .collect::<Result<Vec<_>>>()?
        } else {
            scoped
        };
        let available: std::collections::BTreeSet<_> = models
            .providers
            .iter()
            .filter(|(_, provider)| super::auth::available(provider))
            .map(|(name, _)| name.as_str())
            .collect();
        let choices: Vec<_> = candidates
            .into_iter()
            .filter(|selection| available.contains(selection.provider.as_str()))
            .collect();
        ensure!(
            !choices.is_empty(),
            "No authenticated models; run /login or configure provider credentials"
        );
        let index = choices
            .iter()
            .position(|selection| {
                selection.provider == active.selection.provider
                    && selection.model.id == active.selection.model.id
            })
            .map(|index| (index + 1) % choices.len())
            .unwrap_or(0);
        active.selection = choices[index].clone();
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
    // UI exit abandons unsaved state. Signal without async locks: a request may
    // hold them while its blocking writer or a remote operation is stalled.
    pub(crate) fn request_exit(&self) {
        self.shared.closing.store(true, Ordering::Relaxed);
        self.shared.exit.cancel();
        self.stop_catalog_refresh();
        self.shared.titles.cancel();
        self.shared.job_cancel.lock().unwrap().cancel();
    }

    pub(crate) fn force_exit(&self) {
        self.request_exit();
        self.shared.processes.terminate();
    }

    pub async fn close(&self) -> Result<()> {
        self.shared.closing.store(true, Ordering::Relaxed);
        self.stop_catalog_refresh();
        self.shared.titles.cancel();
        let _operation = self.shared.operations.lock().await;
        let result = if self.shared.data.lock().await.is_some() {
            let result = self.cancel().await;
            let manager = self.shared.data.lock().await.as_ref().unwrap().mcp.clone();
            manager.close().await;
            result
        } else {
            Ok(())
        };
        self.shared.titles.join().await?;
        result
    }
}
fn sync_model_context(session: &mut Session, config: &Config, manager: &Manager) -> Result<bool> {
    let tools_changed = session.sync_tools(available_tools(config, manager)?);
    let catalog_changed = session.sync_mcp_catalog(manager.prompt_catalog());
    Ok(tools_changed || catalog_changed)
}

fn available_tools(_config: &Config, manager: &Manager) -> Result<Vec<registry::Declaration>> {
    let mut declarations = tools::definitions();
    declarations.extend(manager.declarations());
    Ok(declarations)
}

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
mod worker_tests {
    use super::*;
    use crate::{rpc::run_worker, ui::Command};
    use tokio::sync::mpsc;

    #[tokio::test]
    async fn ui_exit_keeps_the_last_checkpoint_without_saving_unsaved_changes() {
        let home = tempfile::tempdir().unwrap();
        let service = Service::new(home.path().into(), home.path().into()).unwrap();
        service.call("agent.initialize", json!({})).await.unwrap();
        let store = {
            let mut data = service.shared.data.lock().await;
            let active = data.as_mut().unwrap();
            active
                .session
                .messages
                .push(Message::user("persisted".into()));
            active.store.save(&active.session).await.unwrap();
            active
                .session
                .messages
                .push(Message::user("discarded".into()));
            active.store.clone()
        };
        let (_commands, command_rx) = mpsc::channel(8);
        let (updates, update_rx) = mpsc::channel(1);
        drop(update_rx);
        tokio::time::timeout(
            Duration::from_secs(2),
            run_worker(service, command_rx, updates),
        )
        .await
        .unwrap();

        let saved = store.load(None).await.unwrap().unwrap();
        assert_eq!(saved.messages.len(), 1);
        assert_eq!(saved.messages[0].text, "persisted");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn exit_deadline_kills_mcp_descendants_even_while_session_lock_is_held() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join(".config/sparrow")).unwrap();
        let script = r#"
printf '%s' "$$" > mcp.pid
(while [ ! -f release ]; do sleep 0.01; done; touch late) &
while IFS= read -r request; do
    id_pattern='"id":([0-9]+|"[^"]+")'
    [[ $request =~ $id_pattern ]] || continue
    id=${BASH_REMATCH[1]}
    if [[ $request == *'"method":"initialize"'* ]]; then
        version_pattern='"protocolVersion":"([^"]+)"'
        [[ $request =~ $version_pattern ]] || exit 1
        result='{"protocolVersion":"'${BASH_REMATCH[1]}'","capabilities":{"tools":{}},"serverInfo":{"name":"exit-test","version":"1"}}'
    elif [[ $request == *'"method":"tools/list"'* ]]; then
        result='{"tools":[]}'
    else
        continue
    fi
    printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
wait
"#;
        std::fs::write(
            home.path().join(".config/sparrow/mcp.json"),
            serde_json::to_vec(&json!({
                "mcpServers":{"local":{"command":"bash","args":["-c",script]}}
            }))
            .unwrap(),
        )
        .unwrap();
        let service = Service::new(home.path().into(), home.path().into()).unwrap();
        service.call("agent.initialize", json!({})).await.unwrap();
        service
            .call("mcp.discover", json!({"server":"local"}))
            .await
            .unwrap();
        let mut changes = service.subscribe();
        tokio::time::timeout(Duration::from_secs(3), async {
            while service.state().await.unwrap().mcp_servers[0].status
                != crate::protocol::McpStatus::Connected
            {
                changes.changed().await.unwrap();
            }
        })
        .await
        .unwrap();
        let pid: i32 = std::fs::read_to_string(home.path().join("mcp.pid"))
            .unwrap()
            .parse()
            .unwrap();
        let data = service.shared.data.lock().await;
        let manager = data.as_ref().unwrap().mcp.clone();
        let (_commands, command_rx) = mpsc::channel(8);
        let (updates, update_rx) = mpsc::channel(1);
        drop(update_rx);
        tokio::time::timeout(
            Duration::from_secs(2),
            run_worker(service.clone(), command_rx, updates),
        )
        .await
        .unwrap();

        // SDK transport cleanup cannot acquire the held session lock. The exit
        // deadline must still kill both the MCP server and its background shell.
        std::fs::write(home.path().join("release"), "go").unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!home.path().join("late").exists());
        drop(data);
        tokio::time::timeout(Duration::from_secs(2), manager.close())
            .await
            .unwrap();
        assert_ne!(
            unsafe { libc::kill(pid, 0) },
            0,
            "MCP server was not reaped"
        );
    }

    #[tokio::test]
    async fn ui_disconnect_cancels_pending_request_and_bounds_cleanup_without_saving() {
        let home = tempfile::tempdir().unwrap();
        let service = Service::new(home.path().into(), home.path().into()).unwrap();
        service.call("agent.initialize", json!({})).await.unwrap();

        // Hold the session lock to gate the request before its first snapshot write.
        let mut data = service.shared.data.lock().await;
        let active = data.as_mut().unwrap();
        active
            .session
            .messages
            .push(Message::user("original".into()));
        let original_id = active.session.id.clone();
        let store = active.store.clone();
        let mut target = active.session.clone();
        target.id = uuid::Uuid::new_v4().to_string();
        target.messages = vec![Message::user("target".into())];
        store.save(&target).await.unwrap();
        store.save(&active.session).await.unwrap();

        let (commands, command_rx) = mpsc::channel(8);
        let (updates, update_rx) = mpsc::channel(1);
        commands
            .send(Command::ResumeSession(target.id.clone()))
            .await
            .unwrap();
        let generation_cancel = service.shared.job_cancel.lock().unwrap().clone();
        let worker = run_worker(service.clone(), command_rx, updates);
        tokio::pin!(worker);
        assert!(futures_util::poll!(&mut worker).is_pending());
        // The request has acquired the operation lock and is waiting for our gate.
        assert!(service.shared.operations.try_lock().is_err());

        drop(update_rx);
        assert!(futures_util::poll!(&mut worker).is_pending());
        assert!(service.shared.closing.load(Ordering::Relaxed));
        assert!(service.shared.exit.is_cancelled());
        assert!(generation_cancel.is_cancelled());
        // Keep the gate locked: neither the abandoned request nor cleanup may
        // require it to be released before the worker's exit deadline.
        tokio::time::timeout(Duration::from_secs(2), &mut worker)
            .await
            .expect("UI exit waited for the pending request");
        drop(data);

        assert_eq!(service.state().await.unwrap().session_id, original_id);
        assert!(store.save(&target).await.is_err());
        assert!(
            store
                .set_title(&original_id, "discarded".into())
                .await
                .is_err()
        );
        let saved = store.load(None).await.unwrap().unwrap();
        assert_eq!(saved.id, original_id);
        assert_eq!(saved.messages[0].text, "original");
        assert!(saved.title.is_none());
        let original = store.load(Some(&original_id)).await.unwrap().unwrap();
        assert_eq!(original.messages[0].text, "original");
    }
}
