//! Output retention, unified handles, pagination and long-wait regressions.
use super::*;
use sha2::Digest;

async fn read_pages(service: &Service, id: &str, view: &str) -> String {
    let mut offset = 0;
    let mut text = String::new();
    loop {
        let result = service
            .background_tool(
                "task_output",
                json!({"id":id,"view":view,"offset":offset}),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(result.text.len() <= tools::OUTPUT_LIMIT);
        let result = json(&result.text);
        assert_eq!(result["page"]["offset"], offset);
        text.push_str(result["page"]["output"].as_str().unwrap());
        match result["page"]["next_offset"].as_u64() {
            Some(next) => {
                assert!(next > offset);
                offset = next;
            }
            None => {
                assert_eq!(result["page"]["complete"], true);
                break;
            }
        }
    }
    text
}

#[tokio::test]
async fn long_reports_are_exported_paged_and_readable_after_close_and_resume() {
    let (home, service, _, server) = fixture(json!({"*":"allow"})).await;
    let parent = service.state().await.unwrap().session_id;
    let launched = tool(&service, "spawn_agent", json!({"message":"long-answer"})).await;
    assert!(launched.get("agent_id").is_none());
    assert!(launched.get("task_id").is_none());
    let id = launched["id"].as_str().unwrap();
    // Use the real coordinator: it used to hard-truncate the JSON tool result.
    let result = dispatch(
        &service,
        "wait_agent",
        json!({"ids":[id],"mode":"all","until_done":true}),
    )
    .await;
    assert!(!result.is_error, "{}", result.text);
    assert!(result.text.len() < 4096);
    let result = json(&result.text);
    let report = &result["tasks"][0];
    assert!(report.get("agent_id").is_none());
    assert!(report.get("task_id").is_none());
    assert_eq!(report["id"], id);
    assert_eq!(report["status"], "completed");
    assert_eq!(report["output_truncated"], true);
    assert_eq!(report["output_chars"], long_answer().chars().count());
    let reply_path = report["reply_path"].as_str().unwrap();
    let transcript_path = report["transcript_path"].as_str().unwrap();
    let cwd_hash = format!(
        "{:x}",
        sha2::Sha256::digest(home.path().to_string_lossy().as_bytes())
    );
    let export_directory = home
        .path()
        .join(".local/share/sparrow/sessions")
        .join(&cwd_hash[..24])
        .join("agents")
        .join(&parent)
        .join("exports");
    assert_eq!(
        Path::new(reply_path),
        export_directory.join(format!("{id}-1.md"))
    );
    assert_eq!(
        Path::new(transcript_path),
        export_directory.join(format!("{id}-1.json"))
    );
    assert_eq!(
        tokio::fs::read_to_string(reply_path).await.unwrap(),
        long_answer()
    );
    let transcript: Session =
        serde_json::from_slice(&tokio::fs::read(transcript_path).await.unwrap()).unwrap();
    assert_eq!(reply(&transcript), long_answer());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(reply_path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(transcript_path)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
    assert_eq!(read_pages(&service, id, "reply").await, long_answer());
    let paged: Session =
        serde_json::from_str(&read_pages(&service, id, "transcript").await).unwrap();
    assert_eq!(reply(&paged), long_answer());

    // A follow-up is a new turn of the same conversation, not a fresh session.
    tool(&service, "send_input", json!({"id":id,"message":"hold"})).await;
    until(async || home.path().join("agent-ready").exists()).await;
    let running = tool(&service, "task_output", json!({"id":id})).await;
    assert_eq!(running["tasks"][0]["turn"], 2);
    assert_eq!(running["tasks"][0]["output"], ""); // Never replay turn 1 as progress.
    let resumed = tool(
        &service,
        "send_input",
        json!({"id":id,"message":"answer","interrupt":true}),
    )
    .await;
    assert_eq!(resumed["turn"], 3);
    let completed = tool(&service, "task_output", json!({"id":id,"until_done":true})).await;
    assert_eq!(completed["tasks"][0]["output"], "child answer");
    assert_ne!(completed["tasks"][0]["reply_path"], reply_path);
    assert_eq!(
        tokio::fs::read_to_string(reply_path).await.unwrap(),
        long_answer()
    );
    tool(&service, "close_agent", json!({"id":id})).await;
    assert_eq!(read_pages(&service, id, "reply").await, "child answer");
    let archive = tool(&service, "task_output", json!({"id":id})).await;
    assert_eq!(archive["tasks"][0]["status"], "archived");
    assert!(
        service
            .background_tool(
                "send_input",
                json!({"id":id,"message":"cannot restart"}),
                &CancellationToken::new()
            )
            .await
            .is_err()
    );
    service
        .execute(Operation::ResumeSession(parent))
        .await
        .unwrap();
    assert_eq!(read_pages(&service, id, "reply").await, "child answer");
    service.execute(Operation::NewSession).await.unwrap();
    assert!(
        service
            .background_tool(
                "task_output",
                json!({"id":id,"view":"transcript"}),
                &CancellationToken::new()
            )
            .await
            .is_err()
    );
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn unified_wait_all_heartbeats_and_wait_cancellation_do_not_cancel_work() {
    let (home, service, _, server) = fixture(json!({"*":"allow"})).await;
    let shell = json(
        &service
            .background_bash(json!({"command":"printf done"}), home.path())
            .await
            .unwrap()
            .text,
    );
    let shell_id = shell["id"].as_str().unwrap();
    assert!(shell.get("task_id").is_none());
    assert!(shell.get("agent_id").is_none());
    let waited = dispatch(
        &service,
        "task_wait",
        json!({"id":shell_id,"until_done":true}),
    )
    .await;
    assert!(!waited.is_error, "{}", waited.text);
    assert_eq!(json(&waited.text)["tasks"][0]["status"], "completed");
    let agent = tool(&service, "spawn_agent", json!({"message":"hold"})).await;
    let agent_id = agent["id"].as_str().unwrap();
    until(async || home.path().join("agent-ready").exists()).await;
    let agent_timeout = tool(&service, "task_wait", json!({"id":agent_id,"timeout_ms":0})).await;
    assert_eq!(agent_timeout["timed_out"], true);
    assert_eq!(agent_timeout["tasks"][0]["status"], "running");
    assert!(
        service
            .background_tool(
                "task_wait",
                json!({"id":uuid::Uuid::new_v4().to_string()}),
                &CancellationToken::new(),
            )
            .await
            .is_err()
    );
    let any = tool(
        &service,
        "task_wait",
        json!({"ids":[shell_id,agent_id],"timeout_ms":10}),
    )
    .await;
    assert_eq!(any["timed_out"], false);
    let all = tool(
        &service,
        "task_wait",
        json!({"ids":[shell_id,agent_id],"timeout_ms":10,"mode":"all"}),
    )
    .await;
    assert_eq!(all["timed_out"], true);
    assert_eq!(
        all["tasks"][1]["progress"]["pending_tools"],
        json!(["bash"])
    );
    let cancel = CancellationToken::new();
    let mut changes = service.subscribe();
    changes.borrow_and_update();
    let waiter = {
        let service = service.clone();
        let cancel = cancel.clone();
        let ids = json!({"ids":[shell_id,agent_id],"mode":"all","until_done":true});
        tokio::spawn(async move { service.background_tool("task_wait", ids, &cancel).await })
    };
    tokio::time::timeout(Duration::from_secs(3), changes.changed())
        .await
        .unwrap()
        .unwrap();
    assert!(!waiter.is_finished());
    cancel.cancel();
    assert!(waiter.await.unwrap().is_err());
    assert_eq!(
        tool(&service, "task_output", json!({"id":agent_id})).await["tasks"][0]["status"],
        "running"
    );
    tool(
        &service,
        "send_input",
        json!({"id":agent_id,"message":"answer","interrupt":true}),
    )
    .await;
    let done = tool(
        &service,
        "task_wait",
        json!({"ids":[shell_id,agent_id],"mode":"all","until_done":true}),
    )
    .await;
    assert_eq!(done["timed_out"], false);
    assert!(
        done["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["status"] == "completed")
    );
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn foreground_cancel_preserves_idle_agents_and_interrupted_agents_can_continue() {
    let (home, service, _, server) = fixture(json!({"*":"allow"})).await;
    let idle = tool(&service, "spawn_agent", json!({"message":"answer"})).await;
    let idle_id = idle["id"].as_str().unwrap();
    tool(
        &service,
        "task_output",
        json!({"id":idle_id,"until_done":true}),
    )
    .await;
    let running = tool(&service, "spawn_agent", json!({"message":"hold"})).await;
    let running_id = running["id"].as_str().unwrap();
    until(async || home.path().join("agent-ready").exists()).await;
    service.execute(Operation::Cancel).await.unwrap();
    let statuses = tool(&service, "task_output", json!({"ids":[idle_id,running_id]})).await;
    assert_eq!(statuses["tasks"][0]["status"], "completed");
    assert_eq!(statuses["tasks"][1]["status"], "cancelled");
    for id in [idle_id, running_id] {
        let next = tool(&service, "send_input", json!({"id":id,"message":"answer"})).await;
        assert_eq!(next["turn"], 2);
        assert_eq!(next["conversation"], "continued");
    }
    let done = tool(
        &service,
        "task_output",
        json!({"ids":[idle_id,running_id],"mode":"all","until_done":true}),
    )
    .await;
    assert!(
        done["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["status"] == "completed")
    );
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn shell_summary_keeps_full_log_path_and_viewer_keeps_retained_output() {
    let (home, service, _, server) = fixture(json!({"*":"allow"})).await;
    let launched = json(
        &service
            .background_bash(json!({"command":"printf '%060000d' 0"}), home.path())
            .await
            .unwrap()
            .text,
    );
    let id = launched["id"].as_str().unwrap();
    let result = tool(&service, "task_output", json!({"id":id,"until_done":true})).await;
    let path = result["tasks"][0]["full_output_path"].as_str().unwrap();
    assert_eq!(tokio::fs::read(path).await.unwrap().len(), 60000);
    let retained = read_pages(&service, id, "reply").await;
    assert!(retained.contains(path));
    assert!(retained.len() > 40_000);
    assert_eq!(
        service.task_state(id).await.unwrap().items[0]
            .output
            .as_deref(),
        Some(retained.as_str())
    );
    tool(&service, "cancel_task", json!({"id":id})).await;
    tokio::fs::remove_file(path).await.unwrap();
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn concurrent_shell_closers_both_wait_for_cleanup() {
    let (send, result) = watch::channel(None);
    let gate = Arc::new(tokio::sync::Notify::new());
    let worker_gate = gate.clone();
    let job = tokio::spawn(async move {
        worker_gate.notified().await;
        let _ = send.send(Some(Arc::new(ToolOutput::text("cleaned up".into()))));
    });
    let task = Arc::new(Task {
        name: String::new(),
        description: String::new(),
        kind: Kind::Shell {
            cancel: CancellationToken::new(),
            result,
            job: Mutex::new(Some(job)),
        },
    });
    let first = {
        let task = task.clone();
        tokio::spawn(async move { task.join().await })
    };
    let second = {
        let task = task.clone();
        tokio::spawn(async move { task.join().await })
    };
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(!first.is_finished());
    assert!(!second.is_finished());
    gate.notify_one();
    first.await.unwrap().unwrap();
    second.await.unwrap().unwrap();
}

#[test]
fn output_is_always_bounded_valid_json_and_pagination_is_unicode_safe() {
    let text = "中文\n\"\\\u{1}".repeat(60_000);
    let value = json!({"tasks":(0..MAX_TASKS).map(|_| json!({"id":uuid::Uuid::new_v4().to_string(),"kind":"bash","status":"completed","output":preview(&text)})).collect::<Vec<_>>()});
    let result = output(value);
    assert!(result.text.len() <= tools::OUTPUT_LIMIT);
    assert_eq!(
        json(&result.text)["tasks"].as_array().unwrap().len(),
        MAX_TASKS
    );
    let oversized = json!({"tasks":[{"id":"example","tool_calls":{text:1}}]});
    let bounded = output(oversized);
    assert!(bounded.text.len() <= tools::OUTPUT_LIMIT);
    assert_eq!(json(&bounded.text)["tasks"][0]["details_omitted"], true);
    assert_eq!(page("甲乙丙", 1, 1)["output"], "乙");
    assert_eq!(page("甲乙丙", 1, 1)["next_offset"], 2);
    assert_eq!(page("甲乙丙", usize::MAX, 4096)["complete"], true);
    assert!(page("", 0, 1)["next_offset"].is_null());
}

#[test]
fn task_wait_schema_defaults_and_validation_require_an_explicit_selection() {
    let id = uuid::Uuid::new_v4().to_string();
    let declaration = declarations()
        .into_iter()
        .find(|tool| tool["function"]["name"] == "task_wait")
        .unwrap();
    let properties = &declaration["function"]["parameters"]["properties"];
    assert_eq!(properties["timeout_ms"]["default"], 10_000);
    assert!(properties.get("view").is_none());
    assert!(properties.get("wait_ms").is_none());
    let defaults: TaskWaitArgs = serde_json::from_value(json!({"id":id})).unwrap();
    assert_eq!(defaults.timeout_ms, 10_000);
    assert!(defaults.mode == WaitMode::Any);
    assert!(!defaults.until_done);
    for args in [
        json!({"id":id}),
        json!({"ids":[id],"timeout_ms":0}),
        json!({"ids":[id],"mode":"all","until_done":true}),
        json!({"id":id,"timeout_ms":86400000}),
        json!({"ids":vec![id.clone();MAX_TASKS]}),
    ] {
        assert!(tools::validate("task_wait", &args).is_ok(), "{args}");
    }
    for args in [
        json!({}),
        json!({"until_done":true}),
        json!({"id":id,"ids":[id]}),
        json!({"ids":[]}),
        json!({"ids":vec![id.clone();MAX_TASKS+1]}),
        json!({"id":"not-an-id"}),
        json!({"id":id,"mode":"invalid"}),
        json!({"id":id,"timeout_ms":86400001}),
        json!({"id":id,"timeout_ms":-1}),
        json!({"id":id,"wait_ms":10}),
        json!({"id":id,"view":"reply"}),
        json!({"id":id,"offset":0}),
    ] {
        assert!(tools::validate("task_wait", &args).is_err(), "{args}");
    }
}

#[test]
fn new_parameters_validate_and_audit_counts_identify_mcp_calls() {
    let id = uuid::Uuid::new_v4().to_string();
    let output_declaration = declarations()
        .into_iter()
        .find(|tool| tool["function"]["name"] == "task_output")
        .unwrap();
    let properties = &output_declaration["function"]["parameters"]["properties"];
    assert!(properties.get("id").is_some());
    assert!(properties.get("task_id").is_none());
    assert!(properties.get("agent_id").is_none());
    assert!(
        validate(
            "spawn_agent",
            &json!({"message":"task","subagent_type":"general"})
        )
        .is_err()
    );
    for args in [
        json!({"id":id,"view":"reply","limit":4096}),
        json!({"ids":[id],"mode":"all","until_done":true}),
        json!({"id":id,"wait_ms":600000}),
    ] {
        assert!(validate("task_output", &args).is_ok(), "{args}");
    }
    for args in [
        json!({"task_id":id}),
        json!({"agent_id":id}),
        json!({"id":id,"task_id":id}),
        json!({"id":id,"ids":[id]}),
        json!({"ids":[]}),
        json!({"ids":[],"until_done":true}),
        json!({"until_done":true}),
        json!({"id":id,"view":"reply","wait_ms":1}),
        json!({"ids":[id],"view":"transcript"}),
        json!({"id":id,"limit":0}),
        json!({"id":id,"limit":4097}),
        json!({"id":id,"wait_ms":86400001}),
    ] {
        assert!(validate("task_output", &args).is_err(), "{args}");
    }
    let session = Session { messages: vec![Message { calls: vec![
        ToolCall { name:"mcp".into(), arguments:json!({"server":"web","tool":"search"}).to_string(), ..Default::default() },
        ToolCall { name:"mcp".into(), arguments:json!({"tool":"web:search"}).to_string(), ..Default::default() },
        ToolCall { name:"mcp".into(), arguments:"{}".into(), ..Default::default() },
    ], ..Default::default() }], ..serde_json::from_value::<Session>(json!({"id":id,"cwd":"/tmp","provider":"test","model":"test","thinkingLevel":"off","messages":[]})).unwrap() };
    let snapshot = agent_snapshot(
        &session,
        &Store::new(Path::new("/tmp"), Path::new("/tmp")),
        "completed",
    );
    assert_eq!(snapshot["tool_calls"]["mcp:web:search"], 2);
    assert_eq!(snapshot["tool_calls"]["mcp:discovery"], 1);
}
