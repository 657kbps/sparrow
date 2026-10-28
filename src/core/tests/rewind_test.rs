use super::*;
use crate::core::session::{Message, Session, Store, WorkspaceChange, item};
use crate::protocol::ItemKind;

fn session() -> Session {
    let models: crate::core::config::Models =
        serde_json::from_str(include_str!("../../../tests/fixtures/models.json")).unwrap();
    let provider = models.providers["deepseek"].clone();
    let selection = crate::core::config::Selection {
        provider: "deepseek".into(),
        model: provider.models[0].clone(),
        thinking: "max".into(),
    };
    Session::new(
        std::path::Path::new("/repo"),
        &selection,
        "instructions".into(),
    )
}

#[test]
fn rewind_to_keeps_earlier_records_and_drops_the_ones_after_the_cut() {
    let mut session = session();
    session.messages = vec![
        Message::user("first".into()),
        Message::assistant(),
        Message::user("second".into()),
        Message::assistant(),
    ]
    .into();
    session.notices = vec![
        (0, item(ItemKind::Notice, "before first".into())),
        (2, item(ItemKind::Notice, "before second".into())),
        (4, item(ItemKind::Notice, "at the end".into())),
    ];
    session.workspace_changes.push(WorkspaceChange {
        at: 2,
        from: "/repo".into(),
        to: "/repo/.worktrees/task".into(),
        baseline: "abc".into(),
    });
    session.rewind_to(2);
    assert_eq!(session.messages.len(), 2);
    // Anchors at the cut sat before the selected message and keep their place.
    assert_eq!(session.notices.len(), 2);
    assert_eq!(session.notices[1].1.text, "before second");
    assert_eq!(session.workspace_changes.len(), 1);
    assert!(
        session
            .notices
            .iter()
            .all(|(at, _)| *at <= session.messages.len())
    );
}

#[test]
fn rewind_to_preserves_current_instructions_at_the_cut() {
    for cut in [0, 2] {
        let mut session = session();
        session.messages = vec![
            Message::user("first".into()),
            Message::assistant(),
            Message::user("second".into()),
            Message::assistant(),
        ]
        .into();
        session.sync_instructions("updated instructions".into());
        session.rewind_to(cut);
        assert_eq!(session.instructions_at(cut), "updated instructions");
        if cut > 0 {
            assert_eq!(session.instructions_at(cut - 1), "instructions");
        }
        assert!(!session.sync_instructions("updated instructions".into()));
        assert_eq!(session.instructions_at(cut), "updated instructions");
        let changes = session.context_changes.len();
        session.rewind_to(cut);
        assert_eq!(session.context_changes.len(), changes);
    }
}

#[tokio::test]
async fn rewind_keeps_reloaded_instructions_in_requests_and_after_resume() {
    let (home, service, mock, server) = fixture("plain", json!({"*":"allow"})).await;
    tokio::fs::write(home.path().join("AGENTS.md"), "original project rules")
        .await
        .unwrap();
    service.call("agent.reload", json!({})).await.unwrap();
    prompt_and_wait(&service, "first question").await;
    prompt_and_wait(&service, "second question").await;
    tokio::fs::write(home.path().join("AGENTS.md"), "updated project rules")
        .await
        .unwrap();
    service.call("agent.reload", json!({})).await.unwrap();
    service
        .call("agent.rewind", json!({"index": 1}))
        .await
        .unwrap();
    let store = Store::new(home.path(), home.path());
    let saved = store.load(None).await.unwrap().unwrap();
    assert!(saved.instructions_at(0).contains("original project rules"));
    assert!(
        saved
            .instructions_at(saved.messages.len())
            .contains("updated project rules")
    );
    // Reloading identical files must not undo the boundary's effective rules.
    service.call("agent.reload", json!({})).await.unwrap();
    prompt_and_wait(&service, "after rewind").await;
    service.close().await.unwrap();
    let resumed = Service::new(home.path().into(), home.path().into()).unwrap();
    resumed
        .call("agent.initialize", json!({"resume": true}))
        .await
        .unwrap();
    prompt_and_wait(&resumed, "after resume").await;
    let requests = mock.requests.lock().await;
    for request in requests.iter().rev().take(2) {
        assert!(
            request["messages"]
                .as_array()
                .unwrap()
                .iter()
                .map(|message| message_text(&message["content"]))
                .any(|text| text.contains("updated project rules"))
        );
    }
    drop(requests);
    resumed.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[test]
fn rewind_to_resets_a_summary_that_would_describe_the_removed_turns() {
    let mut session = session();
    session.messages = vec![
        Message::user("first".into()),
        Message::assistant(),
        Message::user("second".into()),
    ]
    .into();
    session.first_kept = 1;
    session.summary = "summarized history".into();
    session.rewind_to(2);
    // A cut past the boundary keeps the summary for the retained history.
    assert_eq!(session.first_kept, 1);
    assert_eq!(session.summary, "summarized history");
    session.rewind_to(1);
    // The summary covered the removed turns and goes with them.
    assert_eq!(session.first_kept, 0);
    assert_eq!(session.summary, "");
}

#[tokio::test]
async fn rewind_removes_the_selected_message_and_later_turns_from_the_record() {
    let (home, service, mock, server) = fixture("rewind", json!({"*":"allow"})).await;
    prompt_and_wait(&service, "first question").await;
    prompt_and_wait(&service, "second question").await;
    prompt_and_wait(&service, "third question").await;
    // Rewind to before the second message: it and all later turns leave the record.
    service
        .call("agent.rewind", json!({"index": 1}))
        .await
        .unwrap();
    let snapshot = state(&service).await;
    assert_eq!(snapshot.error, None);
    let users: Vec<_> = snapshot
        .items
        .iter()
        .filter(|item| item.kind == ItemKind::User)
        .map(|item| item.text.as_str())
        .collect();
    assert_eq!(users, ["first question"]);
    // The rollback is persisted, so a reload cannot bring the turns back.
    let saved = Store::new(home.path(), home.path())
        .load(None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        saved.messages.iter().filter(|m| m.role == "user").count(),
        1
    );
    // The next turn continues from the rewound history only.
    prompt_and_wait(&service, "ask again").await;
    let requests = mock.requests.lock().await;
    let conversation = requests
        .iter()
        .rfind(|request| request.get("tools").is_some())
        .unwrap();
    let contents: Vec<_> = conversation["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|message| message_text(&message["content"]))
        .collect();
    assert!(contents.iter().any(|text| text.contains("first question")));
    assert!(!contents.iter().any(|text| text.contains("second question")));
    assert!(!contents.iter().any(|text| text.contains("third question")));
    drop(requests);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn rewind_cancels_the_running_turn_and_persists_the_emptied_record() {
    let (home, service, mock, server) = fixture("steer-slow-first", json!({"*":"allow"})).await;
    service
        .call("agent.prompt", json!({"text": "slow task"}))
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while mock.count.load(std::sync::atomic::Ordering::Relaxed) == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert!(state(&service).await.busy);
    // The running turn is what the rewind removes, so it is cancelled first.
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        service.call("agent.rewind", json!({"index": 0})),
    )
    .await
    .unwrap()
    .unwrap();
    wait_idle(&service).await;
    let snapshot = state(&service).await;
    assert_eq!(snapshot.error, None);
    assert!(
        snapshot
            .items
            .iter()
            .all(|item| item.kind != ItemKind::User && item.kind != ItemKind::Assistant)
    );
    // Even an emptied conversation must not leave the old snapshot on disk.
    let saved = Store::new(home.path(), home.path())
        .load(None)
        .await
        .unwrap()
        .unwrap();
    assert!(saved.messages.is_empty());
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn invalid_rewind_does_not_cancel_the_running_turn() {
    let (_home, service, mock, server) = fixture("steer-slow-first", json!({"*":"allow"})).await;
    service
        .call("agent.prompt", json!({"text": "slow task"}))
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while mock.count.load(std::sync::atomic::Ordering::Relaxed) == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    let before = state(&service).await;
    assert!(before.busy);
    let error = service
        .call("agent.rewind", json!({"index": 4}))
        .await
        .err()
        .unwrap();
    assert!(error.to_string().contains("Message not found"));
    let after = state(&service).await;
    assert!(after.busy);
    assert_eq!(after.items, before.items);
    assert_eq!(after.error, None);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn rewind_rejects_an_unknown_user_message_and_keeps_the_record() {
    let (_home, service, _mock, server) = fixture("rewind", json!({"*":"allow"})).await;
    prompt_and_wait(&service, "only question").await;
    assert!(
        service
            .call("agent.rewind", json!({"index": 4}))
            .await
            .is_err()
    );
    let snapshot = state(&service).await;
    assert_eq!(snapshot.error, None);
    assert_eq!(
        snapshot
            .items
            .iter()
            .filter(|item| item.kind == ItemKind::User)
            .count(),
        1
    );
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}
