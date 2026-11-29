//! Wire-level ACP turns, cancellation and replay.
mod common;
use axum::response::IntoResponse;
use common::{Core, SHELL_TOOL, SHELL_WRITE_EFFECT, isolate_tokio_cmd};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::Notify;

struct Fixture {
    home: tempfile::TempDir,
    count: Arc<AtomicUsize>,
    release: Arc<Notify>,
    bodies: Arc<std::sync::Mutex<Vec<Value>>>,
    server: tokio::task::JoinHandle<()>,
}
impl Fixture {
    /// A session whose first model response calls the platform shell tool.
    async fn new(tools: bool) -> Self {
        let call = tools.then(|| {
            (
                SHELL_TOOL.to_owned(),
                json!({
                    "command": SHELL_WRITE_EFFECT
                })
                .to_string(),
            )
        });
        Self::with_first_call(call, false).await
    }
    /// A session whose first model response writes a file.
    async fn write_file(path: &std::path::Path, content: &str) -> Self {
        let call = (
            "write".to_owned(),
            json!({"path": path, "content": content}).to_string(),
        );
        Self::with_first_call(Some(call), false).await
    }
    /// A session whose first model response writes a file below a configured
    /// `sandbox.writableRoots` entry.
    async fn write_file_with_roots(
        path: &std::path::Path,
        content: &str,
        writable_roots: &[&std::path::Path],
    ) -> Self {
        let call = (
            "write".to_owned(),
            json!({"path": path, "content": content}).to_string(),
        );
        let roots: Vec<String> = writable_roots
            .iter()
            .map(|root| root.to_string_lossy().into_owned())
            .collect();
        Self::with_first_call_and_roots(Some(call), false, &roots).await
    }
    /// A session whose first model response escalates the shell out of the sandbox.
    async fn escalated_shell(justification: &str) -> Self {
        let call = (
            SHELL_TOOL.to_owned(),
            json!({
                "command": SHELL_WRITE_EFFECT,
                "sandbox_permissions": "danger-full-access",
                "justification": justification,
            })
            .to_string(),
        );
        Self::with_first_call(Some(call), false).await
    }
    /// A session whose first model response reads a skill file.
    async fn skill(path: &str) -> Self {
        let call = ("read".to_owned(), json!({"path": path}).to_string());
        Self::with_first_call(Some(call), false).await
    }
    /// A session whose provider rejects every request.
    async fn failing() -> Self {
        Self::with_first_call(None, true).await
    }
    async fn with_first_call(first_call: Option<(String, String)>, failing: bool) -> Self {
        Self::with_first_call_and_roots(first_call, failing, &[]).await
    }
    async fn with_first_call_and_roots(
        first_call: Option<(String, String)>,
        failing: bool,
        writable_roots: &[String],
    ) -> Self {
        let home = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let count = Arc::new(AtomicUsize::new(0));
        let release = Arc::new(Notify::new());
        let bodies = Arc::new(std::sync::Mutex::new(Vec::new()));
        let requests = count.clone();
        let gate = release.clone();
        let captured = bodies.clone();
        let app = axum::Router::new().route("/chat/completions", axum::routing::post(move |body: axum::body::Bytes| {
            let requests = requests.clone();
            let gate = gate.clone();
            let first_call = first_call.clone();
            let captured = captured.clone();
            async move {
                if let Ok(value) = serde_json::from_slice::<Value>(&body) {
                    captured.lock().unwrap().push(value);
                }
                let at = requests.fetch_add(1, Ordering::SeqCst);
                if failing {
                    return (
                        axum::http::StatusCode::BAD_REQUEST,
                        axum::Json(json!({"error":{"message":"mock provider failure"}})),
                    )
                        .into_response();
                }
                if let Some((name, arguments)) = &first_call
                    && at == 0
                {
                    let content = json!({"choices":[{"index":0,"delta":{"role":"assistant","content":"Before tool."}}]});
                    let call = json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"effect","type":"function","function":{"name":name,"arguments":arguments}}]}}]});
                    let finish = json!({"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]});
                    return ([("content-type", "text/event-stream")], format!("data: {content}\n\ndata: {call}\n\ndata: {finish}\n\ndata: [DONE]\n\n")).into_response();
                }
                gate.notified().await;
                let first = json!({"choices":[{"index":0,"delta":{"role":"assistant","content":"Hello"}}]});
                let second = json!({"choices":[{"index":0,"delta":{"content":" world."}}]});
                let finish = json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]});
                ([("content-type", "text/event-stream")], format!("data: {first}\n\ndata: {second}\n\ndata: {finish}\n\ndata: [DONE]\n\n")).into_response()
            }
        }));
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let config = home.path().join(".config/sparrow");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(
            config.join("config.json"),
            serde_json::to_vec(&json!({
                "defaultModel":"test/test/off",
                "compaction":{"enabled":false},
                "sandbox":{"writableRoots": writable_roots},
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(config.join("models.json"), serde_json::to_vec(&json!({"providers":{"test":{"api":"openai-completions","baseUrl":format!("http://{address}"),"models":[{"id":"test","name":"test","reasoning":false,"contextWindow":100000,"maxTokens":10000}]}}})).unwrap()).unwrap();
        Self {
            home,
            count,
            release,
            bodies,
            server,
        }
    }
    async fn wait_requests(&self, count: usize) {
        tokio::time::timeout(Duration::from_secs(4), async {
            while self.count.load(Ordering::SeqCst) < count {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}
fn prompt(id: &str, text: &str) -> Value {
    json!({"sessionId":id,"prompt":[{"type":"text","text":text}]})
}
/// A directory outside both the session workspace and the operating-system
/// temp directory, so writes there cross the write fence.
fn outside_dir(prefix: &str) -> tempfile::TempDir {
    let root = std::env::current_dir().unwrap().join("target");
    std::fs::create_dir_all(&root).unwrap();
    let directory = tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in(&root)
        .unwrap();
    let canonical = std::fs::canonicalize(directory.path()).unwrap();
    for fence in [std::env::temp_dir(), std::path::PathBuf::from("/tmp")] {
        let fence = std::fs::canonicalize(&fence).unwrap_or(fence);
        assert!(
            !canonical.starts_with(&fence),
            "{} is inside the write fence: check the repository out outside the \
             operating-system temp directory to test fence-crossing writes",
            directory.path().display()
        );
    }
    directory
}
#[tokio::test]
async fn official_sdk_client_can_initialize_prompt_and_execute_tools() {
    use agent_client_protocol::{ByteStreams, Client, schema::ProtocolVersion, v1::schema::*};
    use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};
    let fixture = Fixture::new(true).await;
    fixture.release.notify_one();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_sparrow"));
    isolate_tokio_cmd(&mut cmd, fixture.home.path());
    let mut child = cmd
        .arg("--acp")
        .current_dir(fixture.home.path())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let transport = ByteStreams::new(
        child.stdin.take().unwrap().compat_write(),
        child.stdout.take().unwrap().compat(),
    );
    let result =
        tokio::time::timeout(
            Duration::from_secs(8),
            Client
                .v1()
                .on_receive_notification(
                    async |_notification: SessionNotification, _| Ok(()),
                    agent_client_protocol::on_receive_notification!(),
                )
                .on_receive_request(
                    async |request: RequestPermissionRequest, responder, _| {
                        let option_id = request
                            .options
                            .first()
                            .map(|option| option.option_id.clone());
                        match option_id {
                            Some(option_id) => responder.respond(RequestPermissionResponse::new(
                                RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
                                    option_id,
                                )),
                            )),
                            None => responder.respond(RequestPermissionResponse::new(
                                RequestPermissionOutcome::Cancelled,
                            )),
                        }
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .connect_with(transport, async |cx| {
                    let initialized = cx
                        .send_request(InitializeRequest::new(ProtocolVersion::V1))
                        .block_task()
                        .await?;
                    assert_eq!(initialized.protocol_version, ProtocolVersion::V1);
                    let session = cx
                        .send_request(NewSessionRequest::new(fixture.home.path()))
                        .block_task()
                        .await?;
                    let options = session.config_options.as_ref().unwrap();
                    assert!(options.iter().any(|option| {
                        option.category == Some(SessionConfigOptionCategory::Model)
                    }));
                    let configured = cx
                        .send_request(SetSessionConfigOptionRequest::new(
                            session.session_id.clone(),
                            "model",
                            "test/test",
                        ))
                        .block_task()
                        .await?;
                    assert_eq!(configured.config_options, *options);
                    cx.send_request(PromptRequest::new(
                        session.session_id,
                        vec![ContentBlock::Text(TextContent::new("run the tool"))],
                    ))
                    .block_task()
                    .await
                }),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result.stop_reason, StopReason::EndTurn);
    assert_eq!(
        std::fs::read_to_string(fixture.home.path().join("effects.txt")).unwrap(),
        "x"
    );
    let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(status.success());
}

#[tokio::test]
async fn prompt_content_blocks_reach_the_model() {
    let fixture = Fixture::new(false).await;
    let models_path = fixture.home.path().join(".config/sparrow/models.json");
    let mut models: Value =
        serde_json::from_str(&std::fs::read_to_string(&models_path).unwrap()).unwrap();
    models["providers"]["test"]["models"][0]["input"] =
        json!(["text", "image", "audio", "document"]);
    std::fs::write(&models_path, serde_json::to_vec(&models).unwrap()).unwrap();
    fixture.release.notify_one();
    let mut core = Core::start(fixture.home.path()).await;
    let id = core.new_session(fixture.home.path()).await;
    let response = core
        .call(
            "session/prompt",
            json!({
                "sessionId": id,
                "prompt": [
                    {"type": "text", "text": "inspect attachments"},
                    {"type": "image", "data": "aGVsbG8=", "mimeType": "image/png"},
                    {"type": "audio", "data": "aGVsbG8=", "mimeType": "audio/wav"},
                    {"type": "resource", "resource": {
                        "uri": "file:///src/main.rs",
                        "mimeType": "text/plain",
                        "text": "fn main() {}"
                    }}
                ]
            }),
        )
        .await;
    assert_eq!(response["stopReason"], "end_turn", "{response}");
    fixture.wait_requests(1).await;
    let body = fixture.bodies.lock().unwrap()[0].clone();
    let body_text = serde_json::to_string(&body).unwrap();
    assert!(body_text.contains("image_url"), "{body_text}");
    assert!(body_text.contains("input_audio"), "{body_text}");
    assert!(body_text.contains("fn main() {}"), "{body_text}");
    core.stop().await;
}

#[tokio::test]
async fn prompt_waits_for_completion_and_replays_tools_without_reexecution() {
    let fixture = Fixture::new(true).await;
    let mut core = Core::start(fixture.home.path()).await;
    let id = core.new_session(fixture.home.path()).await;
    let turn = core
        .request("session/prompt", prompt(&id, "record an effect"))
        .await;
    fixture.wait_requests(2).await;
    assert_eq!(
        std::fs::read_to_string(fixture.home.path().join("effects.txt")).unwrap(),
        "x"
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(80), core.response(turn))
            .await
            .is_err(),
        "prompt must remain open until the final model response"
    );
    fixture.release.notify_one();
    let response = core.response(turn).await;
    assert_eq!(response["result"]["stopReason"], "end_turn", "{response}");
    let call_id = core
        .events
        .iter()
        .find_map(|event| {
            (event["params"]["update"]["sessionUpdate"] == "tool_call")
                .then(|| event["params"]["update"]["toolCallId"].clone())
        })
        .expect("tool_call notification must reach the client");
    assert!(
        core.events
            .iter()
            .all(|event| event["method"] != "session/request_permission"),
        "a confined shell must run without asking the client: {:?}",
        core.events
    );
    for status in ["in_progress", "completed"] {
        assert!(
            core.events
                .iter()
                .any(|e| e["params"]["update"]["toolCallId"] == call_id
                    && e["params"]["update"]["status"] == status),
            "missing {status}"
        );
    }
    let text: String = core
        .events
        .iter()
        .filter(|e| e["params"]["update"]["sessionUpdate"] == "agent_message_chunk")
        .filter_map(|e| e["params"]["update"]["content"]["text"].as_str())
        .collect();
    assert_eq!(text, "Before tool.Hello world.");
    core.stop().await;
    let mut loaded = Core::start(fixture.home.path()).await;
    loaded
        .call(
            "session/load",
            json!({"sessionId":id,"cwd":fixture.home.path(),"mcpServers":[]}),
        )
        .await;
    assert!(
        loaded
            .events
            .iter()
            .any(|e| e["params"]["update"]["status"] == "completed"
                && e["params"]["update"]["toolCallId"] == call_id)
    );
    assert!(
        loaded
            .events
            .iter()
            .any(|e| e["params"]["update"]["sessionUpdate"] == "user_message_chunk")
    );
    assert_eq!(fixture.count.load(Ordering::SeqCst), 2);
    loaded.call("session/close", json!({"sessionId":id})).await;
    loaded.events.clear();
    loaded
        .call(
            "session/resume",
            json!({"sessionId":id,"cwd":fixture.home.path(),"mcpServers":[]}),
        )
        .await;
    assert!(loaded.events.iter().all(|e| !matches!(
        e["params"]["update"]["sessionUpdate"].as_str(),
        Some("user_message_chunk" | "agent_message_chunk" | "tool_call")
    )));
    loaded.stop().await;
}
#[tokio::test]
async fn reads_of_skill_files_reach_clients_titled_by_the_skill() {
    let relative = ".config/sparrow/skills/pdf-tools/SKILL.md";
    let fixture = Fixture::skill(relative).await;
    let skill = fixture.home.path().join(relative);
    std::fs::create_dir_all(skill.parent().unwrap()).unwrap();
    std::fs::write(
        &skill,
        "---\nname: pdf-tools\ndescription: Extract PDF text. Use when handling PDFs.\n---\n# PDF tools\n\nRun scripts/extract.sh.\n",
    )
    .unwrap();
    let mut core = Core::start(fixture.home.path()).await;
    let id = core.new_session(fixture.home.path()).await;
    let turn = core
        .request("session/prompt", prompt(&id, "extract the report"))
        .await;
    fixture.wait_requests(2).await;
    fixture.release.notify_one();
    let response = core.response(turn).await;
    assert_eq!(response["result"]["stopReason"], "end_turn", "{response}");
    let call = core
        .events
        .iter()
        .find(|event| event["params"]["update"]["sessionUpdate"] == "tool_call")
        .expect("the skill read must reach the client");
    assert_eq!(
        call["params"]["update"]["title"], "Skill [pdf-tools]",
        "{call}"
    );
    // The tool that ran is still the reader, so clients keep showing a read.
    assert_eq!(call["params"]["update"]["name"], "read", "{call}");
    assert_eq!(call["params"]["update"]["kind"], "read", "{call}");
    assert!(
        core.events.iter().any(|event| {
            event["params"]["update"]["sessionUpdate"] == "tool_call_update"
                && event["params"]["update"]["rawOutput"]
                    .as_str()
                    .is_some_and(|output| output.contains("# PDF tools"))
        }),
        "the loaded instructions must reach the client: {:?}",
        core.events
    );
    core.stop().await;
}
#[tokio::test]
async fn reads_outside_the_session_workspace_run_without_prompting() {
    let relative = ".config/sparrow/skills/pdf-tools/SKILL.md";
    let fixture = Fixture::skill("~/.config/sparrow/skills/pdf-tools/SKILL.md").await;
    let skill = fixture.home.path().join(relative);
    std::fs::create_dir_all(skill.parent().unwrap()).unwrap();
    std::fs::write(
        &skill,
        "---\nname: pdf-tools\ndescription: Extract PDF text. Use when handling PDFs.\n---\n# PDF tools\n\nRun scripts/extract.sh.\n",
    )
    .unwrap();
    // A project working directory, so the skill read crosses the boundary.
    let project = fixture.home.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let mut core = Core::start(fixture.home.path()).await;
    let id = core.new_session(&project).await;
    let turn = core
        .request("session/prompt", prompt(&id, "extract the report"))
        .await;
    fixture.wait_requests(2).await;
    fixture.release.notify_one();
    let response = core.response(turn).await;
    assert_eq!(response["result"]["stopReason"], "end_turn", "{response}");
    assert!(
        core.events
            .iter()
            .all(|event| event["method"] != "session/request_permission"),
        "tool calls must not emit permission requests: {:?}",
        core.events
    );
    assert!(
        core.events.iter().any(|event| {
            event["params"]["update"]["sessionUpdate"] == "tool_call_update"
                && event["params"]["update"]["rawOutput"]
                    .as_str()
                    .is_some_and(|output| output.contains("# PDF tools"))
        }),
        "the loaded instructions must reach the client: {:?}",
        core.events
    );
    core.stop().await;
}
#[tokio::test]
async fn writes_outside_the_session_workspace_request_permission() {
    let outside = outside_dir("sparrow-acp-outside-");
    let target = outside.path().join("outside-acp.txt");
    let fixture = Fixture::write_file(&target, "written outside").await;
    assert!(!outside.path().starts_with(fixture.home.path()));
    let project = fixture.home.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let mut core = Core::start(fixture.home.path()).await;
    let id = core.new_session(&project).await;
    let turn = core
        .request("session/prompt", prompt(&id, "write outside workspace"))
        .await;
    core.approve_next_permission().await;
    fixture.wait_requests(2).await;
    fixture.release.notify_one();
    let response = core.response(turn).await;
    assert_eq!(response["result"]["stopReason"], "end_turn", "{response}");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "written outside");
    let permission = core
        .events
        .iter()
        .find(|event| event["method"] == "session/request_permission")
        .expect("writes must request permission");
    assert_eq!(permission["params"]["toolCall"]["kind"], "edit");
    let call_id = core
        .events
        .iter()
        .find(|event| event["params"]["update"]["sessionUpdate"] == "tool_call")
        .and_then(|event| event["params"]["update"]["toolCallId"].as_str())
        .expect("the tool call must reach the client");
    assert_eq!(
        permission["params"]["toolCall"]["toolCallId"], call_id,
        "the permission request must reference the preceding tool_call update"
    );
    assert!(
        permission["params"]["toolCall"]["locations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|location| location["path"] == target.to_string_lossy().as_ref())
    );
    let options: Vec<&str> = permission["params"]["options"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|option| option["optionId"].as_str())
        .collect();
    assert_eq!(options, ["allow_once", "allow_session", "deny"]);
    core.stop().await;
}
#[tokio::test]
async fn configured_writable_roots_write_without_requesting_permission() {
    let extra = outside_dir("sparrow-acp-roots-");
    let target = extra.path().join("configured.txt");
    let fixture = Fixture::write_file_with_roots(&target, "configured", &[extra.path()]).await;
    let mut core = Core::start(fixture.home.path()).await;
    let id = core.new_session(fixture.home.path()).await;
    let turn = core
        .request(
            "session/prompt",
            prompt(&id, "write to the configured root"),
        )
        .await;
    fixture.wait_requests(2).await;
    fixture.release.notify_one();
    let response = core.response(turn).await;
    assert_eq!(response["result"]["stopReason"], "end_turn", "{response}");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "configured");
    assert!(
        core.events
            .iter()
            .all(|event| event["method"] != "session/request_permission"),
        "a configured writable root must not ask the client: {:?}",
        core.events
    );
    core.stop().await;
}
#[tokio::test]
async fn escalated_shell_requests_permission_over_acp() {
    let justification = "write the effect outside the sandbox";
    let fixture = Fixture::escalated_shell(justification).await;
    let mut core = Core::start(fixture.home.path()).await;
    core.auto_approve = false;
    let id = core.new_session(fixture.home.path()).await;
    let turn = core
        .request("session/prompt", prompt(&id, "run the escalated shell"))
        .await;
    let permission = core.wait_for_permission().await;
    assert_eq!(permission["params"]["toolCall"]["kind"], "execute");
    assert_eq!(permission["params"]["_meta"]["sparrow/escalated"], true);
    assert!(
        permission["params"]["toolCall"]["title"]
            .as_str()
            .unwrap()
            .contains(justification),
        "the approval request must carry the justification: {permission}"
    );
    let request_id = permission["id"].clone();
    core.send(json!({
        "jsonrpc": "2.0",
        "id": request_id,
        "result": {"outcome": {"outcome": "selected", "optionId": "allow_once"}}
    }))
    .await;
    fixture.wait_requests(2).await;
    fixture.release.notify_one();
    assert_eq!(
        core.response(turn).await["result"]["stopReason"],
        "end_turn"
    );
    assert_eq!(
        std::fs::read_to_string(fixture.home.path().join("effects.txt")).unwrap(),
        "x"
    );
    core.stop().await;
}
#[tokio::test]
async fn denied_permission_prevents_tool_side_effect() {
    let outside = outside_dir("sparrow-acp-denied-");
    let target = outside.path().join("denied.txt");
    let fixture = Fixture::write_file(&target, "must not be written").await;
    fixture.release.notify_one();
    let mut core = Core::start(fixture.home.path()).await;
    let id = core.new_session(fixture.home.path()).await;
    let turn = core
        .request("session/prompt", prompt(&id, "write denied"))
        .await;
    let permission = core.wait_for_permission().await;
    let request_id = permission["id"].clone();
    core.send(json!({
        "jsonrpc": "2.0",
        "id": request_id,
        "result": {"outcome": {"outcome": "selected", "optionId": "deny"}}
    }))
    .await;
    let response = core.response(turn).await;
    assert_eq!(response["result"]["stopReason"], "end_turn", "{response}");
    assert!(!target.exists(), "denied write must not run");
    core.stop().await;
}

#[tokio::test]
async fn provider_turn_failures_are_not_reported_as_authentication_required() {
    let fixture = Fixture::failing().await;
    let mut core = Core::start(fixture.home.path()).await;
    let id = core.new_session(fixture.home.path()).await;
    let turn = core.request("session/prompt", prompt(&id, "reply")).await;
    let response = core.response(turn).await;
    // ACP reserves -32000 for `auth_required`, which clients show as a sign-in
    // prompt. A failed provider turn must stay an ordinary internal error.
    assert_eq!(response["error"]["code"], -32603, "{response}");
    assert!(
        response["error"]["message"]
            .as_str()
            .unwrap()
            .contains("mock provider failure"),
        "{response}"
    );
    core.stop().await;
}

#[tokio::test]
async fn concurrent_sessions_cancel_independently_and_reject_duplicate_turns() {
    let fixture = Fixture::new(false).await;
    let mut core = Core::start(fixture.home.path()).await;
    let a = core.new_session(fixture.home.path()).await;
    let b = core.new_session(fixture.home.path()).await;
    let first = core.request("session/prompt", prompt(&a, "first")).await;
    let second = core.request("session/prompt", prompt(&b, "second")).await;
    fixture.wait_requests(2).await;
    let duplicate = core
        .request("session/prompt", prompt(&a, "duplicate"))
        .await;
    // A busy session is an internal error, never ACP's `auth_required`.
    assert_eq!(core.response(duplicate).await["error"]["code"], -32603);
    core.send(json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":a}}))
        .await;
    assert_eq!(
        core.response(first).await["result"]["stopReason"],
        "cancelled"
    );
    let state = core.extension(&b, json!({"type":"state"})).await;
    assert_eq!(state["busy"], true);
    // Wake all HTTP handlers: the cancelled handler may still be waiting server-side.
    fixture.release.notify_waiters();
    assert_eq!(
        core.response(second).await["result"]["stopReason"],
        "end_turn"
    );
    core.stop().await;
}
#[tokio::test]
async fn steer_validates_before_cancelling_and_waits_for_the_replacement_turn() {
    let fixture = Fixture::new(false).await;
    let mut core = Core::start(fixture.home.path()).await;
    let id = core.new_session(fixture.home.path()).await;
    let original = core
        .request("session/prompt", prompt(&id, "original"))
        .await;
    fixture.wait_requests(1).await;
    let invalid = core
        .request(
            "_sparrow/session",
            json!({"sessionId":id,"action":{"type":"steer","text":" "}}),
        )
        .await;
    assert_eq!(core.response(invalid).await["error"]["code"], -32602);
    assert_eq!(
        core.extension(&id, json!({"type":"state"})).await["busy"],
        true
    );
    let replacement = core
        .request(
            "_sparrow/session",
            json!({"sessionId":id,"action":{"type":"steer","text":"replacement"}}),
        )
        .await;
    fixture.wait_requests(2).await;
    assert_eq!(
        core.response(original).await["result"]["stopReason"],
        "cancelled"
    );
    fixture.release.notify_waiters();
    assert_eq!(
        core.response(replacement).await["result"]["stopReason"],
        "end_turn"
    );
    let state = core.extension(&id, json!({"type":"state"})).await;
    let users: Vec<_> = state["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["kind"] == "user")
        .map(|item| item["text"].as_str().unwrap())
        .collect();
    assert_eq!(users, ["original", "replacement"]);
    core.stop().await;
}

#[tokio::test]
async fn eof_with_active_prompt_shuts_down_promptly() {
    let fixture = Fixture::new(true).await;
    let mut core = Core::start(fixture.home.path()).await;
    let id = core.new_session(fixture.home.path()).await;
    let _turn = core
        .request("session/prompt", prompt(&id, "stop on EOF"))
        .await;
    fixture.wait_requests(2).await;
    core.stop().await;
    assert!(fixture.home.path().join("effects.txt").exists());
}
#[tokio::test]
async fn closing_active_session_completes_cancelled_turn_and_rejects_future_prompts() {
    let fixture = Fixture::new(false).await;
    let mut core = Core::start(fixture.home.path()).await;
    let id = core.new_session(fixture.home.path()).await;
    let turn = core
        .request("session/prompt", prompt(&id, "close while busy"))
        .await;
    fixture.wait_requests(1).await;
    core.call("session/close", json!({"sessionId":id})).await;
    assert_eq!(
        core.response(turn).await["result"]["stopReason"],
        "cancelled"
    );
    let rejected = core.request("session/prompt", prompt(&id, "closed")).await;
    assert_eq!(core.response(rejected).await["error"]["code"], -32602);
    core.stop().await;
}

#[tokio::test]
async fn permission_mode_controls_read_only_and_full_access_sandbox() {
    let outside = outside_dir("sparrow-acp-mode-");
    let target = outside.path().join("outside-mode.txt");
    let fixture = Fixture::write_file(&target, "written outside").await;
    let project = fixture.home.path().join("project");
    std::fs::create_dir_all(&project).unwrap();

    let mut core = Core::spawn(fixture.home.path());
    let initialized = core
        .call(
            "initialize",
            json!({"protocolVersion":1,"clientCapabilities":{},"clientInfo":{"name":"test","version":"1"}}),
        )
        .await;
    assert_eq!(
        initialized["agentCapabilities"]["_meta"]["sparrow/permissions"]["modes"],
        json!(["read_only", "workspace_write", "full_access"])
    );

    let session = core
        .call("session/new", json!({"cwd": project, "mcpServers": []}))
        .await;
    let id = session["sessionId"].as_str().unwrap().to_owned();
    let mode_option = session["configOptions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|option| option["id"] == "permission_mode")
        .expect("permission_mode selector must be advertised");
    assert_eq!(mode_option["currentValue"], "workspace_write");

    let ro = core
        .call(
            "session/set_config_option",
            json!({"sessionId": id, "configId": "permission_mode", "value": "read_only"}),
        )
        .await;
    assert_eq!(
        ro["configOptions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|option| option["id"] == "permission_mode")
            .unwrap()["currentValue"],
        "read_only"
    );

    let denied_turn = core
        .request("session/prompt", prompt(&id, "blocked write"))
        .await;
    fixture.wait_requests(2).await;
    fixture.release.notify_one();
    assert_eq!(
        core.response(denied_turn).await["result"]["stopReason"],
        "end_turn"
    );
    assert!(
        !target.exists(),
        "read_only must block writes without prompting"
    );
    assert!(
        core.events
            .iter()
            .all(|event| event["method"] != "session/request_permission")
    );

    core.call(
        "session/set_config_option",
        json!({"sessionId": id, "configId": "permission_mode", "value": "full_access"}),
    )
    .await;
    fixture.count.store(0, Ordering::SeqCst);
    let full_turn = core
        .request("session/prompt", prompt(&id, "full access outside write"))
        .await;
    fixture.wait_requests(2).await;
    fixture.release.notify_one();
    assert_eq!(
        core.response(full_turn).await["result"]["stopReason"],
        "end_turn"
    );
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "written outside");
    assert!(
        core.events
            .iter()
            .all(|event| event["method"] != "session/request_permission"),
        "full_access must execute without requesting permission"
    );

    // Switching back out of full_access re-enables the sandbox and ACP prompts.
    core.call(
        "session/set_config_option",
        json!({"sessionId": id, "configId": "permission_mode", "value": "workspace_write"}),
    )
    .await;
    std::fs::remove_file(&target).unwrap();
    fixture.count.store(0, Ordering::SeqCst);
    let prompt_turn = core
        .request("session/prompt", prompt(&id, "ask again"))
        .await;
    let request = core.wait_for_permission().await;
    let request_id = request["id"].clone();
    core.send(json!({
        "jsonrpc": "2.0",
        "id": request_id,
        "result": {"outcome": {"outcome": "selected", "optionId": "deny"}}
    }))
    .await;
    fixture.wait_requests(2).await;
    fixture.release.notify_one();
    assert_eq!(
        core.response(prompt_turn).await["result"]["stopReason"],
        "end_turn"
    );
    assert!(!target.exists());
    core.stop().await;
}

#[tokio::test]
async fn gate_reads_client_capability_routes_reads_through_acp_permissions() {
    let fixture = Fixture::skill("secret.txt").await;
    let secret = fixture.home.path().join("secret.txt");
    std::fs::write(&secret, "top-secret-content").unwrap();

    let mut core = Core::spawn(fixture.home.path());
    core.call(
        "initialize",
        json!({
            "protocolVersion": 1,
            "clientCapabilities": {
                "_meta": {
                    "sparrow": {
                        "permissions": {
                            "gateReads": true
                        }
                    }
                }
            },
            "clientInfo": {"name": "test", "version": "1"}
        }),
    )
    .await;
    let id = core.new_session(fixture.home.path()).await;
    let turn = core
        .request("session/prompt", prompt(&id, "try reading secret"))
        .await;
    let permission = core.wait_for_permission().await;
    assert_eq!(permission["params"]["toolCall"]["kind"], "read");
    assert!(
        permission["params"]["toolCall"]["locations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|location| location["path"] == secret.to_string_lossy().as_ref())
    );
    let request_id = permission["id"].clone();
    core.send(json!({
        "jsonrpc": "2.0",
        "id": request_id,
        "result": {"outcome": {"outcome": "selected", "optionId": "deny"}}
    }))
    .await;
    fixture.wait_requests(2).await;
    fixture.release.notify_one();
    assert_eq!(
        core.response(turn).await["result"]["stopReason"],
        "end_turn"
    );
    assert!(
        core.events.iter().all(|event| {
            !event["params"]["update"]["rawOutput"]
                .as_str()
                .is_some_and(|output| output.contains("top-secret-content"))
        }),
        "denied gated read must not leak file contents: {:?}",
        core.events
    );
    core.stop().await;
}

#[tokio::test]
async fn permission_mode_can_change_during_generation_and_reaches_the_next_request() {
    let fixture = Fixture::new(true).await;
    let project = fixture.home.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let mut core = Core::start(fixture.home.path()).await;
    let id = core.new_session(&project).await;

    let turn = core
        .request("session/prompt", prompt(&id, "run and wait"))
        .await;
    fixture.wait_requests(1).await;
    // The tool result has been recorded and the follow-up model call is gated.
    fixture.wait_requests(2).await;
    let changed = core
        .call(
            "session/set_config_option",
            json!({"sessionId": id, "configId": "permission_mode", "value": "read_only"}),
        )
        .await;
    assert_eq!(
        changed["configOptions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|option| option["id"] == "permission_mode")
            .unwrap()["currentValue"],
        "read_only"
    );
    fixture.release.notify_one();
    assert_eq!(
        core.response(turn).await["result"]["stopReason"],
        "end_turn"
    );

    let next = core
        .request("session/prompt", prompt(&id, "next turn"))
        .await;
    fixture.wait_requests(3).await;
    fixture.release.notify_one();
    assert_eq!(
        core.response(next).await["result"]["stopReason"],
        "end_turn"
    );

    let (text, first_user, next_first_user, next_user) = {
        let bodies = fixture.bodies.lock().unwrap();
        let first = bodies.first().expect("first request must reach the model");
        let next = bodies.last().expect("next request must reach the model");
        let users = |body: &Value| {
            body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|message| message["role"] == "user")
                .map(|message| message["content"].clone())
                .collect::<Vec<_>>()
        };
        let next_users = users(next);
        (
            serde_json::to_string(next).unwrap(),
            users(first).into_iter().next().unwrap(),
            next_users.first().unwrap().clone(),
            next_users.into_iter().last().unwrap(),
        )
    };
    assert!(
        text.contains("Permission mode changed from `workspace_write` to `read_only`"),
        "mode change must be injected into the next request: {text}"
    );
    assert_eq!(
        first_user, next_first_user,
        "the original user content must not be rewritten"
    );
    assert!(
        first_user.to_string().contains("run and wait"),
        "the first request must carry the original user content: {first_user}"
    );
    assert!(
        next_user
            .to_string()
            .contains("Permission mode changed from `workspace_write` to `read_only`")
            && next_user.to_string().contains("next turn"),
        "the change notice must be appended before the next user content part: {next_user}"
    );
    core.stop().await;
}

/// Runs a prompt whose automatic compaction precedes the model call and returns
/// the compaction updates the client received.
async fn compaction_updates_for(client_capabilities: Value) -> Vec<Value> {
    let fixture = Fixture::new(false).await;
    let path = fixture.home.path().join(".config/sparrow/config.json");
    let mut config: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    config["compaction"] = json!({"enabled": true, "autoCompactTokenLimit": 1});
    std::fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
    let mut core = Core::spawn(fixture.home.path());
    core.call(
        "initialize",
        json!({
            "protocolVersion": 1,
            "clientCapabilities": client_capabilities,
            "clientInfo": {"name": "test", "version": "1"},
        }),
    )
    .await;
    let session = core.new_session(fixture.home.path()).await;
    let turn = core
        .request("session/prompt", prompt(&session, "hello"))
        .await;
    // Auto compaction summarizes before the prompt's own model call.
    fixture.wait_requests(1).await;
    fixture.release.notify_one();
    fixture.wait_requests(2).await;
    fixture.release.notify_one();
    let response = core.response(turn).await;
    assert_eq!(response["result"]["stopReason"], "end_turn", "{response}");
    let updates = core
        .events
        .iter()
        .map(|event| &event["params"]["update"])
        .filter(|update| update["sessionUpdate"] == "compaction_update")
        .cloned()
        .collect();
    core.stop().await;
    updates
}

#[tokio::test]
async fn automatic_compaction_is_reported_to_capable_clients() {
    let updates = compaction_updates_for(json!({"session": {"compaction": {}}})).await;
    assert_eq!(updates.len(), 2, "{updates:?}");
    assert_eq!(updates[0]["status"], "in_progress");
    assert_eq!(updates[1]["status"], "completed");
    assert_eq!(updates[0]["compactionId"], updates[1]["compactionId"]);
}

#[tokio::test]
async fn compaction_updates_are_withheld_without_client_support() {
    let updates = compaction_updates_for(json!({})).await;
    assert!(updates.is_empty(), "{updates:?}");
}

#[tokio::test]
async fn manual_compaction_extension_reports_completion() {
    let fixture = Fixture::new(false).await;
    let mut core = Core::spawn(fixture.home.path());
    core.call(
        "initialize",
        json!({
            "protocolVersion": 1,
            "clientCapabilities": {"session": {"compaction": {}}},
            "clientInfo": {"name": "test", "version": "1"},
        }),
    )
    .await;
    let session = core.new_session(fixture.home.path()).await;

    let prompt_turn = core
        .request("session/prompt", prompt(&session, "hello"))
        .await;
    fixture.wait_requests(1).await;
    fixture.release.notify_one();
    assert_eq!(
        core.response(prompt_turn).await["result"]["stopReason"],
        "end_turn"
    );
    let baseline = core.events.len();

    let compact = core
        .request(
            "_sparrow/session",
            json!({"sessionId": session, "action": {"type": "compact"}}),
        )
        .await;
    fixture.wait_requests(2).await;
    fixture.release.notify_one();
    assert_eq!(
        core.response(compact).await["result"]["stopReason"],
        "end_turn"
    );

    let updates: Vec<&Value> = core.events[baseline..]
        .iter()
        .map(|event| &event["params"]["update"])
        .filter(|update| update["sessionUpdate"] == "compaction_update")
        .collect();
    assert_eq!(updates.len(), 2, "{updates:?}");
    assert_eq!(updates[0]["status"], "in_progress");
    assert_eq!(updates[1]["status"], "completed");
    assert_eq!(updates[0]["compactionId"], updates[1]["compactionId"]);
    core.stop().await;
}

#[tokio::test]
async fn manual_compaction_extension_reports_cancellation() {
    let fixture = Fixture::new(false).await;
    let mut core = Core::spawn(fixture.home.path());
    core.call(
        "initialize",
        json!({
            "protocolVersion": 1,
            "clientCapabilities": {"session": {"compaction": {}}},
            "clientInfo": {"name": "test", "version": "1"},
        }),
    )
    .await;
    let session = core.new_session(fixture.home.path()).await;

    let prompt_turn = core
        .request("session/prompt", prompt(&session, "hello"))
        .await;
    fixture.wait_requests(1).await;
    fixture.release.notify_one();
    assert_eq!(
        core.response(prompt_turn).await["result"]["stopReason"],
        "end_turn"
    );
    let baseline = core.events.len();

    let compact = core
        .request(
            "_sparrow/session",
            json!({"sessionId": session, "action": {"type": "compact"}}),
        )
        .await;
    fixture.wait_requests(2).await;
    core.send(
        json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": session}}),
    )
    .await;
    assert_eq!(
        core.response(compact).await["result"]["stopReason"],
        "cancelled"
    );

    let updates: Vec<&Value> = core.events[baseline..]
        .iter()
        .map(|event| &event["params"]["update"])
        .filter(|update| update["sessionUpdate"] == "compaction_update")
        .collect();
    assert_eq!(updates.len(), 2, "{updates:?}");
    assert_eq!(updates[0]["status"], "in_progress");
    assert_eq!(updates[1]["status"], "cancelled");
    assert_eq!(updates[0]["compactionId"], updates[1]["compactionId"]);
    core.stop().await;
}
