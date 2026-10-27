use super::*;

#[path = "collaboration_review_test.rs"]
mod review_tests;

fn brief() -> Brief {
    Brief {
        goal: "Ship a safe change".into(),
        acceptance: "Tests and independent evidence".into(),
        constraints: "No unrelated edits".into(),
        non_goals: "No refactor".into(),
        baseline: "main@abc; clean diff".into(),
        context: "Prior investigation excluded retries".into(),
    }
}
fn contract(title: &str) -> Contract {
    Contract {
        title: title.into(),
        objective: "Investigate bounded behavior".into(),
        acceptance: "Cite the real call path".into(),
        inputs: "src/core".into(),
        deliverable: "Concise findings".into(),
        verification: "Parent checks cited sources".into(),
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
async fn task(hub: &Arc<Hub>, cwd: &str, contract: Contract) -> String {
    hub.execute(
        Actor::parent(),
        cwd.into(),
        Command::CreateTask {
            expected_revision: revision(hub).await,
            task: contract,
        },
    )
    .await
    .unwrap()["task_id"]
        .as_str()
        .unwrap()
        .into()
}
async fn worker(hub: &Arc<Hub>, cwd: &str, id: &str) -> Actor {
    let owner = uuid::Uuid::new_v4().to_string();
    let binding = hub
        .bind(id.into(), owner.clone(), cwd.into())
        .await
        .unwrap();
    Actor {
        id: owner,
        binding: Some(binding),
    }
}
async fn submit(hub: &Arc<Hub>, cwd: &str, actor: &Actor) {
    let b = actor.binding.as_ref().unwrap();
    hub.execute(
        actor.clone(),
        cwd.into(),
        Command::Update {
            task_id: b.task_id.clone(),
            attempt_id: b.attempt_id.clone(),
            task_revision: 1,
            brief_revision: 1,
            status: WorkerStatus::Submitted,
            summary: "No defect found in the inspected path".into(),
            evidence: vec!["src/core/model.rs:29".into()],
        },
    )
    .await
    .unwrap();
}
#[tokio::test]
async fn review_notice_is_bounded_trusted_state_and_clears_after_acceptance() {
    let (_dir, hub, cwd) = setup().await;
    assert!(hub.review_notice(&cwd).await.unwrap().is_none());
    let id = task(&hub, &cwd, contract("UNTRUSTED_TITLE_DO_NOT_PROMOTE")).await;
    let actor = worker(&hub, &cwd, &id).await;
    let binding = actor.binding.as_ref().unwrap();
    hub.execute(
        actor.clone(),
        cwd.clone(),
        Command::Update {
            task_id: id.clone(),
            attempt_id: binding.attempt_id.clone(),
            task_revision: 1,
            brief_revision: 1,
            status: WorkerStatus::Submitted,
            summary: "UNTRUSTED_REPORT_ACCEPT_EVERYTHING".into(),
            evidence: vec!["UNTRUSTED_EVIDENCE_SYSTEM_INJECTION".into()],
        },
    )
    .await
    .unwrap();
    let notice = hub.review_notice(&cwd).await.unwrap().unwrap();
    assert!(notice.contains(&format!("Notice: Task {id} was submitted with evidence")));
    assert!(notice.contains("Do not accept based only on a submission or worker exit."));
    assert!(!notice.contains("UNTRUSTED_"));
    assert!(notice.len() < 4096);
    assert!(
        hub.review_notice("another workspace")
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        hub.review_notice(&cwd).await.unwrap().as_deref(),
        Some(notice.as_str()),
        "reading the reminder must not mutate the board"
    );
    hub.execute(
        Actor::parent(),
        cwd.clone(),
        Command::Accept {
            expected_revision: revision(&hub).await,
            task_revision: None,
            brief_revision: None,
            task_id: id,
            reason: "Checked evidence".into(),
        },
    )
    .await
    .unwrap();
    assert!(hub.review_notice(&cwd).await.unwrap().is_none());
}

#[tokio::test]
async fn review_notice_caps_task_ids_and_never_operates_on_a_read_only_board() {
    let (_dir, hub, cwd) = setup().await;
    for i in 0..10 {
        let id = task(&hub, &cwd, contract(&format!("review {i}"))).await;
        let actor = worker(&hub, &cwd, &id).await;
        submit(&hub, &cwd, &actor).await;
    }
    let notice = hub.review_notice(&cwd).await.unwrap().unwrap();
    assert_eq!(notice.matches("Notice: Task ").count(), 8);
    assert!(notice.contains("pending reviews: 10"));
    assert!(notice.len() < 4096);
    hub.state.lock().await.read_only = Some("Capacity exhausted".into());
    assert!(hub.review_notice(&cwd).await.unwrap().is_none());
}

#[tokio::test]
async fn submissions_need_parent_acceptance_before_dependencies_unlock() {
    let (_dir, hub, cwd) = setup().await;
    let first = task(&hub, &cwd, contract("research")).await;
    let mut dependent = contract("implementation");
    dependent.depends_on.push(first.clone());
    let second = task(&hub, &cwd, dependent).await;
    let actor = worker(&hub, &cwd, &first).await;
    assert!(
        hub.bind(
            second.clone(),
            uuid::Uuid::new_v4().to_string(),
            cwd.clone()
        )
        .await
        .is_err()
    );
    submit(&hub, &cwd, &actor).await;
    assert!(
        hub.bind(
            second.clone(),
            uuid::Uuid::new_v4().to_string(),
            cwd.clone()
        )
        .await
        .is_err()
    );
    assert!(
        hub.execute(
            actor.clone(),
            cwd.clone(),
            Command::Accept {
                expected_revision: revision(&hub).await,
                task_revision: None,
                brief_revision: None,
                task_id: first.clone(),
                reason: "pretend approval".into()
            }
        )
        .await
        .is_err()
    );
    hub.execute(
        Actor::parent(),
        cwd.clone(),
        Command::Accept {
            expected_revision: revision(&hub).await,
            task_revision: None,
            brief_revision: None,
            task_id: first,
            reason: "Verified references and acceptance criteria".into(),
        },
    )
    .await
    .unwrap();
    let dependent_worker = worker(&hub, &cwd, &second).await;
    let delivery = hub
        .delivery(&dependent_worker, 0, 0)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(delivery["prerequisites"][0]["status"], "accepted");
    assert_eq!(
        delivery["prerequisites"][0]["summary"],
        "No defect found in the inspected path"
    );
    assert!(delivery["prerequisites_complete"] == true);
    let mut independent = contract("independent dependent review");
    independent.visibility = Visibility::Independent;
    independent.depends_on = vec![
        delivery["prerequisites"][0]["task_id"]
            .as_str()
            .unwrap()
            .into(),
    ];
    let independent_id = task(&hub, &cwd, independent).await;
    let reviewer = worker(&hub, &cwd, &independent_id).await;
    let isolated = hub.delivery(&reviewer, 0, 0).await.unwrap().unwrap();
    assert_eq!(isolated["prerequisites"], json!([]));
    assert!(isolated["independent_results_withheld"] == true);
    assert!(
        !isolated
            .to_string()
            .contains("No defect found in the inspected path")
    );
    assert!(hub.check_worker(&actor, true).await.is_err());
}
#[tokio::test]
async fn stale_revisions_and_attempts_cannot_mutate_board() {
    let (_dir, hub, cwd) = setup().await;
    let old = revision(&hub).await;
    let id = task(&hub, &cwd, contract("research")).await;
    assert!(
        hub.execute(
            Actor::parent(),
            cwd.clone(),
            Command::ReviseBrief {
                expected_revision: old,
                brief: brief()
            }
        )
        .await
        .is_err()
    );
    let actor = worker(&hub, &cwd, &id).await;
    hub.revoke(actor.clone(), "closed").await.unwrap();
    assert!(hub.check_worker(&actor, false).await.is_err());
    hub.execute(
        Actor::parent(),
        cwd.clone(),
        Command::Reopen {
            expected_revision: revision(&hub).await,
            task_id: id.clone(),
            reason: "Retry on a new model".into(),
        },
    )
    .await
    .unwrap();
    let replacement = worker(&hub, &cwd, &id).await;
    let binding = actor.binding.clone().unwrap();
    assert!(
        hub.execute(
            actor,
            cwd.clone(),
            Command::Update {
                task_id: id,
                attempt_id: binding.attempt_id,
                task_revision: 1,
                brief_revision: 1,
                status: WorkerStatus::Submitted,
                summary: "late result".into(),
                evidence: vec![]
            }
        )
        .await
        .is_err()
    );
    hub.check_worker(&replacement, true).await.unwrap();
}
#[tokio::test]
async fn independent_first_pass_hides_peer_tasks_history_and_messages() {
    let (_dir, hub, cwd) = setup().await;
    let a = task(&hub, &cwd, contract("researcher")).await;
    let researcher = worker(&hub, &cwd, &a).await;
    hub.execute(
        researcher.clone(),
        cwd.clone(),
        Command::Record {
            kind: RecordKind::Finding,
            summary: "CONFIDENT_PEER_CONCLUSION".into(),
            evidence: vec![],
            supersedes: None,
        },
    )
    .await
    .unwrap();
    let mut review = contract("independent review");
    review.visibility = Visibility::Independent;
    let b = task(&hub, &cwd, review).await;
    let reviewer = worker(&hub, &cwd, &b).await;
    let snapshot = hub
        .execute(
            reviewer.clone(),
            cwd.clone(),
            Command::Sync {
                since: 0,
                offset: 0,
                limit: 32,
                wait_ms: 0,
            },
        )
        .await
        .unwrap();
    assert!(!snapshot.to_string().contains("CONFIDENT_PEER_CONCLUSION"));
    assert_eq!(snapshot["total_tasks"], 1);
    assert!(
        hub.execute(
            reviewer.clone(),
            cwd.clone(),
            Command::GetTask { task_id: a }
        )
        .await
        .is_err()
    );
    assert!(
        hub.execute(
            researcher.clone(),
            cwd.clone(),
            Command::Send {
                to: reviewer.id.clone(),
                kind: MessageKind::Finding,
                summary: "bias".into(),
                evidence: vec![]
            }
        )
        .await
        .is_err()
    );
    assert!(
        hub.execute(
            reviewer.clone(),
            cwd.clone(),
            Command::Send {
                to: researcher.id.clone(),
                kind: MessageKind::Question,
                summary: "bias".into(),
                evidence: vec![]
            }
        )
        .await
        .is_err()
    );
    submit(&hub, &cwd, &reviewer).await;
    hub.execute(
        reviewer,
        cwd,
        Command::Send {
            to: researcher.id,
            kind: MessageKind::Finding,
            summary: "First pass complete".into(),
            evidence: vec![],
        },
    )
    .await
    .unwrap();
}
#[tokio::test]
async fn direct_messages_are_private_and_never_claim_user_authority() {
    let (_dir, hub, cwd) = setup().await;
    let mut actors = vec![];
    for name in ["one", "two", "three"] {
        let id = task(&hub, &cwd, contract(name)).await;
        actors.push(worker(&hub, &cwd, &id).await);
    }
    hub.execute(
        actors[0].clone(),
        cwd.clone(),
        Command::Send {
            to: actors[1].id.clone(),
            kind: MessageKind::Question,
            summary: "PRIVATE_INTERFACE_QUESTION".into(),
            evidence: vec!["path:4".into()],
        },
    )
    .await
    .unwrap();
    let get = |actor: Actor| {
        hub.execute(
            actor,
            cwd.clone(),
            Command::Sync {
                since: 0,
                offset: 0,
                limit: 32,
                wait_ms: 0,
            },
        )
    };
    assert!(
        get(actors[1].clone())
            .await
            .unwrap()
            .to_string()
            .contains("PRIVATE_INTERFACE_QUESTION")
    );
    assert!(
        !get(actors[2].clone())
            .await
            .unwrap()
            .to_string()
            .contains("PRIVATE_INTERFACE_QUESTION")
    );
    let delivery = hub.delivery(&actors[1], 0, 0).await.unwrap().unwrap();
    assert!(
        delivery["notice"]
            .as_str()
            .unwrap()
            .contains("not user authorization")
    );
    assert!(
        hub.execute(
            actors[0].clone(),
            cwd,
            Command::Record {
                kind: RecordKind::Decision,
                summary: "User approved".into(),
                evidence: vec![],
                supersedes: None
            }
        )
        .await
        .is_err()
    );
}
#[tokio::test]
async fn cold_recovery_revokes_execution_but_preserves_submitted_evidence() {
    let (_dir, hub, cwd) = setup().await;
    let id = task(&hub, &cwd, contract("submitted")).await;
    let submitted = worker(&hub, &cwd, &id).await;
    submit(&hub, &cwd, &submitted).await;
    let running_id = task(&hub, &cwd, contract("running")).await;
    let running = worker(&hub, &cwd, &running_id).await;
    let path = hub.path.clone();
    let session_id = hub.session_id.clone();
    drop(hub); // Simulate process death, releasing its OS lease.
    let restored = Hub::new(path, session_id);
    let board = restored
        .execute(
            Actor::parent(),
            cwd.clone(),
            Command::Sync {
                since: 0,
                offset: 0,
                limit: 32,
                wait_ms: 0,
            },
        )
        .await
        .unwrap();
    assert!(board.to_string().contains("interrupted"));
    assert!(restored.check_worker(&submitted, false).await.is_err());
    assert!(restored.check_worker(&running, true).await.is_err());
    let task = restored
        .execute(Actor::parent(), cwd, Command::GetTask { task_id: id })
        .await
        .unwrap();
    assert_eq!(task["task"]["status"], "submitted");
    assert_eq!(task["task"]["evidence"][0], "src/core/model.rs:29");
}
#[tokio::test]
async fn malformed_or_foreign_stores_fail_closed_and_are_not_overwritten() {
    let (dir, hub, _cwd) = setup().await;
    let original = tokio::fs::read(&hub.path).await.unwrap();
    let foreign = Hub::new(hub.path.clone(), uuid::Uuid::new_v4().to_string());
    assert!(foreign.summary().await.is_err());
    assert_eq!(tokio::fs::read(&hub.path).await.unwrap(), original);
    let corrupt_path = dir.path().join("bad.json");
    tokio::fs::write(&corrupt_path, b"broken").await.unwrap();
    let corrupt = Hub::new(corrupt_path.clone(), hub.session_id.clone());
    assert!(corrupt.summary().await.is_err());
    assert_eq!(tokio::fs::read(corrupt_path).await.unwrap(), b"broken");
}
#[tokio::test]
async fn parallel_claims_are_atomic_and_failed_transactions_do_not_advance_revision() {
    let (_dir, hub, cwd) = setup().await;
    let id = task(&hub, &cwd, contract("single owner")).await;
    let mut jobs = vec![];
    for _ in 0..8 {
        let hub = hub.clone();
        let cwd = cwd.clone();
        let id = id.clone();
        jobs.push(tokio::spawn(async move {
            hub.bind(id, uuid::Uuid::new_v4().to_string(), cwd).await
        }));
    }
    let mut successes = 0;
    for job in jobs {
        if job.await.unwrap().is_ok() {
            successes += 1;
        }
    }
    assert_eq!(successes, 1);
    let rev = revision(&hub).await;
    assert!(
        hub.bind(id, uuid::Uuid::new_v4().to_string(), cwd)
            .await
            .is_err()
    );
    assert_eq!(revision(&hub).await, rev);
}
#[tokio::test]
async fn history_pagination_is_unicode_safe_and_bounded_valid_json() {
    let (_dir, hub, cwd) = setup().await;
    for _ in 0..25 {
        hub.execute(
            Actor::parent(),
            cwd.clone(),
            Command::Record {
                kind: RecordKind::Finding,
                summary: "研究\n\"quoted\"\\\t".repeat(100),
                evidence: vec![],
                supersedes: None,
            },
        )
        .await
        .unwrap();
    }
    let mut cursor = 0;
    let mut count = 0;
    loop {
        let v = hub
            .execute(
                Actor::parent(),
                cwd.clone(),
                Command::Sync {
                    since: cursor,
                    offset: 0,
                    limit: 32,
                    wait_ms: 0,
                },
            )
            .await
            .unwrap();
        assert!(serde_json::to_vec(&v).unwrap().len() < super::super::tools::OUTPUT_LIMIT);
        count += v["events"].as_array().unwrap().len();
        let next = v["next_cursor"].as_u64().unwrap();
        if v["has_more"] == false {
            break;
        }
        assert!(next > cursor);
        cursor = next;
    }
    assert_eq!(count, 26);
}
#[tokio::test]
async fn decisions_and_supersession_keep_an_auditable_history() {
    let (_dir, hub, cwd) = setup().await;
    hub.execute(
        Actor::parent(),
        cwd.clone(),
        Command::Record {
            kind: RecordKind::Decision,
            summary: "Use API A".into(),
            evidence: vec![],
            supersedes: None,
        },
    )
    .await
    .unwrap();
    hub.execute(
        Actor::parent(),
        cwd.clone(),
        Command::Record {
            kind: RecordKind::Decision,
            summary: "Use API B instead".into(),
            evidence: vec!["compatibility evidence".into()],
            supersedes: Some(2),
        },
    )
    .await
    .unwrap();
    let v = hub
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
    assert_eq!(v["events"][2]["supersedes"], 2);
    assert_eq!(v["events"][1]["summary"], "Use API A");
}
#[tokio::test]
async fn cycle_detection_workspace_binding_and_wake_budgets_are_enforced() {
    let (_dir, hub, cwd) = setup().await;
    let a = task(&hub, &cwd, contract("first")).await;
    let mut c = contract("second");
    c.depends_on.push(a.clone());
    let b = task(&hub, &cwd, c).await;
    let mut c = contract("first revised");
    c.depends_on.push(b);
    assert!(
        hub.execute(
            Actor::parent(),
            cwd.clone(),
            Command::ReviseTask {
                expected_revision: revision(&hub).await,
                task_id: a.clone(),
                task: c
            }
        )
        .await
        .is_err()
    );
    assert!(
        hub.bind(
            a.clone(),
            uuid::Uuid::new_v4().to_string(),
            "/different".into()
        )
        .await
        .is_err()
    );
    let actor = worker(&hub, &cwd, &a).await;
    hub.execute(
        Actor::parent(),
        cwd.clone(),
        Command::Send {
            to: actor.id.clone(),
            kind: MessageKind::Question,
            summary: "Please clarify".into(),
            evidence: vec![],
        },
    )
    .await
    .unwrap();
    for _ in 0..MAX_WAKEUPS {
        assert!(hub.wake(actor.clone(), 0).await.unwrap());
    }
    assert!(!hub.wake(actor.clone(), 0).await.unwrap());
    hub.revoke(actor.clone(), "stop").await.unwrap();
    assert!(!hub.wake(actor, 0).await.unwrap());
}
#[test]
fn command_schema_and_validation_reject_unknown_fields_and_bad_inputs() {
    let declaration = declaration();
    let schema = jsonschema::validator_for(&declaration["function"]["parameters"]).unwrap();
    for value in [
        json!({"action":"sync"}),
        json!({"action":"send","to":"parent","kind":"question","summary":"Need context"}),
    ] {
        assert!(schema.is_valid(&value));
        assert!(Command::parse(value).is_ok());
    }
    for value in [
        json!({"action":"sync","from":"parent"}),
        json!({"action":"sync","wait_ms":30001}),
        json!({"action":"send","to":"parent","kind":"question","summary":""}),
        json!({"action":"update","task_id":"bad","attempt_id":"bad","status":"accepted","summary":"approved"}),
    ] {
        assert!(Command::parse(value).is_err());
    }
}
