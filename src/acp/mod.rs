//! ACP v1 is an external adapter; the engine and TUI retain domain types.
mod config;
mod updates;

use crate::{
    core::{Event, Operation, Service, auth, mcp, session::Store},
    protocol::PermissionDecision,
};
use agent_client_protocol::{
    Agent, ByteStreams, Client, ConnectionTo, Error,
    schema::{ProtocolVersion, v1::*},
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
use tokio::sync::{Mutex, mpsc};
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
    config: Arc<config::ConfigUpdates>,
}
struct Server {
    home: PathBuf,
    initialized: AtomicBool,
    closing: CancellationToken,
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    // Includes sessions still initializing, so disconnect cannot orphan processes.
    services: Mutex<Vec<Service>>,
    setup: Mutex<()>,
}
fn domain_error(error: anyhow::Error) -> Error {
    Error::new(-32000, crate::logging::redact(&error.to_string()))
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
            use sha2::{Digest, Sha256};
            let digest = format!("{:x}", Sha256::digest(name.as_bytes()));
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
            return Err(Error::new(-32000, "Agent is shutting down"));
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
        let service =
            Service::with_mcp(self.home.clone(), cwd.clone(), definitions).map_err(domain_error)?;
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
                config: Arc::new(config::ConfigUpdates::default()),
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
            .map_err(|_| Error::new(-32000, "Session is busy"))?;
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
            .map_err(|_| Error::new(-32000, "Session already has an active turn"))?;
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
        let mut events = session.service.subscribe_events();
        let mut updates = Updates::seed(&session.service.history().await.map_err(domain_error)?);
        session
            .service
            .execute(operation)
            .await
            .map_err(domain_error)?;
        let permissions_done = CancellationToken::new();
        let result = async {
            self.metadata(session, &cx).await?;
            loop {
                let event = tokio::select! {
                    biased;
                    _ = self.closing.cancelled() => return Ok(PromptResponse::new(StopReason::Cancelled)),
                    event = events.recv() => event.map_err(|error| Error::new(-32000, format!("Session event stream lost synchronization: {error}")))?,
                };
                for update in updates.event(&event) { notify(&cx, &id, update)?; }
                match event {
                    Event::Permission { call_id, request } => {
                        let service = session.service.clone();
                        let done = permissions_done.clone();
                        let connection = cx.clone();
                        let options = vec![
                            PermissionOption::new("allow_once", "Allow once", PermissionOptionKind::AllowOnce),
                            PermissionOption::new("allow_session", "Allow for this session", PermissionOptionKind::AllowAlways),
                            PermissionOption::new("deny", "Reject", PermissionOptionKind::RejectOnce),
                        ];
                        let fields = ToolCallUpdateFields::new().title(request.command.clone().unwrap_or(request.tool.clone())).raw_input(serde_json::from_str::<Value>(&request.input).unwrap_or(Value::Null));
                        let mut meta = Meta::new();
                        meta.insert("sparrow/request".into(), serde_json::to_value(&request).map_err(|error| Error::internal_error().data(error.to_string()))?);
                        let permission = RequestPermissionRequest::new(SessionId::new(id.as_str()), ToolCallUpdate::new(ToolCallId::new(updates.call_id(&call_id)), fields), options).meta(meta);
                        cx.spawn(async move {
                            let response = tokio::select! {
                                _ = done.cancelled() => return Ok(()),
                                response = connection.send_request(permission).block_task() => response,
                            };
                            let (decision, reason) = match response {
                                Ok(response) => match response.outcome {
                                    RequestPermissionOutcome::Cancelled => { let _ = service.cancel_prompt().await; return Ok(()); }
                                    RequestPermissionOutcome::Selected(selected) => {
                                        let decision = match selected.option_id.to_string().as_str() {
                                            "allow_once" => PermissionDecision::AllowOnce,
                                            "allow_session" => PermissionDecision::AllowSession,
                                            _ => PermissionDecision::Deny,
                                        };
                                        let reason = if decision == PermissionDecision::Deny { response.meta.as_ref().and_then(|m| m.get("sparrow/reason")).and_then(Value::as_str).map(str::to_owned) } else { None };
                                        let reason = reason.filter(|reason| (1..=4000).contains(&reason.trim().encode_utf16().count()));
                                        (decision, reason)
                                    }
                                    _ => (PermissionDecision::Deny, None),
                                },
                                Err(_) => (PermissionDecision::Deny, None),
                            };
                            // A reply can race cancellation or the configured permission deadline.
                            let _ = service.execute(Operation::RespondPermission { id: request.id, decision, reason }).await;
                            Ok(())
                        })?;
                    }
                    Event::Finished { cancelled, error } => {
                        self.metadata(session, &cx).await?;
                        if cancelled { return Ok(PromptResponse::new(StopReason::Cancelled)); }
                        if let Some(error) = error { return Err(Error::new(-32000, error)); }
                        return Ok(PromptResponse::new(StopReason::EndTurn));
                    }
                    _ => {}
                }
            }
        }.await;
        permissions_done.cancel();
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
            ClientRequest::InitializeRequest(_) => {
                if self.initialized.swap(true, Ordering::AcqRel) {
                    return Err(Error::invalid_request().data("Already initialized"));
                }
                let capabilities = AgentCapabilities::new()
                    .load_session(true)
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
                let text = prompt_text(request.prompt)?;
                Ok(AgentResponse::PromptResponse(
                    self.turn(
                        session,
                        request.session_id.to_string(),
                        Operation::Prompt(text),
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
        // The SDK removes the wire extension prefix before dispatch.
        if request.method.as_ref() != "sparrow/session" {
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
        let _turn = session
            .turn
            .try_lock()
            .map_err(|_| Error::new(-32000, "Session is busy"))?;
        if session.closed.load(Ordering::Acquire) {
            return Err(invalid("Session is closed"));
        }
        let operation = match request.action {
            ExtensionAction::State => Operation::State,
            ExtensionAction::Reload => Operation::Reload,
            ExtensionAction::Compact => Operation::Compact,
            ExtensionAction::Rewind { index } => Operation::Rewind { index },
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
fn prompt_text(content: Vec<ContentBlock>) -> AcpResult<String> {
    let mut parts = vec![];
    for part in content {
        match part {
            ContentBlock::Text(text) => parts.push(text.text),
            _ => return Err(invalid("Only text prompt content is supported")),
        }
    }
    let text = parts.join("\n");
    Operation::Prompt(text.clone())
        .validate()
        .map_err(|error| invalid(error.to_string()))?;
    Ok(text)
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
    Steer { text: String },
    SetMcpEnabled { server: String, enabled: bool },
    DiscoverMcp { server: String },
}

pub(crate) async fn run(home: PathBuf) -> Result<()> {
    let server = Arc::new(Server::new(home));
    let request_server = server.clone();
    let cancel_server = server.clone();
    let close_server = server.clone();
    let connection = Agent
        .builder()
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
                    let _ = session.service.cancel_prompt().await;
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
    #[cfg(unix)]
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let stopped = async {
        #[cfg(unix)]
        tokio::select! { _ = terminate.recv() => {}, _ = tokio::signal::ctrl_c() => {} }
        #[cfg(not(unix))]
        let _ = tokio::signal::ctrl_c().await;
    };
    let result = tokio::select! { result = connection => result.context("ACP connection failed"), _ = stopped => Ok(()) };
    server.shutdown().await;
    result
}
