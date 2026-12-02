mod auth;
mod oauth_http;

use super::tools::ToolOutput;
use super::{
    process::{ChildProcesses, ProcessGroup, isolate_command},
    registry::{Declaration, Target},
};
use crate::protocol::{McpServerState, McpStatus};
use anyhow::{Context, Result, bail, ensure};
use rmcp::{
    RoleClient, ServiceExt,
    model::{CallToolRequestParams, Tool},
    service::{RunningService, RxJsonRpcMessage, TxJsonRpcMessage},
    transport::{
        StreamableHttpClientTransport, TokioChildProcess, Transport,
        streamable_http_client::StreamableHttpClientTransportConfig,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    process::Command,
    sync::{Mutex as AsyncMutex, watch},
};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct Definition {
    pub command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub inherit_env: bool,
    pub cwd: Option<String>,
    pub url: Option<String>,
    #[serde(rename = "type")]
    pub transport: Option<String>,
    pub headers: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oauth: Option<auth::OAuthConfig>,
    pub disabled: bool,
}
impl Default for Definition {
    fn default() -> Self {
        Self {
            command: None,
            description: None,
            args: vec![],
            env: BTreeMap::new(),
            inherit_env: true,
            cwd: None,
            url: None,
            transport: None,
            headers: BTreeMap::new(),
            oauth: None,
            disabled: false,
        }
    }
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Settings {
    timeout_ms: u64,
    idle_timeout_ms: u64,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            timeout_ms: 60000,
            idle_timeout_ms: 600000,
        }
    }
}
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Config {
    mcp_servers: BTreeMap<String, Definition>,
    settings: Settings,
}
/// The project file `.sparrow/mcp.json` patches the global configuration:
/// every field present in a patch replaces the global value, absent fields
/// inherit it, and an explicit `null` clears a nullable field.
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Patch {
    mcp_servers: BTreeMap<String, DefinitionPatch>,
    settings: SettingsPatch,
}
impl Patch {
    fn apply(self, config: &mut Config) {
        if let Some(timeout_ms) = self.settings.timeout_ms {
            config.settings.timeout_ms = timeout_ms;
        }
        if let Some(idle_timeout_ms) = self.settings.idle_timeout_ms {
            config.settings.idle_timeout_ms = idle_timeout_ms;
        }
        for (name, definition) in self.mcp_servers {
            let base = config.mcp_servers.remove(&name).unwrap_or_default();
            config.mcp_servers.insert(name, definition.apply(base));
        }
    }
}
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct SettingsPatch {
    timeout_ms: Option<u64>,
    idle_timeout_ms: Option<u64>,
}
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct DefinitionPatch {
    // Nullable fields use a nested Option so an explicit `null` clears the
    // inherited value instead of being indistinguishable from an absent field.
    #[serde(deserialize_with = "double_option")]
    command: Option<Option<String>>,
    #[serde(deserialize_with = "double_option")]
    description: Option<Option<String>>,
    args: Option<Vec<String>>,
    env: Option<BTreeMap<String, String>>,
    inherit_env: Option<bool>,
    #[serde(deserialize_with = "double_option")]
    cwd: Option<Option<String>>,
    #[serde(deserialize_with = "double_option")]
    url: Option<Option<String>>,
    #[serde(rename = "type", deserialize_with = "double_option")]
    transport: Option<Option<String>>,
    headers: Option<BTreeMap<String, String>>,
    #[serde(deserialize_with = "double_option")]
    oauth: Option<Option<auth::OAuthConfig>>,
    disabled: Option<bool>,
}
impl DefinitionPatch {
    fn apply(self, mut definition: Definition) -> Definition {
        if let Some(command) = self.command {
            definition.command = command;
        }
        if let Some(description) = self.description {
            definition.description = description;
        }
        if let Some(args) = self.args {
            definition.args = args;
        }
        if let Some(env) = self.env {
            definition.env = env;
        }
        if let Some(inherit_env) = self.inherit_env {
            definition.inherit_env = inherit_env;
        }
        if let Some(cwd) = self.cwd {
            definition.cwd = cwd;
        }
        if let Some(url) = self.url {
            definition.url = url;
        }
        if let Some(transport) = self.transport {
            definition.transport = transport;
        }
        if let Some(headers) = self.headers {
            definition.headers = headers;
        }
        if let Some(oauth) = self.oauth {
            definition.oauth = oauth;
        }
        if let Some(disabled) = self.disabled {
            definition.disabled = disabled;
        }
        definition
    }
}
fn double_option<'de, D, T>(deserializer: D) -> std::result::Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Some(Option::<T>::deserialize(deserializer)?))
}
async fn read_config<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match tokio::fs::read(path).await {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes).with_context(|| {
            format!("Invalid MCP configuration: {}", path.display())
        })?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    server: Option<String>,
    connect: Option<String>,
    search: Option<String>,
    describe: Option<String>,
    tool: Option<String>,
    args: Option<serde_json::Map<String, Value>>,
    limit: Option<usize>,
    offset: Option<usize>,
}
pub fn validate_args(args: &Value) -> Result<()> {
    let args: Args = serde_json::from_value(args.clone())?;
    ensure!(
        [&args.connect, &args.search, &args.describe, &args.tool]
            .into_iter()
            .filter(|v| v.is_some())
            .count()
            <= 1,
        "Specify only one MCP action"
    );
    ensure!(
        args.limit.is_none_or(|limit| (1..=100).contains(&limit)),
        "Invalid MCP limit"
    );
    if let Some(target) = args.tool.as_ref().or(args.describe.as_ref()) {
        if let Some((server, tool)) = target.split_once(':') {
            ensure!(
                !server.is_empty()
                    && !tool.is_empty()
                    && args.server.as_ref().is_none_or(|s| s == server),
                "Invalid or conflicting MCP target"
            );
        } else {
            ensure!(
                args.server.is_some(),
                "Use server:tool or provide an explicit server"
            );
        }
    }
    ensure!(
        args.search
            .as_deref()
            .is_none_or(|search| !tokens(search).is_empty()),
        "Empty MCP search query"
    );
    ensure!(
        [
            &args.server,
            &args.connect,
            &args.search,
            &args.describe,
            &args.tool
        ]
        .into_iter()
        .all(|v| v.as_ref().is_none_or(|v| !v.is_empty())),
        "Empty MCP target"
    );
    Ok(())
}
struct Entry {
    name: String,
    definition: Definition,
    enabled: AtomicBool,
    snapshot: Mutex<McpServerState>,
    connection: AsyncMutex<Option<RunningService<RoleClient, ()>>>,
    tools: Mutex<Vec<Tool>>,
    last_used: Mutex<Instant>,
    cancel: Mutex<CancellationToken>,
    idle_cancel: Mutex<CancellationToken>,
}
/// Prompt-safe configuration metadata, never connection settings or live status.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PromptServer {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

pub struct Manager {
    entries: BTreeMap<String, Arc<Entry>>,
    /// Model-visible MCP tools, least recently selected or called first.
    exposed: Mutex<VecDeque<(String, String)>>,
    cwd: PathBuf,
    home: PathBuf,
    timeout: Duration,
    idle: Duration,
    changes: watch::Sender<u64>,
    closing: CancellationToken,
    processes: ChildProcesses,
}

// Tie the process-group guard to the actual transport lifetime, including failed
// handshakes and SDK-owned background tasks. kill_on_drop alone only kills the leader.
struct StdioTransport {
    group: Option<ProcessGroup>,
    transport: TokioChildProcess,
}
impl Transport<RoleClient> for StdioTransport {
    type Error = std::io::Error;

    fn send(
        &mut self,
        item: TxJsonRpcMessage<RoleClient>,
    ) -> impl std::future::Future<Output = Result<(), Self::Error>> + Send + 'static {
        self.transport.send(item)
    }

    fn receive(
        &mut self,
    ) -> impl std::future::Future<Output = Option<RxJsonRpcMessage<RoleClient>>> + Send {
        self.transport.receive()
    }

    async fn close(&mut self) -> Result<(), Self::Error> {
        let result = self.transport.close().await;
        // No reaped PID survives a later await; terminate any remaining descendants.
        drop(self.group.take());
        result
    }
}

pub fn changed(changes: &watch::Sender<u64>) {
    changes.send_modify(|revision| *revision += 1);
}
impl Manager {
    #[cfg(test)]
    pub async fn load(home: &Path, cwd: &Path, changes: watch::Sender<u64>) -> Result<Arc<Self>> {
        Self::load_with_servers(home, cwd, changes, &BTreeMap::new()).await
    }
    pub async fn load_with_servers(
        home: &Path,
        cwd: &Path,
        changes: watch::Sender<u64>,
        servers: &BTreeMap<String, Definition>,
    ) -> Result<Arc<Self>> {
        let mut config: Config = read_config(&home.join(".config/sparrow/mcp.json"))
            .await?
            .unwrap_or_default();
        if let Some(patch) = read_config::<Patch>(&cwd.join(".sparrow/mcp.json")).await? {
            patch.apply(&mut config);
        }
        config.mcp_servers.extend(servers.clone());
        ensure!(
            (1..=600000).contains(&config.settings.timeout_ms),
            "Invalid MCP timeout"
        );
        let mut entries = BTreeMap::new();
        for (name, definition) in config.mcp_servers {
            ensure!(
                !name.is_empty()
                    && name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'),
                "Invalid MCP server name"
            );
            ensure!(
                definition.command.is_some() != definition.url.is_some(),
                "MCP server requires exactly one command or URL"
            );
            if let Some(url) = &definition.url {
                ensure!(
                    matches!(reqwest::Url::parse(url)?.scheme(), "http" | "https"),
                    "Invalid MCP URL scheme"
                );
            }
            auth::validate(&definition)?;
            // The maintained Rust SDK implements Streamable HTTP, not deprecated SSE.
            ensure!(
                definition.transport.as_deref() != Some("sse") || definition.disabled,
                "Legacy MCP SSE is unsupported; migrate this server to Streamable HTTP"
            );
            ensure!(
                definition
                    .transport
                    .as_deref()
                    .is_none_or(|t| matches!(t, "stdio" | "http" | "sse")),
                "Unknown MCP transport"
            );
            ensure!(
                definition.transport.as_deref() != Some("stdio") || definition.command.is_some(),
                "MCP transport mismatch"
            );
            ensure!(
                !matches!(definition.transport.as_deref(), Some("http" | "sse"))
                    || definition.url.is_some(),
                "MCP transport mismatch"
            );
            let snapshot = McpServerState {
                name: name.clone(),
                enabled: !definition.disabled,
                status: if definition.disabled {
                    McpStatus::Disabled
                } else {
                    McpStatus::NotConnected
                },
                tools_known: false,
                tools: vec![],
            };
            entries.insert(
                name.clone(),
                Arc::new(Entry {
                    name,
                    enabled: AtomicBool::new(!definition.disabled),
                    definition,
                    snapshot: Mutex::new(snapshot),
                    connection: AsyncMutex::new(None),
                    tools: Mutex::new(vec![]),
                    last_used: Mutex::new(Instant::now()),
                    cancel: Mutex::new(CancellationToken::new()),
                    idle_cancel: Mutex::new(CancellationToken::new()),
                }),
            );
        }
        Ok(Arc::new(Self {
            entries,
            exposed: Mutex::new(VecDeque::new()),
            cwd: cwd.to_owned(),
            home: home.to_owned(),
            timeout: Duration::from_millis(config.settings.timeout_ms),
            idle: Duration::from_millis(config.settings.idle_timeout_ms),
            changes,
            closing: CancellationToken::new(),
            processes: ChildProcesses::current(),
        }))
    }
    pub fn snapshots(&self) -> Vec<McpServerState> {
        self.entries
            .values()
            .map(|e| e.snapshot.lock().unwrap_or_else(|e| e.into_inner()).clone())
            .collect()
    }
    /// Reading the directory never connects a server or loads tool schemas.
    pub fn prompt_catalog(&self) -> Vec<PromptServer> {
        self.entries
            .iter()
            .filter(|(_, entry)| entry.enabled.load(Ordering::Relaxed))
            .map(|(name, entry)| PromptServer {
                name: name.clone(),
                description: entry.definition.description.as_ref().and_then(|text| {
                    let text: String = text
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .chars()
                        .filter(|character| !character.is_control())
                        .take(200)
                        .collect();
                    (!text.is_empty()).then_some(text)
                }),
            })
            .collect()
    }
    fn source(entry: &Entry) -> String {
        // Descriptions are prompt metadata, not connection identity. Keep old
        // fingerprints compatible and allow description-only edits on resume.
        let mut definition = entry.definition.clone();
        definition.description = None;
        crate::core::digest_hex(
            serde_json::to_vec(&definition).expect("MCP definitions are serializable"),
        )
    }
    fn declaration(server: &str, entry: &Entry, tool: &Tool) -> Declaration {
        let qualified = format!("{server}:{}", tool.name);
        let hash = crate::core::digest_hex(qualified.as_bytes());
        let server_label: String = server.chars().take(12).collect();
        let label: String = tool
            .name
            .chars()
            .take(20)
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let mut parameters = Value::Object((*tool.input_schema).clone());
        if parameters["type"].is_null() {
            parameters["type"] = json!("object");
        }
        Declaration {
            name: format!("mcp_{server_label}_{label}_{}", &hash[..20]),
            description: format!(
                "MCP {qualified}: {}",
                tool.description.as_deref().unwrap_or_default()
            ),
            parameters,
            target: Target::Mcp {
                server: server.into(),
                tool: tool.name.to_string(),
                source: Self::source(entry),
            },
        }
    }
    pub fn declarations(&self) -> Vec<Declaration> {
        let mut declarations = Vec::new();
        let exposed = self.exposed.lock().unwrap_or_else(|e| e.into_inner());
        for (server, entry) in &self.entries {
            if !entry.enabled.load(Ordering::Relaxed) {
                continue;
            }
            let tools = entry.tools.lock().unwrap_or_else(|e| e.into_inner());
            declarations.extend(
                tools
                    .iter()
                    .filter(|tool| {
                        exposed.iter().any(|(current_server, current_tool)| {
                            current_server == server && current_tool.as_str() == tool.name.as_ref()
                        })
                    })
                    .map(|tool| Self::declaration(server, entry, tool)),
            );
        }
        declarations.sort_by(|left, right| left.name.cmp(&right.name));
        declarations
    }
    // Only restore declarations for exactly the same server configuration. No connection is opened.
    pub fn restore_declarations(&self, declarations: &[Declaration]) -> Result<()> {
        for declaration in declarations {
            let Target::Mcp {
                server,
                tool,
                source,
            } = &declaration.target
            else {
                continue;
            };
            let Some(entry) = self.entries.get(server) else {
                continue;
            };
            if !entry.enabled.load(Ordering::Relaxed) || *source != Self::source(entry) {
                continue;
            }
            if input_validator(&declaration.parameters).is_err() {
                continue;
            }
            let prefix = format!("MCP {server}:{tool}: ");
            let description = declaration
                .description
                .strip_prefix(&prefix)
                .unwrap_or(&declaration.description);
            let cached: Tool =
                serde_json::from_value(json!({"name":tool,"description":description,
                "inputSchema":declaration.parameters}))
                .context("Invalid cached MCP declaration")?;
            // Never let a saved alias redirect execution to a different qualified target.
            ensure!(
                Self::declaration(server, entry, &cached).name == declaration.name,
                "Invalid cached MCP alias"
            );
            {
                let mut tools = entry.tools.lock().unwrap_or_else(|e| e.into_inner());
                if !tools.iter().any(|cached| cached.name.as_ref() == tool) {
                    tools.push(cached);
                }
            }
            self.expose_tool(server, tool);
        }
        Ok(())
    }
    pub fn resolve_call(&self, name: &str, args: &Value) -> Result<(Declaration, Value)> {
        let declaration = self
            .declarations()
            .into_iter()
            .find(|tool| tool.name == name)
            .context("MCP tool is not loaded or has been removed; use mcp to discover it")?;
        validate_tool_arguments(&declaration.parameters, args)?;
        let Target::Mcp { server, tool, .. } = &declaration.target else {
            unreachable!()
        };
        // A call proves the tool is in use; refresh it before a later search can evict it.
        self.expose_tool(server, tool);
        let input = json!({"tool":format!("{server}:{tool}"),"args":args});
        Ok((declaration, input))
    }
    fn expose(&self, found: &[Match]) -> Result<()> {
        for candidate in found {
            input_validator(&Value::Object((*candidate.tool.input_schema).clone()))?;
        }
        // Best match last: within one result the freshest entry is the one that
        // has to survive the next eviction.
        for candidate in found.iter().rev() {
            self.expose_tool(&candidate.server, candidate.tool.name.as_ref());
        }
        Ok(())
    }
    /// Expose valid search hits up to the catalog bound, skipping broken schemas
    /// so one malformed tool does not break discovery across healthy tools.
    fn expose_search_results(&self, page: &[Match]) {
        for candidate in page[..page.len().min(EXPOSED_LIMIT)].iter().rev() {
            if input_validator(&Value::Object((*candidate.tool.input_schema).clone())).is_ok() {
                self.expose_tool(&candidate.server, candidate.tool.name.as_ref());
            }
        }
    }
    fn is_exposed(&self, server: &str, tool: &str) -> bool {
        self.exposed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|(current_server, current_tool)| current_server == server && current_tool == tool)
    }
    /// Make a tool callable and refresh its recency, retiring the tool that was
    /// selected longest ago once the catalog exceeds its bound.
    fn expose_tool(&self, server: &str, tool: &str) {
        let mut exposed = self.exposed.lock().unwrap_or_else(|e| e.into_inner());
        exposed.retain(|(current_server, current_tool)| {
            current_server != server || current_tool != tool
        });
        exposed.push_back((server.to_owned(), tool.to_owned()));
        while exposed.len() > EXPOSED_LIMIT {
            exposed.pop_front();
        }
    }
    fn entry(&self, name: &str) -> Result<Arc<Entry>> {
        ensure!(!self.closing.is_cancelled(), "MCP manager is closed");
        let entry = self
            .entries
            .get(name)
            .context("Unknown MCP server")?
            .clone();
        ensure!(
            entry.enabled.load(Ordering::Relaxed),
            "MCP server is disabled"
        );
        Ok(entry)
    }
    fn status(&self, entry: &Entry, status: McpStatus) {
        let mut snapshot = entry.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        snapshot.status = if entry.enabled.load(Ordering::Relaxed) {
            status
        } else {
            McpStatus::Disabled
        };
        snapshot.enabled = entry.enabled.load(Ordering::Relaxed);
        drop(snapshot);
        changed(&self.changes);
    }
    pub async fn set_enabled(self: &Arc<Self>, name: &str, enabled: bool) -> Result<()> {
        let entry = self
            .entries
            .get(name)
            .context("Unknown MCP server")?
            .clone();
        if enabled == entry.enabled.swap(enabled, Ordering::Relaxed) {
            return Ok(());
        }
        if !enabled {
            self.exposed
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|(current_server, _)| current_server != name);
        }
        entry
            .cancel
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cancel();
        entry
            .idle_cancel
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cancel();
        self.status(&entry, McpStatus::NotConnected);
        let mut connection = entry.connection.lock().await;
        if let Some(mut client) = connection.take() {
            let _ = client.close().await;
        }
        if enabled {
            *entry.cancel.lock().unwrap_or_else(|e| e.into_inner()) = CancellationToken::new();
        }
        self.status(&entry, McpStatus::NotConnected);
        Ok(())
    }
    pub fn discover(self: &Arc<Self>, name: &str) -> Result<()> {
        let entry = self.entry(name)?;
        if entry
            .snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .status
            == McpStatus::Connecting
        {
            return Ok(());
        }
        self.status(&entry, McpStatus::Connecting);
        let manager = self.clone();
        tokio::spawn(async move {
            if let Ok(connected_now) = manager.ensure_connected(&entry, &manager.closing).await
                && !connected_now
            {
                let _ = manager.refresh_tools(&entry, &manager.closing).await;
            }
        });
        Ok(())
    }
    /// Explicit human login only; never called by the model-facing gateway.
    pub(crate) async fn login(&self, name: &str, notify: impl Fn(&str)) -> Result<()> {
        let entry = self.entry(name)?;
        tokio::time::timeout(
            Duration::from_secs(300),
            auth::login(&self.home, name, &entry.definition, notify),
        )
        .await
        .context("MCP OAuth login timed out after five minutes")?
        .with_context(|| format!("Cannot log in to MCP server {name:?}"))
    }
    pub(crate) async fn logout(&self, name: &str) -> Result<()> {
        let entry = self.entries.get(name).context("Unknown MCP server")?;
        auth::logout(&self.home, name, &entry.definition).await
    }
    async fn connect(&self, entry: &Entry) -> Result<RunningService<RoleClient, ()>> {
        let definition = &entry.definition;
        if let Some(command) = &definition.command {
            let mut process = Command::new(command);
            process
                .args(&definition.args)
                .current_dir(self.cwd.join(definition.cwd.as_deref().unwrap_or(".")))
                .kill_on_drop(true);
            if !definition.inherit_env {
                process.env_clear();
            }
            process.envs(&definition.env);
            isolate_command(&mut process);
            // The SDK overrides Command stdio; its default stderr inherits the TUI terminal.
            // Configure the transport builder so server/package-manager diagnostics stay off-screen.
            let (transport, _) = TokioChildProcess::builder(process)
                .stderr(std::process::Stdio::null())
                .spawn()?;
            let group = self
                .processes
                .register(transport.id().context("Missing MCP process ID")?)?;
            Ok(()
                .serve(StdioTransport {
                    group: Some(group),
                    transport,
                })
                .await?)
        } else {
            ensure!(
                definition.transport.as_deref() != Some("sse"),
                "Legacy SSE transport is unsupported"
            );
            let mut headers = std::collections::HashMap::new();
            for (name, value) in &definition.headers {
                crate::logging::register_secret(value);
                headers.insert(name.parse()?, value.parse()?);
            }
            let config = StreamableHttpClientTransportConfig::with_uri(
                definition.url.clone().context("Missing MCP URL")?,
            )
            .custom_headers(headers)
            .max_concurrent_requests(1)
            .reinit_on_expired_session(false)
            .max_sse_event_size(2 * 1024 * 1024);
            let name = entry
                .snapshot
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .name
                .clone();
            if let Some(auth) = auth::cached(&self.home, &name, definition).await? {
                // Do not apply the OAuth endpoint timeout to long-lived SSE streams.
                let http = reqwest::Client::builder()
                    .no_proxy()
                    .redirect(reqwest::redirect::Policy::none())
                    .build()?;
                let client = rmcp::transport::auth::AuthClient::new(http, auth);
                let transport = StreamableHttpClientTransport::with_client(client, config);
                Ok(().serve(transport).await?)
            } else {
                let transport = StreamableHttpClientTransport::with_client(
                    reqwest::Client::builder().no_proxy().build()?,
                    config,
                );
                Ok(().serve(transport).await?)
            }
        }
    }
    async fn ensure_connected(
        self: &Arc<Self>,
        entry: &Arc<Entry>,
        cancel: &CancellationToken,
    ) -> Result<bool> {
        let disabled = entry
            .cancel
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let mut connection = tokio::select! {
            biased;
            _ = cancel.cancelled() => bail!("MCP operation cancelled"),
            _ = self.closing.cancelled() => bail!("MCP manager is closed"),
            _ = disabled.cancelled() => bail!("MCP server disabled"),
            connection = entry.connection.lock() => connection,
        };
        ensure!(!self.closing.is_cancelled(), "MCP manager is closed");
        ensure!(
            entry.enabled.load(Ordering::Relaxed),
            "MCP server is disabled"
        );
        if connection.is_some() {
            *entry.last_used.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
            return Ok(false);
        }
        self.status(entry, McpStatus::Connecting);
        let deadline = tokio::time::Instant::now() + self.timeout;
        let result = async {
            let mut client = tokio::select! {
                biased;
                _ = cancel.cancelled() => bail!("MCP operation cancelled"),
                _ = self.closing.cancelled() => bail!("MCP closed"),
                _ = disabled.cancelled() => bail!("MCP disabled"),
                result = tokio::time::timeout_at(deadline, self.connect(entry)) => result.context("MCP discovery timed out")??,
            };
            let tools = tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(anyhow::anyhow!("MCP operation cancelled")),
                _ = self.closing.cancelled() => Err(anyhow::anyhow!("MCP closed")),
                _ = disabled.cancelled() => Err(anyhow::anyhow!("MCP disabled")),
                result = tokio::time::timeout_at(deadline, client.list_all_tools()) => result.context("MCP discovery timed out").and_then(|r| r.map_err(Into::into)),
            };
            let tools = tools.and_then(|tools| { validate_tool_names(&tools)?; Ok(tools) });
            match tools {
                Ok(tools) => Ok((client, tools)),
                Err(error) => {
                    // Keep the initialized client owned here so cancellation waits
                    // for transport/child cleanup instead of detaching its task.
                    let _ = client.close().await;
                    Err(error)
                }
            }
        }.await;
        match result {
            Ok((client, tools)) => {
                {
                    let mut snapshot = entry.snapshot.lock().unwrap_or_else(|e| e.into_inner());
                    snapshot.tools = tools.iter().map(|t| t.name.to_string()).collect();
                    snapshot.tools_known = true;
                }
                replace_tools(self, entry, tools);
                *connection = Some(client);
                *entry.last_used.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
                self.status(entry, McpStatus::Connected);
                if !self.idle.is_zero() {
                    let idle_cancel = CancellationToken::new();
                    {
                        let mut previous =
                            entry.idle_cancel.lock().unwrap_or_else(|e| e.into_inner());
                        previous.cancel();
                        *previous = idle_cancel.clone();
                    }
                    let manager = self.clone();
                    let entry = entry.clone();
                    tokio::spawn(async move {
                        loop {
                            tokio::select! { _ = manager.closing.cancelled() => break, _ = idle_cancel.cancelled() => break, _ = tokio::time::sleep(manager.idle) => {} }
                            let mut connection = entry.connection.lock().await;
                            if connection.is_none() {
                                break;
                            }
                            if entry
                                .last_used
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .elapsed()
                                >= manager.idle
                            {
                                if let Some(mut client) = connection.take() {
                                    let _ = client.close().await;
                                }
                                manager.status(&entry, McpStatus::NotConnected);
                                break;
                            }
                        }
                    });
                }
                Ok(true)
            }
            Err(_) => {
                self.status(entry, McpStatus::Failed);
                bail!(
                    "MCP connection or discovery failed; for OAuth servers run sparrow mcp login <server>"
                );
            }
        }
    }
    async fn refresh_tools(&self, entry: &Arc<Entry>, cancel: &CancellationToken) -> Result<()> {
        let disabled = entry
            .cancel
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let mut connection = tokio::select! {
            _ = cancel.cancelled() => bail!("MCP discovery cancelled"),
            _ = self.closing.cancelled() => bail!("MCP manager is closed"),
            _ = disabled.cancelled() => bail!("MCP server disabled"),
            connection = entry.connection.lock() => connection,
        };
        let client = connection.as_ref().context("MCP disconnected")?;
        let result = tokio::select! {
            _ = cancel.cancelled() => Err(anyhow::anyhow!("MCP discovery cancelled")),
            _ = self.closing.cancelled() => Err(anyhow::anyhow!("MCP manager is closed")),
            _ = disabled.cancelled() => Err(anyhow::anyhow!("MCP server disabled")),
            result = tokio::time::timeout(self.timeout, client.list_all_tools()) => result.context("MCP discovery timed out").and_then(|result| result.map_err(Into::into)),
        };
        let result = result.and_then(|tools| {
            validate_tool_names(&tools)?;
            Ok(tools)
        });
        match result {
            Ok(tools) => {
                let names = tools.iter().map(|tool| tool.name.to_string()).collect();
                replace_tools(self, entry, tools);
                let mut snapshot = entry.snapshot.lock().unwrap_or_else(|e| e.into_inner());
                snapshot.tools = names;
                snapshot.tools_known = true;
                drop(snapshot);
                self.status(entry, McpStatus::Connected);
                Ok(())
            }
            Err(_) => {
                if let Some(mut client) = connection.take() {
                    let _ = client.close().await;
                }
                self.status(entry, McpStatus::Failed);
                bail!("MCP tool discovery failed or was cancelled");
            }
        }
    }
    async fn fetch_server_tools(
        self: &Arc<Self>,
        entry: &Arc<Entry>,
        refresh: bool,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let connected_now = self.ensure_connected(entry, cancel).await?;
        if refresh && !connected_now {
            self.refresh_tools(entry, cancel).await?;
        }
        Ok(())
    }
    fn score_entry_tools(
        entry: &Entry,
        query_terms: Option<&[String]>,
        tool_name: Option<&str>,
    ) -> Vec<Match> {
        let tools = entry.tools.lock().unwrap_or_else(|e| e.into_inner());
        tools
            .iter()
            .filter_map(|tool| {
                let score = match query_terms {
                    Some(terms) => search_score(
                        tool.name.as_ref(),
                        tool.description.as_deref(),
                        &tool.input_schema,
                        terms,
                    ),
                    None => SearchScore::from_match(tool_name.is_none_or(|t| t == tool.name)),
                };
                (score.matched_terms > 0).then(|| Match {
                    score,
                    server: entry.name.clone(),
                    tool: tool.clone(),
                })
            })
            .collect()
    }
    pub async fn execute(
        self: &Arc<Self>,
        input: Value,
        cancel: &CancellationToken,
    ) -> Result<ToolOutput> {
        self.execute_checked(input, cancel, None).await
    }
    pub(super) async fn execute_checked(
        self: &Arc<Self>,
        input: Value,
        cancel: &CancellationToken,
        expected: Option<&Declaration>,
    ) -> Result<ToolOutput> {
        validate_args(&input)?;
        let args: Args = serde_json::from_value(input)?;
        if let Some(name) = args.connect {
            let entry = self.entry(&name)?;
            self.ensure_connected(&entry, cancel).await?;
            return Ok(ToolOutput::text(format!("Connected to {name}")));
        }
        if args.search.is_none()
            && args.describe.is_none()
            && args.tool.is_none()
            && args.server.is_none()
        {
            return Ok(ToolOutput::text(serde_json::to_string(&self.snapshots())?));
        }
        let target = args.describe.as_ref().or(args.tool.as_ref());
        let qualified = target.and_then(|t| t.split_once(':'));
        let server = qualified.map(|(s, _)| s).or(args.server.as_deref());
        let tool_name = qualified.map(|(_, t)| t).or(target.map(String::as_str));
        let terms = args.search.as_deref().map(search_terms).unwrap_or_default();
        let mut unavailable: Vec<Value> = vec![];
        let mut found: Vec<Match> = vec![];
        if let Some(server) = server {
            let entry = self.entry(server)?;
            self.fetch_server_tools(&entry, args.tool.is_none(), cancel)
                .await?;
            found = Self::score_entry_tools(
                &entry,
                args.search.as_deref().map(|_| terms.as_slice()),
                tool_name,
            );
        } else {
            ensure!(!self.closing.is_cancelled(), "MCP manager is closed");
            let entries: Vec<_> = self
                .entries
                .values()
                .filter(|entry| entry.enabled.load(Ordering::Relaxed))
                .cloned()
                .collect();
            let outcomes = futures_util::future::join_all(entries.iter().map(|entry| async {
                let name = entry.name.clone();
                let result = self
                    .fetch_server_tools(entry, true, cancel)
                    .await
                    .map(|()| Self::score_entry_tools(entry, Some(&terms), None));
                (name, result)
            }))
            .await;
            ensure!(!cancel.is_cancelled(), "MCP discovery cancelled");
            ensure!(!self.closing.is_cancelled(), "MCP manager is closed");
            let mut succeeded = 0usize;
            let mut first_error = None;
            for (name, outcome) in outcomes {
                match outcome {
                    Ok(matches) => {
                        succeeded += 1;
                        found.extend(matches);
                    }
                    Err(error) => {
                        unavailable.push(json!({"server": name, "error": error.to_string()}));
                        if first_error.is_none() {
                            first_error = Some(error);
                        }
                    }
                }
            }
            if succeeded == 0
                && let Some(error) = first_error
            {
                return Err(error);
            }
        }
        // Stable: equally scored tools keep their discovery order.
        found.sort_by_key(|found| std::cmp::Reverse(found.score));
        if args.tool.is_some() {
            ensure!(
                found.len() == 1,
                "MCP tool not found or ambiguous; use server:tool"
            );
            self.expose(&found)?;
            let candidate = found.pop().unwrap();
            let (name, tool) = (candidate.server, candidate.tool);
            let entry = self.entry(&name)?;
            let disabled = entry
                .cancel
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let mut connection = tokio::select! {
                biased;
                _ = cancel.cancelled() => bail!("MCP call cancelled"),
                _ = self.closing.cancelled() => bail!("MCP manager is closed"),
                _ = disabled.cancelled() => bail!("MCP server disabled"),
                connection = entry.connection.lock() => connection,
            };
            // Refresh and calls share the connection lock. Recheck the live declaration here,
            // not the snapshot cloned before waiting for this lock or reconnecting.
            let tool = entry
                .tools
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .find(|current| current.name == tool.name)
                .cloned()
                .context("MCP tool was removed before execution")?;
            if let Some(expected) = expected {
                ensure!(
                    Self::declaration(&name, &entry, &tool) == *expected,
                    "MCP declaration changed on reconnect; load the tool again"
                );
            }
            let arguments = args.args.unwrap_or_default();
            validate_tool_arguments(
                &Value::Object((*tool.input_schema).clone()),
                &Value::Object(arguments.clone()),
            )?;
            let request =
                CallToolRequestParams::new(tool.name.to_string()).with_arguments(arguments);
            let result = tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(anyhow::anyhow!("MCP call cancelled")),
                _ = self.closing.cancelled() => Err(anyhow::anyhow!("MCP manager is closed")),
                _ = disabled.cancelled() => Err(anyhow::anyhow!("MCP server disabled")),
                result = tokio::time::timeout(self.timeout,connection.as_ref().context("MCP disconnected")?.call_tool(request)) => result.context("MCP call timed out").and_then(|r| r.map_err(Into::into)),
            };
            *entry.last_used.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
            match result {
                Ok(result) => {
                    let mut text = String::new();
                    let mut images = vec![];
                    for content in &result.content {
                        let part = serde_json::to_value(content)?;
                        match part["type"].as_str() {
                            Some("text") => { if !text.is_empty() { text.push('\n'); } text.push_str(part["text"].as_str().unwrap_or("")); },
                            Some("image") => images.push(json!({"type":"image_url","image_url":{"url":format!("data:{};base64,{}",part["mimeType"].as_str().unwrap_or("image/png"),part["data"].as_str().unwrap_or(""))}})),
                            _ => { text.push_str(&part.to_string()); }
                        }
                    }
                    Ok(ToolOutput {
                        file_preview: None,
                        structured: result.structured_content,
                        line_ranges: vec![],
                        text: super::tools::truncate(text),
                        images,
                        is_error: result.is_error.unwrap_or(false),
                    }
                    .limit_structured())
                }
                Err(_) => {
                    if let Some(mut client) = connection.take() {
                        let _ = client.close().await;
                    }
                    self.status(&entry, McpStatus::Failed);
                    bail!("MCP call failed or was cancelled; do not retry automatically")
                }
            }
        } else if args.describe.is_some() {
            ensure!(
                found.len() == 1,
                "MCP tool not found or ambiguous; use server:tool"
            );
            self.expose(&found)?;
            Ok(ToolOutput::text(super::tools::truncate(
                serde_json::to_string(&found[0].tool)?,
            )))
        } else {
            let matched = found.len();
            let offset = args.offset.unwrap_or(0);
            let limit = args.limit.unwrap_or(match args.search {
                Some(_) => SEARCH_LIMIT,
                None => LIST_LIMIT,
            });
            let page: Vec<_> = found.into_iter().skip(offset).take(limit).collect();
            if args.search.is_some() {
                self.expose_search_results(&page);
            }
            let results: Vec<_> = page
                .into_iter()
                .map(|candidate| {
                    let server = candidate.server;
                    let tool = candidate.tool;
                    let mut item = json!({
                        "name": format!("{server}:{}", tool.name),
                        "description": tool.description,
                    });
                    if self.is_exposed(&server, tool.name.as_ref()) {
                        let alias = Self::declaration(&server, &self.entries[&server], &tool).name;
                        item["modelName"] = json!(alias);
                    } else if input_validator(&Value::Object((*tool.input_schema).clone())).is_err()
                    {
                        item["invalidSchema"] = json!(true);
                    }
                    item
                })
                .collect();
            let mut payload = json!({
                "matched": matched,
                "returned": results.len(),
                "tools": results,
            });
            if offset + results.len() < matched {
                payload["nextOffset"] = json!(offset + results.len());
            }
            if !unavailable.is_empty() {
                payload["unavailable"] = json!(unavailable);
            }
            // `matched` counts every hit; `tools` holds the requested page.
            Ok(ToolOutput::text(super::tools::truncate(
                serde_json::to_string(&payload)?,
            )))
        }
    }
    pub async fn close(&self) {
        self.closing.cancel();
        for entry in self.entries.values() {
            entry
                .cancel
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .cancel();
        }
        for entry in self.entries.values() {
            if let Some(mut connection) = entry.connection.lock().await.take() {
                let _ = connection.close().await;
            }
        }
    }
}
struct NoSchemaRetrieval;
impl jsonschema::Retrieve for NoSchemaRetrieval {
    fn retrieve(
        &self,
        _: &jsonschema::Uri<String>,
    ) -> std::result::Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        Err("External schema references are not supported".into())
    }
}
fn input_validator(schema: &Value) -> Result<jsonschema::Validator> {
    ensure!(
        schema.is_object() && (schema["type"].is_null() || schema["type"] == "object"),
        "MCP input schema must describe an object"
    );
    let mut schema = schema.clone();
    schema["type"] = json!("object");
    // Reject external retrieval explicitly, even if another dependency enables resolver features.
    jsonschema::options()
        .with_retriever(NoSchemaRetrieval)
        .build(&schema)
        .map_err(|_| anyhow::anyhow!("Unsupported MCP input schema"))
}
fn validate_tool_arguments(schema: &Value, args: &Value) -> Result<()> {
    ensure!(args.is_object(), "MCP tool arguments must be an object");
    ensure!(
        input_validator(schema)?.is_valid(args),
        "MCP arguments do not match the tool input schema"
    );
    Ok(())
}
/// Ranking score: matches on more query terms always outrank partial matches,
/// and within the same term coverage exact token and name matches rank highest.
#[derive(Clone, Copy, Default, Eq, PartialEq, Ord, PartialOrd)]
struct SearchScore {
    matched_terms: usize,
    points: usize,
}
impl SearchScore {
    fn from_match(matched: bool) -> Self {
        Self {
            matched_terms: usize::from(matched),
            points: 0,
        }
    }
}
/// A tool that matched a search or a name lookup, with its ranking score.
struct Match {
    score: SearchScore,
    server: String,
    tool: Tool,
}
/// Ranked search answers with its best matches; a plain listing returns the
/// catalog page instead.
const SEARCH_LIMIT: usize = 8;
const LIST_LIMIT: usize = 20;
/// Weights of one query term matching the tool name, an argument, or a description.
/// Exact token matches strictly outrank prefixes, and any name match outweighs
/// matching only in arguments and descriptions.
const NAME_EXACT_WEIGHT: usize = 10;
const NAME_PREFIX_WEIGHT: usize = 7;
const ARGUMENT_EXACT_WEIGHT: usize = 4;
const ARGUMENT_PREFIX_WEIGHT: usize = 3;
const DESCRIPTION_EXACT_WEIGHT: usize = 2;
const DESCRIPTION_PREFIX_WEIGHT: usize = 1;
/// Model-visible MCP tools. Tool selection degrades past 30-50 tools, so the
/// catalog keeps the most recently selected or called ones inside that band.
const EXPOSED_LIMIT: usize = 32;
/// Lowercase word tokens: split on non-alphanumeric separators, camelCase, and
/// acronym boundaries, so `getHTTPResponse` and `get http response` agree.
fn tokens(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    for word in text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
    {
        let chars: Vec<char> = word.chars().collect();
        let mut start = 0;
        for index in 1..chars.len() {
            let previous = chars[index - 1];
            let current = chars[index];
            let next_lower = chars.get(index + 1).is_some_and(|c| c.is_lowercase());
            let camel_boundary =
                current.is_uppercase() && (previous.is_lowercase() || previous.is_numeric());
            let acronym_boundary = previous.is_uppercase() && current.is_uppercase() && next_lower;
            if camel_boundary || acronym_boundary {
                let segment: String = chars[start..index].iter().collect();
                tokens.push(segment.to_lowercase());
                start = index;
            }
        }
        let tail: String = chars[start..].iter().collect();
        tokens.push(tail.to_lowercase());
    }
    tokens
}
fn resolve_local_ref<'a>(root: &'a Map<String, Value>, reference: &str) -> Option<&'a Value> {
    let pointer = reference.strip_prefix('#')?;
    let segments = pointer.strip_prefix('/')?;
    let mut current: Option<&Value> = None;
    for (index, segment) in segments.split('/').enumerate() {
        let key = if segment.contains('~') {
            std::borrow::Cow::Owned(segment.replace("~1", "/").replace("~0", "~"))
        } else {
            std::borrow::Cow::Borrowed(segment)
        };
        current = match (index, current) {
            (0, None) => root.get(key.as_ref()),
            (_, Some(Value::Object(map))) => map.get(key.as_ref()),
            (_, Some(Value::Array(items))) => key.parse::<usize>().ok().and_then(|i| items.get(i)),
            _ => return None,
        };
        current?;
    }
    current
}
/// Argument names and descriptions of an input schema, tokenized (resolving local `$ref`).
fn schema_tokens(
    schema: &Map<String, Value>,
    root: &Map<String, Value>,
    visited_refs: &mut BTreeSet<String>,
    names: &mut Vec<String>,
    descriptions: &mut Vec<String>,
) {
    if let Some(reference) = schema.get("$ref").and_then(Value::as_str)
        && visited_refs.insert(reference.to_owned())
        && let Some(target) = resolve_local_ref(root, reference)
    {
        schema_value(target, root, visited_refs, names, descriptions);
    }
    if let Some(description) = schema.get("description").and_then(Value::as_str) {
        descriptions.extend(tokens(description));
    }
    for (argument, subschema) in schema
        .get("properties")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        names.extend(tokens(argument));
        schema_value(subschema, root, visited_refs, names, descriptions);
    }
    if let Some(Value::Object(additional)) = schema.get("additionalProperties") {
        schema_tokens(additional, root, visited_refs, names, descriptions);
    }
    for keyword in ["items", "prefixItems", "anyOf", "oneOf", "allOf"] {
        match schema.get(keyword) {
            Some(Value::Array(variants)) => {
                for variant in variants {
                    schema_value(variant, root, visited_refs, names, descriptions);
                }
            }
            Some(schema) => schema_value(schema, root, visited_refs, names, descriptions),
            None => {}
        }
    }
}
fn schema_value(
    value: &Value,
    root: &Map<String, Value>,
    visited_refs: &mut BTreeSet<String>,
    names: &mut Vec<String>,
    descriptions: &mut Vec<String>,
) {
    match value {
        Value::Object(schema) => schema_tokens(schema, root, visited_refs, names, descriptions),
        Value::Array(items) => {
            for item in items {
                schema_value(item, root, visited_refs, names, descriptions);
            }
        }
        _ => {}
    }
}
/// Query terms, deduplicated: order and repetition cannot change the ranking.
fn search_terms(query: &str) -> Vec<String> {
    let mut terms = tokens(query);
    terms.sort();
    terms.dedup();
    terms
}
fn field_score(tokens: &[String], term: &str, exact_weight: usize, prefix_weight: usize) -> usize {
    if tokens.iter().any(|token| token == term) {
        exact_weight
    } else if tokens.iter().any(|token| token.starts_with(term)) {
        prefix_weight
    } else {
        0
    }
}
/// Rank a tool for a query by term coverage first, then exact/prefix field weights.
fn search_score(
    name: &str,
    description: Option<&str>,
    schema: &Map<String, Value>,
    terms: &[String],
) -> SearchScore {
    let name_tokens = tokens(name);
    let mut description_tokens = tokens(description.unwrap_or(""));
    let mut argument_tokens = Vec::new();
    let mut visited_refs = BTreeSet::new();
    schema_tokens(
        schema,
        schema,
        &mut visited_refs,
        &mut argument_tokens,
        &mut description_tokens,
    );
    let mut score = SearchScore::default();
    for term in terms {
        let term = term.as_str();
        let points = field_score(&name_tokens, term, NAME_EXACT_WEIGHT, NAME_PREFIX_WEIGHT)
            + field_score(
                &argument_tokens,
                term,
                ARGUMENT_EXACT_WEIGHT,
                ARGUMENT_PREFIX_WEIGHT,
            )
            + field_score(
                &description_tokens,
                term,
                DESCRIPTION_EXACT_WEIGHT,
                DESCRIPTION_PREFIX_WEIGHT,
            );
        if points > 0 {
            score.matched_terms += 1;
            score.points += points;
        }
    }
    score
}
fn validate_tool_names(tools: &[Tool]) -> Result<()> {
    let mut names = BTreeSet::new();
    ensure!(
        tools
            .iter()
            .all(|tool| !tool.name.is_empty() && names.insert(tool.name.as_ref())),
        "Invalid or duplicate MCP tool name"
    );
    Ok(())
}
fn replace_tools(manager: &Manager, entry: &Entry, tools: Vec<Tool>) {
    // Keep the same lock order as declarations(). Invalid or removed schemas cannot leak
    // into the next model request through a previously exposed name.
    let mut exposed = manager.exposed.lock().unwrap();
    let mut cached = entry.tools.lock().unwrap();
    exposed.retain(|(current_server, current_tool)| {
        current_server != &entry.name
            || tools
                .iter()
                .find(|tool| tool.name.as_ref() == current_tool.as_str())
                .is_some_and(|tool| {
                    input_validator(&Value::Object((*tool.input_schema).clone())).is_ok()
                })
    });
    *cached = tools;
}

#[cfg(test)]
mod output_tests;
#[cfg(test)]
mod prompt_tests;
#[cfg(test)]
mod registry_tests;

#[cfg(test)]
mod tests {
    use super::*;
    async fn mock_http(axum::Json(request): axum::Json<Value>) -> axum::response::Response {
        use axum::response::IntoResponse;
        let result = match request["method"].as_str() {
            Some("initialize") => {
                json!({"protocolVersion":request["params"]["protocolVersion"],"capabilities":{"tools":{}},"serverInfo":{"name":"test","version":"1"}})
            }
            Some("tools/list") => {
                json!({"tools":[{"name":"echo","description":"Echo text","inputSchema":{"type":"object","properties":{"text":{"type":"string"}}}}]})
            }
            Some("tools/call") => {
                json!({"content":[{"type":"text","text":request["params"]["arguments"]["text"]}],"isError":false})
            }
            _ => return axum::http::StatusCode::NO_CONTENT.into_response(),
        };
        axum::Json(json!({"jsonrpc":"2.0","id":request["id"],"result":result})).into_response()
    }
    #[test]
    fn oauth_project_patch_replaces_inherits_and_clears() {
        let mut config: Config = serde_json::from_value(json!({"mcpServers":{"remote":{
            "url":"https://example.com/mcp", "oauth":{"clientId":"global", "scopes":["global"]}
        }}}))
        .unwrap();
        let patch: Patch =
            serde_json::from_value(json!({"mcpServers":{"remote":{"description":"new"}}})).unwrap();
        patch.apply(&mut config);
        assert_eq!(
            config.mcp_servers["remote"]
                .oauth
                .as_ref()
                .unwrap()
                .client_id
                .as_deref(),
            Some("global")
        );
        let patch: Patch = serde_json::from_value(
            json!({"mcpServers":{"remote":{"oauth":{"scopes":["project"]}}}}),
        )
        .unwrap();
        patch.apply(&mut config);
        let oauth = config.mcp_servers["remote"].oauth.as_ref().unwrap();
        assert!(oauth.client_id.is_none());
        assert_eq!(oauth.scopes, ["project"]);
        let patch: Patch =
            serde_json::from_value(json!({"mcpServers":{"remote":{"oauth":null}}})).unwrap();
        patch.apply(&mut config);
        assert!(config.mcp_servers["remote"].oauth.is_none());
        // Adding OAuth must not invalidate restored aliases for old, non-OAuth definitions.
        assert!(
            serde_json::to_value(&config.mcp_servers["remote"])
                .unwrap()
                .get("oauth")
                .is_none()
        );
    }

    #[tokio::test]
    async fn streamable_http_discovery_call_and_idle_disconnect() {
        let home = tempfile::tempdir().unwrap();
        tokio::fs::create_dir_all(home.path().join(".config/sparrow"))
            .await
            .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let app = axum::Router::new().route("/mcp", axum::routing::post(mock_http));
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        tokio::fs::write(home.path().join(".config/sparrow/mcp.json"),serde_json::to_vec(&json!({"mcpServers":{"test":{"url":url}},"settings":{"timeoutMs":2000,"idleTimeoutMs":50}})).unwrap()).await.unwrap();
        let manager = Manager::load(home.path(), home.path(), watch::channel(0).0)
            .await
            .unwrap();
        assert_eq!(manager.snapshots()[0].status, McpStatus::NotConnected);
        let output = manager
            .execute(
                json!({"tool":"test:echo","args":{"text":"hello"}}),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(output.text, "hello");
        assert_eq!(manager.snapshots()[0].tools, vec!["echo"]);
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(manager.snapshots()[0].status, McpStatus::NotConnected);
        let output = manager
            .execute(json!({"describe":"test:echo"}), &CancellationToken::new())
            .await
            .unwrap();
        assert!(output.text.contains("inputSchema"));
        manager.close().await;
        server.abort();
        let _ = server.await;
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn stdio_discovery_call_and_child_cleanup() {
        let home = tempfile::tempdir().unwrap();
        tokio::fs::create_dir_all(home.path().join(".config/sparrow"))
            .await
            .unwrap();
        let script = r#"
printf '%s' "$$" > child.pid
printf 'MCP startup diagnostic\n' >&2
while IFS= read -r request; do
    id_pattern='"id":([0-9]+|"[^"]+")'
    [[ $request =~ $id_pattern ]] || continue
    id=${BASH_REMATCH[1]}
    if [[ $request == *'"method":"initialize"'* ]]; then
        version_pattern='"protocolVersion":"([^"]+)"'
        [[ $request =~ $version_pattern ]] || exit 1
        result='{"protocolVersion":"'${BASH_REMATCH[1]}'","capabilities":{"tools":{}},"serverInfo":{"name":"fixture","version":"1"}}'
    elif [[ $request == *'"method":"tools/list"'* ]]; then
        result='{"tools":[{"name":"hello","inputSchema":{"type":"object"}}]}'
    elif [[ $request == *'"method":"tools/call"'* ]]; then
        printf 'MCP tool diagnostic\n' >&2
        result='{"content":[{"type":"text","text":"hello"}],"isError":false}'
    else
        continue
    fi
    printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
"#;
        tokio::fs::write(home.path().join(".config/sparrow/mcp.json"),serde_json::to_vec(&json!({"mcpServers":{"local":{"command":"bash","args":["-c",script]}},"settings":{"timeoutMs":2000}})).unwrap()).await.unwrap();
        let manager = Manager::load(home.path(), home.path(), watch::channel(0).0)
            .await
            .unwrap();
        let output = manager
            .execute(json!({"tool":"local:hello"}), &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(output.text, "hello");
        let pid: i32 = tokio::fs::read_to_string(home.path().join("child.pid"))
            .await
            .unwrap()
            .parse()
            .unwrap();
        manager.close().await;
        tokio::time::timeout(Duration::from_secs(2), async {
            while unsafe { libc::kill(pid, 0) } == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("MCP child was not cleaned up");
    }

    #[tokio::test]
    async fn connect_can_be_cancelled_while_waiting_for_the_connection_lock() {
        let home = tempfile::tempdir().unwrap();
        tokio::fs::create_dir_all(home.path().join(".config/sparrow"))
            .await
            .unwrap();
        tokio::fs::write(
            home.path().join(".config/sparrow/mcp.json"),
            br#"{"mcpServers":{"slow":{"command":"definitely-missing"}}}"#,
        )
        .await
        .unwrap();
        let manager = Manager::load(home.path(), home.path(), watch::channel(0).0)
            .await
            .unwrap();
        let entry = manager.entry("slow").unwrap();
        let locked = entry.connection.lock().await;
        let cancel = CancellationToken::new();
        let mut operation = Box::pin(manager.execute(json!({"connect":"slow"}), &cancel));
        assert!(futures_util::poll!(operation.as_mut()).is_pending());
        cancel.cancel();
        let result = tokio::time::timeout(Duration::from_secs(1), &mut operation).await;
        drop(operation);
        drop(locked);
        manager.close().await;
        assert!(result.unwrap().is_err());
        assert_eq!(manager.snapshots()[0].status, McpStatus::NotConnected);
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn connect_cancellation_and_shutdown_clean_up_stalled_children_promptly() {
        let script = r#"
printf '%s' "$$" > child.pid
while IFS= read -r request; do
    id_pattern='"id":([0-9]+|"[^"]+")'
    [[ $request =~ $id_pattern ]] || continue
    id=${BASH_REMATCH[1]}
    if [[ $request == *'"method":"initialize"'* ]]; then
        if [[ $STALL_INITIALIZE == 1 ]]; then
            printf ready > stage
            continue
        fi
        version_pattern='"protocolVersion":"([^"]+)"'
        [[ $request =~ $version_pattern ]] || exit 1
        printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"%s","capabilities":{"tools":{}},"serverInfo":{"name":"stalled","version":"1"}}}\n' "$id" "${BASH_REMATCH[1]}"
    elif [[ $request == *'"method":"tools/list"'* ]]; then
        printf ready > stage
    fi
done
"#;
        for stall_initialize in [true, false] {
            for shutdown in [false, true] {
                let home = tempfile::tempdir().unwrap();
                tokio::fs::create_dir_all(home.path().join(".config/sparrow"))
                    .await
                    .unwrap();
                tokio::fs::write(
                    home.path().join(".config/sparrow/mcp.json"),
                    serde_json::to_vec(&json!({"mcpServers":{"slow":{"command":"bash","args":["-c",script],"env":{"STALL_INITIALIZE":if stall_initialize { "1" } else { "0" }}}},"settings":{"timeoutMs":60000}})).unwrap(),
                ).await.unwrap();
                let manager = Manager::load(home.path(), home.path(), watch::channel(0).0)
                    .await
                    .unwrap();
                let cancel = CancellationToken::new();
                let mut operation = Box::pin(manager.execute(json!({"connect":"slow"}), &cancel));
                tokio::select! {
                    result = &mut operation => panic!("Unexpected connect result: {:?}", result.err()),
                    ready = tokio::time::timeout(Duration::from_secs(3), async {
                        while !home.path().join("stage").exists() {
                            tokio::time::sleep(Duration::from_millis(5)).await;
                        }
                    }) => ready.unwrap(),
                }
                let pid: i32 = tokio::fs::read_to_string(home.path().join("child.pid"))
                    .await
                    .unwrap()
                    .parse()
                    .unwrap();
                let close = if shutdown {
                    let manager = manager.clone();
                    Some(tokio::spawn(async move { manager.close().await }))
                } else {
                    cancel.cancel();
                    None
                };
                let result = tokio::time::timeout(Duration::from_secs(1), &mut operation).await;
                drop(operation);
                if let Some(close) = close {
                    tokio::time::timeout(Duration::from_secs(1), close)
                        .await
                        .unwrap()
                        .unwrap();
                }
                tokio::time::timeout(Duration::from_secs(2), async {
                    while unsafe { libc::kill(pid, 0) } == 0 {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                })
                .await
                .expect("Cancelled MCP child was not cleaned up");
                if !shutdown {
                    assert_eq!(manager.snapshots()[0].status, McpStatus::Failed);
                    assert!(manager.snapshots()[0].enabled);
                }
                manager.close().await;
                assert!(
                    result.is_ok(),
                    "connect waited for timeout: init={stall_initialize}, shutdown={shutdown}"
                );
                assert!(result.unwrap().is_err());
            }
        }
    }
    #[tokio::test]
    async fn status_is_lazy_and_toggles_are_session_local() {
        let home = tempfile::tempdir().unwrap();
        tokio::fs::create_dir_all(home.path().join(".config/sparrow"))
            .await
            .unwrap();
        tokio::fs::write(
            home.path().join(".config/sparrow/mcp.json"),
            br#"{"mcpServers":{"local":{"command":"definitely-missing"}}}"#,
        )
        .await
        .unwrap();
        let manager = Manager::load(home.path(), home.path(), watch::channel(0).0)
            .await
            .unwrap();
        assert_eq!(manager.snapshots()[0].status, McpStatus::NotConnected);
        manager.set_enabled("local", false).await.unwrap();
        assert_eq!(manager.snapshots()[0].status, McpStatus::Disabled);
        assert!(manager.discover("local").is_err());
        assert!(manager.set_enabled("missing", true).await.is_err());
        manager.close().await;
    }
    async fn write_json(path: &Path, value: &Value) {
        tokio::fs::create_dir_all(path.parent().unwrap())
            .await
            .unwrap();
        tokio::fs::write(path, serde_json::to_vec(value).unwrap())
            .await
            .unwrap();
    }
    #[tokio::test]
    async fn project_configuration_merges_fields_over_global() {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        write_json(
            &home.path().join(".config/sparrow/mcp.json"),
            &json!({"mcpServers":{"local":{"command":"global","args":["a"],"env":{"A":"1"},"description":"global","disabled":true}},"settings":{"timeoutMs":5000}}),
        )
        .await;
        write_json(
            &project.path().join(".sparrow/mcp.json"),
            &json!({"mcpServers":{"local":{"args":["b"],"disabled":false},"fresh":{"command":"project-only"}},"settings":{"idleTimeoutMs":1234}}),
        )
        .await;
        let manager = Manager::load(home.path(), project.path(), watch::channel(0).0)
            .await
            .unwrap();
        let local = &manager.entries["local"].definition;
        assert_eq!(local.command.as_deref(), Some("global"));
        assert_eq!(local.args, ["b"]);
        assert_eq!(
            local.env,
            BTreeMap::from([("A".to_string(), "1".to_string())])
        );
        assert_eq!(local.description.as_deref(), Some("global"));
        assert!(!local.disabled);
        assert!(manager.entries["local"].enabled.load(Ordering::Relaxed));
        assert_eq!(
            manager.entries["local"].snapshot.lock().unwrap().status,
            McpStatus::NotConnected
        );
        // A project-only server starts from the definition defaults.
        let fresh = &manager.entries["fresh"].definition;
        assert_eq!(fresh.command.as_deref(), Some("project-only"));
        assert!(fresh.inherit_env && !fresh.disabled);
        // Settings merge per field: the project overrides idle only.
        assert_eq!(manager.timeout, Duration::from_millis(5000));
        assert_eq!(manager.idle, Duration::from_millis(1234));
        manager.close().await;
    }
    #[tokio::test]
    async fn project_configuration_clears_nullable_fields_with_null() {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        write_json(
            &home.path().join(".config/sparrow/mcp.json"),
            &json!({"mcpServers":{"switchable":{"command":"cmd","description":"d","cwd":"sub","type":"stdio"}}}),
        )
        .await;
        write_json(
            &project.path().join(".sparrow/mcp.json"),
            &json!({"mcpServers":{"switchable":{"command":null,"url":"http://127.0.0.1:1/mcp","type":"http","description":null}}}),
        )
        .await;
        let manager = Manager::load(home.path(), project.path(), watch::channel(0).0)
            .await
            .unwrap();
        let definition = &manager.entries["switchable"].definition;
        assert_eq!(definition.command, None);
        assert_eq!(definition.description, None);
        assert_eq!(definition.url.as_deref(), Some("http://127.0.0.1:1/mcp"));
        assert_eq!(definition.transport.as_deref(), Some("http"));
        // Absent fields still inherit the global values.
        assert_eq!(definition.cwd.as_deref(), Some("sub"));
        manager.close().await;
    }
    #[tokio::test]
    async fn client_servers_replace_project_definitions_wholesale() {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        write_json(
            &project.path().join(".sparrow/mcp.json"),
            &json!({"mcpServers":{"local":{"command":"project","args":["p"],"disabled":true}}}),
        )
        .await;
        let manager = Manager::load_with_servers(
            home.path(),
            project.path(),
            watch::channel(0).0,
            &BTreeMap::from([(
                "local".to_string(),
                Definition {
                    command: Some("client".into()),
                    ..Default::default()
                },
            )]),
        )
        .await
        .unwrap();
        let definition = &manager.entries["local"].definition;
        assert_eq!(definition.command.as_deref(), Some("client"));
        assert!(definition.args.is_empty());
        assert!(!definition.disabled);
        manager.close().await;
    }
    #[tokio::test]
    async fn invalid_project_configurations_fail_to_load() {
        for (patch, expected) in [
            (
                json!({"mcpServers":{"local":{"command":"c","url":"http://127.0.0.1:1/mcp"}}}),
                "exactly one command or URL",
            ),
            (
                json!({"mcpServers":{"local":{"command":"c","type":"invalid"}}}),
                "Unknown MCP transport",
            ),
            (json!({"settings":{"timeoutMs":0}}), "Invalid MCP timeout"),
        ] {
            let home = tempfile::tempdir().unwrap();
            let project = tempfile::tempdir().unwrap();
            write_json(&project.path().join(".sparrow/mcp.json"), &patch).await;
            let error = Manager::load(home.path(), project.path(), watch::channel(0).0)
                .await
                .err()
                .expect("project configuration must be rejected");
            let message = format!("{error:#}");
            assert!(message.contains(expected), "{message}");
        }
    }
    #[tokio::test]
    async fn unknown_fields_are_tolerated_in_global_and_project_configs() {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        write_json(
            &home.path().join(".config/sparrow/mcp.json"),
            &json!({
                "$schema": "https://example.com/schema.json",
                "extraGlobalRoot": 123,
                "settings": {
                    "timeoutMs": 4000,
                    "extraGlobalSettings": "ignored"
                },
                "mcpServers": {
                    "serverA": {
                        "command": "global-cmd",
                        "args": ["g1"],
                        "extraGlobalServerField": true
                    }
                }
            }),
        )
        .await;
        write_json(
            &project.path().join(".sparrow/mcp.json"),
            &json!({
                "extraProjectRoot": [1, 2, 3],
                "settings": {
                    "idleTimeoutMs": 2500,
                    "extraProjectSettings": { "nested": true }
                },
                "mcpServers": {
                    "serverA": {
                        "args": ["p1"],
                        "extraProjectServerField": "ignored"
                    },
                    "serverB": {
                        "command": "project-cmd",
                        "extraServerField": 999
                    }
                }
            }),
        )
        .await;
        let manager = Manager::load(home.path(), project.path(), watch::channel(0).0)
            .await
            .expect("configs with unknown fields must load successfully");
        assert_eq!(manager.timeout, Duration::from_millis(4000));
        assert_eq!(manager.idle, Duration::from_millis(2500));
        let server_a = &manager.entries["serverA"].definition;
        assert_eq!(server_a.command.as_deref(), Some("global-cmd"));
        assert_eq!(server_a.args, ["p1"]);
        let server_b = &manager.entries["serverB"].definition;
        assert_eq!(server_b.command.as_deref(), Some("project-cmd"));
        assert!(server_b.inherit_env);
        manager.close().await;
    }
}
