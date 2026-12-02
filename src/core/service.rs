//! Transport-independent command boundary and foreground job/session lifecycle.
//! Domain modules share the session lock so durable checkpoints, replacements,
//! background title commits retain their ordering.
pub(crate) mod background;
mod compaction;
mod generation;
mod job;
mod lifecycle;
mod model_retry;
mod permissions;
mod runtime_context;
mod settings;
mod title_manager;
mod tool_coordinator;
mod worktree_service;

pub(crate) use self::job::{JobState, TurnOutcome};
use self::{
    job::{Job, JobSlot},
    lifecycle::{available_tools, instructions, log_skill_warnings, sync_model_context},
    permissions::SessionPermissions,
    title_manager::TitleManager,
};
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
    job: JobSlot,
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
            .context("New service instance is not unique")?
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
            .job
            .state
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
        match operation {
            Operation::State => return Ok(Response::State(Box::new(self.state().await?))),
            Operation::ListSessions => {
                let store = self.active_store().await?;
                return Ok(Response::Sessions(store.list().await?));
            }
            Operation::Reload
            | Operation::SetModel(_)
            | Operation::SetThinking(_)
            | Operation::SetPermissionMode(_) => {
                return self.execute_config_operation(operation).await;
            }
            _ => {}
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
                    json!({"id": id}),
                    &CancellationToken::new(),
                )
                .await?;
            }
            Operation::Rewind { index } => self.rewind(index).await?,
            Operation::NewSession => self.replace(None).await?,
            Operation::DeleteSession(id) => {
                self.delete_session(&id).await?;
                let store = self.active_store().await?;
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
                self.with_usable_mcp(|mcp| async move { mcp.set_enabled(&server, enabled).await })
                    .await?;
            }
            Operation::DiscoverMcp(server) => {
                self.with_usable_mcp(|mcp| async move { mcp.discover(&server) })
                    .await?;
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

    async fn active_store(&self) -> Result<Store> {
        Ok(self
            .shared
            .data
            .lock()
            .await
            .as_ref()
            .context("Initialize the agent first")?
            .store
            .clone())
    }

    async fn execute_config_operation(&self, operation: Operation) -> Result<Response> {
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
        tokio::spawn(self.shared.processes.clone().scope(async move {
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
        .context("Configuration operation task failed")?
    }

    async fn with_usable_mcp<F, Fut>(&self, action: F) -> Result<()>
    where
        F: FnOnce(Arc<Manager>) -> Fut,
        Fut: std::future::Future<Output = Result<()>>,
    {
        let mcp = {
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
            active.mcp.clone()
        };
        action(mcp).await
    }

    // UI exit abandons unsaved state. Signal without async locks: a request may
    // hold them while its blocking writer or a remote operation is stalled.
    pub(crate) fn request_exit(&self) {
        self.shared.closing.store(true, Ordering::Relaxed);
        self.shared.exit.cancel();
        self.shared.titles.cancel();
        self.shared
            .job_cancel
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cancel();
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
            let manager = self
                .shared
                .data
                .lock()
                .await
                .as_ref()
                .map(|active| active.mcp.clone());
            if let Some(manager) = manager {
                manager.close().await;
            }
            result.and(background)
        } else {
            Ok(())
        };
        self.shared.titles.join().await?;
        result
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
