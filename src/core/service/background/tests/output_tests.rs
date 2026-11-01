//! Background shell views, output retention and wait regressions.
use super::*;

async fn read_pages(service: &Service, id: &str, view: &str) -> String {
    let mut offset = 0;
    let mut text = String::new();
    loop {
        let result = service
            .background_tool(
                "view_background",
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
async fn shell_summary_keeps_full_log_path_and_viewer_keeps_retained_output() {
    let (home, service, _, server) = fixture(json!({"*":"allow"})).await;
    let command = if cfg!(windows) {
        "[Console]::Write(('0' * 60000))"
    } else {
        "printf '%060000d' 0"
    };
    let launched = json(
        &start_background(&service, json!({"command": command}), home.path())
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
        cancel: CancellationToken::new(),
        result,
        job: Mutex::new(Some(job)),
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
    {
        let key = "backgrounds";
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
    {
        let key = "backgrounds";
        let entries: Vec<_> = (0..400)
            .map(|_| {
                json!({"id":uuid::Uuid::new_v4().to_string(),"kind":tools::SHELL_TOOL,
                    "status":"completed","output":preview(&text),"tool_calls":{(text.as_str()):1}})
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
#[test]
fn wait_background_schema_defaults_and_validation() {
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
}

#[test]
fn view_background_schema_and_validation() {
    let id = uuid::Uuid::new_v4().to_string();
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

    let parsed: OutputArgs = serde_json::from_value(json!({"id":id,"view":"output"})).unwrap();
    assert_eq!(parsed.offset, 0);
    assert_eq!(parsed.limit, 4096);
    assert!(parsed.view == OutputView::Output);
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
}

#[tokio::test]
async fn shell_wait_heartbeats_and_cancellation_leave_work_running() {
    let (home, service, _, server) = fixture(json!({"*":"allow"})).await;
    let command = if cfg!(windows) {
        "while (-not (Test-Path release-shell)) { Start-Sleep -Milliseconds 10 }; [Console]::Write('shell-done')"
    } else {
        "while [ ! -f release-shell ]; do sleep 0.01; done; printf shell-done"
    };
    let launch = start_background(&service, json!({"command":command}), home.path())
        .await
        .unwrap();
    let id = json(&launch.text)["id"].as_str().unwrap().to_owned();
    let timed_out = tool(&service, "wait_background", json!({"id":id,"timeout_ms":0})).await;
    assert_eq!(timed_out["timed_out"], true);
    assert_eq!(timed_out["backgrounds"][0]["status"], "running");

    let unknown = uuid::Uuid::new_v4().to_string();
    for name in ["wait_background", "view_background"] {
        assert!(
            service
                .background_tool(name, json!({"ids":[id,unknown]}), &CancellationToken::new())
                .await
                .is_err()
        );
    }
    let cancel = CancellationToken::new();
    let mut changes = service.subscribe();
    changes.borrow_and_update();
    let waiter = {
        let service = service.clone();
        let id = id.clone();
        let cancel = cancel.clone();
        tokio::spawn(async move {
            service
                .background_tool(
                    "wait_background",
                    json!({"id":id,"until_done":true}),
                    &cancel,
                )
                .await
        })
    };
    tokio::time::timeout(Duration::from_secs(3), changes.changed())
        .await
        .unwrap()
        .unwrap();
    assert!(!waiter.is_finished());
    cancel.cancel();
    assert!(waiter.await.unwrap().is_err());
    assert_eq!(
        tool(&service, "view_background", json!({"id":id})).await["backgrounds"][0]["status"],
        "running"
    );
    tokio::fs::write(home.path().join("release-shell"), "")
        .await
        .unwrap();
    let done = tool(
        &service,
        "wait_background",
        json!({"ids":[id],"mode":"all","until_done":true}),
    )
    .await;
    assert_eq!(done["timed_out"], false);
    assert_eq!(done["backgrounds"][0]["status"], "completed");
    assert_eq!(done["backgrounds"][0]["output"], "shell-done");
    service.close().await.unwrap();
    server.abort();
}
