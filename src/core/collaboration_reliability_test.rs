use super::*;

fn brief() -> Brief {
    Brief {
        goal: "Goal".into(),
        acceptance: "Evidence".into(),
        constraints: String::new(),
        non_goals: String::new(),
        baseline: "commit abc".into(),
        context: String::new(),
    }
}
fn contract() -> Contract {
    Contract {
        title: "Task".into(),
        objective: "Investigate".into(),
        acceptance: "Cite sources".into(),
        inputs: String::new(),
        deliverable: "Report".into(),
        verification: "Parent checks".into(),
        owned_paths: vec![],
        depends_on: vec![],
        visibility: Visibility::Shared,
    }
}
async fn setup() -> (tempfile::TempDir, Arc<Hub>, String) {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().to_string_lossy().into_owned();
    let hub = Hub::new(
        dir.path().join("state/board.json"),
        uuid::Uuid::new_v4().to_string(),
    );
    hub.execute(
        Actor::parent(),
        cwd.clone(),
        Command::Create { brief: brief() },
    )
    .await
    .unwrap();
    (dir, hub, cwd)
}
async fn revision(hub: &Hub) -> u64 {
    hub.summary().await.unwrap().unwrap()["revision"]
        .as_u64()
        .unwrap()
}
async fn create(hub: &Arc<Hub>, cwd: &str, task: Contract) -> String {
    hub.execute(
        Actor::parent(),
        cwd.into(),
        Command::CreateTask {
            expected_revision: revision(hub).await,
            task,
        },
    )
    .await
    .unwrap()["task_id"]
        .as_str()
        .unwrap()
        .into()
}
#[tokio::test]
async fn a_second_live_store_owner_is_rejected_until_the_lease_is_released() {
    let (_dir, first, cwd) = setup().await;
    let second = Hub::new(first.path.clone(), first.session_id.clone());
    assert!(
        second
            .summary()
            .await
            .unwrap_err()
            .to_string()
            .contains("another live Sparrow process")
    );
    first.close().await;
    assert!(second.summary().await.unwrap().is_some());
    assert!(
        first
            .execute(
                Actor::parent(),
                cwd,
                Command::Record {
                    kind: RecordKind::Finding,
                    summary: "Cannot write after close".into(),
                    evidence: vec![],
                    supersedes: None
                }
            )
            .await
            .is_err()
    );
}
#[tokio::test]
async fn failed_persistence_never_publishes_the_candidate_board() {
    let (dir, hub, cwd) = setup().await;
    let revision_before = revision(&hub).await;
    let backup = dir.path().join("backup.json");
    // Obstruct the commit target, not its parent: Windows cannot rename the
    // parent directory while the collaboration lease holds a file open in it.
    tokio::fs::rename(&hub.path, &backup).await.unwrap();
    tokio::fs::create_dir(&hub.path).await.unwrap();
    let result = hub
        .execute(
            Actor::parent(),
            cwd.clone(),
            Command::Record {
                kind: RecordKind::Decision,
                summary: "UNCOMMITTED_DECISION".into(),
                evidence: vec![],
                supersedes: None,
            },
        )
        .await;
    assert!(result.is_err());
    assert_eq!(revision(&hub).await, revision_before);
    assert!(
        !hub.summary()
            .await
            .unwrap()
            .unwrap()
            .to_string()
            .contains("UNCOMMITTED_DECISION")
    );
    let stored = tokio::fs::read(&backup).await.unwrap();
    assert!(
        !String::from_utf8(stored)
            .unwrap()
            .contains("UNCOMMITTED_DECISION")
    );
    tokio::fs::remove_dir(&hub.path).await.unwrap();
    tokio::fs::rename(backup, &hub.path).await.unwrap();
    hub.execute(
        Actor::parent(),
        cwd,
        Command::Record {
            kind: RecordKind::Finding,
            summary: "Subsequent write works".into(),
            evidence: vec![],
            supersedes: None,
        },
    )
    .await
    .unwrap();
}
#[tokio::test]
async fn caller_cancellation_does_not_abandon_a_started_transaction() {
    let (_dir, hub, cwd) = setup().await;
    let (started, observed) = tokio::sync::oneshot::channel();
    let mut changes = hub.subscribe();
    let transaction_hub = hub.clone();
    let caller = tokio::spawn(async move {
        transaction_hub
            .transact(move |slot| {
                slot.as_mut().unwrap().push(
                    &Actor::parent(),
                    None,
                    None,
                    "finding",
                    "COMMIT_AFTER_CALLER_ABORT".into(),
                    vec![],
                    None,
                )?;
                let _ = started.send(());
                Ok(json!({}))
            })
            .await
    });
    observed.await.unwrap();
    caller.abort();
    let _ = caller.await;
    tokio::time::timeout(std::time::Duration::from_secs(5), changes.changed())
        .await
        .unwrap()
        .unwrap();
    let record = hub
        .execute(
            Actor::parent(),
            cwd,
            Command::Sync {
                since: 0,
                offset: 0,
                limit: 32,
                wait_ms: 0,
            },
        )
        .await
        .unwrap();
    assert!(record.to_string().contains("COMMIT_AFTER_CALLER_ABORT"));
    let disk: Board = serde_json::from_slice(&tokio::fs::read(&hub.path).await.unwrap()).unwrap();
    assert_eq!(disk.revision, record["revision"].as_u64().unwrap());
}
#[test]
fn ownership_compares_future_paths_without_changing_execution_permissions() {
    let root = tempfile::tempdir().unwrap();
    assert_eq!(
        ownership_root(&root.path().join("missing/../new/file")).unwrap(),
        std::fs::canonicalize(root.path()).unwrap().join("new/file")
    );
    let execution_path =
        super::super::permissions::canonical(&root.path().join("missing/../new/file"));
    #[cfg(not(windows))]
    assert!(execution_path.is_err());
    // Win32 resolves missing/.. lexically before filesystem lookup. The
    // execution boundary must match that native behavior, not Unix traversal.
    #[cfg(windows)]
    assert_eq!(
        execution_path.unwrap(),
        root.path().canonicalize().unwrap().join("new/file")
    );
}

#[cfg(unix)]
#[test]
fn ownership_resolves_links_before_removing_parent_segments() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::create_dir(outside.path().join("child")).unwrap();
    std::os::unix::fs::symlink(outside.path().join("child"), root.path().join("link")).unwrap();
    assert_eq!(
        ownership_root(&root.path().join("link/missing/../../new")).unwrap(),
        std::fs::canonicalize(outside.path()).unwrap().join("new")
    );
}

#[tokio::test]
async fn overlapping_paths_cannot_be_assigned_to_live_workers() {
    let (_dir, hub, cwd) = setup().await;
    let mut a = contract();
    a.owned_paths.push("src".into());
    let first = create(&hub, &cwd, a).await;
    let mut b = contract();
    b.owned_paths.push("src/../src/lib.rs".into());
    let second = create(&hub, &cwd, b).await;
    let owner = uuid::Uuid::new_v4().to_string();
    let binding = hub.bind(first, owner.clone(), cwd.clone()).await.unwrap();
    assert!(
        hub.bind(
            second.clone(),
            uuid::Uuid::new_v4().to_string(),
            cwd.clone()
        )
        .await
        .is_err()
    );
    hub.revoke(
        Actor {
            id: owner,
            binding: Some(binding),
        },
        "closed",
    )
    .await
    .unwrap();
    hub.bind(second, uuid::Uuid::new_v4().to_string(), cwd)
        .await
        .unwrap();
}
#[tokio::test]
async fn brief_changes_reject_outdated_updates_and_outdated_acceptance() {
    let (_dir, hub, cwd) = setup().await;
    let id = create(&hub, &cwd, contract()).await;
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
        Actor::parent(),
        cwd.clone(),
        Command::ReviseBrief {
            expected_revision: revision(&hub).await,
            brief: brief(),
        },
    )
    .await
    .unwrap();
    let update = |brief_revision| Command::Update {
        task_id: id.clone(),
        attempt_id: binding.attempt_id.clone(),
        task_revision: 1,
        brief_revision,
        status: WorkerStatus::Submitted,
        summary: "Inspected".into(),
        evidence: vec!["src/lib.rs:1".into()],
    };
    assert!(
        hub.execute(actor.clone(), cwd.clone(), update(1))
            .await
            .is_err()
    );
    hub.execute(actor, cwd.clone(), update(2)).await.unwrap();
    hub.execute(
        Actor::parent(),
        cwd.clone(),
        Command::ReviseBrief {
            expected_revision: revision(&hub).await,
            brief: brief(),
        },
    )
    .await
    .unwrap();
    assert!(
        hub.execute(
            Actor::parent(),
            cwd,
            Command::Accept {
                expected_revision: revision(&hub).await,
                task_revision: None,
                brief_revision: None,
                task_id: id,
                reason: "Cannot accept obsolete assumptions".into()
            }
        )
        .await
        .is_err()
    );
}
#[tokio::test]
async fn rewound_history_requires_explicit_brief_reconfirmation() {
    let (_dir, hub, cwd) = setup().await;
    let id = create(&hub, &cwd, contract()).await;
    hub.suspend_for_rewind().await.unwrap();
    assert!(hub.summary().await.unwrap().unwrap()["requires_brief_refresh"] == true);
    assert!(
        hub.bind(id.clone(), uuid::Uuid::new_v4().to_string(), cwd.clone())
            .await
            .is_err()
    );
    hub.execute(
        Actor::parent(),
        cwd.clone(),
        Command::ReviseBrief {
            expected_revision: revision(&hub).await,
            brief: brief(),
        },
    )
    .await
    .unwrap();
    hub.bind(id, uuid::Uuid::new_v4().to_string(), cwd)
        .await
        .unwrap();
}
#[tokio::test]
async fn maximal_task_pages_always_leave_room_for_history_progress() {
    let (_dir, hub, _cwd) = setup().await;
    let mut board = hub.state.lock().await.board.clone().unwrap();
    board.brief.context = "\u{1}".repeat(1900);
    board.brief.validate().unwrap();
    let ids = (0..MAX_TASKS)
        .map(|_| uuid::Uuid::new_v4().to_string())
        .collect::<Vec<_>>();
    for (index, id) in ids.iter().enumerate() {
        let mut c = contract();
        c.title = format!("T{}", "\u{1}".repeat(198));
        c.depends_on = ids.iter().take(index.min(32)).cloned().collect();
        board.tasks.insert(
            id.clone(),
            Task {
                id: id.clone(),
                revision: 1,
                contract: c,
                status: Status::Pending,
                owner: None,
                attempt_id: None,
                result: String::new(),
                evidence: vec![],
                result_brief_revision: None,
                wakeups: 0,
                messages: 0,
            },
        );
    }
    for _ in 0..3 {
        board
            .push(
                &Actor::parent(),
                None,
                None,
                "finding",
                "\u{1}".repeat(1950),
                vec![],
                None,
            )
            .unwrap();
    }
    let mut cursor = 0;
    let mut offset = 0;
    let mut seen = BTreeSet::new();
    loop {
        let page = board
            .snapshot(&Actor::parent(), cursor, offset, 32)
            .unwrap();
        assert!(serde_json::to_vec(&page).unwrap().len() <= PAGE_BYTES);
        let next = page["next_cursor"].as_u64().unwrap();
        if cursor < board.events.last().unwrap().seq {
            assert!(next > cursor);
        }
        cursor = next;
        for task in page["tasks"].as_array().unwrap() {
            assert!(seen.insert(task["id"].as_str().unwrap().to_owned()));
        }
        let Some(next) = page["next_offset"].as_u64() else {
            break;
        };
        assert!(next as usize > offset);
        offset = next as usize;
    }
    assert_eq!(seen.len(), MAX_TASKS);
    assert_eq!(cursor, board.events.last().unwrap().seq);
}

#[tokio::test]
async fn invalid_persisted_capabilities_are_rejected_without_rewriting_evidence() {
    let (_dir, hub, cwd) = setup().await;
    let id = create(&hub, &cwd, contract()).await;
    hub.bind(id.clone(), uuid::Uuid::new_v4().to_string(), cwd)
        .await
        .unwrap();
    let path = hub.path.clone();
    let session_id = hub.session_id.clone();
    hub.close().await;
    let mut board: Board = serde_json::from_slice(&tokio::fs::read(&path).await.unwrap()).unwrap();
    board.tasks.get_mut(&id).unwrap().attempt_id = Some("forged-attempt".into());
    let bytes = serde_json::to_vec(&board).unwrap();
    tokio::fs::write(&path, &bytes).await.unwrap();
    let restored = Hub::new(path.clone(), session_id);
    let error = restored.summary().await.unwrap_err();
    assert!(error.to_string().contains("Invalid collaboration store"));
    assert_eq!(tokio::fs::read(path).await.unwrap(), bytes);
}

#[cfg(unix)]
#[tokio::test]
async fn snapshots_and_lease_files_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let (_dir, hub, _cwd) = setup().await;
    for path in [&hub.path, &hub.path.with_extension("lock")] {
        assert_eq!(
            tokio::fs::metadata(path)
                .await
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
}
