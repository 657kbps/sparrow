use super::super::session::{Session, Store};
use super::*;
use std::{
    path::{Path, PathBuf},
    sync::atomic::Ordering,
    time::Duration,
};

fn snapshot_path(home: &Path, id: &str) -> PathBuf {
    use sha2::{Digest, Sha256};
    let cwd = std::fs::canonicalize(home).unwrap();
    let hash = format!("{:x}", Sha256::digest(cwd.to_string_lossy().as_bytes()));
    home.join(".local/share/sparrow/sessions")
        .join(&hash[..24])
        .join(format!("{id}.jsonl"))
}

async fn snapshot(home: &Path, service: &Service) -> Session {
    let id = state(service).await.session_id;
    let bytes = tokio::fs::read(snapshot_path(home, &id)).await.unwrap();
    let text = String::from_utf8(bytes).unwrap();
    // The first line is the summary header; the snapshot follows it.
    serde_json::from_str(text.split_once('\n').unwrap().1).unwrap()
}

async fn wait_request(mock: &MockState, count: usize) {
    tokio::time::timeout(Duration::from_secs(3), async {
        while mock.count.load(Ordering::Relaxed) < count {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn prompt_is_saved_before_acknowledgement_even_while_model_hangs() {
    let (home, service, _, server) = fixture("slow", json!({"*":"allow"})).await;
    service
        .call("agent.prompt", json!({"text":"save this immediately"}))
        .await
        .unwrap();
    let saved = snapshot(home.path(), &service).await;
    assert!(state(&service).await.busy);
    assert_eq!(saved.messages[0].role, "user");
    assert_eq!(saved.messages[0].text, "save this immediately");
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn tool_intentions_are_saved_before_permission_waits() {
    let (home, service, mock, server) = fixture("tool", json!({"*":"ask"})).await;
    service
        .call("agent.prompt", json!({"text":"create file"}))
        .await
        .unwrap();
    wait_permission(&service).await;
    let saved = snapshot(home.path(), &service).await;
    assert_eq!(saved.messages.len(), 2);
    assert_eq!(saved.messages[1].calls[0].id, "test-call");
    assert_eq!(saved.messages[1].calls[0].name, "write");
    assert!(saved.messages[1].finished_at.is_some());
    assert!(!home.path().join("created.txt").exists());
    assert_eq!(mock.count.load(Ordering::Relaxed), 1);
    // Recovery adds an interrupted result, never replays the saved intention.
    let recovered = Store::new(home.path(), home.path())
        .load(None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(recovered.messages.len(), 3);
    assert!(recovered.messages[2].is_error);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn running_tool_is_saved_before_its_side_effects() {
    let (home, service, _, server) = fixture("running-tool-checkpoint", json!({"*":"allow"})).await;
    service
        .call("agent.prompt", json!({"text":"run a slow command"}))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while !home.path().join("started.txt").exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    let saved = snapshot(home.path(), &service).await;
    assert!(state(&service).await.busy);
    assert_eq!(saved.messages.len(), 3);
    assert_eq!(saved.messages[2].role, "tool");
    assert_eq!(saved.messages[2].tool_call_id, "test-call");
    assert!(saved.messages[2].finished_at.is_none());
    let recovered = Store::new(home.path(), home.path())
        .load(None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(recovered.messages.len(), 3);
    assert!(recovered.messages[2].is_error);
    assert_eq!(recovered.messages[2].text, "Interrupted tool execution");
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn tool_success_and_failure_are_saved_before_the_next_request() {
    for (mode, is_error) in [("tool-checkpoint", false), ("tool-error-checkpoint", true)] {
        let (home, service, mock, server) = fixture(mode, json!({"*":"allow"})).await;
        service
            .call("agent.prompt", json!({"text":"run tool"}))
            .await
            .unwrap();
        wait_request(&mock, 2).await;
        let saved = snapshot(home.path(), &service).await;
        assert!(state(&service).await.busy, "{mode}");
        assert_eq!(saved.messages.len(), 3, "{mode}");
        let result = &saved.messages[2];
        assert_eq!(result.role, "tool", "{mode}");
        assert_eq!(result.is_error, is_error, "{mode}");
        assert!(result.finished_at.is_some(), "{mode}");
        assert!(!result.text.is_empty(), "{mode}");
        assert_eq!(
            home.path().join("created.txt").exists(),
            !is_error,
            "{mode}"
        );
        service.close().await.unwrap();
        server.abort();
        let _ = server.await;
    }
}

#[tokio::test]
async fn denied_tool_result_is_saved_before_the_next_request() {
    let (home, service, mock, server) = fixture("tool-checkpoint", json!({"*":"ask"})).await;
    service
        .call("agent.prompt", json!({"text":"create file"}))
        .await
        .unwrap();
    let pending = wait_permission(&service).await;
    service
        .call(
            "permission.respond",
            json!({"id":pending.id,"decision":"deny"}),
        )
        .await
        .unwrap();
    wait_request(&mock, 2).await;
    let saved = snapshot(home.path(), &service).await;
    assert!(state(&service).await.busy);
    assert!(saved.messages[2].is_error);
    assert!(saved.messages[2].text.contains("Permission denied by user"));
    assert!(!home.path().join("created.txt").exists());
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn failed_prompt_save_rejects_submission_without_starting_generation() {
    let (home, service, mock, server) = fixture("tool", json!({"*":"allow"})).await;
    let data = home.path().join(".local/share/sparrow");
    tokio::fs::create_dir_all(&data).await.unwrap();
    tokio::fs::write(data.join("sessions"), "not a directory")
        .await
        .unwrap();
    let error = service
        .call("agent.prompt", json!({"text":"create file"}))
        .await
        .err()
        .unwrap();
    assert!(error.to_string().contains("Cannot save session"));
    assert!(!state(&service).await.busy);
    assert!(state(&service).await.items.is_empty());
    assert_eq!(mock.count.load(Ordering::Relaxed), 0);
    assert!(!home.path().join("created.txt").exists());
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn failed_batch_result_save_stops_queued_calls_and_drains_running_calls() {
    let (home, service, mock, server) = fixture("batch-many", json!({"*":"allow"})).await;
    service
        .call(
            "agent.prompt",
            json!({"text":"stop after persistence failure"}),
        )
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if (0..8).all(|index| home.path().join(format!("job-{index}.started")).exists()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    let path = snapshot_path(home.path(), &state(&service).await.session_id);
    tokio::fs::rename(&path, path.with_extension("backup"))
        .await
        .unwrap();
    tokio::fs::create_dir(&path).await.unwrap();
    // Only the first running call can finish naturally; a failed result save
    // must cancel the other seven and never launch calls nine and ten.
    tokio::fs::write(home.path().join("release-0"), "go")
        .await
        .unwrap();
    wait_idle(&service).await;
    let snapshot = state(&service).await;
    assert!(snapshot.error.is_some());
    assert!(!home.path().join("job-8.started").exists());
    assert!(!home.path().join("job-9.started").exists());
    let tools: Vec<_> = snapshot
        .items
        .iter()
        .filter(|item| item.tool_name.is_some())
        .collect();
    assert_eq!(tools.len(), 10);
    assert_eq!(tools[0].output.as_deref(), Some("result-0"));
    for tool in &tools[1..8] {
        assert_eq!(tool.status.as_deref(), Some("error"));
        assert!(
            tool.output
                .as_deref()
                .unwrap()
                .contains("Command cancelled")
        );
    }
    assert_eq!(mock.count.load(Ordering::Relaxed), 1);
    assert!(service.close().await.is_err());
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn failed_tool_checkpoint_stops_execution_and_continuation() {
    for decision in ["allow_once", "deny"] {
        let (home, service, mock, server) = fixture("tool", json!({"*":"ask"})).await;
        service
            .call("agent.prompt", json!({"text":"create file"}))
            .await
            .unwrap();
        let pending = wait_permission(&service).await;
        let path = snapshot_path(home.path(), &state(&service).await.session_id);
        // Make atomic replacement fail without deleting the recoverable snapshot.
        tokio::fs::rename(&path, path.with_extension("backup"))
            .await
            .unwrap();
        tokio::fs::create_dir(&path).await.unwrap();
        service
            .call(
                "permission.respond",
                json!({"id":pending.id,"decision":decision}),
            )
            .await
            .unwrap();
        // An approval can encounter another permission surface; no file mutation
        // occurs until all surfaces have been approved.
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let current = state(&service).await;
                if !current.busy {
                    break;
                }
                if let Some(pending) = current.permission_request {
                    service
                        .call(
                            "permission.respond",
                            json!({"id":pending.id,"decision":decision}),
                        )
                        .await
                        .unwrap();
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        assert!(state(&service).await.error.is_some(), "{decision}");
        assert!(!home.path().join("created.txt").exists(), "{decision}");
        assert_eq!(mock.count.load(Ordering::Relaxed), 1, "{decision}");
        assert!(service.close().await.is_err(), "{decision}");
        server.abort();
        let _ = server.await;
    }
}
