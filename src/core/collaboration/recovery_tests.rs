//! Cold recovery must retain its transaction/lease even when a reader vanishes,
//! and full older snapshots must remain inspectable without reviving execution.
use super::*;
use std::time::Duration;

async fn running_board() -> (tempfile::TempDir, Arc<Hub>, String, Actor) {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().to_string_lossy().into_owned();
    let hub = Hub::new(
        dir.path().join("state/board.json"),
        uuid::Uuid::new_v4().to_string(),
    );
    hub.execute(
        Actor::parent(),
        cwd.clone(),
        Command::Create {
            brief: Brief {
                goal: "Inspect recovery".into(),
                acceptance: "Preserve evidence".into(),
                constraints: String::new(),
                non_goals: String::new(),
                baseline: "commit abc".into(),
                context: String::new(),
            },
        },
    )
    .await
    .unwrap();
    let id = hub
        .execute(
            Actor::parent(),
            cwd.clone(),
            Command::CreateTask {
                expected_revision: 1,
                task: Contract {
                    title: "Recovery task".into(),
                    objective: "Inspect".into(),
                    acceptance: "Cite".into(),
                    inputs: String::new(),
                    deliverable: "Report".into(),
                    verification: "Parent verifies".into(),
                    owned_paths: vec![],
                    depends_on: vec![],
                    visibility: Visibility::Shared,
                },
            },
        )
        .await
        .unwrap()["task_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let owner = uuid::Uuid::new_v4().to_string();
    let binding = hub
        .bind(id.clone(), owner.clone(), cwd.clone())
        .await
        .unwrap();
    let actor = Actor {
        id: owner,
        binding: Some(binding.clone()),
    };
    hub.execute(
        actor.clone(),
        cwd.clone(),
        Command::Update {
            task_id: id,
            attempt_id: binding.attempt_id,
            task_revision: 1,
            brief_revision: 1,
            status: WorkerStatus::Running,
            summary: "PRESERVED_RECOVERY_EVIDENCE".into(),
            evidence: vec!["src/core/collaboration.rs:1".into()],
        },
    )
    .await
    .unwrap();
    (dir, hub, cwd, actor)
}

fn recovery_gate(
    hub: &Hub,
) -> (
    tokio::sync::oneshot::Receiver<()>,
    tokio::sync::oneshot::Sender<()>,
) {
    let (started, observed) = tokio::sync::oneshot::channel();
    let (resume, released) = tokio::sync::oneshot::channel();
    *hub.recovery_gate.lock().unwrap() = Some(RecoveryGate {
        started,
        resume: released,
    });
    (observed, resume)
}

fn record(summary: &str) -> Command {
    Command::Record {
        kind: RecordKind::Finding,
        summary: summary.into(),
        evidence: vec![],
        supersedes: None,
    }
}

#[tokio::test]
async fn cancelled_recovery_reader_retains_lock_until_commit_and_publication() {
    let (_dir, first, cwd, _actor) = running_board().await;
    first.close().await;
    let restored = Hub::new(first.path.clone(), first.session_id.clone());
    let (started, resume) = recovery_gate(&restored);
    let reader_hub = restored.clone();
    let reader = tokio::spawn(async move { reader_hub.summary().await });
    tokio::time::timeout(Duration::from_secs(5), started)
        .await
        .unwrap()
        .unwrap();
    reader.abort();
    let _ = reader.await;
    assert!(restored.state.try_lock().is_err());

    let writer_hub = restored.clone();
    let mut writer = tokio::spawn(async move {
        writer_hub
            .execute(Actor::parent(), cwd, record("ACKNOWLEDGED_AFTER_RECOVERY"))
            .await
    });
    assert!(
        tokio::time::timeout(Duration::from_millis(30), &mut writer)
            .await
            .is_err()
    );
    resume.send(()).unwrap();
    let acknowledged = tokio::time::timeout(Duration::from_secs(5), writer)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let disk: Board = serde_json::from_slice(&tokio::fs::read(&first.path).await.unwrap()).unwrap();
    assert_eq!(disk.revision, acknowledged["revision"].as_u64().unwrap());
    assert!(
        disk.events
            .iter()
            .any(|event| event.summary == "ACKNOWLEDGED_AFTER_RECOVERY")
    );
    assert_eq!(
        disk.events
            .iter()
            .filter(|event| event.kind == "recovered")
            .count(),
        1
    );
    assert_eq!(
        restored.summary().await.unwrap().unwrap()["revision"],
        disk.revision
    );
    assert!(disk.tasks.values().all(|task| task.attempt_id.is_none()));
}

#[tokio::test]
async fn close_cannot_release_lease_while_abandoned_recovery_is_committing() {
    let (_dir, first, _cwd, _actor) = running_board().await;
    first.close().await;
    let restored = Hub::new(first.path.clone(), first.session_id.clone());
    let (started, resume) = recovery_gate(&restored);
    let reader_hub = restored.clone();
    let reader = tokio::spawn(async move { reader_hub.summary().await });
    tokio::time::timeout(Duration::from_secs(5), started)
        .await
        .unwrap()
        .unwrap();
    reader.abort();
    let _ = reader.await;
    let closing_hub = restored.clone();
    let mut closing = tokio::spawn(async move { closing_hub.close().await });
    assert!(
        tokio::time::timeout(Duration::from_millis(30), &mut closing)
            .await
            .is_err()
    );
    let other = Hub::new(first.path.clone(), first.session_id.clone());
    assert!(
        other
            .summary()
            .await
            .unwrap_err()
            .to_string()
            .contains("another live Sparrow process")
    );
    resume.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), closing)
        .await
        .unwrap()
        .unwrap();
    assert!(other.summary().await.unwrap().is_some());
}

// Build valid legacy snapshots without thousands of fsyncs. The final brief
// padding is small and stays within its own encoded size limit.
fn pad_board(mut board: Board, target: usize) -> Board {
    let mut bytes = serde_json::to_vec(&board).unwrap().len();
    while bytes + 4600 < target {
        board
            .push(
                &Actor::parent(),
                None,
                None,
                "finding",
                "x".repeat(4096),
                vec![],
                None,
            )
            .unwrap();
        bytes += serde_json::to_vec(board.events.last().unwrap())
            .unwrap()
            .len()
            + 1;
    }
    board.brief.context.push_str(&"x".repeat(target - bytes));
    board.validate().unwrap();
    assert_eq!(serde_json::to_vec(&board).unwrap().len(), target);
    board
}
async fn install(hub: &Hub, board: Board) {
    hub.persist(&board).await.unwrap();
    hub.state.lock().await.board = Some(board);
}

async fn assert_read_only_evidence(hub: &Arc<Hub>, cwd: &str, actor: &Actor) {
    let summary = hub.summary().await.unwrap().unwrap();
    assert_eq!(summary["read_only"], true);
    assert!(
        summary["read_only_reason"]
            .as_str()
            .unwrap()
            .contains("capacity")
    );
    let binding = actor.binding.as_ref().unwrap();
    let task = hub
        .execute(
            Actor::parent(),
            cwd.into(),
            Command::GetTask {
                task_id: binding.task_id.clone(),
            },
        )
        .await
        .unwrap();
    assert_eq!(task["read_only"], true);
    assert_eq!(task["task"]["status"], "interrupted");
    assert_eq!(task["task"]["attempt_id"], Value::Null);
    assert_eq!(task["task"]["result"], "PRESERVED_RECOVERY_EVIDENCE");
    let page = hub
        .execute(
            Actor::parent(),
            cwd.into(),
            Command::Sync {
                since: 0,
                offset: 0,
                limit: 16,
                wait_ms: 0,
            },
        )
        .await
        .unwrap();
    assert_eq!(page["read_only"], true);
    assert!(!page["events"].as_array().unwrap().is_empty());
    assert!(hub.check_worker(actor, false).await.is_err());
    assert!(!hub.wake(actor.clone(), 0).await.unwrap());
    assert!(
        hub.execute(Actor::parent(), cwd.into(), record("MUST_NOT_COMMIT"))
            .await
            .unwrap_err()
            .to_string()
            .contains("read-only")
    );
    assert!(
        hub.bind(
            binding.task_id.clone(),
            uuid::Uuid::new_v4().to_string(),
            cwd.into()
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn full_legacy_snapshot_recovers_read_only_without_overwriting_evidence() {
    let (_dir, hub, cwd, actor) = running_board().await;
    let board = hub.state.lock().await.board.clone().unwrap();
    install(&hub, pad_board(board, MAX_BYTES - 16)).await;
    let bytes = tokio::fs::read(&hub.path).await.unwrap();
    hub.close().await;
    let restored = Hub::new(hub.path.clone(), hub.session_id.clone());
    assert_read_only_evidence(&restored, &cwd, &actor).await;
    assert_eq!(tokio::fs::read(&hub.path).await.unwrap(), bytes);
    restored.close().await;
    let again = Hub::new(hub.path.clone(), hub.session_id.clone());
    assert_read_only_evidence(&again, &cwd, &actor).await;
    assert_eq!(tokio::fs::read(&hub.path).await.unwrap(), bytes);
}

#[tokio::test]
async fn full_legacy_event_ledger_remains_readable_with_revoked_attempts() {
    let (_dir, hub, cwd, actor) = running_board().await;
    let mut board = hub.state.lock().await.board.clone().unwrap();
    while board.events.len() < MAX_EVENTS + LIFECYCLE_EVENTS {
        board
            .push(
                &Actor::parent(),
                None,
                None,
                "worker_idle",
                "Idle".into(),
                vec![],
                None,
            )
            .unwrap();
    }
    board.validate().unwrap();
    install(&hub, board).await;
    let bytes = tokio::fs::read(&hub.path).await.unwrap();
    hub.close().await;
    let restored = Hub::new(hub.path.clone(), hub.session_id.clone());
    assert_read_only_evidence(&restored, &cwd, &actor).await;
    assert_eq!(tokio::fs::read(&hub.path).await.unwrap(), bytes);
}

#[tokio::test]
async fn ordinary_writes_reserve_bytes_for_lifecycle_and_cold_recovery() {
    let (_dir, hub, cwd, actor) = running_board().await;
    let board = hub.state.lock().await.board.clone().unwrap();
    install(&hub, pad_board(board, ORDINARY_MAX_BYTES - 16)).await;
    let before = tokio::fs::read(&hub.path).await.unwrap();
    let revision = hub.summary().await.unwrap().unwrap()["revision"].clone();
    assert!(
        hub.execute(
            Actor::parent(),
            cwd.clone(),
            record("ORDINARY_RECORD_AT_CAPACITY")
        )
        .await
        .is_err()
    );
    assert_eq!(hub.summary().await.unwrap().unwrap()["revision"], revision);
    assert_eq!(tokio::fs::read(&hub.path).await.unwrap(), before);
    // Idle lifecycle records preserve the attempt, exercising a real recovery
    // write after using the otherwise unavailable lifecycle byte reserve.
    hub.finish(actor.clone(), false, None).await.unwrap();
    assert!(tokio::fs::metadata(&hub.path).await.unwrap().len() > ORDINARY_MAX_BYTES as u64);
    hub.close().await;
    let restored = Hub::new(hub.path.clone(), hub.session_id.clone());
    let summary = restored.summary().await.unwrap().unwrap();
    assert!(summary.get("read_only").is_none());
    let task = restored
        .execute(
            Actor::parent(),
            cwd,
            Command::GetTask {
                task_id: actor.binding.unwrap().task_id,
            },
        )
        .await
        .unwrap();
    assert_eq!(task["task"]["status"], "interrupted");
    let disk: Board = serde_json::from_slice(&tokio::fs::read(&hub.path).await.unwrap()).unwrap();
    assert_eq!(disk.events.last().unwrap().kind, "recovered");
    assert!(tokio::fs::metadata(&hub.path).await.unwrap().len() <= MAX_BYTES as u64);
}

#[tokio::test]
async fn lifecycle_writes_cannot_consume_the_final_recovery_byte_reserve() {
    let (_dir, hub, _cwd, actor) = running_board().await;
    let board = hub.state.lock().await.board.clone().unwrap();
    install(&hub, pad_board(board, LIFECYCLE_MAX_BYTES - 16)).await;
    let before = tokio::fs::read(&hub.path).await.unwrap();
    assert!(hub.finish(actor, false, None).await.is_err());
    assert_eq!(tokio::fs::read(&hub.path).await.unwrap(), before);
    hub.close().await;
    let restored = Hub::new(hub.path.clone(), hub.session_id.clone());
    let summary = restored.summary().await.unwrap().unwrap();
    assert!(summary.get("read_only").is_none());
    assert_eq!(summary["tasks"][0]["status"], "interrupted");
}

#[tokio::test]
async fn lifecycle_writes_reserve_the_final_recovery_event() {
    let (_dir, hub, _cwd, actor) = running_board().await;
    let mut board = hub.state.lock().await.board.clone().unwrap();
    while board.events.len() < MAX_EVENTS + LIFECYCLE_EVENTS - 1 {
        board
            .push(
                &Actor::parent(),
                None,
                None,
                "worker_idle",
                "Idle".into(),
                vec![],
                None,
            )
            .unwrap();
    }
    board.validate().unwrap();
    install(&hub, board).await;
    let before = tokio::fs::read(&hub.path).await.unwrap();
    assert!(hub.finish(actor, false, None).await.is_err());
    assert_eq!(tokio::fs::read(&hub.path).await.unwrap(), before);
    hub.close().await;
    let restored = Hub::new(hub.path.clone(), hub.session_id.clone());
    let summary = restored.summary().await.unwrap().unwrap();
    assert!(summary.get("read_only").is_none());
    assert_eq!(summary["tasks"][0]["status"], "interrupted");
    assert_eq!(summary["events"], MAX_EVENTS + LIFECYCLE_EVENTS);
}
