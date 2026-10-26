//! Separate subagent/background views, output retention and long-wait regressions.
use super::*;

async fn read_pages(service: &Service, id: &str, view: &str) -> String {
    let tool_name = if view == "output" {
        "view_background"
    } else {
        "view_agent"
    };
    let mut offset = 0;
    let mut text = String::new();
    loop {
        let result = service
            .background_tool(
                tool_name,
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
    let report = &result["agents"][0];
    assert!(report.get("agent_id").is_none());
    assert!(report.get("task_id").is_none());
    assert_eq!(report["id"], id);
    assert_eq!(report["status"], "completed");
    assert_eq!(report["output_truncated"], true);
    assert_eq!(report["output_chars"], long_answer().chars().count());
    let reply_path = report["reply_path"].as_str().unwrap();
    let transcript_path = report["transcript_path"].as_str().unwrap();
    let (expected_reply, expected_transcript) = Store::new(home.path(), home.path())
        .for_subagent(&parent)
        .subagent_artifacts(id, 1);
    assert_eq!(Path::new(reply_path), expected_reply);
    assert_eq!(Path::new(transcript_path), expected_transcript);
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
    tool(&service, "prompt_agent", json!({"id":id,"message":"hold"})).await;
    until(async || home.path().join("agent-ready").exists()).await;
    let running = tool(&service, "view_agent", json!({"id":id})).await;
    assert_eq!(running["agents"][0]["turn"], 2);
    assert_eq!(running["agents"][0]["output"], ""); // Never replay turn 1 as progress.
    let resumed = tool(
        &service,
        "prompt_agent",
        json!({"id":id,"message":"answer","interrupt":true}),
    )
    .await;
    assert_eq!(resumed["turn"], 3);
    tool(
        &service,
        "wait_agent",
        json!({"ids":[id],"until_done":true}),
    )
    .await;
    let completed = tool(&service, "view_agent", json!({"id":id})).await;
    assert_eq!(completed["agents"][0]["output"], "child answer");
    assert_ne!(completed["agents"][0]["reply_path"], reply_path);
    assert_eq!(
        tokio::fs::read_to_string(reply_path).await.unwrap(),
        long_answer()
    );
    let closed = tool(&service, "close_agent", json!({"id":id})).await;
    assert_eq!(closed["status"], "closed");
    assert_eq!(closed["last_turn_status"], "completed");
    assert_eq!(read_pages(&service, id, "reply").await, "child answer");
    let closed_view = tool(&service, "view_agent", json!({"id":id})).await;
    assert_eq!(closed_view["agents"][0]["status"], "closed");
    assert_eq!(closed_view["agents"][0]["last_turn_status"], "completed");
    assert!(
        service
            .background_tool(
                "prompt_agent",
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
    let archive = tool(&service, "view_agent", json!({"id":id})).await;
    assert_eq!(archive["agents"][0]["status"], "archived");
    assert_eq!(archive["offset"], 0);
    assert_eq!(archive["total_count"], 1);
    assert!(archive["next_offset"].is_null());
    let past_archive = tool(&service, "view_agent", json!({"id":id,"offset":1})).await;
    assert_eq!(past_archive["agents"], json!([]));
    assert_eq!(past_archive["total_count"], 1);
    assert!(past_archive["next_offset"].is_null());
    // Background tools cannot read agent archive
    assert!(
        service
            .background_tool(
                "view_background",
                json!({"id":id}),
                &CancellationToken::new()
            )
            .await
            .is_err()
    );
    assert!(
        service
            .background_tool(
                "view_background",
                json!({"id":id,"view":"output"}),
                &CancellationToken::new()
            )
            .await
            .is_err()
    );
    service.execute(Operation::NewSession).await.unwrap();
    assert!(
        service
            .background_tool(
                "view_agent",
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
async fn independent_group_waits_heartbeats_cancellation_and_kind_isolation() {
    let (home, service, _, server) = fixture(json!({"*":"allow"})).await;
    let command = if cfg!(windows) {
        "while (-not (Test-Path release-shell)) { Start-Sleep -Milliseconds 10 }; [Console]::Write('shell-done')"
    } else {
        "while [ ! -f release-shell ]; do sleep 0.01; done; printf shell-done"
    };
    let shell = json(
        &service
            .background_bash(json!({"command": command}), home.path())
            .await
            .unwrap()
            .text,
    );
    let shell_id = shell["id"].as_str().unwrap();
    assert!(shell.get("task_id").is_none());
    assert!(shell.get("agent_id").is_none());

    let agent = tool(&service, "spawn_agent", json!({"message":"hold"})).await;
    let agent_id = agent["id"].as_str().unwrap();
    until(async || home.path().join("agent-ready").exists()).await;

    // Independent zero-timeout checks report timed_out: true
    let agent_timeout = tool(
        &service,
        "wait_agent",
        json!({"ids":[agent_id],"until_done":false,"timeout_ms":0}),
    )
    .await;
    assert_eq!(agent_timeout["timed_out"], true);
    assert_eq!(agent_timeout["agents"][0]["status"], "running");

    let shell_timeout = tool(
        &service,
        "wait_background",
        json!({"id":shell_id,"timeout_ms":0}),
    )
    .await;
    assert_eq!(shell_timeout["timed_out"], true);
    assert_eq!(shell_timeout["backgrounds"][0]["status"], "running");

    // IDs must never cross: waiting or viewing on wrong kind fails atomically
    assert!(
        service
            .background_tool(
                "wait_agent",
                json!({"ids":[shell_id]}),
                &CancellationToken::new(),
            )
            .await
            .is_err()
    );
    assert!(
        service
            .background_tool(
                "wait_background",
                json!({"id":agent_id}),
                &CancellationToken::new(),
            )
            .await
            .is_err()
    );
    assert!(
        service
            .background_tool(
                "wait_background",
                json!({"ids":[agent_id]}),
                &CancellationToken::new(),
            )
            .await
            .is_err()
    );

    // Mixed IDs lists must fail atomically with no side effects
    assert!(
        service
            .background_tool(
                "wait_agent",
                json!({"ids":[agent_id, shell_id]}),
                &CancellationToken::new(),
            )
            .await
            .is_err()
    );
    assert!(
        service
            .background_tool(
                "wait_background",
                json!({"ids":[shell_id, agent_id]}),
                &CancellationToken::new(),
            )
            .await
            .is_err()
    );
    assert!(
        service
            .background_tool(
                "view_agent",
                json!({"ids":[agent_id, shell_id]}),
                &CancellationToken::new(),
            )
            .await
            .is_err()
    );
    assert!(
        service
            .background_tool(
                "view_background",
                json!({"ids":[shell_id, agent_id]}),
                &CancellationToken::new(),
            )
            .await
            .is_err()
    );

    // Cross-kind control rejects
    assert!(
        service
            .background_tool(
                "prompt_agent",
                json!({"id":shell_id,"message":"hi"}),
                &CancellationToken::new(),
            )
            .await
            .is_err()
    );
    assert!(
        service
            .background_tool(
                "stop_background",
                json!({"id":agent_id}),
                &CancellationToken::new(),
            )
            .await
            .is_err()
    );
    assert!(
        service
            .background_tool(
                "close_agent",
                json!({"id":shell_id}),
                &CancellationToken::new(),
            )
            .await
            .is_err()
    );

    // Both tasks remain completely unaffected by rejected cross-kind calls
    assert_eq!(
        tool(&service, "view_agent", json!({"id":agent_id})).await["agents"][0]["status"],
        "running"
    );
    assert_eq!(
        tool(&service, "view_background", json!({"id":shell_id})).await["backgrounds"][0]["status"],
        "running"
    );

    // Status heartbeats during wait: wait_agent with until_done emits changes
    let cancel = CancellationToken::new();
    let mut changes = service.subscribe();
    changes.borrow_and_update();
    let waiter = {
        let service = service.clone();
        let cancel = cancel.clone();
        let ids = json!({"ids":[agent_id],"until_done":true});
        tokio::spawn(async move { service.background_tool("wait_agent", ids, &cancel).await })
    };
    tokio::time::timeout(Duration::from_secs(3), changes.changed())
        .await
        .unwrap()
        .unwrap();
    assert!(!waiter.is_finished());

    // Cancelling the wait token cancels waiting but does NOT cancel work
    cancel.cancel();
    assert!(waiter.await.unwrap().is_err());
    assert_eq!(
        tool(&service, "view_agent", json!({"id":agent_id})).await["agents"][0]["status"],
        "running"
    );

    // Complete the agent group independently
    tool(
        &service,
        "prompt_agent",
        json!({"id":agent_id,"message":"answer","interrupt":true}),
    )
    .await;
    let agent_done = tool(
        &service,
        "wait_agent",
        json!({"ids":[agent_id],"until_done":true}),
    )
    .await;
    assert_eq!(agent_done["timed_out"], false);
    assert_eq!(agent_done["agents"][0]["status"], "completed");

    // Complete the shell group independently
    tokio::fs::write(home.path().join("release-shell"), "")
        .await
        .unwrap();
    let shell_done = tool(
        &service,
        "wait_background",
        json!({"id":shell_id,"until_done":true}),
    )
    .await;
    assert_eq!(shell_done["timed_out"], false);
    assert_eq!(shell_done["backgrounds"][0]["status"], "completed");
    assert_eq!(shell_done["backgrounds"][0]["output"], "shell-done");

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
        "wait_agent",
        json!({"ids":[idle_id],"until_done":true}),
    )
    .await;
    let running = tool(&service, "spawn_agent", json!({"message":"hold"})).await;
    let running_id = running["id"].as_str().unwrap();
    until(async || home.path().join("agent-ready").exists()).await;
    service.execute(Operation::Cancel).await.unwrap();
    let statuses = tool(&service, "view_agent", json!({"ids":[idle_id,running_id]})).await;
    assert_eq!(statuses["agents"][0]["status"], "completed");
    assert_eq!(statuses["agents"][1]["status"], "cancelled");
    for id in [idle_id, running_id] {
        let next = tool(
            &service,
            "prompt_agent",
            json!({"id":id,"message":"answer"}),
        )
        .await;
        assert_eq!(next["turn"], 2);
        assert_eq!(next["conversation"], "continued");
    }
    tool(
        &service,
        "wait_agent",
        json!({"ids":[idle_id,running_id],"mode":"all","until_done":true}),
    )
    .await;
    let done = tool(&service, "view_agent", json!({"ids":[idle_id,running_id]})).await;
    assert!(
        done["agents"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["status"] == "completed")
    );
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn user_only_runtime_errors_are_not_exposed_in_model_facing_task_snapshots() {
    let (_home, service, _, server) = fixture(json!({"*":"allow"})).await;
    let body = "Rig model request failed (provider_response, status=None)\napiKey=secret-key; prompt=原始请求";
    {
        let mut data = service.shared.data.lock().await;
        data.as_mut().unwrap().error = Some(body.into());
    }
    assert_eq!(service.state().await.unwrap().error.as_deref(), Some(body));
    // Construct a task wrapper only; no child agent or model request is launched.
    let task = Task {
        name: "Test".into(),
        description: "User-only error boundary".into(),
        kind: Kind::Agent(service.clone()),
    };
    let snapshot = task.snapshot("test").await.unwrap();
    assert_eq!(snapshot["status"], "failed");
    assert!(
        snapshot["error"]
            .as_str()
            .unwrap()
            .contains("details are available in the user interface")
    );
    assert!(!snapshot.to_string().contains("secret-key"));
    assert!(!snapshot.to_string().contains("原始请求"));
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn shell_summary_keeps_full_log_path_and_viewer_keeps_retained_output() {
    let (home, service, _, server) = fixture(json!({"*":"allow"})).await;
    let command = if cfg!(windows) {
        "[Console]::Write(('0' * 60000))"
    } else {
        "printf '%060000d' 0"
    };
    let launched = json(
        &service
            .background_bash(json!({"command": command}), home.path())
            .await
            .unwrap()
            .text,
    );
    let id = launched["id"].as_str().unwrap();
    tool(
        &service,
        "wait_background",
        json!({"id":id,"until_done":true}),
    )
    .await;
    let result = tool(&service, "view_background", json!({"id":id})).await;
    let path = result["backgrounds"][0]["full_output_path"]
        .as_str()
        .unwrap();
    assert_eq!(tokio::fs::read(path).await.unwrap().len(), 60000);
    let retained = read_pages(&service, id, "output").await;
    assert!(retained.contains(path));
    assert!(retained.len() > tools::TEXT_OUTPUT_LIMIT - 1024);
    assert!(retained.len() <= tools::TEXT_OUTPUT_LIMIT);
    assert_eq!(
        service.task_state(id).await.unwrap().items[0]
            .output
            .as_deref(),
        Some(retained.as_str())
    );
    tool(&service, "stop_background", json!({"id":id})).await;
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
    for key in ["agents", "backgrounds"] {
        let value = json!({key:(0..MAX_TASKS).map(|_| json!({"id":uuid::Uuid::new_v4().to_string(),"kind":tools::SHELL_TOOL,"status":"completed","output":preview(&text)})).collect::<Vec<_>>()});
        let result = output(value);
        assert!(result.text.len() <= tools::OUTPUT_LIMIT);
        assert_eq!(json(&result.text)[key].as_array().unwrap().len(), MAX_TASKS);
        let oversized = json!({key:[{"id":"example","tool_calls":{(text.as_str()):1}}]});
        let bounded = output(oversized);
        assert!(bounded.text.len() <= tools::OUTPUT_LIMIT);
        assert_eq!(json(&bounded.text)[key][0]["details_omitted"], true);
    }
    assert_eq!(page("甲乙丙", 1, 1)["output"], "乙");
    assert_eq!(page("甲乙丙", 1, 1)["next_offset"], 2);
    assert_eq!(page("甲乙丙", usize::MAX, 4096)["complete"], true);
    assert!(page("", 0, 1)["next_offset"].is_null());
}

#[test]
fn oversized_lists_are_bounded_before_entry_compaction() {
    let text = "中文\n\"\\\u{1}".repeat(1000);
    for key in ["agents", "backgrounds"] {
        let entries: Vec<_> = (0..400)
            .map(|_| {
                json!({"id":uuid::Uuid::new_v4().to_string(),"kind":"agent",
                    "status":"closed","output":preview(&text),"tool_calls":{(text.as_str()):1}})
            })
            .collect();
        let result = output(json!({key:entries}));
        assert!(result.text.len() <= tools::OUTPUT_LIMIT);
        // The coordinator's final safety net must leave the JSON unchanged.
        assert_eq!(tools::truncate(result.text.clone()), result.text);
        let result = json(&result.text);
        assert_eq!(result[key].as_array().unwrap().len(), MAX_TASKS);
        assert_eq!(result["offset"], 0);
        assert_eq!(result["total_count"], 400);
        assert_eq!(result["next_offset"], MAX_TASKS);
        assert_eq!(result[key][0]["details_omitted"], true);
    }
}

#[tokio::test]
async fn closed_agent_summary_pages_preserve_all_ids_through_the_coordinator() {
    let (_home, service, _, server) = fixture(json!({"*":"allow"})).await;
    let state = service.state().await.unwrap();
    let text = "中文\n\"\\\u{1}".repeat(1000);
    let mut expected = Vec::new();
    for index in 1..=400 {
        let id = uuid::Uuid::from_u128(index).to_string();
        let mut state = state.clone();
        state.session_id = id.clone();
        service
            .shared
            .background
            .insert(
                id.clone(),
                Arc::new(Task {
                    name: "General".into(),
                    description: "Retained closed agent".into(),
                    kind: Kind::ClosedAgent(Box::new(ClosedAgent {
                        state,
                        snapshot: json!({"id":id,"kind":"agent","status":"closed",
                            "output":preview(&text),"tool_calls":{(text.as_str()):1}}),
                    })),
                }),
            )
            .unwrap();
        expected.push(id);
    }

    let mut offset = 0;
    let mut found = Vec::new();
    loop {
        let result = dispatch(&service, "view_agent", json!({"offset":offset})).await;
        assert!(!result.is_error, "{}", result.text);
        assert!(result.text.len() <= tools::OUTPUT_LIMIT);
        let result = json(&result.text);
        assert_eq!(result["offset"], offset);
        assert_eq!(result["total_count"], expected.len());
        let agents = result["agents"].as_array().unwrap();
        assert!(!agents.is_empty());
        assert!(agents.len() <= MAX_TASKS);
        for agent in agents {
            assert_eq!(agent["status"], "closed");
            found.push(agent["id"].as_str().unwrap().to_owned());
        }
        match result["next_offset"].as_u64() {
            Some(next) => {
                assert_eq!(next as usize, offset + agents.len());
                offset = next as usize;
            }
            None => break,
        }
    }
    assert_eq!(found, expected);
    assert_eq!(service.state().await.unwrap().background_tasks.len(), 400);

    for offset in [400, usize::MAX] {
        let result = tool(&service, "view_agent", json!({"offset":offset})).await;
        assert_eq!(result["agents"], json!([]));
        assert_eq!(result["total_count"], 400);
        assert!(result["next_offset"].is_null());
    }
    // An explicit selection uses the same entry offsets without changing its order.
    let selected = vec![expected[399].clone(), expected[0].clone()];
    let result = tool(&service, "view_agent", json!({"ids":selected,"offset":1})).await;
    assert_eq!(result["total_count"], 2);
    assert_eq!(result["agents"].as_array().unwrap().len(), 1);
    assert_eq!(result["agents"][0]["id"], expected[0]);
    assert!(result["next_offset"].is_null());

    service.close().await.unwrap();
    server.abort();
}

#[test]
fn wait_background_and_wait_agent_schema_defaults_and_validation() {
    let id = uuid::Uuid::new_v4().to_string();

    // wait_background schema & defaults
    let bg_decl = declarations()
        .into_iter()
        .find(|tool| tool["function"]["name"] == "wait_background")
        .unwrap();
    let bg_props = &bg_decl["function"]["parameters"]["properties"];
    assert_eq!(bg_props["timeout_ms"]["default"], 10_000);
    assert!(bg_props.get("view").is_none());
    assert!(bg_props.get("wait_ms").is_none());
    let bg_defaults: BackgroundWaitArgs = serde_json::from_value(json!({"id":id})).unwrap();
    assert_eq!(bg_defaults.timeout_ms, 10_000);
    assert!(bg_defaults.mode == WaitMode::Any);
    assert!(!bg_defaults.until_done);
    for args in [
        json!({"id":id}),
        json!({"ids":[id],"timeout_ms":0}),
        json!({"ids":[id],"mode":"all","until_done":true}),
        json!({"id":id,"timeout_ms":86400000}),
        json!({"ids":vec![id.clone();MAX_TASKS]}),
    ] {
        assert!(tools::validate("wait_background", &args).is_ok(), "{args}");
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
        json!({"id":id,"view":"output"}),
        json!({"id":id,"offset":0}),
    ] {
        assert!(tools::validate("wait_background", &args).is_err(), "{args}");
    }

    // wait_agent schema & defaults
    let ag_decl = declarations()
        .into_iter()
        .find(|tool| tool["function"]["name"] == "wait_agent")
        .unwrap();
    let ag_props = &ag_decl["function"]["parameters"]["properties"];
    assert_eq!(ag_props["timeout_ms"]["default"], 10_000);
    assert_eq!(ag_props["until_done"]["default"], true);
    assert!(ag_decl["function"]["description"].as_str().unwrap().contains(
        "intermediate text, reasoning, tool results and progress notifications do not complete the wait"
    ));
    assert!(ag_props.get("view").is_none());
    assert!(ag_props.get("wait_ms").is_none());
    let ag_defaults: WaitArgs = serde_json::from_value(json!({"ids":[id]})).unwrap();
    assert_eq!(ag_defaults.timeout_ms, 10_000);
    assert!(ag_defaults.mode == WaitMode::Any);
    assert!(ag_defaults.until_done);
    let bounded: WaitArgs = serde_json::from_value(json!({"ids":[id],"until_done":false})).unwrap();
    assert!(!bounded.until_done);
    assert_eq!(bounded.timeout_ms, 10_000);
    for args in [
        json!({"ids":[id]}),
        json!({"ids":[id],"timeout_ms":0}),
        json!({"ids":[id],"until_done":false,"timeout_ms":0}),
        json!({"ids":[id],"mode":"all","until_done":true}),
        json!({"ids":[id],"timeout_ms":86400000}),
        json!({"ids":vec![id.clone();MAX_AGENTS]}),
    ] {
        assert!(tools::validate("wait_agent", &args).is_ok(), "{args}");
    }
    for args in [
        json!({}),
        json!({"id":id}),
        json!({"ids":[]}),
        json!({"ids":vec![id.clone();MAX_AGENTS+1]}),
        json!({"ids":["not-an-id"]}),
        json!({"ids":[id],"mode":"invalid"}),
        json!({"ids":[id],"timeout_ms":86400001}),
        json!({"ids":[id],"timeout_ms":-1}),
        json!({"ids":[id],"wait_ms":10}),
        json!({"ids":[id],"view":"reply"}),
    ] {
        assert!(tools::validate("wait_agent", &args).is_err(), "{args}");
    }
}

#[test]
fn view_agent_and_view_background_schemas_and_audit_counts() {
    let id = uuid::Uuid::new_v4().to_string();

    // view_agent declaration
    let agent_decl = declarations()
        .into_iter()
        .find(|tool| tool["function"]["name"] == "view_agent")
        .unwrap();
    let ag_props = &agent_decl["function"]["parameters"]["properties"];
    assert!(ag_props.get("id").is_some());
    assert!(ag_props.get("ids").is_some());
    assert!(ag_props.get("view").is_some());
    assert!(ag_props.get("offset").is_some());
    assert!(ag_props.get("limit").is_some());
    assert!(ag_props.get("wait_ms").is_none());
    assert!(ag_props.get("until_done").is_none());
    assert!(ag_props.get("timeout_ms").is_none());
    assert!(ag_props.get("mode").is_none());

    // view_background declaration
    let bg_decl = declarations()
        .into_iter()
        .find(|tool| tool["function"]["name"] == "view_background")
        .unwrap();
    let bg_props = &bg_decl["function"]["parameters"]["properties"];
    assert!(bg_props.get("id").is_some());
    assert!(bg_props.get("ids").is_some());
    assert!(bg_props.get("view").is_some());
    assert!(bg_props.get("offset").is_some());
    assert!(bg_props.get("limit").is_some());
    assert!(bg_props.get("wait_ms").is_none());
    assert!(bg_props.get("until_done").is_none());
    assert!(bg_props.get("timeout_ms").is_none());
    assert!(bg_props.get("mode").is_none());

    // OutputArgs deserialization
    let parsed: OutputArgs = serde_json::from_value(json!({"id":id,"view":"reply"})).unwrap();
    assert_eq!(parsed.offset, 0);
    assert_eq!(parsed.limit, 4096);
    assert!(parsed.view == OutputView::Reply);

    // No old tool aliases
    for old in [
        "wait_task",
        "view_task",
        "cancel_task",
        "send_input",
        "task_wait",
        "task_output",
    ] {
        assert!(
            !declarations()
                .into_iter()
                .any(|tool| tool["function"]["name"] == old),
            "{old}"
        );
        assert!(!is_tool(old), "{old}");
    }

    // view_agent valid & invalid
    for args in [
        json!({}),
        json!({"id":id}),
        json!({"ids":[id]}),
        json!({"id":id,"view":"reply","limit":4096}),
        json!({"id":id,"view":"transcript","offset":100}),
    ] {
        assert!(validate("view_agent", &args).is_ok(), "{args}");
    }
    for args in [
        json!({"id":id,"ids":[id]}),
        json!({"ids":[]}),
        json!({"wait_ms":100}),
        json!({"until_done":true}),
        json!({"timeout_ms":1000}),
        json!({"mode":"all"}),
        json!({"view":"output"}),
        json!({"ids":[id],"view":"reply"}),
        json!({"ids":[id],"view":"transcript"}),
        json!({"view":"reply"}),
        json!({"id":id,"limit":0}),
        json!({"id":id,"limit":4097}),
    ] {
        assert!(validate("view_agent", &args).is_err(), "{args}");
    }

    // view_background valid & invalid
    for args in [
        json!({}),
        json!({"id":id}),
        json!({"ids":[id]}),
        json!({"id":id,"view":"output","limit":4096}),
    ] {
        assert!(validate("view_background", &args).is_ok(), "{args}");
    }
    for args in [
        json!({"id":id,"ids":[id]}),
        json!({"ids":[]}),
        json!({"wait_ms":100}),
        json!({"until_done":true}),
        json!({"timeout_ms":1000}),
        json!({"mode":"all"}),
        json!({"view":"reply"}),
        json!({"view":"transcript"}),
        json!({"ids":[id],"view":"output"}),
        json!({"view":"output"}),
        json!({"id":id,"limit":0}),
        json!({"id":id,"limit":4097}),
    ] {
        assert!(validate("view_background", &args).is_err(), "{args}");
    }

    // Audit counts for MCP calls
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
