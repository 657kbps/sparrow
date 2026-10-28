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
async fn malformed_call_ids_abort_the_batch_before_approval_or_side_effects() {
    for mode in ["batch-duplicate-id", "batch-empty-id"] {
        let (home, service, mock, server) = fixture(mode, json!({"*":"allow"})).await;
        service
            .call("agent.prompt", json!({"text":"invalid IDs"}))
            .await
            .unwrap();
        wait_idle(&service).await;
        let snapshot = state(&service).await;
        assert!(snapshot.error.as_deref().unwrap().contains("ID"));
        assert!(snapshot.permission_request.is_none());
        assert!(!home.path().join("first.txt").exists());
        assert!(!home.path().join("second.txt").exists());
        assert_eq!(mock.count.load(std::sync::atomic::Ordering::Relaxed), 1);
        service.close().await.unwrap();
        server.abort();
        let _ = server.await;
    }
}

#[tokio::test]
async fn same_file_calls_follow_input_order_across_new_file_aliases() {
    let (home, service, mock, server) = fixture("batch-file-order", json!({"*":"allow"})).await;
    #[cfg(unix)]
    std::os::unix::fs::symlink(home.path(), home.path().join("alias")).unwrap();
    service
        .call("agent.prompt", json!({"text":"write edit read write"}))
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
    assert_eq!(tools.len(), 4);
    assert!(
        tools
            .iter()
            .all(|tool| tool.status.as_deref() == Some("success"))
    );
    assert_eq!(tools[2].output.as_deref(), Some("two"));
    assert_eq!(
        tokio::fs::read_to_string(home.path().join("shared.txt"))
            .await
            .unwrap(),
        "last"
    );
    let requests = mock.requests.lock().await;
    let results: Vec<_> = requests[1]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "tool")
        .map(|message| message["tool_call_id"].clone())
        .collect();
    assert_eq!(
        results,
        vec![
            json!("write-first"),
            json!("edit-second"),
            json!("read-third"),
            json!("write-last")
        ]
    );
    drop(requests);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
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

#[cfg(unix)]
#[tokio::test]
async fn outside_write_target_is_rechecked_after_approval_waits() {
    // OS temp is a writable sandbox root, so use test-owned directories outside
    // both the session workspace and the temp tree as escape targets.
    let outside = tempfile::Builder::new()
        .prefix("sparrow-sandbox-escape-")
        .tempdir_in(std::env::current_dir().unwrap())
        .unwrap();
    let replacement = tempfile::Builder::new()
        .prefix("sparrow-sandbox-replacement-")
        .tempdir_in(std::env::current_dir().unwrap())
        .unwrap();
    let (home, service, _, server) = fixture("batch-stale-target", json!({"*":"allow"})).await;
    // Start outside the workspace so the write itself needs one-call approval.
    std::os::unix::fs::symlink(outside.path(), home.path().join("link")).unwrap();
    service
        .call("agent.prompt", json!({"text":"change an approved target"}))
        .await
        .unwrap();
    let pending = wait_permission(&service).await;
    assert_eq!(pending.tool, "write");
    tokio::fs::rename(home.path().join("link"), home.path().join("old-link"))
        .await
        .unwrap();
    std::os::unix::fs::symlink(replacement.path(), home.path().join("link")).unwrap();
    service
        .call(
            "permission.respond",
            json!({"id":pending.id,"decision":"allow_once"}),
        )
        .await
        .unwrap();
    // The original approval named a different outside target, so the retarget
    // must be approved again instead of silently reusing the first grant.
    let renewed = wait_permission(&service).await;
    assert_eq!(renewed.tool, "write");
    assert_ne!(renewed.id, pending.id);
    service
        .call(
            "permission.respond",
            json!({"id":renewed.id,"decision":"deny"}),
        )
        .await
        .unwrap();
    wait_idle(&service).await;
    assert!(!outside.path().join("new.txt").exists());
    assert!(!replacement.path().join("new.txt").exists());
    let snapshot = state(&service).await;
    assert_eq!(snapshot.error, None);
    let tool = snapshot
        .items
        .iter()
        .find(|item| item.tool_name.as_deref() == Some("write"))
        .unwrap();
    assert_eq!(tool.status.as_deref(), Some("error"));
    assert!(
        tool.output
            .as_deref()
            .unwrap()
            .contains("Permission denied")
    );
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[cfg(unix)]
#[tokio::test]
async fn permissions_are_rechecked_after_waiting_for_the_file_lock() {
    let outside = tempfile::tempdir().unwrap();
    let (home, service, _, server) = fixture(
        "batch-file-queue",
        json!({
            "*":"allow"
        }),
    )
    .await;
    tokio::fs::create_dir(home.path().join("local"))
        .await
        .unwrap();
    std::os::unix::fs::symlink("local", home.path().join("link")).unwrap();
    let cancel = tokio_util::sync::CancellationToken::new();
    let guard = super::super::tools::lock_file(&home.path().join("local/new.txt"), &cancel)
        .await
        .unwrap();
    service
        .call("agent.prompt", json!({"text":"queue then change target"}))
        .await
        .unwrap();
    let mut changes = service.subscribe();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if state(&service)
                .await
                .items
                .iter()
                .any(|item| item.status.as_deref() == Some("running") && item.tool_name.is_some())
            {
                break;
            }
            changes.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    tokio::fs::rename(home.path().join("link"), home.path().join("old-link"))
        .await
        .unwrap();
    std::os::unix::fs::symlink(outside.path(), home.path().join("link")).unwrap();
    drop(guard);
    wait_idle(&service).await;
    assert!(!outside.path().join("new.txt").exists());
    let snapshot = state(&service).await;
    let tool = snapshot
        .items
        .iter()
        .find(|item| item.tool_name.is_some())
        .unwrap();
    assert_eq!(tool.status.as_deref(), Some("error"));
    assert!(
        tool.output
            .as_deref()
            .unwrap()
            .contains("changed before execution")
    );
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn blocked_file_access_does_not_block_other_files_but_keeps_their_order() {
    let (home, service, _, server) = fixture("batch-independent-files", json!({"*":"allow"})).await;
    tokio::fs::write(home.path().join("left.txt"), "left")
        .await
        .unwrap();
    let cancel = tokio_util::sync::CancellationToken::new();
    let guard = super::super::tools::lock_file(&home.path().join("left.txt"), &cancel)
        .await
        .unwrap();
    service
        .call("agent.prompt", json!({"text":"parallel files"}))
        .await
        .unwrap();
    let mut changes = service.subscribe();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let snapshot = state(&service).await;
            let tools: Vec<_> = snapshot
                .items
                .iter()
                .filter(|item| item.tool_name.is_some())
                .collect();
            if tools.len() == 3 && tools[2].status.as_deref() == Some("success") {
                assert_eq!(tools[0].status.as_deref(), Some("running"));
                assert_eq!(tools[1].status.as_deref(), Some("success"));
                break;
            }
            changes.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    assert_eq!(
        tokio::fs::read_to_string(home.path().join("right.txt"))
            .await
            .unwrap(),
        "done"
    );
    drop(guard);
    wait_idle(&service).await;
    assert_eq!(state(&service).await.error, None);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn opaque_host_calls_and_file_calls_are_separated_by_ordered_barriers() {
    let (home, service, _, server) = fixture("batch-host-barrier", json!({"*":"allow"})).await;
    service
        .call("agent.prompt", json!({"text":"host file host"}))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(15), async {
        while !home.path().join("host.started").exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert!(!home.path().join("from-bash.txt").exists());
    tokio::fs::write(home.path().join("release-host"), "go")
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
    assert!(
        tools
            .iter()
            .all(|tool| tool.status.as_deref() == Some("success"))
    );
    assert_eq!(tools[1].output.as_deref(), Some("created"));
    assert_eq!(tools[2].output.as_deref(), Some("last"));
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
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
            .contains("Path is empty")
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
