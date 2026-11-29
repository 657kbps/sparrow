//! Transport-independent command boundary and foreground job/session lifecycle.
//! Domain modules share the session lock so durable checkpoints, replacements,
//! background title commits retain their ordering.
pub(crate) mod background;
mod compaction;
mod generation;
mod model_retry;
mod permissions;
mod runtime_context;
mod settings;
mod title_manager;
mod tool_coordinator;
mod worktree_service;

use self::{permissions::SessionPermissions, title_manager::TitleManager};
use super::{CompactionState, Event, Operation, Prompt};
use super::{
    config::{self, Config, Models, Selection},
    mcp::{self, Manager},
    model,
    process::ChildProcesses,
    prompts::{self, PromptTemplate},
    registry,
    session::{Message, Session, Store, item, now, repair_calls},
    skills::{self, Discovery},
    tools, worktree,
};
use crate::{
    logging::{self, Level, log},
    protocol::{AgentState, ItemKind, PromptCommand},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::json;
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, broadcast, watch};
use tokio_util::sync::CancellationToken;

enum Job {
    Prompt(Prompt),
    Compact,
}
/// How the foreground job ended. Transports end a turn from this value, not
/// from the advisory event broadcast, so a slow receiver cannot lose it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TurnOutcome {
    pub cancelled: bool,
    pub error: Option<String>,
}
/// Progress of the foreground job slot. `Finished` stays observable after the
/// job is gone, so a subscriber that connects late still sees the outcome.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum JobState {
    Idle,
    Running,
    Finished(TurnOutcome),
}

/// Atomic transcript snapshot used to seed or reconcile streaming transports.
pub(crate) struct Transcript {
    pub messages: Vec<Message>,
    pub compactions: Vec<(String, CompactionState)>,
}

struct Active {
    config: Config,
    models: Models,
    prompts: Vec<PromptTemplate>,
    skills: Discovery,
    selection: Selection,
    session: Session,
    store: Store,
    mcp: Arc<Manager>,
    busy: bool,
    error: Option<String>,
    // Display-only notices: excluded from Session, saved history, and model inputs.
    retry_notices: Vec<(usize, crate::protocol::ConversationItem)>,
    // Runtime compaction lifecycles for the active session; reconciles lagged streams.
    compactions: Vec<(String, CompactionState)>,
    permissions: SessionPermissions,
    cancel: CancellationToken,
    job: Option<tokio::task::JoinHandle<()>>,
    job_state: watch::Receiver<JobState>,
    directory_error: Option<String>,
}

struct Shared {
    home: PathBuf,
    cwd: PathBuf,
    client_servers: std::collections::BTreeMap<String, mcp::Definition>,
    // Published only while holding `data`, so `Service::transcript` can
    // subscribe and snapshot the transcript atomically.
    events: broadcast::Sender<Event>,
    data: Mutex<Option<Active>>,
    operations: Arc<Mutex<()>>,
    changes: watch::Sender<u64>,
    // Completion/lifecycle notifications are separate from token/UI refreshes.
    task_changes: watch::Sender<u64>,
    settings_changes: watch::Sender<u64>,
    catalog_changes: watch::Sender<u64>,
    closing: AtomicBool,
    exit: CancellationToken,
    processes: ChildProcesses,
    titles: TitleManager,
    job_cancel: std::sync::Mutex<CancellationToken>,
    client: reqwest::Client,
    background: background::Tasks,
    permission_gate: Arc<Mutex<()>>,
    // File tasks retain this lease and their path lock if a generation aborts.
    file_operations: Arc<tokio::sync::RwLock<()>>,
}
/// A dropped generation future must never leave a live session marked busy.
/// A separate recovery task survives abort/unwind of the generation itself.
struct JobCompletionGuard {
    recovery: Option<(Service, watch::Sender<JobState>)>,
}
impl JobCompletionGuard {
    fn new(service: Service, done: watch::Sender<JobState>) -> Self {
        Self {
            recovery: Some((service, done)),
        }
    }
    fn disarm(&mut self) {
        self.recovery = None;
    }
}
impl Drop for JobCompletionGuard {
    fn drop(&mut self) {
        let Some((service, done)) = self.recovery.take() else {
            return;
        };
        // Drop runs after the generation's held locks and nested futures have
        // unwound. Do not block that unwind on asynchronous recovery.
        tokio::spawn(async move {
            service.shared.job_cancel.lock().unwrap().cancel();
            let error = "Generation task terminated unexpectedly; partial results retained";
            // Stop owned work before publishing a terminal status.
            let cleanup = service.stop_background().await;
            // File commits outlive a dropped tool future. Wait for their leases
            // before advertising failure.
            drop(service.shared.file_operations.write().await);
            service.clear_generation_permission().await;
            let mut data = service.shared.data.lock().await;
            let snapshot = if let Some(active) = data.as_mut() {
                let finished = now();
                for message in &mut active.session.messages {
                    if message.finished_at.is_none() {
                        message.finished_at = Some(finished);
                        if message.role == "tool" {
                            message.text = "Tool execution interrupted".into();
                            message.is_error = true;
                        }
                    }
                }
                repair_calls(&mut active.session, finished);
                Some((active.store.clone(), active.session.clone()))
            } else {
                None
            };
            drop(data);
            if let Some((store, session)) = snapshot {
                let saved = store.save(&session).await;
                for failure in [cleanup, saved].into_iter().filter_map(Result::err) {
                    log(
                        Level::Warn,
                        "Generation recovery cleanup failed",
                        json!({"error":logging::error(&failure)}),
                    );
                }
            }
            let mut data = service.shared.data.lock().await;
            let outcome = match data.as_mut() {
                Some(active) => {
                    active.error = Some(error.into());
                    active.busy = false;
                    TurnOutcome {
                        cancelled: false,
                        error: active.error.clone(),
                    }
                }
                // The session was replaced or closed; there is nothing to fail.
                None => TurnOutcome {
                    cancelled: true,
                    error: None,
                },
            };
            drop(data);
            done.send_replace(JobState::Finished(outcome));
            service.task_changed();
            log(Level::Warn, "Generation lifecycle interrupted", json!({}));
        });
    }
}

#[derive(Clone)]
pub struct Service {
    shared: Arc<Shared>,
    permissions: Arc<permissions::PermissionState>,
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
            permissions: Arc::new(permissions::PermissionState::default()),
            shared: Arc::new(Shared {
                home,
                cwd,
                client_servers: Default::default(),
                events: broadcast::channel(1024).0,
                data: Mutex::new(None),
                operations: Arc::new(Mutex::new(())),
                changes,
                task_changes: watch::channel(0).0,
                settings_changes: watch::channel(0).0,
                catalog_changes: watch::channel(0).0,
                closing: AtomicBool::new(false),
                exit: CancellationToken::new(),
                processes: ChildProcesses::default(),
                titles: TitleManager::default(),
                job_cancel: std::sync::Mutex::new(CancellationToken::new()),
                background: background::Tasks::default(),
                permission_gate: Arc::new(Mutex::new(())),
                file_operations: Arc::new(tokio::sync::RwLock::new(())),
                client: reqwest::Client::builder()
                    .no_proxy()
                    .pool_max_idle_per_host(1)
                    .connect_timeout(Duration::from_secs(15))
                    .build()?,
            }),
        })
    }
    pub(crate) fn same_instance(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.shared, &other.shared)
    }
    pub(crate) fn with_mcp(
        home: PathBuf,
        cwd: PathBuf,
        servers: std::collections::BTreeMap<String, mcp::Definition>,
    ) -> Result<Self> {
        let mut service = Self::new(home, cwd)?;
        Arc::get_mut(&mut service.shared)
            .expect("new service is unique")
            .client_servers = servers;
        Ok(service)
    }
    /// Transcript updates for streaming transports. The channel is bounded and
    /// lossy: a receiver that falls behind must re-anchor with
    /// [`Service::transcript`] instead of trusting its queued updates.
    pub fn subscribe_events(&self) -> broadcast::Receiver<Event> {
        self.shared.events.subscribe()
    }
    fn emit(&self, event: Event) {
        // The atomic snapshot in `transcript` depends on every publish happening
        // inside the session lock.
        debug_assert!(
            self.shared.data.try_lock().is_err(),
            "transcript events must be published under the session lock"
        );
        let _ = self.shared.events.send(event);
    }
    fn emit_message(&self, index: usize, message: &Message) {
        if self.shared.events.receiver_count() > 0 {
            self.emit(Event::Message {
                index,
                message: Box::new(message.clone()),
            });
        }
    }
    fn emit_compaction(&self, active: &mut Active, id: String, state: CompactionState) {
        if let Some((_, existing)) = active
            .compactions
            .iter_mut()
            .find(|(existing_id, _)| *existing_id == id)
        {
            *existing = state.clone();
        } else {
            active.compactions.push((id.clone(), state.clone()));
        }
        self.emit(Event::Compaction { id, state });
    }
    pub async fn checkpoint(&self) -> Result<()> {
        let data = self.shared.data.lock().await;
        let active = data.as_ref().context("Initialize the agent first")?;
        active.store.save_created(&active.session).await
    }
    /// Foreground-only cancellation, used when steering into a replacement turn.
    pub async fn cancel_prompt(&self) -> Result<()> {
        self.cancel().await
    }
    /// Explicit aborts cancel generation while preserving background shell jobs.
    pub(crate) async fn abort_prompt(&self) -> Result<()> {
        self.cancel().await
    }
    /// Reserve a FIFO commit while locked, await durable acknowledgement without
    /// the session lock, then revalidate identity before touching live state.
    async fn checkpoint_locked<'a>(
        &'a self,
        data: tokio::sync::MutexGuard<'a, Option<Active>>,
    ) -> Result<tokio::sync::MutexGuard<'a, Option<Active>>> {
        let active = data.as_ref().context("Agent unavailable")?;
        let id = active.session.id.clone();
        let receipt = active.store.checkpoint(&active.session);
        drop(data);
        receipt.wait().await?;
        let data = self.shared.data.lock().await;
        ensure!(
            data.as_ref().is_some_and(|active| active.session.id == id),
            "Session replaced during checkpoint; stale continuation rejected"
        );
        Ok(data)
    }

    pub async fn history(&self) -> Result<Vec<Message>> {
        let data = self.shared.data.lock().await;
        Ok(data
            .as_ref()
            .context("Initialize the agent first")?
            .session
            .messages
            .iter()
            .cloned()
            .collect())
    }
    /// Atomically subscribes to transcript events and snapshots the messages they
    /// describe.
    ///
    /// Events published before the snapshot are already part of it and are never
    /// delivered by the returned receiver; later events are. Publishing happens
    /// under the session lock, which keeps the subscription and the snapshot on
    /// the same side of every update, so a transport that fell behind can replay
    /// the snapshot and then follow this receiver without repeating or skipping
    /// an update.
    pub(crate) async fn transcript(&self) -> Result<(broadcast::Receiver<Event>, Transcript)> {
        let data = self.shared.data.lock().await;
        let active = data.as_ref().context("Initialize the agent first")?;
        let events = self.subscribe_events();
        Ok((
            events,
            Transcript {
                messages: active.session.messages.iter().cloned().collect(),
                compactions: active.compactions.clone(),
            },
        ))
    }
    pub(crate) async fn transcript_snapshot(&self) -> Result<Transcript> {
        let data = self.shared.data.lock().await;
        let active = data.as_ref().context("Initialize the agent first")?;
        Ok(Transcript {
            messages: active.session.messages.iter().cloned().collect(),
            compactions: active.compactions.clone(),
        })
    }
    /// Foreground job progress. Unlike [`Service::subscribe_events`] this cannot
    /// drop the terminal status, so transports end a turn from it.
    pub(crate) async fn job_state(&self) -> Result<watch::Receiver<JobState>> {
        let data = self.shared.data.lock().await;
        Ok(data
            .as_ref()
            .context("Initialize the agent first")?
            .job_state
            .clone())
    }
    /// Exit must not wait for a session lock held by stalled I/O. The caller
    /// can fall back to its last state snapshot when the lock is unavailable.
    pub(crate) fn try_resume_session_id(
        &self,
    ) -> Result<Option<String>, tokio::sync::TryLockError> {
        let data = self.shared.data.try_lock()?;
        Ok(data.as_ref().and_then(|active| {
            active
                .session
                .messages
                .iter()
                .any(|message| message.role == "user")
                .then(|| active.session.id.clone())
        }))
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
    fn task_changed(&self) {
        mcp::changed(&self.shared.task_changes);
        self.changed();
    }
    pub async fn state(&self) -> Result<AgentState> {
        self.state_since(None).await
    }
    pub(crate) async fn state_since(&self, since: Option<(&str, u64)>) -> Result<AgentState> {
        let started = Instant::now();
        loop {
            // Stamp the snapshot before collecting asynchronous components. A
            // later notification must not be swallowed by UI revision deduplication.
            let revision = *self.shared.changes.borrow();
            let session_id = {
                let data = self.shared.data.lock().await;
                let active = data.as_ref().context("Initialize the agent first")?;
                active.session.id.clone()
            };
            let background_tasks = self.background_summaries().await?;
            let data = self.shared.data.lock().await;
            let active = data.as_ref().context("Initialize the agent first")?;
            if active.session.id != session_id {
                continue;
            }
            let since = since
                .filter(|(id, _)| *id == active.session.id)
                .map(|(_, revision)| revision);
            let (items_revision, items_patch_from, items) =
                active.session.projected(&active.retry_notices, since);
            let state = AgentState {
                background_tasks,
                session_id: active.session.id.clone(),
                session_title: active.session.title(),
                cwd: active.session.cwd.clone(),
                restored_input: active.session.restored_input.clone(),
                revision,
                busy: active.busy,
                items,
                items_revision,
                items_patch_from,
                model_name: active.selection.model.name.clone(),
                thinking_level: active.selection.thinking.clone(),
                thinking_label: active
                    .selection
                    .model
                    .thinking_label(&active.selection.thinking)
                    .into(),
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
                    .map(|pending| pending.request.clone()),
                full_access: active.permissions.sandbox.full_access(),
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
                skills: active
                    .skills
                    .entries
                    .iter()
                    .map(|skill| PromptCommand {
                        name: format!("{}{}", skills::COMMAND, skill.name),
                        description: skill.description.clone(),
                        argument_hint: None,
                    })
                    .collect(),
            };
            log(
                Level::Debug,
                "State projected",
                json!({"durationMs":started.elapsed().as_millis(),"messages":active.session.messages.len(),"items":state.items.len(),"tasks":state.background_tasks.len()}),
            );
            return Ok(state);
        }
    }
    // The same typed boundary is used by the in-process TUI and ACP adapter.
    pub async fn execute(&self, operation: Operation) -> Result<Response> {
        operation.validate()?;
        self.shared
            .processes
            .clone()
            .scope(self.execute_inner(operation))
            .await
    }

    async fn execute_inner(&self, operation: Operation) -> Result<Response> {
        ensure!(
            !self.shared.closing.load(Ordering::Relaxed),
            "Core is shutting down"
        );
        if matches!(operation, Operation::State) {
            return Ok(Response::State(Box::new(self.state().await?)));
        }
        if matches!(operation, Operation::ListSessions) {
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
        if matches!(
            operation,
            Operation::Reload
                | Operation::SetModel(_)
                | Operation::SetThinking(_)
                | Operation::SetPermissionMode(_)
        ) {
            let guard = self
                .shared
                .operations
                .clone()
                .try_lock_owned()
                .context("Wait for the active operation to finish")?;
            let service = self.clone();
            // The commit owns the operation lock even if an external client disconnects.
            // Shutdown waits for it; dropping the caller cannot interrupt a
            // durable selection commit or leave MCP half replaced.
            return tokio::spawn(self.shared.processes.clone().scope(async move {
                let _operation = guard;
                match operation {
                    Operation::Reload => service.reload().await?,
                    Operation::SetModel(id) => service.set_model(&id).await?,
                    Operation::SetThinking(level) => service.set_thinking(&level).await?,
                    Operation::SetPermissionMode(mode) => service.set_permission_mode(mode).await?,
                    _ => unreachable!(),
                }
                Ok(Response::State(Box::new(service.state().await?)))
            }))
            .await
            .context("Configuration operation task failed")?;
        }
        let _operation = self
            .shared
            .operations
            .try_lock()
            .context("Wait for the active operation to finish")?;
        let steering = matches!(operation, Operation::Steer(_));
        match operation {
            Operation::Initialize { resume } => self.initialize(resume, None).await?,
            Operation::InitializeSession(id) => self.initialize(true, Some(&id)).await?,
            Operation::Prompt(text) | Operation::Steer(text) => {
                if steering {
                    // Hold the operation lock across cancellation and restart. The old
                    // job repairs interrupted tool calls and saves before the new turn.
                    self.cancel().await?;
                }
                self.start_job(Job::Prompt(Prompt::text(text))).await?
            }
            Operation::PromptContent(prompt) => self.start_job(Job::Prompt(prompt)).await?,
            Operation::Compact => self.start_job(Job::Compact).await?,
            Operation::Cancel => self.abort_prompt().await?,
            Operation::CancelTask(id) => {
                self.stop_activity(&id).await?;
            }
            Operation::StopBackground(id) => {
                self.background_tool(
                    "stop_background",
                    json!({"id":id}),
                    &CancellationToken::new(),
                )
                .await?;
            }
            Operation::Rewind { index } => self.rewind(index).await?,
            Operation::NewSession => self.replace(None).await?,
            Operation::DeleteSession(id) => {
                self.delete_session(&id).await?;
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
            Operation::ResumeSession(id) => self.replace(Some(&id)).await?,
            Operation::CycleModel => self.cycle_model().await?,
            Operation::CycleThinking => self.cycle_thinking().await?,
            Operation::ToggleFullAccess => self.toggle_full_access().await?,
            Operation::RespondPermission {
                id,
                decision,
                reason,
            } => self.respond(&id, decision, reason).await?,
            Operation::SetMcpEnabled { server, enabled } => {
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
                active.mcp.set_enabled(&server, enabled).await?;
            }
            Operation::DiscoverMcp(server) => {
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
                active.mcp.discover(&server)?;
            }
            Operation::State
            | Operation::ListSessions
            | Operation::Reload
            | Operation::SetModel(_)
            | Operation::SetThinking(_)
            | Operation::SetPermissionMode(_) => unreachable!(),
        }
        Ok(Response::State(Box::new(self.state().await?)))
    }
    async fn initialize(&self, resume: bool, id: Option<&str>) -> Result<()> {
        ensure!(
            self.shared.data.lock().await.is_none(),
            "Agent is already initialized"
        );
        let (config, models) = config::load(&self.shared.home).await?;
        let mut selection = models.default_selection(&config)?;
        let owner = worktree::owner(&self.shared.home, &self.shared.cwd).await?;
        let store = Store::new(&self.shared.home, &owner).with_shutdown(self.shared.exit.clone());
        let mut session = if resume { store.load(id).await? } else { None }
            .unwrap_or_else(|| Session::new(&self.shared.cwd, &selection, String::new()));
        session.owner = owner.to_string_lossy().into_owned();
        selection = restored_selection(&config, &models, &session)?;
        session.select(&selection);
        let (mcp, directory_error, skills) = self.prepare_environment(&mut session).await?;
        mcp.restore_declarations(&session.current_tools())?;
        session.sync_tools(available_tools(&config, &mcp)?);
        let permissions =
            SessionPermissions::new(Path::new(&session.cwd), &config.sandbox.writable_roots)?;
        for update in permissions.runtime_context_updates(&session) {
            session.sync_runtime_context(update);
        }
        if resume {
            store.save(&session).await?;
        }
        let prompts = prompts::load(&self.shared.home, Path::new(&session.cwd)).await?;
        let mut data = self.shared.data.lock().await;
        *data = Some(Active {
            config,
            models,
            prompts,
            skills,
            selection,
            session,
            store,
            mcp,
            busy: false,
            error: None,
            retry_notices: Vec::new(),
            compactions: Vec::new(),
            permissions,
            cancel: CancellationToken::new(),
            job: None,
            job_state: watch::channel(JobState::Idle).1,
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
        ensure!(
            !self.shared.closing.load(Ordering::Relaxed),
            "Core is shutting down"
        );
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
            Job::Prompt(prompt) if worktree::requirement(&prompt.text).is_some() => {
                ensure!(
                    !worktree::requirement(&prompt.text)
                        .unwrap()
                        .trim()
                        .is_empty(),
                    "Missing requirement description after /worktree"
                );
                Some(prompt.text.clone())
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
        let message = match job {
            Job::Prompt(prompt) => {
                ensure!(
                    !prompt.text.trim().is_empty() || !prompt.attachments.is_empty(),
                    "Prompt text is empty"
                );
                if worktree_input.is_some() {
                    None
                } else {
                    // Skills load their instructions and prompt templates expand
                    // before their text enters the agent. A skill nobody
                    // installed still reaches the model, told that it is missing.
                    let expanded = match active.skills.expand(&prompt.text) {
                        Some(body) => Some(body),
                        None => prompts::expand(&active.prompts, &prompt.text),
                    };
                    let body = expanded.as_deref().unwrap_or(&prompt.text);
                    ensure!(
                        !body.trim().is_empty() || !prompt.attachments.is_empty(),
                        "Prompt expands to empty text"
                    );
                    let mut message = Message::user(body.to_owned());
                    message.images = prompt.attachments;
                    if let Some(display_text) = prompt.display_text {
                        message.display_text = Some(display_text);
                    } else if expanded.is_some() {
                        message.display_text = Some(prompt.text);
                    }
                    Some(message)
                }
            }
            Job::Compact => {
                ensure!(
                    !active.session.messages.is_empty(),
                    "No conversation to compact"
                );
                None
            }
        };
        // Keep the current mode and tool catalog ahead of a prompt. Before any
        // conversation exists, catalog changes update the initial baseline;
        // later changes append at this boundary before the new user message.
        let previous_input = active.session.restored_input.clone();
        let messages_before = active.session.messages.len();
        let runtime_context_before = active.session.runtime_context.clone();
        let initial_mcp_catalog_before = active.session.initial_mcp_catalog.clone();
        let initial_tools_before = active.session.initial_tools.clone();
        let context_changes_before = active.session.context_changes.len();
        active.sync_runtime_context();
        if worktree_input.is_none()
            && let Err(error) = sync_model_context(&mut active.session, &active.config, &active.mcp)
        {
            active.session.runtime_context = runtime_context_before;
            return Err(error);
        }
        if !manual_compaction {
            active.session.restored_input = None;
        }
        if let Some(ref input) = worktree_input {
            let mut notice = item(ItemKind::Notice, "Creating worktree".into());
            notice.status = Some("creatingWorktree".into());
            notice.started_at = Some(now());
            let notice_index = active.session.notices.len();
            active
                .session
                .notices
                .push((active.session.messages.len(), notice));
            active.session.worktree_attempt = Some(super::session::WorktreeAttempt {
                input: input.clone(),
                original_cwd: active.session.cwd.clone(),
                notice_index,
                ..Default::default()
            });
        } else if let Some(message) = message {
            active.session.messages.push(message);
        }
        active.session.select(&active.selection);
        if let Err(error) = active.store.save(&active.session).await {
            active.session.messages.truncate(messages_before);
            active.session.runtime_context = runtime_context_before;
            active.session.initial_mcp_catalog = initial_mcp_catalog_before;
            active.session.initial_tools = initial_tools_before;
            active
                .session
                .context_changes
                .truncate(context_changes_before);
            if worktree_input.is_some() {
                active.session.notices.pop();
                active.session.worktree_attempt = None;
            }
            active.session.restored_input = previous_input;
            return Err(error).context("Cannot save session before starting generation");
        }
        if first_prompt && worktree_input.is_none() {
            // The title only needs the first user message, so it starts with the turn.
            self.schedule_title(active).await;
        }
        if !manual_compaction && worktree_input.is_none() {
            let index = active.session.messages.len() - 1;
            self.emit_message(index, &active.session.messages[index]);
        }
        // Closing can race the awaited prompt checkpoint. Do not reset the
        // cancellation token and launch orphan work after a task was closed.
        ensure!(
            !self.shared.closing.load(Ordering::Relaxed),
            "Core is shutting down"
        );
        {
            let mut job_cancel = self.shared.job_cancel.lock().unwrap();
            active.busy = true;
            active.error = None;
            active.cancel = self.shared.exit.child_token();
            *job_cancel = active.cancel.clone();
        }
        let selection = active.selection.clone();
        let session_id = active.session.id.clone();
        let service = self.clone();
        let cancel = active.cancel.clone();
        let (done, state) = watch::channel(JobState::Running);
        active.job_state = state;
        let trace = json!({
            "sessionId": session_id,
            "generationId": uuid::Uuid::new_v4().to_string(),
        });
        // Construct before spawn so aborting an unpolled future also recovers.
        let mut completion_guard = JobCompletionGuard::new(service.clone(), done.clone());
        let job = tokio::spawn(self.shared.processes.clone().scope(logging::scope(trace, async move {
            let started = Instant::now();
            let started_at = now();
            use futures_util::FutureExt;
            log(Level::Info, "Generation started", json!({
                "provider":selection.provider,"model":selection.model.id,
                "thinking":selection.thinking,"manualCompaction":manual_compaction,
            }));
            let result = std::panic::AssertUnwindSafe(async {
                if let Some(input) = worktree_input {
                    service.stop_background().await?;
                    service.create_worktree(&input, &cancel).await?;
                }
                service.run_job(selection, manual_compaction, &cancel).await
            })
            .catch_unwind()
            .await
            .unwrap_or_else(|_| Err(anyhow::anyhow!("Generation task panicked")));
            let mut failure_stage = result.as_ref().err().map(|_| "run");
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
                    log(
                        Level::Warn,
                        "Generation failed",
                        json!({"error":model::error_for_log(error)}),
                    );
                    active.error = Some(model::error_for_user(error));
                }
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
                    && active
                        .session
                        .messages
                        .last()
                        .is_some_and(|message| message.role == "user")
                    && let Some(message) = active.session.messages.last_mut()
                {
                    message.finished_at = Some(finished_at);
                }
                for index in 0..active.session.messages.len() {
                    if active.session.messages[index].role != "user"
                        && active.session.messages[index].finished_at.is_none()
                    {
                        let message = &mut active.session.messages[index];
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
                // A mode change during the final stream with no following tool
                // call still needs a model-visible notice at the end of the turn.
                active.sync_runtime_context();
                for (_, notice) in &mut active.session.notices {
                    if notice.status.as_deref() == Some("compacting") {
                        notice.status = Some("compactionError".into());
                        notice.text = "Context compaction interrupted".into();
                        notice.finished_at = Some(finished_at);
                    }
                }
                let interrupted: Vec<String> = active
                    .compactions
                    .iter()
                    .filter(|(_, state)| matches!(state, CompactionState::Started))
                    .map(|(id, _)| id.clone())
                    .collect();
                for id in interrupted {
                    service.emit_compaction(
                        active,
                        id,
                        CompactionState::Failed {
                            error: "Context compaction interrupted".into(),
                        },
                    );
                }
                if !manual_compaction && result.is_ok() && !cancel.is_cancelled() {
                    let mut worked = item(ItemKind::Notice, "Worked for".into());
                    worked.status = Some("worked".into());
                    worked.started_at = Some(started_at);
                    worked.finished_at = Some(finished_at.max(started_at));
                    active.session.notices.push((active.session.messages.len(), worked));
                }
                active.session.select(&active.selection);
                let final_save = (!service.shared.exit.is_cancelled())
                    .then(|| active.store.checkpoint(&active.session));
                drop(data);
                if let Some(receipt) = final_save
                    && let Err(error) = receipt.wait().await
                {
                    failure_stage = Some("persistence");
                    log(Level::Warn, "Generation final checkpoint failed", json!({"error":logging::error(&error)}));
                    if let Some(active) = service.shared.data.lock().await.as_mut()
                        && active.session.id == session_id
                    {
                        active.error = Some(format!("Cannot save session: {error}"));
                    }
                }
            } else {
                drop(data);
            }
            service.clear_generation_permission().await;
            {
                let mut data = service.shared.data.lock().await;
                let outcome = match data.as_mut() {
                    Some(active) => {
                        active.busy = false;
                        TurnOutcome {
                            cancelled: cancel.is_cancelled(),
                            error: active.error.clone(),
                        }
                    }
                    None => TurnOutcome {
                        cancelled: true,
                        error: None,
                    },
                };
                // Publish under the session lock: a watcher that sees the outcome
                // also sees the final transcript it should reconcile against.
                let _ = done.send(JobState::Finished(outcome));
            }
            completion_guard.disarm();
            service.task_changed();
            log(
                Level::Info,
                "Generation finished",
                json!({"durationMs":started.elapsed().as_millis(),"cancelled":cancel.is_cancelled(),"manualCompaction":manual_compaction,
                    "outcome": if cancel.is_cancelled() { "cancelled" } else if failure_stage.is_some() { "failed" } else { "succeeded" },
                    "failureStage":failure_stage}),
            );
        })));
        active.job = Some(job);
        self.changed();
        Ok(())
    }
    async fn cancel(&self) -> Result<()> {
        // Signal immediately, even while the job holds the session lock to save a checkpoint.
        self.shared.job_cancel.lock().unwrap().cancel();
        let mut state = {
            let mut data = self.shared.data.lock().await;
            let active = data.as_mut().context("Initialize the agent first")?;
            active.cancel.cancel();
            active.permissions.pending = None;
            active.job_state.clone()
        };
        // Keep the join handle owned by core while waiting. Dropping an HTTP/UI
        // cancellation future must not detach the task before shutdown can await it.
        let _ = state
            .wait_for(|state| !matches!(state, JobState::Running))
            .await;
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
        self.stop_background().await?;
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
        active.compactions.clear();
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
        ensure!(
            !self
                .shared
                .data
                .lock()
                .await
                .as_ref()
                .context("Initialize the agent first")?
                .busy,
            "Wait for the active operation to finish"
        );
        self.stop_background().await?;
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
        let (manager, directory_error, skills) = self.prepare_environment(&mut next).await?;
        let prompts = prompts::load(&self.shared.home, Path::new(&next.cwd)).await?;
        manager.restore_declarations(&next.current_tools())?;
        next.sync_tools(available_tools(&active.config, &manager)?);
        let permissions =
            SessionPermissions::new(Path::new(&next.cwd), &active.config.sandbox.writable_roots)?;
        for update in permissions.runtime_context_updates(&next) {
            next.sync_runtime_context(update);
        }
        if id.is_some() {
            active.store.save(&next).await?;
        }
        active.mcp.close().await;
        active.mcp = manager;
        active.session = next;
        active.retry_notices.clear();
        active.compactions.clear();
        active.prompts = prompts;
        active.skills = skills;
        active.selection = selection;
        active.permissions = permissions;
        active.error = None;
        active.directory_error = directory_error;
        if id.is_some() {
            self.schedule_title(active).await;
        }
        self.settings_changed();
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
        let (config, models) = config::reload(&self.shared.home).await?;
        let writable_roots =
            crate::core::sandbox::Sandbox::resolve_writable_roots(&config.sandbox.writable_roots)?;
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
        let skills = skills::load(&self.shared.home, &cwd).await;
        log_skill_warnings(&skills);
        let instructions = instructions(&self.shared.home, &cwd, &skills).await?;
        let prompts = prompts::load(&self.shared.home, &cwd).await?;
        let manager = Manager::load_with_servers(
            &self.shared.home,
            &cwd,
            self.shared.changes.clone(),
            &self.shared.client_servers,
        )
        .await?;
        self.stop_background().await?;
        let mut data = self.shared.data.lock().await;
        let active = data.as_mut().context("Initialize the agent first")?;
        ensure!(!active.busy, "Wait for the active operation to finish");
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
        active
            .permissions
            .sandbox
            .replace_writable_roots(writable_roots);
        active.config = config;
        active.models = models;
        active.prompts = prompts;
        active.skills = skills;
        active.selection = selection;
        active.mcp = manager;
        // A newly enabled auxiliary model can title a session whose first user message is already saved.
        self.schedule_title(active).await;
        self.settings_changed();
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
        let choices = settings::model_choices(active)?;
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
        self.settings_changed();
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
        self.settings_changed();
        Ok(())
    }
    // UI exit abandons unsaved state. Signal without async locks: a request may
    // hold them while its blocking writer or a remote operation is stalled.
    pub(crate) fn request_exit(&self) {
        self.shared.closing.store(true, Ordering::Relaxed);
        self.shared.exit.cancel();
        self.shared.titles.cancel();
        self.shared.job_cancel.lock().unwrap().cancel();
        self.shared.background.cancel_all(true);
    }

    pub(crate) fn force_exit(&self) {
        self.request_exit();
        self.shared.processes.terminate();
    }

    pub async fn close(&self) -> Result<()> {
        self.shared.closing.store(true, Ordering::Relaxed);
        self.shared.titles.cancel();
        let _operation = self.shared.operations.lock().await;
        let result = if self.shared.data.lock().await.is_some() {
            let result = self.cancel().await;
            let background = self.stop_background().await;
            let manager = {
                let data = self.shared.data.lock().await;
                data.as_ref().unwrap().mcp.clone()
            };
            manager.close().await;
            result.and(background)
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

fn available_tools(config: &Config, manager: &Manager) -> Result<Vec<registry::Declaration>> {
    let mut declarations = tools::definitions();
    if config.search.is_some() {
        declarations.extend(super::web::definitions());
    }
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
// directory error. The skill catalog cannot make a read fail, so the probe
// stays on the instruction files and leaves skill discovery to the caller.
async fn usable_directory(home: &Path, cwd: &Path) -> bool {
    let Ok(identity) = worktree::origin_identity(home, cwd).await else {
        return false;
    };
    worktree::available(cwd, identity.as_deref()).await.is_ok()
        && instruction_sections(home, cwd).await.is_ok()
}
/// The `AGENTS.md` sections of the instruction block.
async fn instruction_sections(home: &Path, cwd: &Path) -> Result<Vec<String>> {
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
    Ok(sections)
}
/// Instructions for one working directory. The catalog comes from the discovery
/// that also produced the `/skill:` commands, so the prompt and the commands
/// can never advertise different skills.
async fn instructions(home: &Path, cwd: &Path, skills: &Discovery) -> Result<String> {
    let mut sections = instruction_sections(home, cwd).await?;
    // Skills ride along with the instructions so every historical prompt
    // projection carries the catalog that was live at its boundary.
    let catalog = skills.catalog();
    if !catalog.is_empty() {
        sections.push(catalog);
    }
    Ok(sections.join("\n\n"))
}

/// Discovery problems never block loading, but the user should see them.
fn log_skill_warnings(discovery: &Discovery) {
    for warning in &discovery.warnings {
        log(Level::Warn, "Skill discovery", json!({"warning": warning}));
    }
}

#[cfg(test)]
mod worker_tests {
    use super::*;
    use crate::{core::session::ToolCall, runtime::run_worker, ui::Command};
    use tokio::sync::mpsc;

    #[tokio::test]
    async fn web_tools_follow_search_configuration_and_session_catalog_changes() {
        let home = crate::core::test_support::configured_home();
        let service = Service::new(home.path().into(), home.path().into()).unwrap();
        service.call("agent.initialize", json!({})).await.unwrap();
        {
            let mut data = service.shared.data.lock().await;
            let active = data.as_mut().unwrap();
            assert!(
                !active
                    .session
                    .current_tools()
                    .iter()
                    .any(|tool| super::super::web::is_tool(&tool.name))
            );
            active
                .session
                .messages
                .push(Message::user("enable search".into()));
            active.config.search = Some(super::super::config::SearchConfig {
                base_url: "http://127.0.0.1:8080".into(),
                api_key: None,
            });
            assert!(sync_model_context(&mut active.session, &active.config, &active.mcp).unwrap());
            let changes = active.session.context_changes.len();
            assert!(!sync_model_context(&mut active.session, &active.config, &active.mcp).unwrap());
            assert_eq!(active.session.context_changes.len(), changes);
            let tools = active.session.current_tools();
            for name in ["web_search", "web_fetch"] {
                assert_eq!(tools.iter().filter(|tool| tool.name == name && tool.target == registry::Target::Builtin).count(), 1);
            }
            active
                .session
                .messages
                .push(Message::user("disable search".into()));
            active.config.search = None;
            assert!(sync_model_context(&mut active.session, &active.config, &active.mcp).unwrap());
            assert!(!sync_model_context(&mut active.session, &active.config, &active.mcp).unwrap());
            assert!(
                !active
                    .session
                    .current_tools()
                    .iter()
                    .any(|tool| super::super::web::is_tool(&tool.name))
            );
            assert!(
                active
                    .session
                    .tools_at(1)
                    .iter()
                    .any(|tool| tool.name == "web_search")
            );
        }
        service.close().await.unwrap();
    }

    #[tokio::test]
    async fn web_tools_dispatch_natively_and_reject_disabled_calls() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let app = axum::Router::new()
            .route(
                "/search",
                axum::routing::get(|| async {
                    axum::Json(
                        json!({"results":[{"title":"Native search", "url":"https://example.com"}]}),
                    )
                }),
            )
            .route("/page", axum::routing::get(|| async { "Local page" }));
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let home = crate::core::test_support::configured_home();
        let service = Service::new(home.path().into(), home.path().into()).unwrap();
        service.call("agent.initialize", json!({})).await.unwrap();
        for (enabled, name, args, expected, is_error) in [
            (
                true,
                "web_search",
                json!({"query":"Rust"}),
                "Native search",
                false,
            ),
            (
                true,
                "web_fetch",
                json!({"url":format!("{endpoint}/page")}),
                "Local page",
                false,
            ),
            (
                false,
                "web_search",
                json!({"query":"Rust"}),
                "Web tools are disabled",
                true,
            ),
        ] {
            let call = ToolCall {
                id: uuid::Uuid::new_v4().to_string(),
                name: name.into(),
                arguments: args.to_string(),
            };
            let (config, manager, model) = {
                let mut data = service.shared.data.lock().await;
                let active = data.as_mut().unwrap();
                active.config.search = enabled.then(|| super::super::config::SearchConfig {
                    base_url: endpoint.clone(),
                    api_key: None,
                });
                let mut message = Message::assistant();
                message.calls.push(call.clone());
                active.session.messages.push(message);
                (
                    active.config.clone(),
                    active.mcp.clone(),
                    active.selection.model.clone(),
                )
            };
            service
                .execute_tools(
                    vec![call],
                    &config,
                    &manager,
                    &CancellationToken::new(),
                    &model,
                )
                .await
                .unwrap();
            let data = service.shared.data.lock().await;
            let message = data.as_ref().unwrap().session.messages.last().unwrap();
            assert_eq!(message.tool_name, name);
            assert_eq!(message.is_error, is_error);
            assert!(message.text.contains(expected), "{}", message.text);
        }
        service.close().await.unwrap();
        server.abort();
    }

    #[tokio::test]
    async fn protocol_events_preserve_order_and_report_lag_explicitly() {
        let home = tempfile::tempdir().unwrap();
        let service = Service::new(home.path().into(), home.path().into()).unwrap();
        let mut events = service.subscribe_events();
        let content = |index: usize, text: &str| Event::Content {
            index,
            attempt: "attempt".into(),
            text: text.into(),
            reasoning: String::new(),
            replace: false,
        };
        for index in 0..2 {
            let _data = service.shared.data.lock().await;
            service.emit(content(index, &index.to_string()));
            service.changed();
        }
        for index in 0..2 {
            assert!(
                matches!(events.recv().await.unwrap(), Event::Content { text, .. } if text == index.to_string())
            );
        }
        {
            let _data = service.shared.data.lock().await;
            for _ in 0..1025 {
                service.emit(content(0, ""));
            }
        }
        assert!(matches!(
            events.recv().await,
            Err(broadcast::error::RecvError::Lagged(1))
        ));
    }

    #[tokio::test]
    async fn transcript_snapshot_leaves_no_duplicate_events_queued() {
        let home = crate::core::test_support::configured_home();
        let service = Service::new(home.path().into(), home.path().into()).unwrap();
        service.call("agent.initialize", json!({})).await.unwrap();
        // Publish an update the way generation does: mutate and emit under the
        // session lock.
        {
            let mut data = service.shared.data.lock().await;
            let active = data.as_mut().unwrap();
            active.session.messages.push(Message::assistant());
            active.session.messages[0].text = "hello".into();
            service.emit(Event::Content {
                index: 0,
                attempt: "attempt".into(),
                text: "hello".into(),
                reasoning: String::new(),
                replace: false,
            });
        }

        let (mut events, snapshot) = service.transcript().await.unwrap();
        assert_eq!(snapshot.messages[0].text, "hello");
        // The snapshot already contains the update, so the receiver that starts
        // with it must not deliver it again.
        assert!(matches!(
            events.try_recv(),
            Err(broadcast::error::TryRecvError::Empty)
        ));

        {
            let _data = service.shared.data.lock().await;
            service.emit(Event::Content {
                index: 0,
                attempt: "attempt".into(),
                text: " world".into(),
                reasoning: String::new(),
                replace: false,
            });
        }
        assert!(matches!(
            events.try_recv(),
            Ok(Event::Content { text, .. }) if text == " world"
        ));
        service.close().await.unwrap();
    }

    #[tokio::test]
    async fn resume_hint_uses_current_session_without_waiting_for_its_lock() {
        let home = crate::core::test_support::configured_home();
        let service = Service::new(home.path().into(), home.path().into()).unwrap();
        assert_eq!(service.try_resume_session_id().unwrap(), None);
        service.call("agent.initialize", json!({})).await.unwrap();
        assert_eq!(service.try_resume_session_id().unwrap(), None);
        let id = {
            let mut data = service.shared.data.lock().await;
            assert!(service.try_resume_session_id().is_err());
            let active = data.as_mut().unwrap();
            active.session.messages.push(Message::user("hello".into()));
            active.session.id.clone()
        };
        assert_eq!(service.try_resume_session_id().unwrap(), Some(id));
        service.execute(Operation::NewSession).await.unwrap();
        assert_eq!(service.try_resume_session_id().unwrap(), None);
        service.close().await.unwrap();
    }

    #[tokio::test]
    async fn ui_exit_keeps_the_last_checkpoint_without_saving_unsaved_changes() {
        let home = crate::core::test_support::configured_home();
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
        let home = crate::core::test_support::configured_home();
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
        let home = crate::core::test_support::configured_home();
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
        target.messages = vec![Message::user("target".into())].into();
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

    #[tokio::test]
    async fn state_remains_nonblocking_while_checkpoint_waits_on_locked_session_file() {
        let home = crate::core::test_support::configured_home();
        let service = Service::new(home.path().to_path_buf(), home.path().to_path_buf()).unwrap();
        service.call("agent.initialize", json!({})).await.unwrap();

        let (session_id, lock_path) = {
            let mut data = service.shared.data.lock().await;
            let active = data.as_mut().unwrap();
            active
                .session
                .messages
                .push(Message::user("initial".into()));
            active.store.save(&active.session).await.unwrap();
            let base = active.store.snapshot_path_for_test(&active.session.id);
            (active.session.id.clone(), base.with_extension("lock"))
        };

        // Hold the OS file lock so the background FIFO session writer blocks in commit().
        let held_lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .unwrap();
        held_lock.lock().unwrap();

        let checkpoint_service = service.clone();
        let mut checkpoint_task = tokio::spawn(async move {
            let mut data = checkpoint_service.shared.data.lock().await;
            data.as_mut()
                .unwrap()
                .session
                .messages
                .push(Message::user("while-disk-stalled".into()));
            let _guard = checkpoint_service.checkpoint_locked(data).await?;
            anyhow::Ok(())
        });

        // Give the spawned task a brief moment to enqueue its checkpoint and drop `data`.
        tokio::time::sleep(Duration::from_millis(25)).await;
        assert!(
            !checkpoint_task.is_finished(),
            "checkpoint must still be waiting on the held OS file lock"
        );

        // `Service::state()` must NOT stall behind the blocked disk write.
        let snapshot = tokio::time::timeout(Duration::from_millis(250), service.state())
            .await
            .expect("Service::state() blocked behind session disk write")
            .unwrap();
        assert_eq!(snapshot.session_id, session_id);
        assert_eq!(snapshot.items.len(), 2);
        assert_eq!(snapshot.items[1].text, "while-disk-stalled");

        held_lock.unlock().unwrap();
        drop(held_lock);
        tokio::time::timeout(Duration::from_secs(5), &mut checkpoint_task)
            .await
            .expect("checkpoint did not finish after releasing OS file lock")
            .unwrap()
            .unwrap();

        let fresh_store = Store::new(home.path(), home.path());
        let persisted = fresh_store.load(Some(&session_id)).await.unwrap().unwrap();
        assert_eq!(persisted.messages.len(), 2);
        assert_eq!(persisted.messages[1].text, "while-disk-stalled");
    }
}
