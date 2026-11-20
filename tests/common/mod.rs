#![allow(dead_code)]
use serde_json::{Value, json};
use std::{collections::HashMap, path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout, Command},
};

pub const SHELL_TOOL: &str = "bash";

pub const SHELL_WRITE_EFFECT: &str = "printf x >> effects.txt";

pub const SHELL_BG_READY: &str = "sleep 30 & printf ready > shell-ready; wait";

pub const SHELL_PARENT_READY: &str = "sleep 30 & printf ready > parent-ready; wait";

pub fn isolate_tokio_cmd(cmd: &mut Command, home: &Path) {
    cmd.env("HOME", home)
        .env("SPARROW_LOG_DIR", home.join("logs"));
}

pub fn isolate_std_cmd(cmd: &mut std::process::Command, home: &Path) {
    cmd.env("HOME", home)
        .env("SPARROW_LOG_DIR", home.join("logs"));
}

pub struct Core {
    pub child: Child,
    pub input: Option<ChildStdin>,
    output: Lines<BufReader<ChildStdout>>,
    pub events: Vec<Value>,
    responses: HashMap<u64, Value>,
    id: u64,
    /// Tests that exercise approvals can turn this off and answer manually.
    pub auto_approve: bool,
}
impl Core {
    pub fn spawn(home: &Path) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_sparrow"));
        isolate_tokio_cmd(&mut command, home);
        let mut child = command
            .arg("--acp")
            .current_dir(home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let input = child.stdin.take();
        let output = BufReader::new(child.stdout.take().unwrap()).lines();
        Self {
            child,
            input,
            output,
            events: vec![],
            responses: HashMap::new(),
            id: 0,
            auto_approve: true,
        }
    }
    pub async fn start(home: &Path) -> Self {
        let mut core = Self::spawn(home);
        let initialized = core.call("initialize", json!({"protocolVersion":1,"clientCapabilities":{},"clientInfo":{"name":"test","version":"1"}})).await;
        assert_eq!(initialized["protocolVersion"], 1);
        assert_eq!(initialized["agentInfo"]["name"], "sparrow");
        core
    }
    pub async fn send(&mut self, value: Value) {
        let mut bytes = serde_json::to_vec(&value).unwrap();
        bytes.push(b'\n');
        self.input
            .as_mut()
            .unwrap()
            .write_all(&bytes)
            .await
            .unwrap();
        self.input.as_mut().unwrap().flush().await.unwrap();
    }
    pub async fn request(&mut self, method: &str, params: Value) -> u64 {
        self.id += 1;
        let id = self.id;
        self.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .await;
        id
    }
    pub async fn read(&mut self) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(8), self.output.next_line())
            .await
            .expect("ACP response timed out")
            .unwrap()
            .expect("ACP stdout closed");
        let value: Value =
            serde_json::from_str(&line).expect("stdout must contain only ACP messages");
        assert_eq!(value["jsonrpc"], "2.0");
        value
    }
    pub async fn response(&mut self, id: u64) -> Value {
        if let Some(response) = self.responses.remove(&id) {
            return response;
        }
        loop {
            let value = self.read().await;
            if value.get("method") == Some(&Value::String("session/request_permission".into())) {
                let request_id = value["id"].clone();
                self.events.push(value);
                if self.auto_approve {
                    self.send(json!({
                        "jsonrpc": "2.0",
                        "id": request_id,
                        "result": {"outcome": {"outcome": "selected", "optionId": "allow_once"}}
                    }))
                    .await;
                }
            } else if value.get("method").is_none() && value["id"].is_u64() {
                let response_id = value["id"].as_u64().unwrap();
                if response_id == id {
                    return value;
                }
                self.responses.insert(response_id, value);
            } else {
                self.events.push(value);
            }
        }
    }
    pub async fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.request(method, params).await;
        let response = self.response(id).await;
        assert!(response.get("error").is_none(), "{response}");
        response["result"].clone()
    }
    pub async fn new_session(&mut self, cwd: &Path) -> String {
        self.call("session/new", json!({"cwd":cwd,"mcpServers":[]}))
            .await["sessionId"]
            .as_str()
            .unwrap()
            .into()
    }
    pub async fn extension(&mut self, id: &str, action: Value) -> Value {
        self.call("_sparrow/session", json!({"sessionId":id,"action":action}))
            .await
    }
    /// Read until the agent asks for tool permission and return that request.
    pub async fn wait_for_permission(&mut self) -> Value {
        loop {
            let value = self.read().await;
            if value.get("method") == Some(&Value::String("session/request_permission".into())) {
                self.events.push(value.clone());
                return value;
            }
            if value.get("method").is_none() && value["id"].is_u64() {
                self.responses.insert(value["id"].as_u64().unwrap(), value);
            } else {
                self.events.push(value);
            }
        }
    }
    /// Read until the agent asks for tool permission, then approve it once.
    /// Tests that need to inspect or deny a request can call `read`/`send` directly.
    pub async fn approve_next_permission(&mut self) {
        loop {
            let value = self.read().await;
            if value.get("method") == Some(&Value::String("session/request_permission".into())) {
                let request_id = value["id"].clone();
                self.events.push(value);
                self.send(json!({
                    "jsonrpc": "2.0",
                    "id": request_id,
                    "result": {"outcome": {"outcome": "selected", "optionId": "allow_once"}}
                }))
                .await;
                return;
            }
            if value.get("method").is_none() && value["id"].is_u64() {
                self.responses.insert(value["id"].as_u64().unwrap(), value);
            } else {
                self.events.push(value);
            }
        }
    }
    pub async fn stop(&mut self) {
        self.input.take();
        let status = tokio::time::timeout(Duration::from_secs(5), self.child.wait())
            .await
            .expect("ACP did not exit on EOF")
            .unwrap();
        assert!(status.success(), "ACP exited with {status}");
    }
}

pub fn configure(home: &Path) {
    let config = home.join(".config/sparrow");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("config.json"),
        include_bytes!("../fixtures/config.json"),
    )
    .unwrap();
    std::fs::write(
        config.join("models.json"),
        include_bytes!("../fixtures/models.json"),
    )
    .unwrap();
}
