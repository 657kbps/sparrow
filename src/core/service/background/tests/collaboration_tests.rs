//! End-to-end service boundaries with a real local mock model transport.
use super::*;
use crate::core::collaboration::TOOL;

fn brief_json() -> Value {
    json!({"goal":"SHARED_GOAL","acceptance":"Cite inspected sources","constraints":"Read only","non_goals":"No redesign","baseline":"main@123; working diff","context":"PREVIOUS_INVESTIGATION"})
}
fn task_json(title: &str) -> Value {
    json!({"title":title,"objective":"Investigate the path","acceptance":"Evidence, no guesses","inputs":"src/core","deliverable":"Concise report","verification":"Parent verifies citations","owned_paths":[],"depends_on":[]})
}
async fn board(service: &Service) -> Value {
    tool(service, TOOL, json!({"action":"sync"})).await
}
async fn create(service: &Service, title: &str) -> String {
    let rev = board(service).await["revision"].clone();
    tool(
        service,
        TOOL,
        json!({"action":"create_task","expected_revision":rev,"task":task_json(title)}),
    )
    .await["task_id"]
        .as_str()
        .unwrap()
        .into()
}
async fn start(service: &Service, task: &str) -> (String, Service) {
    start_with_tools(service, task, json!(["read", "write", "agent_collab"])).await
}
async fn start_with_tools(service: &Service, task: &str, allowed: Value) -> (String, Service) {
    let id = tool(service, "spawn_agent", json!({"message":"Inspect the assigned task","task_id":task,"tools":allowed,"writable_paths":[],"mcp_servers":[]})).await["id"].as_str().unwrap().to_owned();
    tool(service, "wait_agent", json!({"ids":[id],"timeout_ms":5000})).await;
    let task = service
        .shared
        .background
        .get_for(&id, Group::Agent)
        .unwrap();
    let Kind::Agent(child) = &task.kind else {
        panic!("expected live agent")
    };
    until(async || !child.state().await.unwrap().busy).await;
    (id, child.clone())
}
async fn submit(service: &Service, child: &Service, id: &str) {
    let task = tool(service, TOOL, json!({"action":"get_task","task_id":id})).await;
    tool(child, TOOL, json!({"action":"update","task_id":id,"attempt_id":task["task"]["attempt_id"],"task_revision":task["task"]["revision"],"brief_revision":task["brief_revision"],"status":"submitted","summary":"Inspected; no defect found","evidence":["src/core/model.rs:29"]})).await;
}
#[tokio::test]
async fn interruption_keeps_the_attempt_owned_until_detached_work_drains() {
    let (_home, service, _requests, server) = fixture(json!({"*":"allow"})).await;
    tool(
        &service,
        TOOL,
        json!({"action":"create","brief":brief_json()}),
    )
    .await;
    let task_id = create(&service, "drain before handoff").await;
    let (_id, child) = start(&service, &task_id).await;
    let cancel = CancellationToken::new();
    let stopped = cancel.clone();
    let (release, gate) = tokio::sync::oneshot::channel::<()>();
    let (send, result) = watch::channel(None);
    let job = tokio::spawn(async move {
        stopped.cancelled().await;
        let _ = gate.await;
        let _ = send.send(Some(Arc::new(ToolOutput::text("drained".into()))));
    });
    child
        .shared
        .background
        .insert(
            "slow-cleanup".into(),
            Arc::new(Task {
                name: String::new(),
                description: String::new(),
                kind: Kind::Shell {
                    cancel: cancel.clone(),
                    result,
                    job: Mutex::new(Some(job)),
                },
            }),
        )
        .unwrap();
    let stopping = child.clone();
    let interrupt = tokio::spawn(async move { stopping.interrupt_worker("test interrupt").await });
    tokio::time::timeout(Duration::from_secs(2), cancel.cancelled())
        .await
        .unwrap();
    let during = tool(
        &service,
        TOOL,
        json!({"action":"get_task","task_id":task_id}),
    )
    .await;
    assert!(
        during["task"]["attempt_id"].is_string(),
        "ownership was released while old side effects could still run"
    );
    release.send(()).unwrap();
    interrupt.await.unwrap().unwrap();
    let after = tool(
        &service,
        TOOL,
        json!({"action":"get_task","task_id":task_id}),
    )
    .await;
    assert!(after["task"]["attempt_id"].is_null());
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn interrupt_revokes_an_idle_bound_attempt_without_sending_followup() {
    let (_home, service, requests, server) = fixture(json!({"*":"allow"})).await;
    tool(
        &service,
        TOOL,
        json!({"action":"create","brief":brief_json()}),
    )
    .await;
    let task = create(&service, "interrupt idle worker").await;
    let (id, child) = start(&service, &task).await;
    let before = requests.lock().await.len();
    let result = tool(
        &service,
        "prompt_agent",
        json!({"id":id,"interrupt":true,"message":"not delivered"}),
    )
    .await;
    assert_eq!(result["followup_sent"], false);
    assert!(result["next_action"].as_str().unwrap().contains("reopen"));
    let record = tool(&service, TOOL, json!({"action":"get_task","task_id":task})).await;
    assert!(record["task"]["attempt_id"].is_null());
    assert!(
        child
            .shared
            .collaboration_worker
            .as_ref()
            .unwrap()
            .paused
            .load(std::sync::atomic::Ordering::Relaxed)
    );
    assert_eq!(before, requests.lock().await.len());
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn pending_submission_is_reviewable_on_the_next_natural_turn() {
    let (_home, service, requests, server) = fixture(json!({"*":"allow"})).await;
    tool(
        &service,
        TOOL,
        json!({"action":"create","brief":brief_json()}),
    )
    .await;
    let task = create(&service, "review before finishing").await;
    let (_id, child) = start(&service, &task).await;
    submit(&service, &child, &task).await;
    {
        let mut data = service.shared.data.lock().await;
        data.as_mut()
            .unwrap()
            .session
            .sync_instructions("LATEST_PARENT_POLICY".into());
    }
    let before_requests = requests.lock().await.len();
    let before_users = service
        .history()
        .await
        .unwrap()
        .iter()
        .filter(|m| m.role == "user")
        .count();
    service
        .call("agent.prompt", json!({"text":"review-submissions"}))
        .await
        .unwrap();
    until(async || !service.state().await.unwrap().busy).await;
    assert!(service.state().await.unwrap().error.is_none());
    assert_eq!(board(&service).await["tasks"][0]["status"], "accepted");
    let requests = requests.lock().await;
    assert_eq!(
        requests.len() - before_requests,
        3,
        "get_task, scoped acceptance, then completion without a paid repair loop"
    );
    assert!(
        requests[before_requests]["messages"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()
            .to_string()
            .contains("Sparrow runtime context: pending task review")
    );
    let system = &requests[before_requests]["messages"][0];
    assert!(system.to_string().contains("LATEST_PARENT_POLICY"));
    assert!(
        !system
            .to_string()
            .contains("Sparrow runtime context: pending task review")
    );
    for request in &requests[before_requests..] {
        assert_eq!(
            &request["messages"][0], system,
            "review must not rewrite system instructions"
        );
    }
    assert!(
        !requests
            .last()
            .unwrap()
            .to_string()
            .contains("Sparrow runtime context: pending task review"),
        "resolved state removes the transient reminder"
    );
    drop(requests);
    let history = service.history().await.unwrap();
    assert_eq!(
        history.iter().filter(|m| m.role == "user").count(),
        before_users + 1
    );
    assert!(
        !serde_json::to_string(&history)
            .unwrap()
            .contains("Sparrow runtime context: pending task review")
    );
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn ignored_review_guard_is_bounded_and_never_auto_accepts() {
    let (_home, service, requests, server) = fixture(json!({"*":"allow"})).await;
    tool(
        &service,
        TOOL,
        json!({"action":"create","brief":brief_json()}),
    )
    .await;
    let task = create(&service, "ignored review").await;
    let (_id, child) = start(&service, &task).await;
    submit(&service, &child, &task).await;
    let before = requests.lock().await.len();
    service
        .call("agent.prompt", json!({"text":"ignore-review"}))
        .await
        .unwrap();
    until(async || !service.state().await.unwrap().busy).await;
    assert!(service.state().await.unwrap().error.is_none());
    assert_eq!(
        requests.lock().await.len() - before,
        1,
        "no forced continuation when the model ignores the advisory"
    );
    assert_eq!(board(&service).await["tasks"][0]["status"], "submitted");
    let data = service.shared.data.lock().await;
    let active = data.as_ref().unwrap();
    let saved = serde_json::to_string(&active.session).unwrap();
    assert!(!saved.contains("Sparrow runtime context: pending task review"));
    drop(data);
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn bound_workers_receive_context_not_parent_history_and_have_restricted_operations() {
    let (_home, service, requests, server) = fixture(json!({"*":"allow"})).await;
    tool(
        &service,
        TOOL,
        json!({"action":"create","brief":brief_json()}),
    )
    .await;
    let task = create(&service, "research").await;
    let (_id, child) = start(&service, &task).await;
    let bodies = requests.lock().await;
    let wire = bodies[0].to_string();
    assert!(wire.contains("SHARED_GOAL") && wire.contains("PREVIOUS_INVESTIGATION"));
    assert!(!wire.contains("private-parent-context"));
    assert!(wire.contains("Subagent execution and collaboration"));
    assert!(!wire.contains("## Subagent delegation guidelines"));
    let tools = bodies[0]["tools"].as_array().unwrap();
    let collab = tools
        .iter()
        .find(|t| t["function"]["name"] == TOOL)
        .unwrap();
    assert!(
        collab["function"]["description"]
            .as_str()
            .unwrap()
            .starts_with("Your durable task-bound collaboration workspace")
    );
    let variants = collab["function"]["parameters"]["oneOf"]
        .as_array()
        .unwrap();
    assert_eq!(variants.len(), 5);
    assert!(
        !variants
            .iter()
            .any(|v| v["properties"]["action"]["const"] == "accept")
    );
    drop(bodies);
    let denied = child
        .collaboration_tool(
            json!({"action":"create_task","expected_revision":1,"task":task_json("unauthorized")}),
            &CancellationToken::new(),
        )
        .await;
    assert!(denied.is_err());
    let child_data = child.shared.data.lock().await;
    let session = &child_data.as_ref().unwrap().session;
    assert_eq!(
        session.messages.iter().filter(|m| m.role == "user").count(),
        1
    );
    assert!(session.collaboration_context().is_some());
    drop(child_data);
    let state = service.state().await.unwrap();
    assert_eq!(
        state.collaboration.as_ref().unwrap()["tasks"][0]["status"],
        "blocked"
    );
    service.close().await.unwrap();
    server.abort();
}
#[tokio::test]
async fn messages_wake_idle_workers_without_new_user_turns_or_overwriting_exports() {
    let (home, service, requests, server) = fixture(json!({"*":"allow"})).await;
    tool(
        &service,
        TOOL,
        json!({"action":"create","brief":brief_json()}),
    )
    .await;
    let task = create(&service, "research").await;
    let (id, child) = start(&service, &task).await;
    let first = tool(&service, "view_agent", json!({"id":id})).await["agents"][0].clone();
    let first_path = first["reply_path"].as_str().unwrap();
    let first_bytes = tokio::fs::read(first_path).await.unwrap();
    tool(&service, TOOL, json!({"action":"send","to":id,"kind":"question","summary":"DIRECT_FOLLOWUP_QUESTION","evidence":[]})).await;
    until(async || requests.lock().await.len() >= 2 && !child.state().await.unwrap().busy).await;
    let second = tool(&service, "view_agent", json!({"id":id})).await["agents"][0].clone();
    assert_eq!(second["turn"], 2);
    assert_ne!(first["reply_path"], second["reply_path"]);
    assert_eq!(tokio::fs::read(first_path).await.unwrap(), first_bytes);
    assert!(
        requests.lock().await[1]
            .to_string()
            .contains("DIRECT_FOLLOWUP_QUESTION")
    );
    assert_eq!(
        child
            .history()
            .await
            .unwrap()
            .iter()
            .filter(|m| m.role == "user")
            .count(),
        1
    );
    assert!(!home.path().join(".agent-teams").exists());
    service.close().await.unwrap();
    server.abort();
}
#[tokio::test]
async fn submission_blocks_side_effects_acceptance_and_restart_are_parent_controlled() {
    let (_home, service, _requests, server) = fixture(json!({"*":"allow"})).await;
    tool(
        &service,
        TOOL,
        json!({"action":"create","brief":brief_json()}),
    )
    .await;
    let task = create(&service, "research").await;
    let (id, child) = start(&service, &task).await;
    submit(&service, &child, &task).await;
    let denied = dispatch(
        &child,
        "write",
        json!({"path":"should-not-exist","content":"bad"}),
    )
    .await;
    assert!(denied.is_error);
    let forbidden = child.collaboration_tool(json!({"action":"accept","task_id":task,"expected_revision":board(&service).await["revision"],"reason":"I approve"}), &CancellationToken::new()).await;
    assert!(forbidden.is_err());
    tool(&service, TOOL, json!({"action":"accept","expected_revision":board(&service).await["revision"],"task_id":task,"reason":"Verified actual references"})).await;
    assert_eq!(
        tool(&service, TOOL, json!({"action":"get_task","task_id":task})).await["task"]["status"],
        "accepted"
    );
    let failed = dispatch(
        &service,
        "spawn_agent",
        json!({"task_id":task,"message":"duplicate"}),
    )
    .await;
    assert!(failed.is_error);
    tool(&service, "close_agent", json!({"id":id})).await;
    service.close().await.unwrap();
    server.abort();
}
#[tokio::test]
async fn stopped_workers_cannot_be_resurrected_and_board_survives_parent_resume() {
    let (home, service, requests, server) = fixture(json!({"*":"allow"})).await;
    tool(
        &service,
        TOOL,
        json!({"action":"create","brief":brief_json()}),
    )
    .await;
    let task = create(&service, "research").await;
    let (id, _child) = start(&service, &task).await;
    let parent = service.state().await.unwrap().session_id;
    service.abort_prompt().await.unwrap();
    assert_eq!(
        tool(&service, TOOL, json!({"action":"get_task","task_id":task})).await["task"]["status"],
        "interrupted"
    );
    let count = requests.lock().await.len();
    assert!(
        service
            .collaboration_tool(
                json!({"action":"send","to":id,"kind":"question","summary":"Do not restart"}),
                &CancellationToken::new()
            )
            .await
            .is_err()
    );
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(requests.lock().await.len(), count);
    service.close().await.unwrap();
    let restored = Service::new(home.path().into(), home.path().into()).unwrap();
    restored.initialize(true, Some(&parent)).await.unwrap();
    let record = tool(&restored, TOOL, json!({"action":"get_task","task_id":task})).await;
    assert_eq!(record["task"]["status"], "interrupted");
    assert_eq!(record["task"]["attempt_id"], Value::Null);
    assert!(restored.state().await.unwrap().background_tasks.is_empty());
    assert_eq!(requests.lock().await.len(), count);
    tool(&restored, TOOL, json!({"action":"reopen","task_id":task,"expected_revision":record["revision"],"reason":"Explicitly retry"})).await;
    let (_replacement, _child) = start(&restored, &task).await;
    restored.close().await.unwrap();
    server.abort();
}
#[tokio::test]
async fn long_poll_and_wait_agent_coordination_are_cancellable_without_stopping_work() {
    let (_home, service, _requests, server) = fixture(json!({"*":"allow"})).await;
    tool(
        &service,
        TOOL,
        json!({"action":"create","brief":brief_json()}),
    )
    .await;
    let task = create(&service, "research").await;
    let (id, child) = start(&service, &task).await;
    let cursor = board(&service).await["next_cursor"].as_u64().unwrap();
    tool(
        &child,
        TOOL,
        json!({"action":"send","to":"parent","kind":"question","summary":"NEEDS_PARENT_DECISION"}),
    )
    .await;
    let result = tool(
        &service,
        "wait_agent",
        json!({"ids":[id],"until_done":true,"collaboration_since":cursor}),
    )
    .await;
    assert_eq!(result["reason"], "collaboration_event");
    assert!(
        result["collaboration"]
            .to_string()
            .contains("NEEDS_PARENT_DECISION")
    );
    let cursor = board(&service).await["next_cursor"].clone();
    let cancel = CancellationToken::new();
    let token = cancel.clone();
    let waiting = service.clone();
    let waiter = tokio::spawn(async move {
        waiting
            .collaboration_tool(
                json!({"action":"sync","since":cursor,"wait_ms":30000}),
                &token,
            )
            .await
    });
    cancel.cancel();
    assert!(waiter.await.unwrap().is_err());
    assert!(
        !child
            .shared
            .closing
            .load(std::sync::atomic::Ordering::Relaxed)
    );
    service.close().await.unwrap();
    server.abort();
}
#[tokio::test]
async fn model_tool_submission_is_durable_and_blocks_later_writes_in_the_same_batch() {
    let (home, service, requests, server) = fixture(json!({"*":"allow"})).await;
    tool(
        &service,
        TOOL,
        json!({"action":"create","brief":brief_json()}),
    )
    .await;
    let task = create(&service, "automatic submission").await;
    let id = tool(&service, "spawn_agent", json!({
        "message":"AUTO_SUBMIT_WORKER", "task_id":task,
        "tools":["write","agent_collab"], "writable_paths":["auto-should-not-exist"], "mcp_servers":[]
    })).await["id"].as_str().unwrap().to_owned();
    tool(
        &service,
        "wait_agent",
        json!({"ids":[id],"timeout_ms":5000}),
    )
    .await;
    let resident = service
        .shared
        .background
        .get_for(&id, Group::Agent)
        .unwrap();
    let Kind::Agent(child) = &resident.kind else {
        panic!("agent expected");
    };
    until(async || !child.state().await.unwrap().busy).await;
    let result = tool(&service, TOOL, json!({"action":"get_task","task_id":task})).await;
    assert_eq!(
        result["task"]["status"],
        "submitted",
        "tool results: {:?}",
        child
            .history()
            .await
            .unwrap()
            .iter()
            .filter(|m| m.role == "tool")
            .map(|m| (&m.tool_name, m.is_error, &m.text))
            .collect::<Vec<_>>()
    );
    assert_eq!(result["task"]["result"], "MODEL_SUBMITTED_RESULT");
    assert!(!home.path().join("auto-should-not-exist").exists());
    let history = child.history().await.unwrap();
    let write = history
        .iter()
        .find(|m| m.role == "tool" && m.tool_call_id == "late-write")
        .unwrap();
    assert!(write.is_error && write.text.contains("Task is no longer open"));
    assert_eq!(requests.lock().await.len(), 2);
    // Explicit parent continuation permits clarification, not more execution.
    tool(
        &service,
        "prompt_agent",
        json!({"id":id,"message":"Clarify your evidence, read only"}),
    )
    .await;
    tool(
        &service,
        "wait_agent",
        json!({"ids":[id],"timeout_ms":5000}),
    )
    .await;
    until(async || !child.state().await.unwrap().busy).await;
    assert_eq!(requests.lock().await.len(), 3);
    assert_eq!(
        tool(&service, TOOL, json!({"action":"get_task","task_id":task})).await["task"]["status"],
        "submitted"
    );
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn failed_delivery_checkpoint_does_not_advance_the_in_memory_cursor() {
    let (_home, service, _requests, server) = fixture(json!({"*":"allow"})).await;
    tool(
        &service,
        TOOL,
        json!({"action":"create","brief":brief_json()}),
    )
    .await;
    service.deliver_collaboration().await.unwrap();
    let (path, cursor) = {
        let data = service.shared.data.lock().await;
        let active = data.as_ref().unwrap();
        (
            active.store.snapshot_path_for_test(&active.session.id),
            active.session.collaboration_context().unwrap().cursor,
        )
    };
    tool(
        &service,
        TOOL,
        json!({"action":"record","kind":"decision","summary":"DELIVERY_MUST_BE_RETRIED"}),
    )
    .await;
    let backup = path.with_extension("backup");
    tokio::fs::rename(&path, &backup).await.unwrap();
    tokio::fs::create_dir(&path).await.unwrap();
    assert!(service.deliver_collaboration().await.is_err());
    assert_eq!(
        service
            .shared
            .data
            .lock()
            .await
            .as_ref()
            .unwrap()
            .session
            .collaboration_context()
            .unwrap()
            .cursor,
        cursor
    );
    tokio::fs::remove_dir(&path).await.unwrap();
    tokio::fs::rename(backup, path).await.unwrap();
    service.deliver_collaboration().await.unwrap();
    let data = service.shared.data.lock().await;
    let context = data
        .as_ref()
        .unwrap()
        .session
        .collaboration_context()
        .unwrap();
    assert!(context.cursor > cursor && context.payload.contains("DELIVERY_MUST_BE_RETRIED"));
    drop(data);
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn stop_drains_idle_worker_jobs_even_when_durable_revocation_fails() {
    let (_home, service, requests, server) = fixture(json!({"*":"allow"})).await;
    tool(
        &service,
        TOOL,
        json!({"action":"create","brief":brief_json()}),
    )
    .await;
    let task = create(&service, "idle worker with detached work").await;
    let (id, child) =
        start_with_tools(&service, &task, json!([tools::SHELL_TOOL, "agent_collab"])).await;
    let command = if cfg!(windows) {
        "Start-Sleep -Seconds 30"
    } else {
        "sleep 30"
    };
    let launched = dispatch(
        &child,
        tools::SHELL_TOOL,
        json!({"command":command,"background":true}),
    )
    .await;
    assert!(!launched.is_error, "{}", launched.text);
    let path = {
        let data = service.shared.data.lock().await;
        let active = data.as_ref().unwrap();
        active.store.collaboration_path(&active.session.id)
    };
    let backup = path.with_extension("backup");
    tokio::fs::rename(&path, &backup).await.unwrap();
    tokio::fs::create_dir(&path).await.unwrap();
    assert!(service.stop_agents().await.is_err());
    assert!(child.shared.background.0.lock().unwrap().is_empty());
    assert!(
        child
            .shared
            .collaboration_worker
            .as_ref()
            .unwrap()
            .paused
            .load(std::sync::atomic::Ordering::Relaxed)
    );
    tokio::fs::remove_dir(&path).await.unwrap();
    tokio::fs::rename(backup, path).await.unwrap();
    let count = requests.lock().await.len();
    tool(&service, TOOL, json!({"action":"send","to":id,"kind":"question","summary":"Stopped workers must not wake"})).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(requests.lock().await.len(), count);
    service.close().await.unwrap();
    server.abort();
}

/// A detached command that performs its side effect only after release, so a
/// missing file proves the cleanup actually stopped the process rather than
/// merely forgetting it in the registry.
async fn dispatch_probe(child: &Service, started: &str, release: &str, leaked: &str) {
    let command = if cfg!(windows) {
        format!(
            "Set-Content -NoNewline {started} -Value started; while (-not (Test-Path {release})) {{ Start-Sleep -Milliseconds 20 }}; [System.IO.File]::WriteAllText('{leaked}','leaked')"
        )
    } else {
        format!(
            "printf started > {started}; while test ! -f {release}; do sleep 0.02; done; printf leaked > {leaked}"
        )
    };
    let launched = dispatch(
        child,
        tools::SHELL_TOOL,
        json!({"command":command,"background":true}),
    )
    .await;
    assert!(!launched.is_error, "{}", launched.text);
}
fn worker_paused(child: &Service) -> bool {
    child
        .shared
        .collaboration_worker
        .as_ref()
        .unwrap()
        .paused
        .load(std::sync::atomic::Ordering::Relaxed)
}
/// Make the next real generation fail at the context boundary without any
/// model request, so the test exercises the service's failure path itself.
async fn fail_next_generation(child: &Service) {
    let mut data = child.shared.data.lock().await;
    let active = data.as_mut().unwrap();
    active.config.compaction.enabled = false;
    active.selection.model.context_window = 1;
}
async fn detached_side_effect(home: &std::path::Path, release: &str, leaked: &str) {
    tokio::fs::write(home.join(release), "go").await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !home.join(leaked).exists(),
        "detached worker process survived terminal cleanup"
    );
}

#[tokio::test]
async fn failed_task_generation_drains_detached_work_before_releasing_the_attempt() {
    let (home, service, _requests, server) = fixture(json!({"*":"allow"})).await;
    tool(
        &service,
        TOOL,
        json!({"action":"create","brief":brief_json()}),
    )
    .await;
    let task = create(&service, "terminal failure").await;
    let (id, child) =
        start_with_tools(&service, &task, json!([tools::SHELL_TOOL, "agent_collab"])).await;
    let record = tool(&service, TOOL, json!({"action":"get_task","task_id":task})).await;
    assert_eq!(record["task"]["status"], "blocked");
    assert!(record["task"]["attempt_id"].is_string());
    dispatch_probe(
        &child,
        "detached.started",
        "detached.release",
        "detached-leaked.txt",
    )
    .await;
    until(async || home.path().join("detached.started").exists()).await;
    assert_eq!(child.shared.background.0.lock().unwrap().len(), 1);
    fail_next_generation(&child).await;
    tool(
        &service,
        "prompt_agent",
        json!({"id":id,"message":"trigger a real generation failure"}),
    )
    .await;
    until(async || !child.state().await.unwrap().busy).await;
    let record = tool(&service, TOOL, json!({"action":"get_task","task_id":task})).await;
    assert_eq!(record["task"]["status"], "failed");
    assert_eq!(record["task"]["attempt_id"], Value::Null);
    assert!(worker_paused(&child));
    assert!(child.shared.background.0.lock().unwrap().is_empty());
    assert!(
        child
            .state()
            .await
            .unwrap()
            .error
            .unwrap()
            .contains("Context is full")
    );
    detached_side_effect(home.path(), "detached.release", "detached-leaked.txt").await;
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn cancelled_task_generation_drains_detached_work_before_releasing_the_attempt() {
    let (home, service, _requests, server) = fixture(json!({"*":"allow"})).await;
    tool(
        &service,
        TOOL,
        json!({"action":"create","brief":brief_json()}),
    )
    .await;
    let task = create(&service, "terminal cancellation").await;
    let (id, child) =
        start_with_tools(&service, &task, json!([tools::SHELL_TOOL, "agent_collab"])).await;
    dispatch_probe(
        &child,
        "cancel.started",
        "cancel.release",
        "cancel-leaked.txt",
    )
    .await;
    until(async || home.path().join("cancel.started").exists()).await;
    assert_eq!(child.shared.background.0.lock().unwrap().len(), 1);
    // Absorb the idle boundary before the prompt so the mock sees `hold` as
    // its last user input instead of a newly delivered collaboration payload.
    child.deliver_collaboration().await.unwrap();
    // A blocking foreground turn keeps the worker cancellable mid-generation.
    tool(&service, "prompt_agent", json!({"id":id,"message":"hold"})).await;
    until(async || home.path().join("agent-ready").exists()).await;
    child.cancel().await.unwrap();
    let record = tool(&service, TOOL, json!({"action":"get_task","task_id":task})).await;
    assert_eq!(record["task"]["status"], "interrupted");
    assert_eq!(record["task"]["attempt_id"], Value::Null);
    assert!(worker_paused(&child));
    assert!(child.shared.background.0.lock().unwrap().is_empty());
    detached_side_effect(home.path(), "cancel.release", "cancel-leaked.txt").await;
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn collaboration_checkpoint_failure_still_drains_runtime_work() {
    let (home, service, _requests, server) = fixture(json!({"*":"allow"})).await;
    tool(
        &service,
        TOOL,
        json!({"action":"create","brief":brief_json()}),
    )
    .await;
    let task = create(&service, "checkpoint failure").await;
    let (id, child) =
        start_with_tools(&service, &task, json!([tools::SHELL_TOOL, "agent_collab"])).await;
    dispatch_probe(
        &child,
        "durable.started",
        "durable.release",
        "durable-leaked.txt",
    )
    .await;
    until(async || home.path().join("durable.started").exists()).await;
    assert_eq!(child.shared.background.0.lock().unwrap().len(), 1);
    let path = {
        let data = service.shared.data.lock().await;
        let active = data.as_ref().unwrap();
        active.store.collaboration_path(&active.session.id)
    };
    let backup = path.with_extension("backup");
    tokio::fs::rename(&path, &backup).await.unwrap();
    tokio::fs::create_dir(&path).await.unwrap();
    fail_next_generation(&child).await;
    tool(
        &service,
        "prompt_agent",
        json!({"id":id,"message":"trigger a real generation failure"}),
    )
    .await;
    until(async || !child.state().await.unwrap().busy).await;
    // Runtime cleanup happened even though the durable lifecycle write failed.
    assert!(child.shared.background.0.lock().unwrap().is_empty());
    assert!(worker_paused(&child));
    assert!(
        child
            .state()
            .await
            .unwrap()
            .error
            .unwrap()
            .contains("Cannot checkpoint collaboration lifecycle")
    );
    tokio::fs::remove_dir(&path).await.unwrap();
    tokio::fs::rename(backup, path).await.unwrap();
    // The failed checkpoint must not look like a safe ownership release.
    let record = tool(&service, TOOL, json!({"action":"get_task","task_id":task})).await;
    assert_eq!(record["task"]["status"], "blocked");
    assert!(record["task"]["attempt_id"].is_string());
    detached_side_effect(home.path(), "durable.release", "durable-leaked.txt").await;
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn runtime_cleanup_failure_does_not_release_the_collaboration_attempt() {
    let (_home, service, _requests, server) = fixture(json!({"*":"allow"})).await;
    tool(
        &service,
        TOOL,
        json!({"action":"create","brief":brief_json()}),
    )
    .await;
    let task = create(&service, "runtime cleanup failure").await;
    let (id, child) =
        start_with_tools(&service, &task, json!([tools::SHELL_TOOL, "agent_collab"])).await;
    let before = tool(&service, TOOL, json!({"action":"get_task","task_id":task})).await;
    // A failed background JoinHandle exercises cleanup's error path without
    // pretending a real process was drained successfully.
    let (result_sender, result) = tokio::sync::watch::channel::<Option<Arc<ToolOutput>>>(None);
    let job = tokio::spawn(async move {
        drop(result_sender);
        panic!("injected background cleanup failure");
    });
    child
        .shared
        .background
        .insert(
            uuid::Uuid::new_v4().to_string(),
            Arc::new(Task {
                name: "injected cleanup failure".into(),
                description: String::new(),
                kind: Kind::Shell {
                    cancel: CancellationToken::new(),
                    result,
                    job: Mutex::new(Some(job)),
                },
            }),
        )
        .unwrap();
    fail_next_generation(&child).await;
    tool(
        &service,
        "prompt_agent",
        json!({"id":id,"message":"trigger a real generation failure"}),
    )
    .await;
    until(async || !child.state().await.unwrap().busy).await;
    assert!(worker_paused(&child));
    assert!(
        child.state().await.unwrap().error.unwrap().contains(
            "Cannot drain detached worker work before releasing its collaboration attempt"
        )
    );
    let after = tool(&service, TOOL, json!({"action":"get_task","task_id":task})).await;
    assert_eq!(after["task"]["status"], "blocked");
    assert_eq!(after["task"]["attempt_id"], before["task"]["attempt_id"]);
    assert!(after["task"]["attempt_id"].is_string());
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn open_turn_endings_keep_the_attempt_and_detached_work_alive() {
    let (home, service, _requests, server) = fixture(json!({"*":"allow"})).await;
    tool(
        &service,
        TOOL,
        json!({"action":"create","brief":brief_json()}),
    )
    .await;
    let task = create(&service, "open turn").await;
    let (id, child) =
        start_with_tools(&service, &task, json!([tools::SHELL_TOOL, "agent_collab"])).await;
    let command = if cfg!(windows) {
        "Set-Content -NoNewline open.started -Value started; while (-not (Test-Path open.release)) { Start-Sleep -Milliseconds 20 }; [System.IO.File]::WriteAllText('open-survived.txt','survived')"
    } else {
        "printf started > open.started; while test ! -f open.release; do sleep 0.02; done; printf survived > open-survived.txt"
    };
    let launched = dispatch(
        &child,
        tools::SHELL_TOOL,
        json!({"command":command,"background":true}),
    )
    .await;
    assert!(!launched.is_error, "{}", launched.text);
    until(async || home.path().join("open.started").exists()).await;
    tool(
        &service,
        "prompt_agent",
        json!({"id":id,"message":"answer"}),
    )
    .await;
    until(async || !child.state().await.unwrap().busy).await;
    let record = tool(&service, TOOL, json!({"action":"get_task","task_id":task})).await;
    assert_eq!(record["task"]["status"], "blocked");
    assert!(record["task"]["attempt_id"].is_string());
    assert!(!worker_paused(&child));
    assert_eq!(child.shared.background.0.lock().unwrap().len(), 1);
    tokio::fs::write(home.path().join("open.release"), "go")
        .await
        .unwrap();
    until(async || home.path().join("open-survived.txt").exists()).await;
    child.stop_background().await.unwrap();
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn unbound_workers_cannot_access_the_board_or_silently_widen_their_allowlist() {
    let (_home, service, requests, server) = fixture(json!({"*":"allow"})).await;
    let result = dispatch(
        &service,
        "spawn_agent",
        json!({"message":"answer","tools":["read"]}),
    )
    .await;
    let id = json(&result.text)["id"].as_str().unwrap().to_owned();
    tool(
        &service,
        "wait_agent",
        json!({"ids":[id],"timeout_ms":5000}),
    )
    .await;
    assert!(
        !requests.lock().await[0]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["function"]["name"] == TOOL)
    );
    tool(
        &service,
        TOOL,
        json!({"action":"create","brief":brief_json()}),
    )
    .await;
    let task = create(&service, "research").await;
    let result = dispatch(
        &service,
        "spawn_agent",
        json!({"message":"answer","task_id":task,"tools":["read"]}),
    )
    .await;
    assert!(result.is_error);
    assert_eq!(
        tool(&service, TOOL, json!({"action":"get_task","task_id":task})).await["task"]["status"],
        "pending"
    );
    service.close().await.unwrap();
    server.abort();
}
