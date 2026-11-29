//! ACP v1 is an external adapter; the engine and TUI retain domain types.
mod config;
mod permissions;
mod prompt;
mod updates;

use crate::core::{
    Event, JobState, Operation, PermissionDecision, PermissionPrompt, Service, Transcript,
    TurnOutcome, auth, mcp, session::Store,
};
use agent_client_protocol::{
    Agent, ByteStreams, Client, Error, ErrorCode,
    schema::ProtocolVersion,
    v1::{ConnectionTo, schema::*},
};
use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::{Mutex, broadcast, mpsc, watch};
use tokio_util::{
    compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt},
    sync::CancellationToken,
};
use updates::Updates;

type AcpResult<T> = std::result::Result<T, Error>;
struct Session {
    service: Service,
    servers: Value,
    turn: Mutex<()>,
    closed: AtomicBool,
    /// The client advertised `session.compaction` during initialize.
    compaction: bool,
    config: Arc<config::ConfigUpdates>,
    permissions: Mutex<Option<mpsc::UnboundedReceiver<PermissionPrompt>>>,
    permission_cancel: Mutex<CancellationToken>,
    updates: Mutex<Option<Arc<Mutex<Updates>>>>,
}
struct Server {
    home: PathBuf,
    initialized: AtomicBool,
    gate_reads: AtomicBool,
    compaction: AtomicBool,
    closing: CancellationToken,
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    // Includes sessions still initializing, so disconnect cannot orphan processes.
    services: Mutex<Vec<Service>>,
    setup: Mutex<()>,
}
fn domain_error(error: anyhow::Error) -> Error {
    internal(crate::core::model::error_for_user(&error))
}
/// Internal failures are not authentication challenges. ACP reserves `-32000`
/// for `auth_required` and clients turn that code into a sign-in prompt, so
/// every non-authentication failure is reported as an internal error.
fn internal(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::INTERNAL_ERROR.value(), message.into())
}
fn invalid(message: impl Into<String>) -> Error {
    Error::invalid_params().data(message.into())
}
fn raw(value: &impl serde::Serialize) -> AcpResult<Arc<serde_json::value::RawValue>> {
    serde_json::value::to_raw_value(value)
        .map(Arc::from)
        .map_err(|error| Error::internal_error().data(error.to_string()))
}
fn notify(cx: &ConnectionTo<Client>, id: &str, update: SessionUpdate) -> AcpResult<()> {
    cx.send_notification(SessionNotification::new(SessionId::new(id), update))
}
/// Sends the updates the client is missing relative to an authoritative
/// transcript snapshot. [`Updates`] drops everything it already delivered, so a
/// replay only sends real changes.
async fn catch_up(
    id: &str,
    cx: &ConnectionTo<Client>,
    updates: &Mutex<Updates>,
    transcript: &Transcript,
) -> AcpResult<()> {
    let batch = updates
        .lock()
        .await
        .replay(&transcript.messages, &transcript.compactions);
    for update in batch {
        notify(cx, id, update)?;
    }
    Ok(())
}
/// Reads the finished outcome out of a job-state value.
fn finished(state: &JobState) -> Option<TurnOutcome> {
    match state {
        JobState::Finished(outcome) => Some(outcome.clone()),
        JobState::Idle | JobState::Running => None,
    }
}
/// The next thing a turn's transport must do.
enum Step {
    /// Deliver one streamed transcript update.
    Forward(Event),
    /// The advisory stream dropped updates; re-anchor and replay the transcript.
    Lagged(u64),
    /// The foreground job finished with this outcome.
    Finished(TurnOutcome),
    /// The connection is closing; the turn is abandoned.
    Closing,
}
/// One turn's advisory event stream and the job that produces it.
///
/// The broadcast drops updates for a slow receiver, so a [`Step::Lagged`]
/// re-derives the transcript from session state instead of failing the turn.
/// The terminal status arrives on a watch that cannot lose it.
struct TurnStream {
    events: broadcast::Receiver<Event>,
    job: watch::Receiver<JobState>,
}
impl TurnStream {
    /// Replaces the receiver after a lag. The caller obtains the replacement
    /// together with the transcript snapshot that precedes it
    /// ([`Service::transcript`]), so replaying the snapshot and then following
    /// this stream covers every update exactly once.
    fn reanchor(&mut self, events: broadcast::Receiver<Event>) {
        self.events = events;
    }
    /// Awaits the next step. Queued events are preferred over the terminal
    /// status, so trailing updates still reach the client before the turn ends.
    async fn next(&mut self, closing: &CancellationToken) -> AcpResult<Step> {
        loop {
            // Closing wins over a backlog: shutdown must not wait behind queued
            // updates the client is about to lose anyway.
            if closing.is_cancelled() {
                return Ok(Step::Closing);
            }
            match self.events.try_recv() {
                Ok(event) => return Ok(Step::Forward(event)),
                Err(broadcast::error::TryRecvError::Lagged(skipped)) => {
                    return Ok(Step::Lagged(skipped));
                }
                Err(broadcast::error::TryRecvError::Closed) => {
                    return Err(internal(
                        "Session event stream closed before the turn finished",
                    ));
                }
                Err(broadcast::error::TryRecvError::Empty) => {}
            }
            if let Some(outcome) = finished(&self.job.borrow()) {
                return Ok(Step::Finished(outcome));
            }
            tokio::select! {
                biased;
                _ = closing.cancelled() => return Ok(Step::Closing),
                event = self.events.recv() => match event {
                    Ok(event) => return Ok(Step::Forward(event)),
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        return Ok(Step::Lagged(skipped));
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        return Err(internal("Session event stream closed before the turn finished"));
                    }
                },
                changed = self.job.changed() => {
                    // A finished job whose sender is gone still has its status;
                    // only a missing status is a failure.
                    if changed.is_err() && finished(&self.job.borrow()).is_none() {
                        return Err(internal("Generation status was dropped"));
                    }
                }
            }
        }
    }
}
fn client_servers(servers: &[McpServer]) -> AcpResult<BTreeMap<String, mcp::Definition>> {
    let mut definitions = BTreeMap::new();
    for server in servers {
        let (name, definition) = match server {
            McpServer::Stdio(server) => {
                if !server.command.is_absolute() {
                    return Err(invalid("MCP command must be absolute"));
                }
                (
                    server.name.clone(),
                    mcp::Definition {
                        command: Some(server.command.to_string_lossy().into()),
                        args: server.args.clone(),
                        env: server
                            .env
                            .iter()
                            .map(|v| (v.name.clone(), v.value.clone()))
                            .collect(),
                        ..Default::default()
                    },
                )
            }
            McpServer::Http(server) => (
                server.name.clone(),
                mcp::Definition {
                    url: Some(server.url.clone()),
                    headers: server
                        .headers
                        .iter()
                        .map(|v| (v.name.clone(), v.value.clone()))
                        .collect(),
                    transport: Some("http".into()),
                    ..Default::default()
                },
            ),
            _ => return Err(invalid("Unsupported MCP transport")),
        };
        if name.is_empty() {
            return Err(invalid("MCP server name must not be empty"));
        }
        // ACP names are human-readable; the engine uses safe model tool aliases.
        let (name, definition) = if name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            (name, definition)
        } else {
            let digest = crate::core::digest_hex(name.as_bytes());
            (
                format!("acp_{}", &digest[..20]),
                mcp::Definition {
                    description: Some(format!("ACP server: {name}")),
                    ..definition
                },
            )
        };
        if definitions.insert(name, definition).is_some() {
            return Err(invalid("Duplicate MCP server name"));
        }
    }
    Ok(definitions)
}
async fn working_directory(cwd: &Path) -> AcpResult<PathBuf> {
    if !cwd.is_absolute() {
        return Err(invalid("cwd must be absolute"));
    }
    let cwd = tokio::fs::canonicalize(cwd)
        .await
        .map_err(|error| invalid(error.to_string()))?;
    if !cwd.is_dir() {
        return Err(invalid("cwd must be a directory"));
    }
    Ok(cwd)
}
impl Server {
    fn new(home: PathBuf) -> Self {
        Self {
            home,
            initialized: AtomicBool::new(false),
            gate_reads: AtomicBool::new(false),
            compaction: AtomicBool::new(false),
            closing: CancellationToken::new(),
            sessions: Mutex::new(HashMap::new()),
            services: Mutex::new(vec![]),
            setup: Mutex::new(()),
        }
    }
    fn ready(&self) -> AcpResult<()> {
        if !self.initialized.load(Ordering::Acquire) {
            return Err(Error::invalid_request().data("initialize must complete first"));
        }
        if self.closing.is_cancelled() {
            return Err(internal("Agent is shutting down"));
        }
        Ok(())
    }
    async fn session(&self, id: &SessionId) -> AcpResult<Arc<Session>> {
        self.ready()?;
        self.sessions
            .lock()
            .await
            .get(&id.to_string())
            .cloned()
            .filter(|session| !session.closed.load(Ordering::Acquire))
            .ok_or_else(|| invalid("Unknown or closed session"))
    }
    async fn setup_session(
        &self,
        cwd: PathBuf,
        servers: Vec<McpServer>,
        load: Option<String>,
    ) -> AcpResult<Arc<Session>> {
        self.ready()?;
        let _setup = self.setup.lock().await;
        let cwd = working_directory(&cwd).await?;
        let definitions = client_servers(&servers)?;
        let encoded = serde_json::to_value(&definitions).map_err(|e| invalid(e.to_string()))?;
        if let Some(id) = &load {
            uuid::Uuid::parse_str(id).map_err(|_| invalid("Invalid session ID"))?;
            let existing = self.sessions.lock().await.get(id).cloned();
            if let Some(session) = existing {
                let current = session.service.state().await.map_err(domain_error)?;
                if working_directory(Path::new(&current.cwd)).await? != cwd
                    || session.servers != encoded
                {
                    return Err(invalid(
                        "Close the session before changing its working directory or MCP servers",
                    ));
                }
                return Ok(session);
            }
        }
        let (permission_sender, permission_receiver) = mpsc::unbounded_channel();
        let service =
            Service::with_mcp(self.home.clone(), cwd.clone(), definitions).map_err(domain_error)?;
        service.set_permission_gate(permission_sender);
        service.set_gate_reads(self.gate_reads.load(Ordering::Acquire));
        {
            let mut services = self.services.lock().await;
            self.ready()?;
            services.push(service.clone());
        }
        let result = async {
            service
                .execute(Operation::Initialize { resume: false })
                .await
                .map_err(domain_error)?;
            if let Some(id) = load {
                service
                    .execute(Operation::ResumeSession(id))
                    .await
                    .map_err(domain_error)?;
                let state = service.state().await.map_err(domain_error)?;
                if working_directory(Path::new(&state.cwd)).await? != cwd {
                    return Err(invalid("cwd does not match the saved session"));
                }
            }
            service.checkpoint().await.map_err(domain_error)?;
            // Attach client-provided servers to the session, retaining normal MCP lifecycle.
            for server in client_servers(&servers)?.keys() {
                service
                    .execute(Operation::DiscoverMcp(server.clone()))
                    .await
                    .map_err(domain_error)?;
            }
            self.ready()?;
            let id = service.state().await.map_err(domain_error)?.session_id;
            let session = Arc::new(Session {
                service: service.clone(),
                servers: encoded,
                turn: Mutex::new(()),
                closed: AtomicBool::new(false),
                compaction: self.compaction.load(Ordering::Acquire),
                config: Arc::new(config::ConfigUpdates::default()),
                permissions: Mutex::new(Some(permission_receiver)),
                permission_cancel: Mutex::new(CancellationToken::new()),
                updates: Mutex::new(None),
            });
            self.sessions.lock().await.insert(id, session.clone());
            Ok(session)
        }
        .await;
        if result.is_err() {
            let _ = service.close().await;
            self.services
                .lock()
                .await
                .retain(|registered| !registered.same_instance(&service));
        }
        result
    }
    fn start_permissions(
        &self,
        session: &Arc<Session>,
        cx: &ConnectionTo<Client>,
    ) -> AcpResult<()> {
        let Some(mut receiver) = session
            .permissions
            .try_lock()
            .map_err(|_| internal("Session is busy"))?
            .take()
        else {
            return Ok(());
        };
        let session = session.clone();
        let task_cx = cx.clone();
        let closing = self.closing.clone();
        cx.spawn(async move {
            let id = session
                .service
                .state()
                .await
                .map_err(domain_error)?
                .session_id;
            loop {
                let prompt = tokio::select! {
                    _ = closing.cancelled() => break,
                    prompt = receiver.recv() => match prompt {
                        Some(prompt) => prompt,
                        None => break,
                    },
                };
                let PermissionPrompt { request, respond } = prompt;
                let updates = session.updates.lock().await.clone();
                let call_id = match updates {
                    Some(updates) => updates.lock().await.call_id(&request.call_id),
                    None => request.call_id.clone(),
                };
                let cancel = session.permission_cancel.lock().await.clone();
                let decision = tokio::select! {
                    _ = cancel.cancelled() => PermissionDecision::Deny,
                    decision = permissions::request(&task_cx, &id, call_id, request) => {
                        decision.unwrap_or(PermissionDecision::Deny)
                    }
                };
                let _ = respond.send(decision);
            }
            Ok(())
        })?;
        Ok(())
    }
    async fn metadata(&self, session: &Session, cx: &ConnectionTo<Client>) -> AcpResult<()> {
        let state = session.service.state().await.map_err(domain_error)?;
        let mut meta = Meta::new();
        meta.insert("sparrow/state".into(), json!({"cwd":state.cwd,"modelName":state.model_name,"thinkingLevel":state.thinking_level,"busy":state.busy,"cacheHitRate":state.cache_hit_rate}));
        notify(
            cx,
            &state.session_id,
            SessionUpdate::SessionInfoUpdate(
                SessionInfoUpdate::new()
                    .title(state.session_title)
                    .meta(meta),
            ),
        )?;
        if let Some(used) = state.context_tokens {
            notify(
                cx,
                &state.session_id,
                SessionUpdate::UsageUpdate(UsageUpdate::new(used, state.context_window)),
            )?;
        }
        let commands = state
            .prompts
            .into_iter()
            .chain(state.skills)
            .map(|p| {
                AvailableCommand::new(p.name.trim_start_matches('/'), p.description).input(
                    p.argument_hint.map(|hint| {
                        AvailableCommandInput::Unstructured(UnstructuredCommandInput::new(hint))
                    }),
                )
            })
            .collect();
        notify(
            cx,
            &state.session_id,
            SessionUpdate::AvailableCommandsUpdate(AvailableCommandsUpdate::new(commands)),
        )?;
        self.config_options(session, cx).await?;
        Ok(())
    }
    async fn replay(&self, session: &Session, cx: &ConnectionTo<Client>) -> AcpResult<()> {
        let _turn = session
            .turn
            .try_lock()
            .map_err(|_| internal("Session is busy"))?;
        let id = session
            .service
            .state()
            .await
            .map_err(domain_error)?
            .session_id;
        let mut updates = Updates::default();
        for (index, message) in session
            .service
            .history()
            .await
            .map_err(domain_error)?
            .iter()
            .enumerate()
        {
            for update in updates.message(index, message) {
                notify(cx, &id, update)?;
            }
        }
        self.metadata(session, cx).await
    }
    async fn turn(
        &self,
        session: Arc<Session>,
        id: String,
        operation: Operation,
        cx: ConnectionTo<Client>,
    ) -> AcpResult<PromptResponse> {
        let _turn = session
            .turn
            .try_lock()
            .map_err(|_| internal("Session already has an active turn"))?;
        self.run_turn(&session, id, operation, cx).await
    }
    async fn run_turn(
        &self,
        session: &Session,
        id: String,
        operation: Operation,
        cx: ConnectionTo<Client>,
    ) -> AcpResult<PromptResponse> {
        if session.closed.load(Ordering::Acquire) {
            return Err(invalid("Session is closed"));
        }
        let permission_cancel = CancellationToken::new();
        *session.permission_cancel.lock().await = permission_cancel.clone();
        // Seed and subscribe together so no update can be both seeded and
        // delivered as an event.
        let (events, transcript) = session.service.transcript().await.map_err(domain_error)?;
        let updates = Arc::new(Mutex::new(Updates::seed(
            &transcript.messages,
            &transcript.compactions,
            session.compaction,
        )));
        *session.updates.lock().await = Some(updates.clone());
        session
            .service
            .execute(operation)
            .await
            .map_err(domain_error)?;
        // `execute` installs this turn's job slot. Its watch keeps the outcome
        // even when the advisory event broadcast drops the end of the turn.
        let mut stream = TurnStream {
            events,
            job: session.service.job_state().await.map_err(domain_error)?,
        };
        let result = async {
            self.metadata(session, &cx).await?;
            loop {
                let outcome = match stream.next(&self.closing).await? {
                    Step::Forward(event) => {
                        let batch = updates.lock().await.event(&event);
                        for update in batch {
                            notify(&cx, &id, update)?;
                        }
                        continue;
                    }
                    Step::Lagged(skipped) => {
                        crate::logging::log(
                            crate::logging::Level::Warn,
                            "ACP turn event stream lagged",
                            json!({"sessionId":id,"skipped":skipped}),
                        );
                        // Re-anchor past the updates still queued behind the gap:
                        // the snapshot already contains them, so replaying the
                        // snapshot and then forwarding them again would duplicate
                        // text. Everything the new receiver delivers is newer
                        // than the snapshot, so the two never overlap.
                        let (events, transcript) =
                            session.service.transcript().await.map_err(domain_error)?;
                        stream.reanchor(events);
                        catch_up(&id, &cx, &updates, &transcript).await?;
                        continue;
                    }
                    Step::Closing => return Ok(PromptResponse::new(StopReason::Cancelled)),
                    Step::Finished(outcome) => outcome,
                };
                // The stream is advisory: reconcile the transcript before
                // reporting the outcome so in-place changes still arrive.
                let transcript = session
                    .service
                    .transcript_snapshot()
                    .await
                    .map_err(domain_error)?;
                catch_up(&id, &cx, &updates, &transcript).await?;
                self.metadata(session, &cx).await?;
                if outcome.cancelled {
                    return Ok(PromptResponse::new(StopReason::Cancelled));
                }
                if let Some(error) = outcome.error {
                    return Err(internal(error));
                }
                return Ok(PromptResponse::new(StopReason::EndTurn));
            }
        }
        .await;
        permission_cancel.cancel();
        if result.is_err() {
            let _ = session.service.cancel_prompt().await;
        }
        result
    }
    async fn handle(
        &self,
        request: ClientRequest,
        cx: ConnectionTo<Client>,
    ) -> AcpResult<AgentResponse> {
        match request {
            ClientRequest::InitializeRequest(request) => {
                if self.initialized.swap(true, Ordering::AcqRel) {
                    return Err(Error::invalid_request().data("Already initialized"));
                }
                let gate_reads = request
                    .client_capabilities
                    .meta
                    .as_ref()
                    .and_then(|meta| meta.get("sparrow"))
                    .and_then(|sparrow| sparrow.get("permissions"))
                    .and_then(|permissions| permissions.get("gateReads"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                self.gate_reads.store(gate_reads, Ordering::Release);
                let compaction = request
                    .client_capabilities
                    .session
                    .as_ref()
                    .is_some_and(|session| session.compaction.is_some());
                self.compaction.store(compaction, Ordering::Release);
                let capabilities = AgentCapabilities::new()
                    .load_session(true)
                    .prompt_capabilities(
                        PromptCapabilities::new()
                            .image(true)
                            .audio(true)
                            .embedded_context(true),
                    )
                    .mcp_capabilities(McpCapabilities::new().http(true))
                    .session_capabilities(
                        SessionCapabilities::new()
                            .list(SessionListCapabilities::new())
                            .delete(SessionDeleteCapabilities::new())
                            .resume(SessionResumeCapabilities::new())
                            .close(SessionCloseCapabilities::new()),
                    );
                let mut meta = Meta::new();
                meta.insert("sparrow/session".into(), json!({"version":1}));
                meta.insert(
                    "sparrow/permissions".into(),
                    json!({
                        "version": 1,
                        "modes": ["read_only", "workspace_write", "full_access"],
                        "gateReads": true
                    }),
                );
                meta.insert("sparrow/logFile".into(), json!(crate::logging::file_path()));
                Ok(AgentResponse::InitializeResponse(
                    InitializeResponse::new(ProtocolVersion::V1)
                        .agent_info(Implementation::new("sparrow", env!("CARGO_PKG_VERSION")))
                        .agent_capabilities(capabilities.meta(meta))
                        .auth_methods(vec![AuthMethod::Agent(AuthMethodAgent::new(
                            "chatgpt",
                            "ChatGPT device-code login",
                        ))]),
                ))
            }
            ClientRequest::AuthenticateRequest(request) => {
                self.ready()?;
                if request.method_id.to_string() != "chatgpt" {
                    return Err(invalid("Unknown authentication method"));
                }
                let (send, mut events) = mpsc::channel(8);
                let login = auth::login(
                    &self.home,
                    auth::LoginMethod::DeviceCode,
                    send,
                    self.closing.child_token(),
                );
                tokio::pin!(login);
                loop {
                    tokio::select! {
                        result = &mut login => { result.map_err(domain_error)?; break; }
                        Some(event) = events.recv() => {
                            if let auth::LoginEvent::DeviceCode { url, code } = event {
                                eprintln!("ChatGPT login: open {url} and enter {code}");
                            }
                        }
                    }
                }
                for session in self.sessions.lock().await.values() {
                    session.service.authentication_changed();
                }
                Ok(AgentResponse::AuthenticateResponse(
                    AuthenticateResponse::new(),
                ))
            }
            ClientRequest::NewSessionRequest(request) => {
                if !request.additional_directories.is_empty() {
                    return Err(invalid("Additional directories are unsupported"));
                }
                let session = self
                    .setup_session(request.cwd, request.mcp_servers, None)
                    .await?;
                self.start_permissions(&session, &cx)?;
                self.metadata(&session, &cx).await?;
                let id = session
                    .service
                    .state()
                    .await
                    .map_err(domain_error)?
                    .session_id;
                Ok(AgentResponse::NewSessionResponse(
                    NewSessionResponse::new(SessionId::new(id))
                        .config_options(self.config_options(&session, &cx).await?),
                ))
            }
            ClientRequest::LoadSessionRequest(request) => {
                if !request.additional_directories.is_empty() {
                    return Err(invalid("Additional directories are unsupported"));
                }
                let session = self
                    .setup_session(
                        request.cwd,
                        request.mcp_servers,
                        Some(request.session_id.to_string()),
                    )
                    .await?;
                self.start_permissions(&session, &cx)?;
                self.replay(&session, &cx).await?;
                Ok(AgentResponse::LoadSessionResponse(
                    LoadSessionResponse::new()
                        .config_options(self.config_options(&session, &cx).await?),
                ))
            }
            ClientRequest::ResumeSessionRequest(request) => {
                if !request.additional_directories.is_empty() {
                    return Err(invalid("Additional directories are unsupported"));
                }
                let session = self
                    .setup_session(
                        request.cwd,
                        request.mcp_servers,
                        Some(request.session_id.to_string()),
                    )
                    .await?;
                self.start_permissions(&session, &cx)?;
                self.metadata(&session, &cx).await?;
                Ok(AgentResponse::ResumeSessionResponse(
                    ResumeSessionResponse::new()
                        .config_options(self.config_options(&session, &cx).await?),
                ))
            }
            ClientRequest::CloseSessionRequest(request) => {
                let _setup = self.setup.lock().await;
                let session = self.session(&request.session_id).await?;
                session.closed.store(true, Ordering::Release);
                session.config.close();
                session.service.close().await.map_err(domain_error)?;
                let _turn = session.turn.lock().await;
                self.sessions
                    .lock()
                    .await
                    .remove(&request.session_id.to_string());
                self.services
                    .lock()
                    .await
                    .retain(|registered| !registered.same_instance(&session.service));
                Ok(AgentResponse::CloseSessionResponse(
                    CloseSessionResponse::new(),
                ))
            }
            ClientRequest::ListSessionsRequest(request) => {
                self.ready()?;
                if request.cursor.is_some() {
                    return Err(invalid(
                        "This agent returns the whole catalog without a cursor",
                    ));
                }
                let cwd = match request.cwd {
                    Some(cwd) => Some(working_directory(&cwd).await?),
                    None => None,
                };
                let catalog = Store::catalog(&self.home).await.map_err(domain_error)?;
                let sessions = catalog
                    .into_iter()
                    .filter(|(_, path, _)| cwd.as_ref().is_none_or(|cwd| cwd == path))
                    .map(|(s, cwd, _)| {
                        let time = chrono::DateTime::from_timestamp_millis(s.updated_at as i64)
                            .map(|time| time.to_rfc3339());
                        SessionInfo::new(SessionId::new(s.id), cwd)
                            .title(s.title)
                            .updated_at(time)
                    })
                    .collect();
                Ok(AgentResponse::ListSessionsResponse(
                    ListSessionsResponse::new(sessions),
                ))
            }
            ClientRequest::DeleteSessionRequest(request) => {
                self.ready()?;
                let _setup = self.setup.lock().await;
                if self
                    .sessions
                    .lock()
                    .await
                    .contains_key(&request.session_id.to_string())
                {
                    return Err(invalid("Close the session before deleting it"));
                }
                let catalog = Store::catalog(&self.home).await.map_err(domain_error)?;
                let (_, _, owner) = catalog
                    .into_iter()
                    .find(|(s, _, _)| s.id == request.session_id.to_string())
                    .ok_or_else(|| invalid("Unknown session"))?;
                Store::new(&self.home, &owner)
                    .delete(&request.session_id.to_string())
                    .await
                    .map_err(domain_error)?;
                Ok(AgentResponse::DeleteSessionResponse(
                    DeleteSessionResponse::new(),
                ))
            }
            ClientRequest::PromptRequest(request) => {
                let session = self.session(&request.session_id).await?;
                let prompt = prompt::parse(request.prompt)?;
                Ok(AgentResponse::PromptResponse(
                    self.turn(
                        session,
                        request.session_id.to_string(),
                        Operation::PromptContent(prompt),
                        cx,
                    )
                    .await?,
                ))
            }
            ClientRequest::SetSessionConfigOptionRequest(request) => {
                self.set_config_option(request, &cx).await
            }
            ClientRequest::ExtMethodRequest(request) => self.extension(request, cx).await,
            _ => Err(Error::method_not_found()),
        }
    }
    async fn extension(
        &self,
        request: ExtRequest,
        cx: ConnectionTo<Client>,
    ) -> AcpResult<AgentResponse> {
        // ACP strips the leading underscore from classic extension methods;
        // accept the wire name too so both SDK generations dispatch alike.
        let method = request.method.strip_prefix('_').unwrap_or(&request.method);
        if method != "sparrow/session" {
            return Err(Error::method_not_found());
        }
        let request: Extension =
            serde_json::from_str(request.params.get()).map_err(|e| invalid(e.to_string()))?;
        let session = self
            .session(&SessionId::new(request.session_id.as_str()))
            .await?;
        if let ExtensionAction::Steer { text } = request.action {
            Operation::Prompt(text.clone())
                .validate()
                .map_err(|error| invalid(error.to_string()))?;
            // Cancel the old ACP turn first, wait for its response, then start a new one.
            session
                .service
                .cancel_prompt()
                .await
                .map_err(domain_error)?;
            let _turn = session.turn.lock().await;
            let result = self
                .run_turn(&session, request.session_id, Operation::Prompt(text), cx)
                .await?;
            return Ok(AgentResponse::ExtMethodResponse(ExtResponse::new(raw(
                &result,
            )?)));
        }
        if matches!(request.action, ExtensionAction::State) {
            let state = session.service.state().await.map_err(domain_error)?;
            return Ok(AgentResponse::ExtMethodResponse(ExtResponse::new(raw(
                &state,
            )?)));
        }
        if matches!(request.action, ExtensionAction::Compact) {
            let result = self
                .turn(session, request.session_id, Operation::Compact, cx)
                .await?;
            return Ok(AgentResponse::ExtMethodResponse(ExtResponse::new(raw(
                &result,
            )?)));
        }
        let _turn = if matches!(request.action, ExtensionAction::StopBackground { .. }) {
            None
        } else {
            Some(
                session
                    .turn
                    .try_lock()
                    .map_err(|_| internal("Session is busy"))?,
            )
        };
        if session.closed.load(Ordering::Acquire) {
            return Err(invalid("Session is closed"));
        }
        let operation = match request.action {
            ExtensionAction::State => Operation::State,
            ExtensionAction::Reload => Operation::Reload,
            ExtensionAction::Compact => Operation::Compact,
            ExtensionAction::Rewind { index } => Operation::Rewind { index },
            ExtensionAction::StopBackground { id } => Operation::StopBackground(id),
            ExtensionAction::CycleModel => Operation::CycleModel,
            ExtensionAction::CycleThinking => Operation::CycleThinking,
            ExtensionAction::SetMcpEnabled { server, enabled } => {
                Operation::SetMcpEnabled { server, enabled }
            }
            ExtensionAction::DiscoverMcp { server } => Operation::DiscoverMcp(server),
            ExtensionAction::Steer { .. } => unreachable!(),
        };
        let response = session
            .service
            .execute(operation)
            .await
            .map_err(domain_error)?;
        self.metadata(&session, &cx).await?;
        Ok(AgentResponse::ExtMethodResponse(ExtResponse::new(raw(
            &response,
        )?)))
    }
    async fn shutdown(&self) {
        self.closing.cancel();
        let services = self.services.lock().await.clone();
        for service in &services {
            service.request_exit();
        }
        let cleanup = async {
            for service in &services {
                let _ = service.close().await;
            }
        };
        let _ = tokio::time::timeout(Duration::from_secs(3), cleanup).await;
        for service in services {
            service.force_exit();
        }
    }
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Extension {
    session_id: String,
    action: ExtensionAction,
}
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum ExtensionAction {
    State,
    Reload,
    Compact,
    Rewind { index: usize },
    CycleModel,
    CycleThinking,
    StopBackground { id: String },
    Steer { text: String },
    SetMcpEnabled { server: String, enabled: bool },
    DiscoverMcp { server: String },
}

pub(crate) async fn run(home: PathBuf) -> Result<()> {
    let mut signals = crate::runtime::signals::ShutdownSignals::new()?;
    let server = Arc::new(Server::new(home));
    let request_server = server.clone();
    let cancel_server = server.clone();
    let close_server = server.clone();
    let connection = Agent
        .v1()
        .name("sparrow-acp-v1")
        .on_receive_request(
            async move |request: ClientRequest, responder, cx| {
                let server = request_server.clone();
                let connection = cx.clone();
                cx.spawn(async move {
                    responder.respond_with_result(
                        server
                            .handle(request, connection)
                            .await
                            .and_then(|response| {
                                serde_json::to_value(response)
                                    .map_err(|e| Error::internal_error().data(e.to_string()))
                            }),
                    )
                })
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_notification(
            async move |notification: CancelNotification, cx| {
                let session = cancel_server.session(&notification.session_id).await?;
                cx.spawn(async move {
                    let _ = session.service.abort_prompt().await;
                    Ok(())
                })
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .on_close(move |_| async move {
            close_server.shutdown().await;
            Ok(())
        })
        .connect_to(ByteStreams::new(
            tokio::io::stdout().compat_write(),
            tokio::io::stdin().compat(),
        ));
    let result = tokio::select! { result = connection => result.context("ACP connection failed"), _ = signals.recv() => Ok(()) };
    server.shutdown().await;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::session::Message;
    use agent_client_protocol::v1::schema::{ContentBlock, SessionUpdate};
    use std::collections::BTreeSet;

    fn content(text: &str) -> Event {
        Event::Content {
            index: 0,
            attempt: "attempt".into(),
            text: text.into(),
            reasoning: String::new(),
            replace: false,
        }
    }

    /// Assembles the client's view the way an ACP client does: text chunks
    /// appended in order, attributed to their message IDs.
    fn append(text: &mut String, ids: &mut BTreeSet<String>, updates: &[SessionUpdate]) {
        for update in updates {
            let SessionUpdate::AgentMessageChunk(chunk) = update else {
                continue;
            };
            let ContentBlock::Text(content) = &chunk.content else {
                continue;
            };
            text.push_str(&content.text);
            if let Some(id) = &chunk.message_id {
                ids.insert(id.0.to_string());
            }
        }
    }

    #[tokio::test]
    async fn a_lagged_turn_replays_queued_text_exactly_once() {
        // Arrange: a slow receiver that lags while five more chunks are queued,
        // then the generation reports its outcome.
        let (events, receiver) = broadcast::channel(4);
        let (job, job_receiver) = watch::channel(JobState::Running);
        let mut stream = TurnStream {
            events: receiver,
            job: job_receiver,
        };
        let closing = CancellationToken::new();
        let updates = std::sync::Mutex::new(Updates::default());
        let (mut text, mut ids) = (String::new(), BTreeSet::new());

        events.send(content("abc")).unwrap();
        let Step::Forward(event) = stream.next(&closing).await.unwrap() else {
            panic!("the first chunk must be forwarded");
        };
        append(&mut text, &mut ids, &updates.lock().unwrap().event(&event));
        // The generation appends these to the transcript while publishing them.
        for chunk in ["def", "ghi", "jkl", "mno", "pqr"] {
            events.send(content(chunk)).unwrap();
        }
        job.send(JobState::Finished(TurnOutcome {
            cancelled: false,
            error: None,
        }))
        .unwrap();

        // Act: recover exactly as the turn does after a lag. The transcript
        // snapshot and the replacement receiver are one atomic unit in
        // production (`Service::transcript`).
        let Step::Lagged(skipped) = stream.next(&closing).await.unwrap() else {
            panic!("a lag must be reported for reconciliation");
        };
        assert_eq!(skipped, 1);
        let snapshot = Message {
            id: "attempt".into(),
            text: "abcdefghijklmnopqr".into(),
            ..Message::assistant()
        };
        stream.reanchor(events.subscribe());
        append(
            &mut text,
            &mut ids,
            &updates.lock().unwrap().replay(&[snapshot], &[]),
        );

        // Assert: the updates still queued behind the gap must not be forwarded
        // again, because the snapshot already contains them.
        let mut forwarded = 0;
        loop {
            match stream.next(&closing).await.unwrap() {
                Step::Forward(event) => {
                    forwarded += 1;
                    append(&mut text, &mut ids, &updates.lock().unwrap().event(&event));
                }
                Step::Finished(_) => break,
                Step::Lagged(skipped) => panic!("lag after re-anchoring: {skipped}"),
                Step::Closing => panic!("the connection is not closing"),
            }
        }
        assert_eq!(forwarded, 0, "queued updates were replayed after recovery");
        assert_eq!(text, "abcdefghijklmnopqr");
        assert_eq!(ids.len(), 1);
    }

    #[tokio::test]
    async fn closing_abandons_queued_updates() {
        let (events, receiver) = broadcast::channel(1);
        let (_job, job_receiver) = watch::channel(JobState::Running);
        events.send(content("queued")).unwrap();
        let mut stream = TurnStream {
            events: receiver,
            job: job_receiver,
        };
        let closing = CancellationToken::new();
        closing.cancel();
        assert!(matches!(
            stream.next(&closing).await.unwrap(),
            Step::Closing
        ));
    }

    #[tokio::test]
    async fn a_cancelled_job_ends_the_turn_as_cancelled() {
        let (events, receiver) = broadcast::channel(1);
        let (job, job_receiver) = watch::channel(JobState::Running);
        job.send(JobState::Finished(TurnOutcome {
            cancelled: true,
            error: None,
        }))
        .unwrap();
        let mut stream = TurnStream {
            events: receiver,
            job: job_receiver,
        };
        let closing = CancellationToken::new();
        let Step::Finished(outcome) = stream.next(&closing).await.unwrap() else {
            panic!("a finished job must end the turn");
        };
        assert!(outcome.cancelled);
        drop(events);
    }

    #[tokio::test]
    async fn a_lagged_turn_reconciles_missed_compaction_completion() {
        let (events, receiver) = broadcast::channel(4);
        let (job, job_receiver) = watch::channel(JobState::Running);
        let mut stream = TurnStream {
            events: receiver,
            job: job_receiver,
        };
        let closing = CancellationToken::new();
        let mut updates = Updates::seed(&[], &[], true);

        events
            .send(Event::Compaction {
                id: "cmp-1".into(),
                state: crate::core::CompactionState::Started,
            })
            .unwrap();
        let Step::Forward(started) = stream.next(&closing).await.unwrap() else {
            panic!("compaction start must be forwarded");
        };
        let started = serde_json::to_value(updates.event(&started)).unwrap();
        assert_eq!(started[0]["status"], "in_progress");

        // The completion event is followed by enough text chunks to overflow the
        // bounded stream before the transport polls again.
        events
            .send(Event::Compaction {
                id: "cmp-1".into(),
                state: crate::core::CompactionState::Completed,
            })
            .unwrap();
        for chunk in ["a", "b", "c", "d", "e"] {
            events.send(content(chunk)).unwrap();
        }
        job.send(JobState::Finished(TurnOutcome {
            cancelled: false,
            error: None,
        }))
        .unwrap();

        let Step::Lagged(_) = stream.next(&closing).await.unwrap() else {
            panic!("lag must be reported");
        };
        let snapshot = Message {
            id: "attempt".into(),
            text: "abcde".into(),
            ..Message::assistant()
        };
        stream.reanchor(events.subscribe());
        let replayed = updates.replay(
            &[snapshot],
            &[("cmp-1".into(), crate::core::CompactionState::Completed)],
        );
        let json = serde_json::to_value(&replayed).unwrap();
        assert_eq!(json[0]["sessionUpdate"], "compaction_update");
        assert_eq!(json[0]["compactionId"], "cmp-1");
        assert_eq!(json[0]["status"], "completed");
        assert_eq!(json[1]["sessionUpdate"], "agent_message_chunk");
        assert_eq!(json[1]["content"]["text"], "abcde");

        assert!(matches!(
            stream.next(&closing).await.unwrap(),
            Step::Finished(_)
        ));
    }
}
