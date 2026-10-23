use super::*;
use crate::{
    core::{
        Operation,
        session::{Message, Store, ToolCall},
    },
    protocol::PermissionDecision,
};
use axum::{Json, Router, routing::post};

#[path = "background_output_test.rs"]
mod output_tests;

async fn fixture(
    permission: Value,
) -> (
    tempfile::TempDir,
    Service,
    Arc<tokio::sync::Mutex<Vec<Value>>>,
    tokio::task::JoinHandle<()>,
) {
    fixture_with_config(permission, json!({})).await
}

async fn fixture_with_config(
    permission: Value,
    overrides: Value,
) -> (
    tempfile::TempDir,
    Service,
    Arc<tokio::sync::Mutex<Vec<Value>>>,
    tokio::task::JoinHandle<()>,
) {
    let home = tempfile::tempdir().unwrap();
    let requests = Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let capture = requests.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let app = Router::new().route("/v1/chat/completions", post(move |Json(body): Json<Value>| {
        let capture = capture.clone();
        async move {
            capture.lock().await.push(body.clone());
            let messages = body["messages"].as_array().unwrap();
            let last = messages.last().unwrap();
            let prompt = last["content"].as_str().unwrap_or_default();
            let delta = if last["role"] != "tool" && prompt == "write-file" {
                json!({"tool_calls":[{"index":0,"id":"child-write","type":"function","function":{"name":"write","arguments":"{\"path\":\"child.txt\",\"content\":\"child output\"}"}}]})
            } else if last["role"] != "tool" && prompt == "hold" {
                json!({"tool_calls":[{"index":0,"id":"child-hold","type":"function","function":{"name":"bash","arguments":"{\"command\":\"sleep 30 & printf ready > agent-ready; wait\"}"}}]})
            } else if prompt == "long-answer" {
                json!({"content":long_answer()})
            } else { json!({"content":"child answer"}) };
            let reason = if delta.get("tool_calls").is_some() { "tool_calls" } else { "stop" };
            ([ ("content-type", "text/event-stream") ], format!("data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                json!({"choices":[{"index":0,"delta":delta,"finish_reason":null}]}),
                json!({"choices":[{"index":0,"delta":{},"finish_reason":reason}],"usage":{"prompt_tokens":20,"completion_tokens":5}})))
        }
    }));
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    tokio::fs::create_dir_all(home.path().join(".config/sparrow"))
        .await
        .unwrap();
    let mut config = json!({
        "defaultModel":"test/inherited-model/off","permission":permission,
        "compaction":{"reserveTokens":1024,"keepRecentTokens":512}
    });
    config
        .as_object_mut()
        .unwrap()
        .extend(overrides.as_object().unwrap().clone());
    tokio::fs::write(
        home.path().join(".config/sparrow/config.json"),
        serde_json::to_vec(&config).unwrap(),
    )
    .await
    .unwrap();
    let model = |id: &str, name: &str| json!({"id":id,"name":name,"reasoning":false,"contextWindow":100000,"maxTokens":4096});
    tokio::fs::write(
        home.path().join(".config/sparrow/models.json"),
        serde_json::to_vec(&json!({"providers":{
            "test":{
                "api":"openai-completions","baseUrl":url,"models":[
                    model("inherited-model", "Inherited"),
                    model("selected-model", "Selected"),
                    model("subagent-model", "Subagent"),
                    model("ambiguous-model", "Ambiguous")
                ]
            },
            "other":{
                "api":"openai-completions","baseUrl":url,"models":[
                    model("other-model", "Other"),
                    model("ambiguous-model", "Other ambiguous")
                ]
            }
        }}))
        .unwrap(),
    )
    .await
    .unwrap();
    let service = Service::new(home.path().into(), home.path().into()).unwrap();
    service
        .execute(Operation::Initialize { resume: false })
        .await
        .unwrap();
    {
        let mut data = service.shared.data.lock().await;
        let active = data.as_mut().unwrap();
        active
            .session
            .sync_instructions("inherited instructions".into());
        active
            .session
            .messages
            .push(Message::user("private-parent-context".into()));
        active.store.save(&active.session).await.unwrap();
    }
    (home, service, requests, server)
}
fn long_answer() -> String {
    // Multibyte characters, control characters and JSON escapes expose both
    // byte/character pagination bugs and output-budget expansion bugs.
    "研究报告\n\"quoted\"\\\t\u{1}".repeat(6000)
}
/// Tool results are JSON text, the only payload the tools hand back.
fn json(text: &str) -> Value {
    serde_json::from_str(text).expect("tool results carry JSON text")
}
async fn tool(service: &Service, name: &str, args: Value) -> Value {
    let output = service
        .background_tool(name, args, &CancellationToken::new())
        .await
        .unwrap();
    json(&output.text)
}
async fn dispatch(service: &Service, name: &str, args: Value) -> Message {
    let call = ToolCall {
        id: uuid::Uuid::new_v4().to_string(),
        name: name.into(),
        arguments: args.to_string(),
    };
    let (config, manager, model) = {
        let mut data = service.shared.data.lock().await;
        let active = data.as_mut().unwrap();
        let mut assistant = Message::assistant();
        assistant.calls.push(call.clone());
        assistant.finished_at = Some(crate::core::session::now());
        active.session.messages.push(assistant);
        (
            active.config.clone(),
            active.mcp.clone(),
            active.selection.model.clone(),
        )
    };
    service
        .shared
        .processes
        .clone()
        .scope(service.execute_tools(
            vec![call],
            &config,
            &manager,
            &CancellationToken::new(),
            &model,
        ))
        .await
        .unwrap();
    service.history().await.unwrap().last().unwrap().clone()
}
async fn until(mut condition: impl AsyncFnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !condition().await {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

#[test]
fn schemas_and_validation_cover_background_and_agent_arguments() {
    for (name, args) in [
        ("spawn_agent", json!({"message":"task"})),
        (
            "spawn_agent",
            json!({"message":"task","tools":[],"writable_paths":[],"mcp_servers":[]}),
        ),
        (
            "spawn_agent",
            json!({"message":"task","tools":["read","edit"],"writable_paths":["src"],"mcp_servers":["docs"]}),
        ),
        ("task_output", json!({})),
        ("bash", json!({"command":"true","background":true})),
    ] {
        assert!(tools::validate(name, &args).is_ok());
    }
    for (name, args) in [
        ("spawn_agent", json!({"message":" "})),
        ("spawn_agent", json!({"message":"task","unknown":true})),
        ("spawn_agent", json!({"message":"task","tools":"read"})),
        ("spawn_agent", json!({"message":"task","tools":[""]})),
        (
            "spawn_agent",
            json!({"message":"task","writable_paths":[" "]}),
        ),
        ("spawn_agent", json!({"message":"task","mcp_servers":[1]})),
        (
            "spawn_agent",
            json!({"message":"task","mcp_servers":["bad\nname"]}),
        ),
        (
            "spawn_agent",
            json!({"message":"task","writable_paths":vec!["a"; 257]}),
        ),
        ("wait_agent", json!({"ids":[]})),
        ("task_output", json!({"wait_ms":1})),
        ("cancel_task", json!({"id":"../escape"})),
        ("bash", json!({"command":"true","background":"yes"})),
    ] {
        assert!(tools::validate(name, &args).is_err(), "{name}: {args}");
    }
    let tools = tools::definitions();
    for name in [
        "spawn_agent",
        "send_input",
        "wait_agent",
        "close_agent",
        "task_wait",
        "task_output",
        "cancel_task",
    ] {
        assert_eq!(tools.iter().filter(|tool| tool.name == name).count(), 1);
    }
}

#[tokio::test]
async fn dynamic_scope_filters_requests_enforces_writes_and_survives_followups() {
    let (home, service, requests, server) = fixture(json!({"*":"allow"})).await;
    let result = dispatch(
        &service,
        "spawn_agent",
        json!({
            "message":"answer", "tools":["read","write","edit"],
            "writable_paths":["allowed"], "mcp_servers":[]
        }),
    )
    .await;
    assert!(!result.is_error, "{}", result.text);
    let id = json(&result.text)["id"].as_str().unwrap().to_owned();
    tool(
        &service,
        "wait_agent",
        json!({"ids":[id],"timeout_ms":5000}),
    )
    .await;
    let task = service.shared.background.get(&id).unwrap();
    let Kind::Agent(child) = &task.kind else {
        panic!("expected agent")
    };
    let names = requests.lock().await[0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["function"]["name"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(names, ["read", "write", "edit"]);
    let allowed = dispatch(
        child,
        "write",
        json!({"path":"allowed/new.txt","content":"before"}),
    )
    .await;
    assert!(!allowed.is_error, "{}", allowed.text);
    let edited = dispatch(
        child,
        "edit",
        json!({"path":"allowed/new.txt","edits":[{"oldText":"before","newText":"after"}]}),
    )
    .await;
    assert!(!edited.is_error, "{}", edited.text);
    assert_eq!(
        tokio::fs::read_to_string(home.path().join("allowed/new.txt"))
            .await
            .unwrap(),
        "after"
    );
    for (name, args) in [
        ("write", json!({"path":"outside.txt","content":"bad"})),
        (
            "write",
            json!({"path":"allowed/../escape.txt","content":"bad"}),
        ),
        (
            "edit",
            json!({"path":"outside.txt","edits":[{"oldText":"x","newText":"bad"}]}),
        ),
        (
            "bash",
            json!({"command":"touch shell-escape","background":true}),
        ),
        ("mcp", json!({})),
    ] {
        let rejected = dispatch(child, name, args).await;
        assert!(rejected.is_error, "{name}: {}", rejected.text);
        assert!(
            rejected.text.contains("scope") || rejected.text.contains("writable paths"),
            "{}",
            rejected.text
        );
    }
    assert!(!home.path().join("outside.txt").exists());
    assert!(!home.path().join("escape.txt").exists());
    assert!(!home.path().join("shell-escape").exists());
    let parent_write = dispatch(
        &service,
        "write",
        json!({"path":"parent.txt","content":"parent still unrestricted"}),
    )
    .await;
    assert!(!parent_write.is_error, "{}", parent_write.text);
    tool(
        &service,
        "send_input",
        json!({"id":id,"message":"write-file"}),
    )
    .await;
    tool(
        &service,
        "wait_agent",
        json!({"ids":[id],"timeout_ms":5000}),
    )
    .await;
    assert!(!home.path().join("child.txt").exists());
    assert!(
        child
            .history()
            .await
            .unwrap()
            .iter()
            .any(|message| message.is_error && message.text.contains("writable paths"))
    );
    for body in requests.lock().await.iter() {
        assert!(!body["tools"].to_string().contains("\"bash\""));
        assert!(!body["tools"].to_string().contains("\"mcp\""));
    }
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn empty_tool_scope_and_invalid_tool_names_are_handled_explicitly() {
    let (_home, service, requests, server) = fixture(json!({"*":"allow"})).await;
    for args in [
        json!({"message":"answer","tools":["typo"]}),
        json!({"message":"answer","tools":["spawn_agent"]}),
        json!({"message":"answer","mcp_servers":["unknown"]}),
    ] {
        assert!(dispatch(&service, "spawn_agent", args).await.is_error);
    }
    assert!(service.shared.background.0.lock().unwrap().is_empty());
    let result = dispatch(
        &service,
        "spawn_agent",
        json!({"message":"answer","tools":[]}),
    )
    .await;
    assert!(!result.is_error, "{}", result.text);
    let id = json(&result.text)["id"].as_str().unwrap().to_owned();
    tool(
        &service,
        "wait_agent",
        json!({"ids":[id],"timeout_ms":5000}),
    )
    .await;
    let bodies = requests.lock().await;
    assert_eq!(bodies.len(), 1);
    assert!(
        bodies[0]["tools"].is_null() || bodies[0]["tools"].as_array().is_some_and(Vec::is_empty)
    );
    drop(bodies);
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn scoped_capabilities_do_not_override_permission_denials() {
    let (home, service, _requests, server) = fixture(json!({"*":"allow","write":"deny"})).await;
    let result = dispatch(
        &service,
        "spawn_agent",
        json!({
            "message":"answer", "tools":["write"], "writable_paths":["."]
        }),
    )
    .await;
    assert!(!result.is_error, "{}", result.text);
    let id = json(&result.text)["id"].as_str().unwrap().to_owned();
    tool(
        &service,
        "wait_agent",
        json!({"ids":[id],"timeout_ms":5000}),
    )
    .await;
    let task = service.shared.background.get(&id).unwrap();
    let Kind::Agent(child) = &task.kind else {
        panic!("expected agent")
    };
    let rejected = dispatch(child, "write", json!({"path":"denied.txt","content":"bad"})).await;
    assert!(rejected.is_error, "{}", rejected.text);
    assert!(
        rejected.text.contains("Permission denied"),
        "{}",
        rejected.text
    );
    assert!(!home.path().join("denied.txt").exists());
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn subagent_mcp_scope_hides_other_servers_and_denies_gateway_targets() {
    let (home, service, requests, server) = fixture(json!({"*":"allow"})).await;
    tokio::fs::write(home.path().join(".config/sparrow/mcp.json"), serde_json::to_vec(&json!({
        "mcpServers":{
            "allowed":{"url":"http://127.0.0.1:1/mcp","description":"allowed-server-description"},
            "blocked":{"url":"http://127.0.0.1:1/mcp","description":"blocked-server-description"}
        }
    })).unwrap()).await.unwrap();
    service.call("agent.reload", json!({})).await.unwrap();
    let result = dispatch(
        &service,
        "spawn_agent",
        json!({"message":"answer","tools":["mcp"],"mcp_servers":["allowed"]}),
    )
    .await;
    assert!(!result.is_error, "{}", result.text);
    let id = json(&result.text)["id"].as_str().unwrap().to_owned();
    tool(
        &service,
        "wait_agent",
        json!({"ids":[id],"timeout_ms":5000}),
    )
    .await;
    let task = service.shared.background.get(&id).unwrap();
    let Kind::Agent(child) = &task.kind else {
        panic!("expected agent")
    };
    let bodies = requests.lock().await;
    assert!(bodies[0].to_string().contains("allowed-server-description"));
    assert!(!bodies[0].to_string().contains("blocked-server-description"));
    drop(bodies);
    let status = dispatch(child, "mcp", json!({})).await;
    assert!(!status.is_error, "{}", status.text);
    let states: Value = serde_json::from_str(&status.text).unwrap();
    assert_eq!(states.as_array().unwrap().len(), 1);
    assert_eq!(states[0]["name"], "allowed");
    for args in [
        json!({"server":"blocked"}),
        json!({"connect":"blocked"}),
        json!({"search":"anything","server":"blocked"}),
        json!({"describe":"blocked:tool"}),
        json!({"tool":"blocked:tool","args":{}}),
    ] {
        let rejected = dispatch(child, "mcp", args).await;
        assert!(rejected.is_error, "{}", rejected.text);
        assert!(
            rejected.text.contains("Unknown MCP server"),
            "{}",
            rejected.text
        );
    }
    assert_eq!(
        service
            .shared
            .data
            .lock()
            .await
            .as_ref()
            .unwrap()
            .mcp
            .prompt_catalog()
            .len(),
        2
    );
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn subagent_inherits_environment_not_history_and_keeps_parent_latest_pointer() {
    let (home, service, requests, server) = fixture(json!({"*":"allow"})).await;
    let parent_id = service.state().await.unwrap().session_id;
    let result = dispatch(&service, "spawn_agent", json!({"message":"answer"})).await;
    assert!(!result.is_error, "{}", result.text);
    let id = json(&result.text)["id"].as_str().unwrap().to_owned();
    let completed = tool(
        &service,
        "wait_agent",
        json!({"ids":[id],"timeout_ms":5000}),
    )
    .await;
    assert_eq!(completed["tasks"][0]["status"], "completed");
    assert_eq!(completed["tasks"][0]["output"], "child answer");
    let bodies = requests.lock().await;
    assert_eq!(bodies.len(), 1);
    assert_eq!(bodies[0]["model"], "inherited-model");
    assert!(bodies[0].to_string().contains("inherited instructions"));
    assert!(!bodies[0].to_string().contains("private-parent-context"));
    assert!(
        !bodies[0]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["function"]["name"] == "spawn_agent")
    );
    drop(bodies);
    let store = Store::new(home.path(), home.path());
    assert_eq!(store.load(None).await.unwrap().unwrap().id, parent_id);
    assert_eq!(store.list().await.unwrap().len(), 1);
    let saved = store
        .for_subagent(&parent_id)
        .load(Some(&id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(saved.parent_session_id.as_deref(), Some(parent_id.as_str()));
    assert_eq!(saved.messages[0].text, "answer");
    assert!(
        !service
            .history()
            .await
            .unwrap()
            .iter()
            .any(|message| message.text == "child answer")
    );
    tool(
        &service,
        "send_input",
        json!({"id":id,"message":"follow up"}),
    )
    .await;
    tool(
        &service,
        "wait_agent",
        json!({"ids":[id],"timeout_ms":5000}),
    )
    .await;
    let requests = requests.lock().await;
    assert_eq!(requests.len(), 2);
    assert!(requests[1].to_string().contains("child answer"));
    assert!(requests[1].to_string().contains("follow up"));
    assert!(requests[1].to_string().contains("answer"));
    drop(requests);
    let closed = tool(&service, "close_agent", json!({"id":id})).await;
    assert_eq!(closed["status"], "closed");
    assert_eq!(closed["last_turn_status"], "completed");
    assert!(service.state().await.unwrap().background_tasks.is_empty());
    service.close().await.unwrap();
    server.abort();
}

async fn spawn_and_wait(service: &Service, args: Value) -> String {
    let launch = dispatch(service, "spawn_agent", args).await;
    assert!(!launch.is_error, "{}", launch.text);
    let id = json(&launch.text)["id"].as_str().unwrap().to_owned();
    let done = tool(service, "wait_agent", json!({"ids":[id],"timeout_ms":5000})).await;
    assert_eq!(done["tasks"][0]["status"], "completed", "{done}");
    id
}

async fn enable_test_model_reasoning(home: &Path) {
    let path = home.join(".config/sparrow/models.json");
    let mut models: Value = serde_json::from_slice(&tokio::fs::read(&path).await.unwrap()).unwrap();
    for model in models["providers"]["test"]["models"]
        .as_array_mut()
        .unwrap()
    {
        model["reasoning"] = json!(true);
    }
    tokio::fs::write(path, serde_json::to_vec(&models).unwrap())
        .await
        .unwrap();
}

#[tokio::test]
async fn configured_subagent_model_is_sent_for_general_and_model_less_profiles() {
    for (reference, expected, expected_name) in [
        ("test/subagent-model", "subagent-model", "Subagent"),
        ("test/subagent-model/off", "subagent-model", "Subagent"),
        ("other/other-model", "other-model", "Other"),
        // Qualified references remain valid even when the bare ID is ambiguous.
        (
            "other/ambiguous-model",
            "ambiguous-model",
            "Other ambiguous",
        ),
    ] {
        let (home, service, requests, server) = fixture_with_config(
            json!({"*":"allow"}),
            json!({"defaultSubagentModel":reference}),
        )
        .await;
        enable_test_model_reasoning(home.path()).await;
        let directory = home.path().join(".config/sparrow/agents");
        tokio::fs::create_dir_all(&directory).await.unwrap();
        tokio::fs::write(
            directory.join("helper.md"),
            "---\nname: helper\ndescription: Help with tasks\n---\nUse the configured default model.",
        )
        .await
        .unwrap();
        service.execute(Operation::Reload).await.unwrap();
        service
            .execute(Operation::SetModel("test/selected-model".into()))
            .await
            .unwrap();
        service
            .execute(Operation::SetThinking("high".into()))
            .await
            .unwrap();
        let parent = service.state().await.unwrap();
        let mut ids = Vec::new();
        for args in [
            json!({"message":"answer"}),
            json!({"message":"answer","agent_type":"general"}),
            json!({"message":"answer","agent_type":"helper"}),
        ] {
            let id = spawn_and_wait(&service, args).await;
            assert_eq!(
                service.task_state(&id).await.unwrap().model_name,
                expected_name,
                "{reference}"
            );
            ids.push(id);
        }
        {
            let bodies = requests.lock().await;
            assert_eq!(bodies.len(), 3, "{reference}");
            for (body, effort) in bodies.iter().zip(["none", "none", "high"]) {
                assert_eq!(body["model"], expected, "{reference}: {body}");
                if reference.starts_with("test/") {
                    // No suffix means off for general agents, not parent inheritance.
                    // Model-less custom profiles retain parent thinking instead.
                    assert_eq!(body["reasoning_effort"], effort, "{reference}: {body}");
                }
            }
        }
        assert_eq!(service.state().await.unwrap().model_name, parent.model_name);
        assert_eq!(service.state().await.unwrap().session_id, parent.session_id);
        assert_eq!(
            service.state().await.unwrap().thinking_level,
            parent.thinking_level
        );
        service
            .start_job(Job::Prompt("parent answer".into()))
            .await
            .unwrap();
        until(async || !service.state().await.unwrap().busy).await;
        assert_eq!(requests.lock().await[3]["model"], "selected-model");
        assert_eq!(requests.lock().await[3]["reasoning_effort"], "high");

        // A continued child keeps its selection, not the parent's new selection
        // or a newly changed subagent default.
        service
            .execute(Operation::SetModel("test/inherited-model".into()))
            .await
            .unwrap();
        {
            let mut data = service.shared.data.lock().await;
            let active = data.as_mut().unwrap();
            let mut config = serde_json::to_value(&active.config).unwrap();
            config["defaultSubagentModel"] = json!("test/selected-model");
            active.config = serde_json::from_value(config).unwrap();
        }
        tool(
            &service,
            "send_input",
            json!({"id":ids[0],"message":"follow up"}),
        )
        .await;
        let done = tool(
            &service,
            "wait_agent",
            json!({"ids":[ids[0]],"timeout_ms":5000}),
        )
        .await;
        assert_eq!(done["tasks"][0]["status"], "completed");
        let bodies = requests.lock().await;
        assert_eq!(bodies.len(), 5);
        assert_eq!(bodies[4]["model"], expected, "{reference}");
        if reference.starts_with("test/") {
            assert_eq!(bodies[4]["reasoning_effort"], "none", "{reference}");
        }
        assert!(bodies[4].to_string().contains("follow up"));
        drop(bodies);
        let fresh = spawn_and_wait(&service, json!({"message":"fresh child"})).await;
        assert_eq!(requests.lock().await[5]["model"], "selected-model");
        assert_eq!(requests.lock().await[5]["reasoning_effort"], "none");
        assert_ne!(fresh, ids[0]);
        assert_eq!(service.state().await.unwrap().model_name, "Inherited");
        service.close().await.unwrap();
        server.abort();
    }
}

#[tokio::test]
async fn configured_thinking_only_applies_to_general_subagents() {
    let (home, service, requests, server) = fixture(json!({"*":"allow"})).await;
    enable_test_model_reasoning(home.path()).await;
    tokio::fs::write(
        home.path().join(".config/sparrow/config.json"),
        serde_json::to_vec(&json!({
            "defaultModel":"test/inherited-model/off", "permission":{"*":"allow"},
            "defaultSubagentModel":"test/subagent-model/high"
        }))
        .unwrap(),
    )
    .await
    .unwrap();
    let directory = home.path().join(".config/sparrow/agents");
    tokio::fs::create_dir_all(&directory).await.unwrap();
    tokio::fs::write(
        directory.join("helper.md"),
        "---\nname: helper\n---\nHelp with tasks.",
    )
    .await
    .unwrap();
    tokio::fs::write(
        directory.join("reviewer.md"),
        "---\nname: reviewer\nthinking: low\n---\nReview code.",
    )
    .await
    .unwrap();
    service.execute(Operation::Reload).await.unwrap();
    let parent = service.state().await.unwrap();
    let mut ids = Vec::new();
    for args in [
        json!({"message":"answer"}),
        json!({"message":"answer","agent_type":"general"}),
        json!({"message":"answer","agent_type":"helper"}),
        json!({"message":"answer","agent_type":"reviewer"}),
    ] {
        ids.push(spawn_and_wait(&service, args).await);
    }
    {
        let bodies = requests.lock().await;
        assert_eq!(bodies.len(), 4);
        for (body, effort) in bodies.iter().zip(["high", "high", "none", "low"]) {
            assert_eq!(body["model"], "subagent-model");
            assert_eq!(body["reasoning_effort"], effort);
        }
    }
    // Continuing a child preserves both its selected model and suffix thinking.
    tool(
        &service,
        "send_input",
        json!({"id":ids[0],"message":"follow up"}),
    )
    .await;
    let done = tool(
        &service,
        "wait_agent",
        json!({"ids":[ids[0]],"timeout_ms":5000}),
    )
    .await;
    assert_eq!(done["tasks"][0]["status"], "completed");
    assert_eq!(requests.lock().await[4]["model"], "subagent-model");
    assert_eq!(requests.lock().await[4]["reasoning_effort"], "high");
    let state = service.state().await.unwrap();
    assert_eq!(state.model_name, parent.model_name);
    assert_eq!(state.session_id, parent.session_id);
    assert_eq!(state.thinking_level, "off");
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn configured_subagent_effort_value_encodes_high_with_custom_labels() {
    let (home, service, requests, server) = fixture(json!({"*":"allow"})).await;
    enable_test_model_reasoning(home.path()).await;
    let config_path = home.path().join(".config/sparrow/config.json");
    let mut config: Value =
        serde_json::from_slice(&tokio::fs::read(&config_path).await.unwrap()).unwrap();
    config["defaultSubagentModel"] = json!("test/subagent-model/high");
    tokio::fs::write(&config_path, serde_json::to_vec(&config).unwrap())
        .await
        .unwrap();
    let models_path = home.path().join(".config/sparrow/models.json");
    let mut models: Value =
        serde_json::from_slice(&tokio::fs::read(&models_path).await.unwrap()).unwrap();
    let model = models["providers"]["test"]["models"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|model| model["id"] == "subagent-model")
        .unwrap();
    model["thinkingLevelMap"] = json!({"off":"Thinking off", "high":"Thinking on"});
    tokio::fs::write(&models_path, serde_json::to_vec(&models).unwrap())
        .await
        .unwrap();
    let directory = home.path().join(".config/sparrow/agents");
    tokio::fs::create_dir_all(&directory).await.unwrap();
    for (name, metadata) in [
        ("helper", ""),
        ("reviewer", "thinking: high\n"),
        ("invalid", "thinking: Thinking on\n"),
    ] {
        tokio::fs::write(
            directory.join(format!("{name}.md")),
            format!("---\nname: {name}\n{metadata}---\nHelp with tasks."),
        )
        .await
        .unwrap();
    }
    service.execute(Operation::Reload).await.unwrap();
    let parent = service.state().await.unwrap();
    {
        let data = service.shared.data.lock().await;
        assert_eq!(
            data.as_ref()
                .unwrap()
                .config
                .default_subagent_model
                .as_deref(),
            Some("test/subagent-model/high")
        );
    }
    for (args, expected_level) in [
        (json!({"message":"answer"}), "high"),
        (json!({"message":"answer", "agent_type":"general"}), "high"),
        (json!({"message":"answer", "agent_type":"helper"}), "off"),
        (json!({"message":"answer", "agent_type":"reviewer"}), "high"),
    ] {
        let id = spawn_and_wait(&service, args).await;
        let child = service.task_state(&id).await.unwrap();
        assert_eq!(child.model_name, "Subagent");
        assert_eq!(child.thinking_level, expected_level);
    }
    {
        let bodies = requests.lock().await;
        assert_eq!(bodies.len(), 4);
        for (body, effort) in bodies.iter().zip(["high", "high", "none", "high"]) {
            assert_eq!(body["model"], "subagent-model");
            assert_eq!(body["reasoning_effort"], effort, "{body}");
        }
    }
    // Profile thinking rejects display labels and requires canonical effort keys.
    let rejected = dispatch(
        &service,
        "spawn_agent",
        json!({"message":"answer", "agent_type":"invalid"}),
    )
    .await;
    assert!(rejected.is_error, "{}", rejected.text);
    assert_eq!(requests.lock().await.len(), 4);
    let state = service.state().await.unwrap();
    assert_eq!(state.session_id, parent.session_id);
    assert_eq!(state.model_name, parent.model_name);
    assert_eq!(state.thinking_level, parent.thinking_level);
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn absent_null_and_blank_subagent_models_inherit_current_session_selection() {
    for overrides in [
        json!({}),
        json!({"defaultSubagentModel":null}),
        json!({"defaultSubagentModel":""}),
        json!({"defaultSubagentModel":" \t\n "}),
    ] {
        let (home, service, requests, server) =
            fixture_with_config(json!({"*":"allow"}), overrides.clone()).await;
        enable_test_model_reasoning(home.path()).await;
        let directory = home.path().join(".config/sparrow/agents");
        tokio::fs::create_dir_all(&directory).await.unwrap();
        tokio::fs::write(
            directory.join("helper.md"),
            "---\nname: helper\n---\nInherit the current session selection.",
        )
        .await
        .unwrap();
        service.execute(Operation::Reload).await.unwrap();
        service
            .execute(Operation::SetModel("test/selected-model".into()))
            .await
            .unwrap();
        service
            .execute(Operation::SetThinking("high".into()))
            .await
            .unwrap();
        for args in [
            json!({"message":"answer"}),
            json!({"message":"answer","agent_type":"general"}),
            json!({"message":"answer","agent_type":"helper"}),
        ] {
            spawn_and_wait(&service, args).await;
        }
        let bodies = requests.lock().await;
        assert_eq!(bodies.len(), 3);
        for body in bodies.iter() {
            assert_eq!(body["model"], "selected-model", "{overrides}: {body}");
            assert_eq!(body["reasoning_effort"], "high", "{overrides}: {body}");
        }
        drop(bodies);
        assert_eq!(service.state().await.unwrap().model_name, "Selected");
        assert_eq!(service.state().await.unwrap().thinking_level, "high");
        service.close().await.unwrap();
        server.abort();
    }
}

#[tokio::test]
async fn bare_and_malformed_subagent_models_are_rejected_on_load_and_reload() {
    for reference in [
        "subagent-model",
        "other-model",
        "ambiguous-model",
        "test/",
        "/subagent-model",
        "test/subagent-model/",
        "test/subagent-model/high/extra",
    ] {
        let (home, service, _, server) = fixture(json!({"*":"allow"})).await;
        let path = home.path().join(".config/sparrow/config.json");
        let mut config: Value =
            serde_json::from_slice(&tokio::fs::read(&path).await.unwrap()).unwrap();
        config["defaultSubagentModel"] = json!(reference);
        tokio::fs::write(&path, serde_json::to_vec(&config).unwrap())
            .await
            .unwrap();
        let parent = service.state().await.unwrap();
        assert!(
            service.execute(Operation::Reload).await.is_err(),
            "{reference}"
        );
        assert_eq!(service.state().await.unwrap().model_name, parent.model_name);
        assert_eq!(service.state().await.unwrap().session_id, parent.session_id);
        service.close().await.unwrap();
        let loaded = Service::new(home.path().into(), home.path().into()).unwrap();
        assert!(
            loaded
                .execute(Operation::Initialize { resume: false })
                .await
                .is_err(),
            "{reference}"
        );
        loaded.close().await.unwrap();
        server.abort();
    }
}

#[tokio::test]
async fn stale_subagent_models_are_disabled_on_load_and_reload() {
    for reference in ["test/missing-model/high", "missing/subagent-model"] {
        let (home, service, requests, server) = fixture_with_config(
            json!({"*":"allow"}),
            json!({"defaultSubagentModel":reference}),
        )
        .await;
        let id = spawn_and_wait(&service, json!({"message":"answer"})).await;
        assert_eq!(
            service.task_state(&id).await.unwrap().model_name,
            "Inherited"
        );
        assert_eq!(requests.lock().await[0]["model"], "inherited-model");
        service
            .execute(Operation::SetModel("test/selected-model".into()))
            .await
            .unwrap();
        service.execute(Operation::Reload).await.unwrap();
        spawn_and_wait(&service, json!({"message":"answer","agent_type":"general"})).await;
        assert_eq!(requests.lock().await[1]["model"], "selected-model");
        assert_eq!(service.state().await.unwrap().model_name, "Selected");
        // Also disable a previously valid default when its model disappears.
        let config_path = home.path().join(".config/sparrow/config.json");
        let mut config: Value =
            serde_json::from_slice(&tokio::fs::read(&config_path).await.unwrap()).unwrap();
        config["defaultSubagentModel"] = json!("test/subagent-model");
        tokio::fs::write(&config_path, serde_json::to_vec(&config).unwrap())
            .await
            .unwrap();
        service.execute(Operation::Reload).await.unwrap();
        spawn_and_wait(&service, json!({"message":"answer"})).await;
        assert_eq!(requests.lock().await[2]["model"], "subagent-model");
        let models_path = home.path().join(".config/sparrow/models.json");
        let mut models: Value =
            serde_json::from_slice(&tokio::fs::read(&models_path).await.unwrap()).unwrap();
        models["providers"]["test"]["models"]
            .as_array_mut()
            .unwrap()
            .retain(|model| model["id"] != "subagent-model");
        tokio::fs::write(&models_path, serde_json::to_vec(&models).unwrap())
            .await
            .unwrap();
        service.execute(Operation::Reload).await.unwrap();
        spawn_and_wait(&service, json!({"message":"answer"})).await;
        assert_eq!(requests.lock().await[3]["model"], "selected-model");
        assert_eq!(service.state().await.unwrap().model_name, "Selected");
        service.close().await.unwrap();
        server.abort();
    }
}

#[tokio::test]
async fn unsupported_subagent_thinking_is_normalized_off_on_load_and_reload() {
    for reference in ["test/subagent-model/high", "test/subagent-model/unknown"] {
        let (home, service, requests, server) = fixture_with_config(
            json!({"*":"allow"}),
            json!({"defaultSubagentModel":reference}),
        )
        .await;
        let id = spawn_and_wait(&service, json!({"message":"answer"})).await;
        let child = service.task_state(&id).await.unwrap();
        assert_eq!(child.model_name, "Subagent");
        assert_eq!(child.thinking_level, "off");
        // Unknown thinking remains off even on a reasoning-capable model.
        // Supported high becomes high on reload, then off if support disappears.
        enable_test_model_reasoning(home.path()).await;
        service.execute(Operation::Reload).await.unwrap();
        let id = spawn_and_wait(&service, json!({"message":"answer"})).await;
        let expected = if reference.ends_with("/high") {
            "high"
        } else {
            "off"
        };
        assert_eq!(
            service.task_state(&id).await.unwrap().thinking_level,
            expected
        );
        let models_path = home.path().join(".config/sparrow/models.json");
        let mut models: Value =
            serde_json::from_slice(&tokio::fs::read(&models_path).await.unwrap()).unwrap();
        for model in models["providers"]["test"]["models"]
            .as_array_mut()
            .unwrap()
        {
            model["reasoning"] = json!(false);
        }
        tokio::fs::write(models_path, serde_json::to_vec(&models).unwrap())
            .await
            .unwrap();
        service.execute(Operation::Reload).await.unwrap();
        let id = spawn_and_wait(&service, json!({"message":"answer","agent_type":"general"})).await;
        assert_eq!(service.task_state(&id).await.unwrap().thinking_level, "off");
        let bodies = requests.lock().await;
        assert_eq!(bodies.len(), 3);
        for body in bodies.iter() {
            assert_eq!(body["model"], "subagent-model");
        }
        assert!(bodies[0].get("reasoning_effort").is_none());
        assert_eq!(
            bodies[1]["reasoning_effort"],
            if expected == "off" { "none" } else { expected }
        );
        assert!(bodies[2].get("reasoning_effort").is_none());
        drop(bodies);
        assert_eq!(service.state().await.unwrap().thinking_level, "off");
        service.close().await.unwrap();
        server.abort();
    }
}

#[tokio::test]
async fn child_permission_is_visible_survives_foreground_cancel_and_inherits_session_grants() {
    let (home, service, _, server) = fixture(json!({"*":"allow","write":"ask"})).await;
    let id = tool(&service, "spawn_agent", json!({"message":"write-file"})).await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    until(async || service.state().await.unwrap().permission_request.is_some()).await;
    let request = service.state().await.unwrap().permission_request.unwrap();
    assert_eq!(request.tool, "write");
    let progress = tool(&service, "task_output", json!({"id":id})).await;
    assert_eq!(
        progress["tasks"][0]["progress"]["phase"],
        "awaiting_permission"
    );
    assert_eq!(progress["tasks"][0]["tool_calls"]["write"], 1);
    assert_eq!(
        service.state().await.unwrap().background_tasks[0]
            .progress
            .as_ref()
            .unwrap()["phase"],
        "awaiting_permission"
    );
    service.cancel().await.unwrap();
    assert_eq!(
        service
            .state()
            .await
            .unwrap()
            .permission_request
            .unwrap()
            .id,
        request.id
    );
    service
        .execute(Operation::RespondPermission {
            id: request.id,
            decision: PermissionDecision::AllowSession,
            reason: None,
        })
        .await
        .unwrap();
    let done = tool(
        &service,
        "wait_agent",
        json!({"ids":[id],"timeout_ms":5000}),
    )
    .await;
    assert_eq!(done["tasks"][0]["status"], "completed");
    assert_eq!(done["tasks"][0]["tool_calls"]["write"], 1);
    assert_eq!(done["tasks"][0]["tool_results"]["completed"], 1);
    assert_eq!(done["tasks"][0]["tool_results"]["errors"], 0);
    assert_eq!(
        tokio::fs::read_to_string(home.path().join("child.txt"))
            .await
            .unwrap(),
        "child output"
    );
    tool(
        &service,
        "send_input",
        json!({"id":id,"message":"write-file"}),
    )
    .await;
    let done = tool(
        &service,
        "wait_agent",
        json!({"ids":[id],"timeout_ms":5000}),
    )
    .await;
    assert_eq!(done["tasks"][0]["status"], "completed");
    assert!(service.state().await.unwrap().permission_request.is_none());
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn wait_timeout_does_not_stop_agent_interrupt_replaces_turn_and_nesting_is_rejected() {
    let (home, service, _, server) = fixture(json!({"*":"allow"})).await;
    let id = tool(&service, "spawn_agent", json!({"message":"hold"})).await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    until(async || home.path().join("agent-ready").exists()).await;
    let timeout = tool(&service, "wait_agent", json!({"ids":[id],"timeout_ms":10})).await;
    assert_eq!(timeout["timed_out"], true);
    assert_eq!(timeout["tasks"][0]["status"], "running");
    assert_eq!(
        timeout["tasks"][0]["progress"]["pending_tools"],
        json!(["bash"])
    );
    let task = service.shared.background.get(&id).unwrap();
    let Kind::Agent(child) = &task.kind else {
        panic!()
    };
    assert!(
        child
            .spawn_subagent(serde_json::from_value(json!({"message":"nested"})).unwrap())
            .await
            .is_err()
    );
    assert!(
        service
            .background_tool(
                "send_input",
                json!({"id":id,"message":"answer"}),
                &CancellationToken::new()
            )
            .await
            .is_err()
    );
    tool(
        &service,
        "send_input",
        json!({"id":id,"message":"answer","interrupt":true}),
    )
    .await;
    let done = tool(
        &service,
        "wait_agent",
        json!({"ids":[id],"timeout_ms":5000}),
    )
    .await;
    assert_eq!(done["tasks"][0]["status"], "completed");
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn aborting_the_main_turn_stops_its_subagents_and_keeps_background_commands() {
    let (home, service, _, server) = fixture(json!({"*":"allow"})).await;
    let launch = service
        .background_bash(
            json!({"command":"while [ ! -f release ]; do sleep 0.01; done; printf shell-done"}),
            home.path(),
        )
        .await
        .unwrap();
    let shell = json(&launch.text)["id"].as_str().unwrap().to_owned();
    let id = tool(&service, "spawn_agent", json!({"message":"hold"})).await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    until(async || home.path().join("agent-ready").exists()).await;
    service.call("agent.cancel", json!({})).await.unwrap();
    // The aborted turn stops the subagent it spawned...
    let agent = tool(&service, "task_output", json!({"id":id})).await;
    assert_eq!(agent["tasks"][0]["status"], "cancelled");
    let resumed = tool(&service, "send_input", json!({"id":id,"message":"answer"})).await;
    assert_eq!(resumed["conversation"], "continued");
    assert_eq!(resumed["turn"], 2);
    // ...and leaves the detached shell job alone to finish on its own.
    let running = tool(&service, "task_output", json!({"id":shell})).await;
    assert_eq!(running["tasks"][0]["status"], "running");
    tokio::fs::write(home.path().join("release"), "")
        .await
        .unwrap();
    until(async || {
        tool(&service, "task_output", json!({"id":shell})).await["tasks"][0]["status"]
            == "completed"
    })
    .await;
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn background_launch_is_permission_gated_and_results_survive_foreground_cancel() {
    let (home, service, _, server) = fixture(json!({"*":"allow","bash":"deny"})).await;
    let rejected = dispatch(
        &service,
        "bash",
        json!({"command":"touch forbidden","background":true}),
    )
    .await;
    assert!(rejected.is_error);
    assert!(!home.path().join("forbidden").exists());
    assert!(service.state().await.unwrap().background_tasks.is_empty());
    service
        .shared
        .data
        .lock()
        .await
        .as_mut()
        .unwrap()
        .config
        .permission = json!({"*":"allow"});
    let launch = dispatch(&service, "bash", json!({"command":"while [ ! -f release ]; do sleep 0.01; done; printf background-result","background":true})).await;
    assert!(!launch.is_error, "{}", launch.text);
    let id = json(&launch.text)["id"].as_str().unwrap().to_owned();
    service.cancel().await.unwrap();
    let status = tool(&service, "task_output", json!({"id":id})).await;
    assert_eq!(status["tasks"][0]["status"], "running");
    tokio::fs::write(home.path().join("release"), "")
        .await
        .unwrap();
    let done = tool(&service, "task_output", json!({"id":id,"wait_ms":5000})).await;
    assert_eq!(done["tasks"][0]["status"], "completed");
    assert_eq!(done["tasks"][0]["output"], "background-result");
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn background_timeout_and_session_replacement_cleanup() {
    let (home, service, _, server) = fixture(json!({"*":"allow"})).await;
    let launch = dispatch(
        &service,
        "bash",
        json!({"command":"sleep 30 & wait","background":true,"timeout":0.05}),
    )
    .await;
    let id = json(&launch.text)["id"].as_str().unwrap().to_owned();
    let done = tool(&service, "task_output", json!({"id":id,"wait_ms":5000})).await;
    assert_eq!(done["tasks"][0]["status"], "failed");
    assert!(
        done["tasks"][0]["output"]
            .as_str()
            .unwrap()
            .contains("timed out")
    );
    let launch = dispatch(&service, "bash", json!({"command":"(while [ ! -f release ]; do sleep 0.01; done; touch leaked) & printf ready > shell-ready; wait","background":true})).await;
    let running_id = json(&launch.text)["id"].as_str().unwrap().to_owned();
    until(async || home.path().join("shell-ready").exists()).await;
    let wait_cancel = CancellationToken::new();
    wait_cancel.cancel();
    assert!(
        service
            .background_tool(
                "task_output",
                json!({"id":running_id,"wait_ms":1000}),
                &wait_cancel
            )
            .await
            .is_err()
    );
    assert_eq!(
        tool(&service, "task_output", json!({"id":running_id})).await["tasks"][0]["status"],
        "running"
    );
    service.execute(Operation::NewSession).await.unwrap();
    assert!(service.state().await.unwrap().background_tasks.is_empty());
    tokio::fs::write(home.path().join("release"), "")
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!home.path().join("leaked").exists());
    assert!(
        service
            .background_tool(
                "task_output",
                json!({"id":running_id}),
                &CancellationToken::new()
            )
            .await
            .is_err()
    );
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn concurrent_agents_serialize_permissions_and_share_queued_session_approval() {
    let (_home, service, requests, server) = fixture(json!({"*":"allow","write":"ask"})).await;
    let first = tool(&service, "spawn_agent", json!({"message":"write-file"})).await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    until(async || service.state().await.unwrap().permission_request.is_some()).await;
    let request = service.state().await.unwrap().permission_request.unwrap();
    assert_eq!(request.agent_id.as_deref(), Some(first.as_str()));
    tool(&service, "spawn_agent", json!({"message":"write-file"})).await;
    until(async || requests.lock().await.len() >= 2).await;
    // Both models dispatched write, but only the first agent may publish a
    // dialog. The queued second agent must observe the resulting session grant.
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(
        service
            .state()
            .await
            .unwrap()
            .permission_request
            .unwrap()
            .id,
        request.id
    );
    service
        .start_job(Job::Prompt("answer".into()))
        .await
        .unwrap();
    until(async || !service.state().await.unwrap().busy).await;
    assert_eq!(
        service
            .state()
            .await
            .unwrap()
            .permission_request
            .unwrap()
            .id,
        request.id
    );
    service
        .execute(Operation::RespondPermission {
            id: request.id,
            decision: PermissionDecision::AllowSession,
            reason: None,
        })
        .await
        .unwrap();
    until(async || {
        service
            .state()
            .await
            .unwrap()
            .background_tasks
            .iter()
            .all(|task| task.status == "completed")
    })
    .await;
    assert!(service.state().await.unwrap().permission_request.is_none());
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn exit_stops_owned_background_descendants_even_with_parent_session_lock_held() {
    let (home, service, _, server) = fixture(json!({"*":"allow"})).await;
    let id = tool(&service, "spawn_agent", json!({"message":"hold"})).await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    until(async || home.path().join("agent-ready").exists()).await;
    let task = service.shared.background.get(&id).unwrap();
    let Kind::Agent(child) = &task.kind else {
        panic!()
    };
    child.background_bash(json!({"command":"(while [ ! -f release ]; do sleep 0.01; done; touch escaped) & printf ready > nested-ready; wait"}), home.path()).await.unwrap();
    until(async || home.path().join("nested-ready").exists()).await;
    let guard = service.shared.data.lock().await;
    service.force_exit();
    tokio::fs::write(home.path().join("release"), "")
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!home.path().join("escaped").exists());
    drop(guard);
    tokio::time::timeout(Duration::from_secs(5), service.close())
        .await
        .unwrap()
        .unwrap();
    assert!(service.state().await.unwrap().background_tasks.is_empty());
    server.abort();
}

#[tokio::test]
async fn custom_profiles_select_models_thinking_and_prompts_without_changing_parent() {
    let (home, service, requests, server) = fixture_with_config(
        json!({"*":"allow"}),
        json!({"defaultSubagentModel":"test/subagent-model"}),
    )
    .await;
    let directory = home.path().join(".config/sparrow/agents");
    tokio::fs::create_dir_all(&directory).await.unwrap();
    let profile = directory.join("reviewer.md");
    tokio::fs::write(&profile, "---\nname: audit\ndisplay_name: Security reviewer\ndescription: Review code for vulnerabilities\nmodel: test/review-model\nthinking: high\n---\nYou are a security auditor.").await.unwrap();
    let models_path = home.path().join(".config/sparrow/models.json");
    let mut models: Value =
        serde_json::from_slice(&tokio::fs::read(&models_path).await.unwrap()).unwrap();
    models["providers"]["test"]["models"].as_array_mut().unwrap().push(json!({"id":"review-model","name":"Review","reasoning":true,"contextWindow":100000,"maxTokens":4096}));
    tokio::fs::write(&models_path, serde_json::to_vec(&models).unwrap())
        .await
        .unwrap();
    tokio::fs::write(
        home.path().join("AGENTS.md"),
        "Parent workspace instructions",
    )
    .await
    .unwrap();
    service.execute(Operation::Reload).await.unwrap();
    let parent = service.state().await.unwrap();
    {
        let data = service.shared.data.lock().await;
        let declarations = data.as_ref().unwrap().session.current_tools();
        let spawn = declarations
            .iter()
            .find(|tool| tool.name == "spawn_agent")
            .unwrap();
        assert!(spawn.description.contains("audit: Review code"));
        assert!(
            spawn.parameters["properties"]["agent_type"]["enum"]
                .as_array()
                .unwrap()
                .contains(&json!("audit"))
        );
    }
    let launch = dispatch(
        &service,
        "spawn_agent",
        json!({"message":"answer","agent_type":"audit"}),
    )
    .await;
    assert!(!launch.is_error, "{}", launch.text);
    let id = json(&launch.text)["id"].as_str().unwrap().to_owned();
    tool(
        &service,
        "wait_agent",
        json!({"ids":[id],"timeout_ms":5000}),
    )
    .await;
    let bodies = requests.lock().await;
    assert_eq!(bodies[0]["model"], "review-model");
    assert_eq!(bodies[0]["reasoning_effort"], "high");
    assert!(
        bodies[0]
            .to_string()
            .contains("You are a security auditor.")
    );
    assert!(
        bodies[0]
            .to_string()
            .contains("Parent workspace instructions")
    );
    drop(bodies);
    let child = service.task_state(&id).await.unwrap();
    assert_eq!(child.model_name, "Review");
    assert_eq!(child.thinking_level, "high");
    assert_eq!(child.session_title, "Security reviewer");
    assert_eq!(service.state().await.unwrap().model_name, parent.model_name);
    assert_eq!(
        service.state().await.unwrap().thinking_level,
        parent.thinking_level
    );
    assert!(
        service
            .background_tool(
                "spawn_agent",
                json!({"message":"answer","agent_type":"missing"}),
                &CancellationToken::new()
            )
            .await
            .is_err()
    );
    tokio::fs::write(
        &profile,
        "---\nname: audit\nunsupported_setting: true\n---\n",
    )
    .await
    .unwrap();
    assert!(service.execute(Operation::Reload).await.is_err());
    assert!(
        service
            .shared
            .data
            .lock()
            .await
            .as_ref()
            .unwrap()
            .agents
            .iter()
            .any(|agent| agent.name == "audit")
    );
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn inspecting_and_messaging_a_child_does_not_block_or_replace_main_conversation() {
    let (home, service, _, server) = fixture(json!({"*":"allow"})).await;
    let parent = service.state().await.unwrap().session_id;
    let id = tool(&service, "spawn_agent", json!({"message":"hold"})).await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    until(async || home.path().join("agent-ready").exists()).await;
    assert!(service.task_state(&id).await.unwrap().busy);
    service
        .start_job(Job::Prompt("main independent work".into()))
        .await
        .unwrap();
    until(async || !service.state().await.unwrap().busy).await;
    assert!(service.task_state(&id).await.unwrap().busy);
    assert_eq!(service.state().await.unwrap().session_id, parent);
    service
        .background_tool(
            "send_input",
            json!({"id":id,"message":"follow up","interrupt":true}),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    tool(
        &service,
        "wait_agent",
        json!({"ids":[id],"timeout_ms":5000}),
    )
    .await;
    let child = service.task_state(&id).await.unwrap();
    assert!(!child.busy);
    assert!(
        child
            .items
            .iter()
            .any(|item| item.kind == crate::protocol::ItemKind::User && item.text == "follow up")
    );
    assert!(
        !service
            .history()
            .await
            .unwrap()
            .iter()
            .any(|message| message.text == "follow up")
    );
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn task_and_agent_limits_are_bounded_and_cancel_releases_slots() {
    let (_home, service, _, server) = fixture(json!({"*":"allow"})).await;
    let mut ids = Vec::new();
    for _ in 0..MAX_AGENTS {
        ids.push(
            tool(&service, "spawn_agent", json!({"message":"answer"})).await["id"]
                .as_str()
                .unwrap()
                .to_owned(),
        );
    }
    assert!(
        service
            .spawn_subagent(serde_json::from_value(json!({"message":"one too many"})).unwrap())
            .await
            .is_err()
    );
    tool(&service, "close_agent", json!({"id":ids[0]})).await;
    assert!(
        service
            .spawn_subagent(serde_json::from_value(json!({"message":"replacement"})).unwrap())
            .await
            .is_ok()
    );
    service.stop_background().await.unwrap();
    for _ in 0..MAX_TASKS {
        let task = Arc::new(Task {
            name: String::new(),
            description: String::new(),
            kind: Kind::Shell {
                cancel: CancellationToken::new(),
                result: watch::channel(None).1,
                job: Mutex::new(None),
            },
        });
        service
            .shared
            .background
            .insert(uuid::Uuid::new_v4().to_string(), task)
            .unwrap();
    }
    assert!(
        service
            .background_bash(
                json!({"command":"true"}),
                Path::new(&service.state().await.unwrap().cwd)
            )
            .await
            .is_err()
    );
    service.close().await.unwrap();
    server.abort();
}
