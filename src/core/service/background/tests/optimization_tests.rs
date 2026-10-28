//! Regression tests for bounded collaboration overhead and safe stop-loss.
use super::*;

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
async fn idle_worker_lifetime_deadline_drains_detached_work() {
    let (_home, service, _requests, server) = fixture(json!({"*":"allow"})).await;
    let id = tool(
        &service,
        "spawn_agent",
        json!({"message":"answer","budget":{"timeout_seconds":1}}),
    )
    .await["id"]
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
    tokio::time::timeout(Duration::from_secs(3), cancel.cancelled())
        .await
        .expect("idle worker escaped lifetime budget");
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
async fn output_budget_retains_partial_reply_and_blocks_unapproved_followup() {
    let (_home, service, _requests, server) = fixture(json!({"*":"allow"})).await;
    let id = tool(
        &service,
        "spawn_agent",
        json!({"message":"answer","budget":{"max_output_tokens":1}}),
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let result = tool(&service, "wait_agent", json!({"ids":[id]})).await;
    assert_eq!(result["agents"][0]["status"], "failed");
    assert!(
        result["agents"][0]["reply_path"]
            .as_str()
            .is_some_and(|path| Path::new(path).is_file())
    );
    assert_eq!(result["agents"][0]["budget"]["output_tokens"], 5);
    let retry = dispatch(
        &service,
        "prompt_agent",
        json!({"id":id,"message":"continue"}),
    )
    .await;
    assert!(retry.is_error);
    assert!(retry.text.contains("budget exhausted"), "{}", retry.text);
    service.close().await.unwrap();
    server.abort();
}
