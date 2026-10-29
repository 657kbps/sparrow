//! Failures must terminate a wait just like successful turns, without a parent
//! polling heartbeat being needed to discover the child's terminal transition.
use super::{wait_agent_tests::*, *};

#[tokio::test]
async fn aborted_permission_wait_clears_parent_approval() {
    let (_home, service, _, server) = fixture(json!({"*":"allow","write":"ask"})).await;
    let id = tool(&service, "spawn_agent", json!({"message":"write-file"})).await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    until(async || service.state().await.unwrap().permission_request.is_some()).await;
    let task = service.shared.background.get(&id).unwrap();
    let Kind::Agent(child) = &task.kind else {
        panic!("expected agent")
    };
    child
        .shared
        .data
        .lock()
        .await
        .as_ref()
        .unwrap()
        .job
        .as_ref()
        .unwrap()
        .abort();
    let result = tokio::time::timeout(
        Duration::from_secs(3),
        tool(&service, "wait_agent", json!({"ids":[id]})),
    )
    .await
    .unwrap();
    assert_eq!(result["agents"][0]["status"], "failed");
    assert!(service.state().await.unwrap().permission_request.is_none());
    service.close().await.ok();
    server.abort();
}

#[tokio::test]
async fn aborted_generation_waits_for_file_operations_before_publishing_failure() {
    let (_home, service, _gates, server) = progress_fixture().await;
    let id = start_progress_agent(&service).await;
    let task = service.shared.background.get(&id).unwrap();
    let Kind::Agent(child) = &task.kind else {
        panic!("expected agent")
    };
    // This is the lease held by an independent file task until its blocking
    // commit returns, even when the generation awaiting it has been aborted.
    let lease = child.shared.file_operations.clone().read_owned().await;
    child
        .shared
        .data
        .lock()
        .await
        .as_ref()
        .unwrap()
        .job
        .as_ref()
        .unwrap()
        .abort();
    until(async || child.shared.job_cancel.lock().unwrap().is_cancelled()).await;
    let mut waiter = {
        let service = service.clone();
        let id = id.clone();
        tokio::spawn(async move {
            service
                .background_tool("wait_agent", json!({"ids":[id]}), &CancellationToken::new())
                .await
        })
    };
    assert_still_waiting(&mut waiter).await;
    assert!(child.shared.data.lock().await.as_ref().unwrap().busy);
    drop(lease);
    let result = tokio::time::timeout(Duration::from_secs(3), waiter)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(json(&result.text)["agents"][0]["status"], "failed");
    service.close().await.ok();
    server.abort();
}

#[tokio::test]
async fn failed_model_turn_wakes_parent_wait_and_retains_artifacts() {
    let (_home, service, gates, server) = progress_fixture().await;
    gates
        .truncate
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let id = start_progress_agent(&service).await;
    let mut parent_changes = service.shared.task_changes.subscribe();
    let mut waiter = {
        let service = service.clone();
        let id = id.clone();
        tokio::spawn(async move {
            service
                .background_tool("wait_agent", json!({"ids":[id]}), &CancellationToken::new())
                .await
        })
    };
    assert_still_waiting(&mut waiter).await;
    parent_changes.borrow_and_update();
    gates.tool_call.notify_one();
    tokio::time::timeout(Duration::from_secs(3), parent_changes.changed())
        .await
        .expect("failed child did not notify parent's task registry")
        .unwrap();
    let result = tokio::time::timeout(Duration::from_secs(3), waiter)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let result = json(&result.text);
    assert_eq!(result["timed_out"], false);
    assert_eq!(result["agents"][0]["status"], "failed");
    assert_eq!(result["agents"][0]["failure_reason"], "output_token_limit");
    assert!(
        result["agents"][0]["next_action"]
            .as_str()
            .unwrap()
            .contains("per-response output limit")
    );
    assert_eq!(result["agents"][0]["output"], PROGRESS);
    assert!(Path::new(result["agents"][0]["reply_path"].as_str().unwrap()).is_file());
    assert!(
        service
            .task_state(&id)
            .await
            .unwrap()
            .error
            .unwrap()
            .contains("output token limit")
    );
    service.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn aborted_generation_finalization_wakes_wait_agent_as_failed() {
    let (_home, service, _gates, server) = progress_fixture().await;
    let id = start_progress_agent(&service).await;
    let task = service.shared.background.get(&id).unwrap();
    let Kind::Agent(child) = &task.kind else {
        panic!("expected agent")
    };
    let mut parent_changes = service.shared.task_changes.subscribe();
    let waiter = {
        let service = service.clone();
        let id = id.clone();
        tokio::spawn(async move {
            service
                .background_tool("wait_agent", json!({"ids":[id]}), &CancellationToken::new())
                .await
        })
    };
    // Simulate an unexpected task termination outside run_job's error boundary.
    child
        .shared
        .data
        .lock()
        .await
        .as_ref()
        .unwrap()
        .job
        .as_ref()
        .unwrap()
        .abort();
    tokio::time::timeout(Duration::from_secs(3), parent_changes.changed())
        .await
        .expect("aborted child did not notify parent's task registry")
        .unwrap();
    let result = tokio::time::timeout(Duration::from_secs(3), waiter)
        .await
        .expect("wait_agent hung after generation task aborted")
        .unwrap()
        .unwrap();
    let result = json(&result.text);
    assert_eq!(result["timed_out"], false);
    assert_eq!(result["agents"][0]["status"], "failed");
    assert!(!child.shared.data.lock().await.as_ref().unwrap().busy);
    assert!(Path::new(result["agents"][0]["reply_path"].as_str().unwrap()).is_file());
    assert!(Path::new(result["agents"][0]["transcript_path"].as_str().unwrap()).is_file());
    let mut done = child
        .shared
        .data
        .lock()
        .await
        .as_ref()
        .unwrap()
        .job_done
        .clone();
    tokio::time::timeout(Duration::from_secs(1), done.wait_for(|done| *done))
        .await
        .unwrap()
        .unwrap();
    // Closing may report the aborted JoinHandle, but must finish and release it.
    tokio::time::timeout(Duration::from_secs(3), service.close())
        .await
        .expect("cleanup hung")
        .ok();
    server.abort();
}
