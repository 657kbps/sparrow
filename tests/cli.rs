//! Exercises the real executable, not an in-memory router; no Node.js or model service.
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

struct Core {
    child: Child,
    ready: Value,
    _home: tempfile::TempDir,
}
impl Core {
    fn start(port: u16) -> Self {
        let home = tempfile::tempdir().unwrap();
        let config = home.path().join(".config/sparrow");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(
            config.join("config.json"),
            include_bytes!("../assets/config.example.json"),
        )
        .unwrap();
        std::fs::write(
            config.join("models.json"),
            include_bytes!("../assets/models.example.json"),
        )
        .unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_sparrow"))
            .args(["--rpc", "--port", &port.to_string()])
            .env("HOME", home.path())
            .env("SPARROW_LOG_DIR", home.path().join("logs"))
            .env("SPARROW_MANAGED", "1")
            .env_remove("SPARROW_RPC_TOKEN")
            .current_dir(home.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        let ready: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(ready["type"], "ready");
        assert_eq!(ready["protocolVersion"], 5);
        assert!(ready["logFile"].as_str().unwrap().contains("sparrow-"));
        assert!(ready["logFile"].as_str().unwrap().ends_with(".log"));
        Self {
            child,
            ready,
            _home: home,
        }
    }
    fn wait(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                assert!(status.success());
                return;
            }
            assert!(Instant::now() < deadline, "Core did not shut down");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
impl Drop for Core {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
#[test]
fn help_advertises_native_modes_and_no_source_checkout_option() {
    let home = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_sparrow"))
        .env("SPARROW_LOG_DIR", home.path())
        .arg("--help")
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("--rpc"));
    assert!(!text.contains("--core-dir"));
}
#[tokio::test]
async fn rpc_only_mode_falls_back_from_occupied_port_and_exits_on_eof() {
    let occupied = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let mut core = Core::start(occupied.local_addr().unwrap().port());
    let port = core.ready["port"].as_u64().unwrap();
    assert_ne!(port, occupied.local_addr().unwrap().port() as u64);
    let result:Value = reqwest::Client::new().post(format!("http://127.0.0.1:{port}/rpc"))
        .bearer_auth(core.ready["token"].as_str().unwrap())
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"agent.initialize","params":{"protocolVersion":5}}))
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(result["result"]["busy"], false);
    let session_id = result["result"]["sessionId"].clone();
    let pid = core.child.id();
    let models_path = core._home.path().join(".config/sparrow/models.json");
    let mut models: Value = serde_json::from_slice(&std::fs::read(&models_path).unwrap()).unwrap();
    models["providers"]
        .as_object_mut()
        .unwrap()
        .retain(|name, _| name == "xiaomi");
    std::fs::write(&models_path, serde_json::to_vec(&models).unwrap()).unwrap();
    let reloaded: Value = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap()
        .post(format!("http://127.0.0.1:{port}/rpc"))
        .bearer_auth(core.ready["token"].as_str().unwrap())
        .json(&json!({"jsonrpc":"2.0","id":3,"method":"agent.reload"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(reloaded.get("error").is_none(), "{reloaded}");
    assert_eq!(reloaded["result"]["sessionId"], session_id);
    assert_eq!(reloaded["result"]["modelName"], "mimo-v2.6-pro");
    assert_eq!(core.child.id(), pid);
    assert!(core.child.try_wait().unwrap().is_none());
    let result: Value = reqwest::Client::new()
        .post(format!("http://127.0.0.1:{port}/rpc"))
        .bearer_auth(core.ready["token"].as_str().unwrap())
        .json(&json!({"jsonrpc":"2.0","id":2,"method":"agent.compact"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(result["error"]["code"], -32000);
    assert!(
        result["error"]["message"]
            .as_str()
            .unwrap()
            .contains("No conversation to compact")
    );
    // A pipe rather than a terminal proves this mode never starts the TUI.
    core.child.stdin.take();
    core.wait();
    let log = std::fs::read_to_string(core.ready["logFile"].as_str().unwrap()).unwrap();
    assert!(log.contains("INFO") && log.contains("Agent initialized"));
    assert!(
        log.lines()
            .all(|line| serde_json::from_str::<Value>(line).is_err())
    );
}
#[cfg(unix)]
#[tokio::test]
async fn mcp_stdio_server_diagnostics_never_reach_the_parent_terminal() {
    use std::io::Read;

    let mut core = Core::start(0);
    let script = r#"
trap 'printf "MCP shutdown diagnostic\n" >&2' EXIT
printf "SearXNG URLs: http://example.invalid/\n" >&2
printf "npm notice run mcp-server\n" >&2
# More than a pipe buffer: discarded diagnostics must not stall initialization.
printf '%*s' 131072 '' >&2
while IFS= read -r request; do
    id_pattern='"id":([0-9]+|"[^"]+")'
    [[ $request =~ $id_pattern ]] || continue
    id=${BASH_REMATCH[1]}
    if [[ $request == *'"method":"initialize"'* ]]; then
        version_pattern='"protocolVersion":"([^"]+)"'
        [[ $request =~ $version_pattern ]] || exit 1
        result='{"protocolVersion":"'${BASH_REMATCH[1]}'","capabilities":{"tools":{}},"serverInfo":{"name":"noisy","version":"1"}}'
    elif [[ $request == *'"method":"tools/list"'* ]]; then
        result='{"tools":[{"name":"hello","inputSchema":{"type":"object"}}]}'
    else
        continue
    fi
    printf "MCP request diagnostic\n" >&2
    printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
"#;
    std::fs::write(
        core._home.path().join(".config/sparrow/mcp.json"),
        serde_json::to_vec(&json!({
            "mcpServers":{"noisy":{"command":"bash","args":["-c",script]}},
            "settings":{"timeoutMs":2000}
        }))
        .unwrap(),
    )
    .unwrap();
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap();
    let url = format!("http://127.0.0.1:{}/rpc", core.ready["port"]);
    let request = |method: &str, params: Value| {
        client
            .post(&url)
            .bearer_auth(core.ready["token"].as_str().unwrap())
            .json(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}))
    };
    let initialized: Value = request("agent.initialize", json!({"protocolVersion":5}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(initialized.get("error").is_none(), "{initialized}");
    let discovered: Value = request("mcp.discover", json!({"server":"noisy"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(discovered.get("error").is_none(), "{discovered}");
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let state: Value = request("agent.state", json!({}))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            let server = &state["result"]["mcpServers"][0];
            assert_ne!(server["status"], "failed", "{state}");
            if server["status"] == "connected" {
                assert_eq!(server["tools"], json!(["hello"]));
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    core.child.stdin.take();
    core.wait();
    let mut stderr = String::new();
    core.child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert!(
        stderr.is_empty(),
        "MCP diagnostics leaked to the terminal: {stderr}"
    );
}

#[cfg(unix)]
#[test]
fn sigterm_exits_with_the_managed_stdin_pipe_still_open() {
    let mut core = Core::start(0);
    unsafe {
        libc::kill(core.child.id() as i32, libc::SIGTERM);
    }
    core.wait();
}
