//! Wire-level ACP turns, reverse permission requests, cancellation and replay.
mod common;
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
    server: tokio::task::JoinHandle<()>,
}
impl Fixture {
    /// A session whose first model response calls the platform shell tool with
    /// explicit one-call escalation, so it asks for permission before it runs.
    async fn new(tools: bool) -> Self {
        let call = tools.then(|| {
            (
                SHELL_TOOL.to_owned(),
                json!({
                    "command": SHELL_WRITE_EFFECT,
                    "sandbox_permissions": "danger-full-access",
                    "justification": "exercise reverse approval for an explicit shell escalation"
                })
                .to_string(),
            )
        });
        Self::with_first_call(call).await
    }
    /// A session whose first model response reads a skill file. Reads are
    /// unrestricted, so the turn needs no reverse permission request.
    async fn skill(path: &str) -> Self {
        let call = ("read".to_owned(), json!({"path": path}).to_string());
        Self::with_first_call(Some(call)).await
    }
    async fn with_first_call(first_call: Option<(String, String)>) -> Self {
        let home = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let count = Arc::new(AtomicUsize::new(0));
        let release = Arc::new(Notify::new());
        let requests = count.clone();
        let gate = release.clone();
        let app = axum::Router::new().route("/chat/completions", axum::routing::post(move || {
            let requests = requests.clone();
            let gate = gate.clone();
            let first_call = first_call.clone();
            async move {
                let at = requests.fetch_add(1, Ordering::SeqCst);
                if let Some((name, arguments)) = &first_call
                    && at == 0
                {
                    let content = json!({"choices":[{"index":0,"delta":{"role":"assistant","content":"Before tool."}}]});
                    let call = json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"effect","type":"function","function":{"name":name,"arguments":arguments}}]}}]});
                    let finish = json!({"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]});
                    return ([("content-type", "text/event-stream")], format!("data: {content}\n\ndata: {call}\n\ndata: {finish}\n\ndata: [DONE]\n\n"));
                }
                gate.notified().await;
                let first = json!({"choices":[{"index":0,"delta":{"role":"assistant","content":"Hello"}}]});
                let second = json!({"choices":[{"index":0,"delta":{"content":" world."}}]});
                let finish = json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]});
                ([("content-type", "text/event-stream")], format!("data: {first}\n\ndata: {second}\n\ndata: {finish}\n\ndata: [DONE]\n\n"))
            }
        }));
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let config = home.path().join(".config/sparrow");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(
            config.join("config.json"),
            serde_json::to_vec(
                &json!({"defaultModel":"test/test/off","compaction":{"enabled":false}}),
            )
            .unwrap(),
        )
        .unwrap();
        std::fs::write(config.join("models.json"), serde_json::to_vec(&json!({"providers":{"test":{"api":"openai-completions","baseUrl":format!("http://{address}"),"models":[{"id":"test","name":"test","reasoning":false,"contextWindow":100000,"maxTokens":10000}]}}})).unwrap()).unwrap();
        Self {
            home,
            count,
            release,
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
async fn permission(core: &mut Core, turn: u64) -> Value {
    loop {
        let event = core.read().await;
        assert!(
            event["id"] != turn || event.get("method").is_some(),
            "prompt returned before permission: {event}"
        );
        if event["method"] == "session/request_permission" {
            return event;
        }
        core.events.push(event);
    }
}
#[tokio::test]
async fn official_sdk_client_can_initialize_prompt_and_answer_permissions() {
    use agent_client_protocol::{
        ByteStreams, Client,
        schema::{ProtocolVersion, v1::*},
    };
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
                .builder()
                .on_receive_request(
                    async |request: RequestPermissionRequest, responder, _| {
                        assert!(
                            request
                                .options
                                .iter()
                                .any(|option| option.option_id.to_string() == "allow_once")
                        );
                        responder.respond(RequestPermissionResponse::new(
                            RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
                                "allow_once",
                            )),
                        ))
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .on_receive_notification(
                    async |_notification: SessionNotification, _| Ok(()),
                    agent_client_protocol::on_receive_notification!(),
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
async fn prompt_waits_for_completion_and_replays_tools_without_reexecution() {
    let fixture = Fixture::new(true).await;
    let mut core = Core::start(fixture.home.path()).await;
    let id = core.new_session(fixture.home.path()).await;
    let turn = core
        .request("session/prompt", prompt(&id, "record an effect"))
        .await;
    let request = permission(&mut core, turn).await;
    assert_eq!(request["params"]["sessionId"], id);
    let call_id = request["params"]["toolCall"]["toolCallId"].clone();
    assert!(
        request["params"]["_meta"]["sparrow/request"]["justification"]
            .as_str()
            .is_some_and(|justification| !justification.trim().is_empty()),
        "explicit escalation must expose its justification: {request}"
    );
    assert!(
        core.events
            .iter()
            .any(|e| e["params"]["update"]["toolCallId"] == call_id
                && e["params"]["update"]["sessionUpdate"] == "tool_call")
    );
    assert!(!fixture.home.path().join("effects.txt").exists());
    core.send(json!({"jsonrpc":"2.0","id":request["id"],"result":{"outcome":{"outcome":"selected","optionId":"allow_once"}}})).await;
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
        "skill reads must not ask for permission: {:?}",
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
async fn cancellation_during_permission_returns_cancelled_and_never_executes_tool() {
    let fixture = Fixture::new(true).await;
    let mut core = Core::start(fixture.home.path()).await;
    let id = core.new_session(fixture.home.path()).await;
    let turn = core
        .request("session/prompt", prompt(&id, "do not execute"))
        .await;
    let request = permission(&mut core, turn).await;
    core.send(json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":id}}))
        .await;
    core.send(
        json!({"jsonrpc":"2.0","id":request["id"],"result":{"outcome":{"outcome":"cancelled"}}}),
    )
    .await;
    let response = core.response(turn).await;
    assert_eq!(response["result"]["stopReason"], "cancelled", "{response}");
    assert!(!fixture.home.path().join("effects.txt").exists());
    let state = core.extension(&id, json!({"type":"state"})).await;
    assert_eq!(state["busy"], false);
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
    assert_eq!(core.response(duplicate).await["error"]["code"], -32000);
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
async fn eof_with_active_prompt_and_permission_shuts_down_promptly() {
    let fixture = Fixture::new(true).await;
    let mut core = Core::start(fixture.home.path()).await;
    let id = core.new_session(fixture.home.path()).await;
    let turn = core
        .request("session/prompt", prompt(&id, "stop on EOF"))
        .await;
    permission(&mut core, turn).await;
    core.stop().await;
    assert!(!fixture.home.path().join("effects.txt").exists());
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
