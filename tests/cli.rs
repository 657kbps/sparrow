//! Exercises the real executable and its stdio ACP v1 boundary.
mod common;
use common::{Core, configure};
use serde_json::{Value, json};
use std::process::Command;
#[cfg(unix)]
use std::time::Duration;

#[test]
fn help_advertises_acp_and_removes_http_rpc() {
    let home = tempfile::tempdir().unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_sparrow"));
    common::isolate_std_cmd(&mut cmd, home.path());
    let output = cmd.arg("--help").output().unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("--acp"));
    assert!(!text.contains("--rpc") && !text.contains("--port") && !text.contains("--core-dir"));
}
#[test]
fn help_wraps_long_descriptions_aligned_to_description_column() {
    let home = tempfile::tempdir().unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_sparrow"));
    common::isolate_std_cmd(&mut cmd, home.path());
    let output = cmd.arg("--help").output().unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    let acp_index = lines
        .iter()
        .position(|line| line.contains("--acp"))
        .expect("missing --acp in help");
    let first = lines[acp_index];
    let second = lines
        .get(acp_index + 1)
        .expect("expected --acp description to wrap at 100 columns");
    let description_column = first
        .find("Serve Agent")
        .expect("missing --acp description");
    let continuation_column = second.len() - second.trim_start().len();
    assert_eq!(continuation_column, description_column, "{text}");
    assert!(second.trim_start().starts_with("terminal UI"), "{text}");
}
#[test]
fn mcp_logout_needs_no_model_setup_and_does_not_start_stdio_servers() {
    let home = tempfile::tempdir().unwrap();
    let directory = home.path().join(".config/sparrow");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        directory.join("mcp.json"),
        serde_json::to_vec(&json!({
            "mcpServers": {
                "remote": { "url": "https://example.invalid/mcp" },
                "local": { "command": "sparrow-this-command-must-never-start" }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_sparrow"));
    common::isolate_std_cmd(&mut cmd, home.path());
    let output = cmd
        .current_dir(home.path())
        .args(["mcp", "logout", "remote"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("Local MCP credentials removed"));
    assert!(!directory.join("models.json").exists());
    for (server, expected) in [
        ("unknown", "Unknown MCP server"),
        ("local", "requires an HTTP server"),
    ] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_sparrow"));
        common::isolate_std_cmd(&mut cmd, home.path());
        let output = cmd
            .current_dir(home.path())
            .args(["mcp", "login", server, "--no-browser"])
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(expected),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[tokio::test]
async fn initialization_is_required_and_version_one_is_negotiated() {
    let home = tempfile::tempdir().unwrap();
    configure(home.path());
    let mut core = Core::spawn(home.path());
    let early = core
        .request("session/new", json!({"cwd":home.path(),"mcpServers":[]}))
        .await;
    assert_eq!(core.response(early).await["error"]["code"], -32600);
    let initialized = core
        .call(
            "initialize",
            json!({"protocolVersion":99,"clientCapabilities":{}}),
        )
        .await;
    assert_eq!(initialized["protocolVersion"], 1);
    assert_eq!(initialized["agentCapabilities"]["loadSession"], true);
    assert_eq!(
        initialized["agentCapabilities"]["promptCapabilities"]["image"],
        true
    );
    assert_eq!(
        initialized["agentCapabilities"]["promptCapabilities"]["audio"],
        true
    );
    assert_eq!(
        initialized["agentCapabilities"]["promptCapabilities"]["embeddedContext"],
        true
    );
    let again = core
        .request(
            "initialize",
            json!({"protocolVersion":1,"clientCapabilities":{}}),
        )
        .await;
    assert_eq!(core.response(again).await["error"]["code"], -32600);
    core.stop().await;
}

#[tokio::test]
async fn acp_headless_reload_catalog_and_eof() {
    let home = tempfile::tempdir().unwrap();
    configure(home.path());
    let mut core = Core::start(home.path()).await;
    let id = core.new_session(home.path()).await;
    let pid = core.child.id();
    let models_path = home.path().join(".config/sparrow/models.json");
    let mut models: Value = serde_json::from_slice(&std::fs::read(&models_path).unwrap()).unwrap();
    models["providers"]["deepseek"]["models"][0]["id"] = json!("deepseek-chat");
    models["providers"]["deepseek"]["models"][0]["name"] = json!("deepseek-chat");
    std::fs::write(models_path, serde_json::to_vec(&models).unwrap()).unwrap();
    let reloaded = core.extension(&id, json!({"type":"reload"})).await;
    assert_eq!(reloaded["sessionId"], id);
    assert_eq!(reloaded["modelName"], "deepseek-chat");
    assert_eq!(core.child.id(), pid);
    let request = core
        .request(
            "_sparrow/session",
            json!({"sessionId":id,"action":{"type":"compact"}}),
        )
        .await;
    let error = core.response(request).await;
    // Internal failure, not ACP's `auth_required` (`-32000`).
    assert_eq!(error["error"]["code"], -32603);
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("No conversation to compact")
    );
    let list = core.call("session/list", json!({"cwd":home.path()})).await;
    assert!(
        list["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["sessionId"] == id)
    );
    core.call("session/close", json!({"sessionId":id})).await;
    core.call("session/delete", json!({"sessionId":id})).await;
    let list = core.call("session/list", json!({})).await;
    assert!(list["sessions"].as_array().unwrap().is_empty());
    core.stop().await;
}
#[tokio::test]
async fn sessions_use_requested_directories_and_are_independent() {
    let home = tempfile::tempdir().unwrap();
    configure(home.path());
    let first = home.path().join("first");
    let second = home.path().join("second");
    std::fs::create_dir_all(&first).unwrap();
    std::fs::create_dir_all(&second).unwrap();
    let mut core = Core::start(home.path()).await;
    let a = core.new_session(&first).await;
    let b = core.new_session(&second).await;
    assert_ne!(a, b);
    let first_canonical = std::fs::canonicalize(&first).unwrap();
    let second_canonical = std::fs::canonicalize(&second).unwrap();
    assert_eq!(
        core.extension(&a, json!({"type":"state"})).await["cwd"],
        first_canonical.to_string_lossy().as_ref()
    );
    assert_eq!(
        core.extension(&b, json!({"type":"state"})).await["cwd"],
        second_canonical.to_string_lossy().as_ref()
    );
    let request = core
        .request("session/new", json!({"cwd":"relative","mcpServers":[]}))
        .await;
    assert_eq!(core.response(request).await["error"]["code"], -32602);
    let request = core
        .request(
            "session/prompt",
            json!({"sessionId":a,"prompt":[{"type":"image","data":"not base64!","mimeType":"image/png"}]}),
        )
        .await;
    assert_eq!(core.response(request).await["error"]["code"], -32602);
    let request = core.request("agent.state", json!({})).await;
    assert_eq!(core.response(request).await["error"]["code"], -32601);
    core.stop().await;
}
#[cfg(unix)]
#[tokio::test]
async fn client_mcp_stdio_diagnostics_never_reach_acp_stdout_or_parent_stderr() {
    use tokio::io::AsyncReadExt;
    let home = tempfile::tempdir().unwrap();
    configure(home.path());
    let mut core = Core::start(home.path()).await;
    let script = r#"
trap 'printf "MCP shutdown diagnostic\n" >&2' EXIT
printf "npm notice run mcp-server\n" >&2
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
    let initialized = core.call("session/new", json!({"cwd":home.path(),"mcpServers":[{"name":"noisy","command":"/bin/bash","args":["-c",script],"env":[]}]})).await;
    let id = initialized["sessionId"].as_str().unwrap();
    tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            let state = core.extension(id, json!({"type":"state"})).await;
            let server = &state["mcpServers"][0];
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
    core.stop().await;
    let mut stderr = String::new();
    core.child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .await
        .unwrap();
    assert!(stderr.is_empty(), "MCP diagnostics leaked: {stderr}");
}
#[cfg(target_os = "linux")]
#[tokio::test]
async fn hangup_interrupts_stalled_initialization_without_a_terminal() {
    use std::{
        os::unix::{ffi::OsStrExt, fs::OpenOptionsExt},
        process::Stdio,
    };

    let home = tempfile::tempdir().unwrap();
    configure(home.path());
    let path = home.path().join(".config/sparrow/models.json");
    std::fs::remove_file(&path).unwrap();
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    // A FIFO holds the blocking config reader in initialization indefinitely.
    assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_sparrow"))
        .env("HOME", home.path())
        .env("SPARROW_LOG_DIR", home.path().join("logs"))
        .current_dir(home.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let _writer = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&path)
            {
                Ok(writer) => break writer,
                Err(error) if error.raw_os_error() == Some(libc::ENXIO) => {
                    assert!(
                        child.try_wait().unwrap().is_none(),
                        "Sparrow exited before reading config"
                    );
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Err(error) => panic!("Cannot open config FIFO: {error}"),
            }
        }
    })
    .await
    .expect("Initialization did not reach the config reader");
    assert_eq!(
        unsafe { libc::kill(child.id().unwrap() as i32, libc::SIGHUP) },
        0
    );
    let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .expect("Hangup did not interrupt initialization")
        .unwrap();
    assert!(status.success(), "Sparrow exited with {status}");
}

#[cfg(unix)]
#[tokio::test]
async fn shutdown_signals_exit_with_stdin_pipe_still_open() {
    for signal in [libc::SIGHUP, libc::SIGTERM, libc::SIGINT] {
        let home = tempfile::tempdir().unwrap();
        configure(home.path());
        let mut core = Core::start(home.path()).await;
        core.new_session(home.path()).await;
        unsafe {
            assert_eq!(libc::kill(core.child.id().unwrap() as i32, signal), 0);
        }
        let status = tokio::time::timeout(Duration::from_secs(5), core.child.wait())
            .await
            .unwrap()
            .unwrap();
        assert!(status.success(), "Signal {signal}: {status}");
    }
}

#[test]
fn clean_removes_cached_images_and_old_logs_without_model_setup() {
    let home = tempfile::tempdir().unwrap();
    let images = home.path().join(".local/share/sparrow/images");
    std::fs::create_dir_all(&images).unwrap();
    std::fs::write(images.join("one.png"), b"image").unwrap();
    std::fs::write(images.join("two.png"), b"image").unwrap();
    let logs = home.path().join("logs");
    std::fs::create_dir_all(&logs).unwrap();
    std::fs::write(logs.join("old.log"), b"old log").unwrap();

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_sparrow"));
    common::isolate_std_cmd(&mut cmd, home.path());
    let output = cmd.args(["clean", "--images"]).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("Removed 2 images"));
    assert_eq!(std::fs::read_dir(&images).unwrap().count(), 0);
    assert!(logs.join("old.log").exists());

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_sparrow"));
    common::isolate_std_cmd(&mut cmd, home.path());
    let output = cmd.args(["clean", "--logs"]).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("Removed 1 logs"));
    assert!(!logs.join("old.log").exists());
    // Cleaning runs before log initialization, so no fresh log is created.
    assert_eq!(std::fs::read_dir(&logs).unwrap().count(), 0);

    std::fs::write(images.join("keep.png"), b"image").unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_sparrow"));
    common::isolate_std_cmd(&mut cmd, home.path());
    let output = cmd.arg("clean").output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("Specify --images or --logs"));
    assert!(images.join("keep.png").exists());
}
