//! Regression tests for collaboration scheduling and worker lifecycle.
use super::*;

#[test]
fn spawn_schema_and_runtime_reject_removed_budget_parameter() {
    let spawn = declarations()
        .into_iter()
        .find(|tool| tool["function"]["name"] == "spawn_agent")
        .unwrap();
    let schema = jsonschema::validator_for(&spawn["function"]["parameters"]).unwrap();
    let args = json!({"message":"task"});
    assert!(schema.is_valid(&args));
    assert!(validate("spawn_agent", &args).is_ok());
    for budget in [
        json!({}),
        json!({"max_tool_calls":128}),
        json!({"timeout_seconds":900}),
        json!({"max_output_tokens":64_000}),
    ] {
        let args = json!({"message":"task","budget":budget});
        assert!(!schema.is_valid(&args));
        assert!(validate("spawn_agent", &args).is_err());
    }
}

#[tokio::test]
async fn worker_can_execute_more_than_128_tools_and_continue() {
    let (home, service, _requests, server) = fixture(json!({"*":"allow"})).await;
    tokio::fs::write(home.path().join("read-target.txt"), "evidence")
        .await
        .unwrap();
    let id = tool(&service, "spawn_agent", json!({"message":"many-reads"})).await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let first = tool(&service, "wait_agent", json!({"ids":[id]})).await;
    assert_eq!(first["agents"][0]["status"], "completed", "{first}");
    assert_eq!(first["agents"][0]["tool_calls"]["read"], 129);
    assert_eq!(first["agents"][0]["tool_results"]["errors"], 0);
    let followup = dispatch(
        &service,
        "prompt_agent",
        json!({"id":id,"message":"continue"}),
    )
    .await;
    assert!(!followup.is_error, "{}", followup.text);
    let result = tool(&service, "wait_agent", json!({"ids":[id]})).await;
    assert_eq!(result["agents"][0]["status"], "completed");
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn model_queue_is_shared_by_children_but_does_not_block_the_parent() {
    let (_home, service, requests, server) = fixture(json!({"*":"allow"})).await;
    let permits = service
        .shared
        .worker_model_slots
        .clone()
        .acquire_many_owned(2)
        .await
        .unwrap();
    let id = tool(&service, "spawn_agent", json!({"message":"answer"})).await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    service
        .call("agent.prompt", json!({"text":"parent answer"}))
        .await
        .unwrap();
    until(async || !service.state().await.unwrap().busy).await;
    assert_eq!(
        requests.lock().await.len(),
        1,
        "queued worker used a reserved slot or blocked foreground"
    );
    drop(permits);
    tool(&service, "wait_agent", json!({"ids":[id]})).await;
    assert_eq!(requests.lock().await.len(), 2);
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn idle_worker_has_no_lifetime_deadline_and_close_drains_detached_work() {
    let (_home, service, _requests, server) = fixture(json!({"*":"allow"})).await;
    let id = tool(&service, "spawn_agent", json!({"message":"answer"})).await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    tool(&service, "wait_agent", json!({"ids":[id]})).await;
    let task = service.shared.background.get(&id).unwrap();
    let Kind::Agent(child) = &task.kind else {
        panic!("Expected worker")
    };
    let cancel = CancellationToken::new();
    let (send, result) = watch::channel(None);
    let stopped = cancel.clone();
    let job = tokio::spawn(async move {
        stopped.cancelled().await;
        let _ = send.send(Some(Arc::new(ToolOutput::text("cancelled".into()))));
    });
    child
        .shared
        .background
        .insert(
            "detached".into(),
            Arc::new(Task {
                name: "test".into(),
                description: String::new(),
                kind: Kind::Shell {
                    cancel: cancel.clone(),
                    result,
                    job: Mutex::new(Some(job)),
                },
            }),
        )
        .unwrap();
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(86_401)).await;
    tokio::task::yield_now().await;
    tokio::time::resume();
    assert!(
        !cancel.is_cancelled(),
        "idle worker was automatically stopped"
    );
    let waited = tool(&service, "wait_agent", json!({"ids":[id]})).await;
    assert_eq!(waited["agents"][0]["status"], "completed");
    assert!(waited["agents"][0].get("budget").is_none());
    tool(&service, "close_agent", json!({"id":id})).await;
    assert!(
        cancel.is_cancelled(),
        "explicit close left detached work running"
    );
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn complete_malformed_arguments_get_bounded_feedback_without_running_peers() {
    for prompt in ["malformed-batch", "malformed-always", "malformed-mixed"] {
        let (home, service, requests, server) = fixture(json!({"*":"allow"})).await;
        service
            .call("agent.prompt", json!({"text":prompt}))
            .await
            .unwrap();
        until(async || !service.state().await.unwrap().busy).await;
        let state = service.state().await.unwrap();
        assert!(!home.path().join("malformed-peer-must-not-run").exists());
        let requests = requests.lock().await;
        if prompt != "malformed-batch" {
            assert!(state.error.is_some());
            assert_eq!(
                requests.len(),
                3,
                "malformed repair must stop at two followups"
            );
        } else {
            assert!(state.error.is_none(), "{:?}", state.error);
            assert_eq!(requests.len(), 2);
            assert!(
                requests[1]
                    .to_string()
                    .contains("No tools in this batch were executed")
            );
        }
        drop(requests);
        service.close().await.unwrap();
        server.abort();
    }
}

#[test]
fn completed_shells_release_capacity_but_retention_remains_bounded() {
    let tasks = Tasks::default();
    for index in 0..MAX_RETAINED_SHELLS + 32 {
        tasks
            .insert(
                index.to_string(),
                Arc::new(Task {
                    name: String::new(),
                    description: String::new(),
                    kind: Kind::Shell {
                        cancel: CancellationToken::new(),
                        result: watch::channel(Some(Arc::new(ToolOutput::text("done".into())))).1,
                        job: Mutex::new(None),
                    },
                }),
            )
            .unwrap();
    }
    assert_eq!(tasks.0.lock().unwrap().len(), MAX_RETAINED_SHELLS);
    let evicted = tasks.1.lock().unwrap().front().unwrap().clone();
    assert!(
        tasks
            .get(&evicted)
            .err()
            .unwrap()
            .to_string()
            .contains("evicted")
    );
    for index in 0..MAX_TASKS {
        tasks
            .insert(
                format!("running-{index}"),
                Arc::new(Task {
                    name: String::new(),
                    description: String::new(),
                    kind: Kind::Shell {
                        cancel: CancellationToken::new(),
                        result: watch::channel(None).1,
                        job: Mutex::new(None),
                    },
                }),
            )
            .unwrap();
    }
    let extra = Arc::new(Task {
        name: String::new(),
        description: String::new(),
        kind: Kind::Shell {
            cancel: CancellationToken::new(),
            result: watch::channel(None).1,
            job: Mutex::new(None),
        },
    });
    assert!(tasks.insert("overflow".into(), extra).is_err());
    assert_eq!(tasks.0.lock().unwrap().len(), MAX_RETAINED_SHELLS);
}

#[tokio::test]
async fn parent_state_does_not_wait_for_a_worker_checkpoint_lock() {
    let (_home, service, _requests, server) = fixture(json!({"*":"allow"})).await;
    let id = tool(&service, "spawn_agent", json!({"message":"answer"})).await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    tool(&service, "wait_agent", json!({"ids":[id]})).await;
    let task = service.shared.background.get(&id).unwrap();
    let Kind::Agent(child) = &task.kind else {
        panic!("Expected worker")
    };
    let held = child.shared.data.lock().await;
    let state = tokio::time::timeout(Duration::from_millis(500), service.state())
        .await
        .expect("UI state waited for child lock")
        .unwrap();
    let worker = state
        .background_tasks
        .iter()
        .find(|task| task.id == id)
        .unwrap();
    assert_eq!(worker.status, "running");
    assert_eq!(worker.progress.as_ref().unwrap()["phase"], "checkpoint");
    let waited = tokio::time::timeout(
        Duration::from_millis(500),
        tool(
            &service,
            "wait_agent",
            json!({"ids":[id],"until_done":false,"timeout_ms":0}),
        ),
    )
    .await
    .expect("bounded wait blocked on worker checkpoint");
    assert_eq!(waited["timed_out"], true);
    assert_eq!(waited["agents"][0]["progress"]["phase"], "checkpoint");
    drop(held);
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn cumulative_output_usage_does_not_limit_worker_followups_or_model_output() {
    let (_home, service, requests, server) = fixture(json!({"*":"allow"})).await;
    let id = tool(&service, "spawn_agent", json!({"message":"answer"})).await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let first = tool(&service, "wait_agent", json!({"ids":[id]})).await;
    assert_eq!(first["agents"][0]["status"], "completed");
    let task = service.shared.background.get(&id).unwrap();
    let Kind::Agent(child) = &task.kind else {
        panic!("Expected worker")
    };
    {
        let mut data = child.shared.data.lock().await;
        let active = data.as_mut().unwrap();
        active
            .session
            .messages
            .iter_mut()
            .rev()
            .find(|message| message.role == "assistant")
            .unwrap()
            .usage
            .as_mut()
            .unwrap()
            .output_tokens = Some(2_000_000);
    }
    let followup = dispatch(
        &service,
        "prompt_agent",
        json!({"id":id,"message":"continue"}),
    )
    .await;
    assert!(!followup.is_error, "{}", followup.text);
    let result = tool(&service, "wait_agent", json!({"ids":[id]})).await;
    assert_eq!(result["agents"][0]["status"], "completed");
    assert_eq!(
        result["agents"][0]["reported_usage"]["output_tokens"],
        2_000_005
    );
    assert!(result["agents"][0].get("budget").is_none());
    let bodies = requests.lock().await;
    assert_eq!(bodies.len(), 2);
    assert_eq!(bodies[0]["max_tokens"], bodies[1]["max_tokens"]);
    assert!(
        bodies[1]["max_tokens"]
            .as_u64()
            .is_some_and(|limit| limit > 0)
    );
    drop(bodies);
    service.close().await.unwrap();
    server.abort();
}
