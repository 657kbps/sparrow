use super::*;
use std::{path::Path, time::Duration};

async fn wait_started(root: &Path, count: usize) {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if (0..count).all(|index| root.join(format!("job-{index}.started")).exists()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

async fn release_jobs(root: &Path) {
    for index in 0..10 {
        tokio::fs::write(root.join(format!("release-{index}")), "go")
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn malformed_call_ids_abort_the_batch_before_side_effects() {
    for mode in ["batch-duplicate-id", "batch-empty-id"] {
        let (home, service, mock, server) = fixture(mode, json!({"*":"allow"})).await;
        service
            .call("agent.prompt", json!({"text":"invalid IDs"}))
            .await
            .unwrap();
        wait_idle(&service).await;
        let snapshot = state(&service).await;
        assert!(snapshot.error.as_deref().unwrap().contains("ID"));
        assert!(!home.path().join("first.txt").exists());
        assert!(!home.path().join("second.txt").exists());
        assert_eq!(mock.count.load(std::sync::atomic::Ordering::Relaxed), 1);
        service.close().await.unwrap();
        server.abort();
        let _ = server.await;
    }
}

#[tokio::test]
async fn fast_result_is_persisted_while_earlier_call_is_still_running() {
    let (home, service, mock, server) = fixture("batch-out-of-order", json!({"*":"allow"})).await;
    service
        .call("agent.prompt", json!({"text":"finish backwards"}))
        .await
        .unwrap();
    let mut changes = service.subscribe();
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let snapshot = state(&service).await;
            let tools: Vec<_> = snapshot
                .items
                .iter()
                .filter(|item| item.tool_name.is_some())
                .collect();
            if tools.len() == 2 && tools[1].status.as_deref() == Some("success") {
                assert_eq!(tools[0].status.as_deref(), Some("running"));
                assert_eq!(tools[1].output.as_deref(), Some("fast-result"));
                break;
            }
            changes.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    let saved = super::super::session::Store::new(home.path(), home.path())
        .load(None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(saved.messages[2].tool_call_id, "slow");
    assert_eq!(saved.messages[3].tool_call_id, "fast");
    assert_eq!(saved.messages[3].text, "fast-result");
    assert!(!saved.messages[3].is_error);
    tokio::fs::write(home.path().join("release-a"), "go")
        .await
        .unwrap();
    wait_idle(&service).await;
    let snapshot = state(&service).await;
    assert_eq!(snapshot.error, None);
    let tools: Vec<_> = snapshot
        .items
        .iter()
        .filter(|item| item.tool_name.is_some())
        .collect();
    assert_eq!(tools[0].output.as_deref(), Some("slow-result"));
    assert_eq!(tools[1].output.as_deref(), Some("fast-result"));
    let requests = mock.requests.lock().await;
    let results: Vec<_> = requests[1]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "tool")
        .map(|message| (message["tool_call_id"].clone(), message["content"].clone()))
        .collect();
    assert_eq!(
        results,
        vec![
            (json!("slow"), json!("slow-result")),
            (json!("fast"), json!("fast-result"))
        ]
    );
    drop(requests);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn batches_larger_than_the_limit_bound_execution_and_remain_cancellable() {
    for cancel in [false, true] {
        let (home, service, _, server) = fixture("batch-many", json!({"*":"allow"})).await;
        service
            .call("agent.prompt", json!({"text":"ten jobs"}))
            .await
            .unwrap();
        wait_started(home.path(), 8).await;
        assert!(!home.path().join("job-8.started").exists());
        assert!(!home.path().join("job-9.started").exists());
        if cancel {
            tokio::time::timeout(
                Duration::from_secs(5),
                service.call("agent.cancel", json!({})),
            )
            .await
            .unwrap()
            .unwrap();
            wait_idle(&service).await;
            assert!(!home.path().join("job-8.started").exists());
            assert!(!home.path().join("job-9.started").exists());
            assert!(!state(&service).await.busy);
        } else {
            release_jobs(home.path()).await;
            wait_idle(&service).await;
            let snapshot = state(&service).await;
            assert_eq!(snapshot.error, None);
            let tools: Vec<_> = snapshot
                .items
                .iter()
                .filter(|item| item.tool_name.is_some())
                .collect();
            assert_eq!(tools.len(), 10);
            for (index, tool) in tools.iter().enumerate() {
                assert_eq!(tool.status.as_deref(), Some("success"));
                assert_eq!(
                    tool.output.as_deref(),
                    Some(format!("result-{index}").as_str())
                );
            }
        }
        service.close().await.unwrap();
        server.abort();
        let _ = server.await;
    }
}

#[tokio::test]
async fn rejected_calls_keep_their_own_result_and_do_not_block_independent_calls() {
    let (home, service, _, server) = fixture("batch-mixed-errors", json!({"*":"allow"})).await;
    service
        .call("agent.prompt", json!({"text":"one invalid call"}))
        .await
        .unwrap();
    wait_idle(&service).await;
    let snapshot = state(&service).await;
    assert_eq!(snapshot.error, None);
    let tools: Vec<_> = snapshot
        .items
        .iter()
        .filter(|item| item.tool_name.is_some())
        .collect();
    assert_eq!(tools.len(), 2);
    assert_eq!(tools[0].status.as_deref(), Some("error"));
    assert!(
        tools[0]
            .output
            .as_deref()
            .unwrap()
            .contains("Invalid bash parameters")
    );
    assert_eq!(tools[1].status.as_deref(), Some("success"));
    assert_eq!(
        tokio::fs::read_to_string(home.path().join("valid.txt"))
            .await
            .unwrap(),
        "valid"
    );
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}
