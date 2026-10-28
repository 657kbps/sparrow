use super::*;
use std::time::Duration;

#[tokio::test]
async fn steer_cancels_pending_model_and_sends_new_prompt_in_the_same_session() {
    let (_home, service, mock, server) = fixture("steer-slow-first", json!({"*":"allow"})).await;
    let session_id = state(&service).await.session_id;
    service
        .call("agent.prompt", json!({"text":"old task"}))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while mock.count.load(std::sync::atomic::Ordering::Relaxed) == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    // Invalid steering input must not cancel the current task.
    assert!(
        service
            .call("agent.steer", json!({"text":" "}))
            .await
            .is_err()
    );
    assert!(state(&service).await.busy);
    tokio::time::timeout(
        Duration::from_secs(3),
        service.call("agent.steer", json!({"text":"new task"})),
    )
    .await
    .unwrap()
    .unwrap();
    wait_idle(&service).await;
    let snapshot = state(&service).await;
    assert_eq!(snapshot.session_id, session_id);
    assert_eq!(snapshot.error, None);
    let users: Vec<_> = snapshot
        .items
        .iter()
        .filter(|item| item.kind == crate::protocol::ItemKind::User)
        .collect();
    assert_eq!(users.len(), 2);
    assert_eq!(users[0].text, "old task");
    assert_eq!(users[1].text, "new task");
    let requests = mock.requests.lock().await;
    assert_eq!(requests.len(), 2);
    assert_eq!(
        message_text(&requests[1]["messages"].as_array().unwrap().last().unwrap()["content"])
            .lines()
            .last()
            .unwrap(),
        "new task"
    );
    drop(requests);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn steer_cancels_tool_batch_repairs_history_and_does_not_start_waiting_tools() {
    let (home, service, mock, server) = fixture("batch-many", json!({"*":"allow"})).await;
    service
        .call("agent.prompt", json!({"text":"ten jobs"}))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(15), async {
        while !(0..8).all(|index| home.path().join(format!("job-{index}.started")).exists()) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    tokio::time::timeout(
        Duration::from_secs(3),
        service.call("agent.steer", json!({"text":"stop tools and answer"})),
    )
    .await
    .unwrap()
    .unwrap();
    wait_idle(&service).await;
    assert!(!home.path().join("job-8.started").exists());
    assert!(!home.path().join("job-9.started").exists());
    let snapshot = state(&service).await;
    assert_eq!(snapshot.error, None);
    assert!(
        snapshot
            .items
            .iter()
            .filter(|item| item.tool_name.is_some())
            .all(|item| item.finished_at.is_some())
    );
    let requests = mock.requests.lock().await;
    let messages = requests[1]["messages"].as_array().unwrap();
    assert_eq!(
        messages
            .iter()
            .filter(|message| message["role"] == "tool")
            .count(),
        10
    );
    assert_eq!(messages.last().unwrap()["content"], "stop tools and answer");
    drop(requests);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn steer_cancels_permission_wait_and_rejects_stale_permission_replies() {
    let (home, service, _, server) = fixture("tool", json!({"*":"ask"})).await;
    service
        .call("agent.prompt", json!({"text":"old task"}))
        .await
        .unwrap();
    let request = wait_permission(&service).await;
    tokio::time::timeout(
        Duration::from_secs(3),
        service.call("agent.steer", json!({"text":"answer instead"})),
    )
    .await
    .unwrap()
    .unwrap();
    wait_idle(&service).await;
    assert!(state(&service).await.permission_request.is_none());
    assert!(!home.path().join("created.txt").exists());
    assert!(
        service
            .call(
                "permission.respond",
                json!({"id":request.id,"decision":"allow_once"})
            )
            .await
            .is_err()
    );
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}
