use std::{
    collections::VecDeque,
    path::Path,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::json;
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::{Child, Command as ProcessCommand},
    time,
};

use super::client::RpcClient;
use crate::{
    logging::{self, Level, log},
    protocol::{AgentState, PROTOCOL_VERSION},
};

/// Own the managed Node process and its startup/shutdown handshake.
pub(crate) struct CoreProcess {
    child: Child,
    pub(super) client: RpcClient,
    diagnostics: Arc<Mutex<VecDeque<String>>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Ready {
    r#type: String,
    protocol_version: u32,
    port: u16,
    token: String,
    log_file: String,
}

impl CoreProcess {
    pub(crate) async fn start(directory: Option<&Path>) -> Result<Self> {
        Self::start_with_environment(directory, &[]).await
    }

    async fn start_with_environment(
        directory: Option<&Path>,
        environment: &[(&str, std::ffi::OsString)],
    ) -> Result<Self> {
        let mut command = core_command(directory)?;
        let token = uuid::Uuid::new_v4().to_string();
        let client = RpcClient::new(token.clone())?;
        command
            .args(["--port", "0"])
            .env("SPARROW_RPC_TOKEN", &token)
            .env("SPARROW_MANAGED", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some((directory, run_id)) = logging::context() {
            command
                .env("SPARROW_LOG_DIR", directory)
                .env("SPARROW_RUN_ID", run_id);
        }
        for (name, value) in environment {
            command.env(name, value);
        }
        log(Level::Info, "Starting managed core", json!({}));
        let child = command.spawn().context("Cannot start Node core")?;
        let mut process = Self {
            child,
            client,
            diagnostics: Arc::new(Mutex::new(VecDeque::new())),
        };
        match process.read_ready().await {
            Ok(ready) => {
                if ready.r#type != "ready"
                    || ready.protocol_version != PROTOCOL_VERSION
                    || ready.token != token
                    || ready.port == 0
                {
                    process.stop().await;
                    bail!("Core protocol handshake failed");
                }
                process.client.set_port(ready.port);
                log(
                    Level::Info,
                    "Managed core ready",
                    json!({"port": ready.port, "protocolVersion": ready.protocol_version, "coreLogFile": ready.log_file}),
                );
                Ok(process)
            }
            Err(error) => {
                process.stop().await;
                let logs = process
                    .diagnostics
                    .lock()
                    .expect("diagnostics lock poisoned")
                    .iter()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("\n");
                Err(error).context(format!("Core startup failed:\n{logs}"))
            }
        }
    }

    async fn read_ready(&mut self) -> Result<Ready> {
        let stdout = self.child.stdout.take().context("Missing core stdout")?;
        let stderr = self.child.stderr.take().context("Missing core stderr")?;
        // Drain logs off-screen; never let child output corrupt the full-screen terminal.
        let diagnostics = Arc::clone(&self.diagnostics);
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                log(
                    Level::Warn,
                    "Core stderr received",
                    json!({"bytes": line.len()}),
                );
                let mut logs = diagnostics.lock().expect("diagnostics lock poisoned");
                if logs.len() == 16 {
                    logs.pop_front();
                }
                logs.push_back(line.chars().take(1024).collect());
            }
        });
        let mut lines = BufReader::new(stdout).lines();
        let line = time::timeout(Duration::from_secs(15), lines.next_line())
            .await
            .context("Core startup timed out")??
            .context("Core exited before handshake")?;
        let ready = serde_json::from_str(&line).context("Invalid core handshake")?;
        tokio::spawn(async move {
            while let Ok(Some(line)) = lines.next_line().await {
                log(
                    Level::Warn,
                    "Unexpected core stdout after handshake",
                    json!({"bytes": line.len()}),
                );
            }
        });
        Ok(ready)
    }

    pub(crate) async fn initialize(&mut self, resume: bool) -> Result<AgentState> {
        self.client
            .call(
                "agent.initialize",
                json!({
                    "protocolVersion": PROTOCOL_VERSION, "resume": resume,
                }),
            )
            .await
    }

    #[cfg(test)]
    pub(super) async fn start_for_test(directory: &Path, home: &Path) -> Result<Self> {
        Self::start_with_environment(
            Some(directory),
            &[
                ("HOME", home.as_os_str().to_owned()),
                ("OPENAI_API_KEY", "test-key".into()),
                ("SPARROW_LOG_DIR", home.join("logs").into_os_string()),
                ("SPARROW_LOG_LEVEL", "info".into()),
                ("SPARROW_RUN_ID", uuid::Uuid::new_v4().to_string().into()),
            ],
        )
        .await
    }

    pub(crate) async fn stop(&mut self) {
        // Closing the parent pipe makes core cancel tools and drain RPC before exiting.
        self.child.stdin.take();
        if !matches!(
            time::timeout(Duration::from_secs(12), self.child.wait()).await,
            Ok(Ok(_))
        ) {
            log(Level::Warn, "Forcing managed core termination", json!({}));
            let _ = self.child.start_kill();
            let _ = self.child.wait().await;
        }
        log(Level::Info, "Managed core stopped", json!({}));
    }
}

fn core_command(directory: Option<&Path>) -> Result<ProcessCommand> {
    #[cfg(feature = "bundled-core")]
    if directory.is_none() {
        return super::bundled::command();
    }
    let directory = directory
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")))
        .canonicalize()
        .context("Cannot find core directory; use --core-dir <sparrow checkout>")?;
    let loader = directory.join("node_modules/tsx/dist/loader.mjs");
    let entry = directory.join("core/main.ts");
    if !loader.is_file() || !entry.is_file() {
        bail!(
            "Core source/dependencies are missing. Run pnpm install in {}",
            directory.display()
        );
    }
    let mut command = ProcessCommand::new("node");
    command.arg("--import").arg(loader).arg(entry);
    Ok(command)
}

#[cfg(test)]
#[path = "process_test.rs"]
mod tests;
