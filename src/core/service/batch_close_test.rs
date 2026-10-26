use super::*;

#[test]
fn batch_close_schema_and_runtime_require_one_bounded_unique_selection() {
    let declaration = declarations()
        .into_iter()
        .find(|tool| tool["function"]["name"] == "close_agent")
        .unwrap();
    let schema = jsonschema::validator_for(&declaration["function"]["parameters"]).unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    let ids = (0..MAX_TASKS)
        .map(|_| uuid::Uuid::new_v4().to_string())
        .collect::<Vec<_>>();
    for args in [json!({"id":id}), json!({"ids":[id]}), json!({"ids":ids})] {
        assert!(schema.is_valid(&args), "{args}");
        assert!(validate("close_agent", &args).is_ok(), "{args}");
    }
    for args in [
        json!({}),
        json!({"ids":[]}),
        json!({"id":id,"ids":[id]}),
        json!({"ids":[id,id]}),
        json!({"ids":"not-an-array"}),
        json!({"ids":[1]}),
        json!({"ids":ids.iter().chain(std::iter::once(&id)).collect::<Vec<_>>()}),
        json!({"id":id,"unknown":true}),
    ] {
        assert!(!schema.is_valid(&args), "{args}");
        assert!(validate("close_agent", &args).is_err(), "{args}");
    }
    assert!(validate("close_agent", &json!({"ids":[id,"not-an-id"]})).is_err());
    assert!(validate("stop_background", &json!({"ids":[id]})).is_err());
}

#[tokio::test]
async fn batch_close_preserves_order_statuses_archives_and_drains_detached_work() {
    let (home, service, _requests, server) = fixture(json!({"*":"allow"})).await;
    let completed = spawn_and_wait(&service, json!({"message":"answer"})).await;
    let archived = spawn_and_wait(&service, json!({"message":"answer"})).await;
    tool(&service, "close_agent", json!({"id":archived})).await;
    let running = tool(&service, "spawn_agent", json!({"message":"hold"})).await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    until(async || home.path().join("agent-ready").exists()).await;
    let task = service.shared.background.get(&completed).unwrap();
    let Kind::Agent(child) = &task.kind else {
        panic!("expected a live service");
    };
    let command = if cfg!(windows) {
        "Start-Sleep -Seconds 30"
    } else {
        "sleep 30"
    };
    child
        .background_bash(json!({"command":command}), home.path())
        .await
        .unwrap();

    let ids = vec![completed.clone(), running.clone(), archived.clone()];
    let output = service
        .background_tool("close_agent", json!({"ids":ids}), &CancellationToken::new())
        .await
        .unwrap();
    assert!(!output.is_error, "{}", output.text);
    let closed = json(&output.text);
    let agents = closed["agents"].as_array().unwrap();
    assert_eq!(agents.len(), ids.len());
    for (snapshot, id) in agents.iter().zip(&ids) {
        assert_eq!(snapshot["id"], *id);
        assert_eq!(snapshot["status"], "closed");
        assert!(matches!(
            service.shared.background.get(id).unwrap().kind,
            Kind::ClosedAgent(_)
        ));
        assert!(
            tokio::fs::metadata(snapshot["reply_path"].as_str().unwrap())
                .await
                .is_ok()
        );
    }
    assert_eq!(agents[0]["last_turn_status"], "completed");
    assert_eq!(agents[1]["last_turn_status"], "cancelled");
    assert_eq!(agents[2]["last_turn_status"], "completed");
    assert!(child.shared.background.0.lock().unwrap().is_empty());
    assert_eq!(
        tool(&service, "close_agent", json!({"ids":ids})).await,
        closed
    );
    let single_batch = tool(&service, "close_agent", json!({"ids":[completed]})).await;
    assert_eq!(single_batch["agents"][0], agents[0]);
    assert!(single_batch.get("id").is_none());
    let reply = tool(
        &service,
        "view_agent",
        json!({"id":completed,"view":"reply"}),
    )
    .await;
    assert_eq!(reply["page"]["output"], "child answer");
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn batch_close_rejects_unknown_or_shell_ids_before_stopping_any_agent() {
    let (home, service, _requests, server) = fixture(json!({"*":"allow"})).await;
    let id = spawn_and_wait(&service, json!({"message":"answer"})).await;
    let command = if cfg!(windows) { "$true" } else { "true" };
    let shell = service
        .background_bash(json!({"command":command}), home.path())
        .await
        .unwrap();
    let shell_id = json(&shell.text)["id"].as_str().unwrap().to_owned();
    for invalid in [uuid::Uuid::new_v4().to_string(), shell_id] {
        assert!(
            service
                .background_tool(
                    "close_agent",
                    json!({"ids":[id,invalid]}),
                    &CancellationToken::new()
                )
                .await
                .is_err()
        );
        let task = service.shared.background.get(&id).unwrap();
        let Kind::Agent(child) = &task.kind else {
            panic!("valid agent was closed by an invalid selection");
        };
        assert!(
            !child
                .shared
                .closing
                .load(std::sync::atomic::Ordering::Relaxed)
        );
        assert_eq!(task.snapshot(&id).await.unwrap()["status"], "completed");
    }
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn batch_close_reports_cleanup_failure_and_continues_closing_other_agents() {
    let (_home, service, _requests, server) = fixture(json!({"*":"allow"})).await;
    tool(
        &service,
        "agent_collab",
        json!({"action":"create","brief":{
            "goal":"inspect", "acceptance":"cite", "constraints":"read only",
            "non_goals":"no changes", "baseline":"main", "context":""
        }}),
    )
    .await;
    let revision =
        tool(&service, "agent_collab", json!({"action":"sync"})).await["revision"].clone();
    let task_id = tool(
        &service,
        "agent_collab",
        json!({"action":"create_task","expected_revision":revision,"task":{
            "title":"inspect", "objective":"inspect", "acceptance":"cite", "inputs":"src",
            "deliverable":"report", "verification":"parent verifies"
        }}),
    )
    .await["task_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let bound = spawn_and_wait(&service, json!({"message":"answer","task_id":task_id})).await;
    let ordinary = spawn_and_wait(&service, json!({"message":"answer"})).await;
    let path = {
        let data = service.shared.data.lock().await;
        let active = data.as_ref().unwrap();
        active.store.collaboration_path(&active.session.id)
    };
    let backup = path.with_extension("backup");
    tokio::fs::rename(&path, &backup).await.unwrap();
    tokio::fs::create_dir(&path).await.unwrap();
    let result = service
        .background_tool(
            "close_agent",
            json!({"ids":[bound,ordinary]}),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    tokio::fs::remove_dir(&path).await.unwrap();
    tokio::fs::rename(backup, path).await.unwrap();
    let response = json(&result.text);
    assert!(result.is_error, "{}", result.text);
    assert_eq!(response["agents"][0]["status"], "closed");
    assert!(response["agents"][0]["cleanup_error"].as_str().is_some());
    assert_eq!(response["agents"][1]["status"], "closed");
    assert!(response["agents"][1].get("cleanup_error").is_none());
    assert!(matches!(
        service.shared.background.get(&ordinary).unwrap().kind,
        Kind::ClosedAgent(_)
    ));
    service.close().await.unwrap();
    server.abort();
}

#[test]
fn batch_close_output_retains_errors_when_large_details_are_omitted() {
    let result = output(json!({"agents":[{
        "id":"agent", "kind":"agent", "status":"closed",
        "output":"x".repeat(tools::OUTPUT_LIMIT + 1), "cleanup_error":"cleanup failed"
    }, {
        "id":"other", "kind":"agent", "error":"close failed"
    }]}));
    let response = json(&result.text);
    assert_eq!(response["agents"][0]["cleanup_error"], "cleanup failed");
    assert_eq!(response["agents"][1]["error"], "close failed");
    assert!(result.text.len() <= tools::OUTPUT_LIMIT);

    let oversized = (0..MAX_TASKS)
        .map(|_| {
            json!({
                "id":uuid::Uuid::new_v4().to_string(), "kind":"agent", "status":"closed",
                "output":"x".repeat(1024), "error":"\u{1}".repeat(1024),
                "cleanup_error":"\u{1}".repeat(1024)
            })
        })
        .collect::<Vec<_>>();
    let result = output(json!({"agents":oversized}));
    assert_eq!(
        json(&result.text)["agents"].as_array().unwrap().len(),
        MAX_TASKS
    );
    assert!(result.text.len() <= tools::OUTPUT_LIMIT);
}
