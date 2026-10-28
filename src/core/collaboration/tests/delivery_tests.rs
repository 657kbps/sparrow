use super::*;

#[tokio::test]
async fn cursor_ahead_resynchronizes_reads_without_granting_an_attempt() {
    let (_dir, hub, cwd) = setup().await;
    let id = task(&hub, &cwd, contract("worker")).await;
    let actor = worker(&hub, &cwd, &id).await;
    let before = revision(&hub).await;
    let result = hub
        .execute(
            actor.clone(),
            cwd,
            Command::Sync {
                since: u64::MAX,
                offset: 0,
                limit: 8,
                wait_ms: 0,
            },
        )
        .await
        .unwrap();
    assert_eq!(result["cursor_reset"]["reason"], "cursor_ahead");
    assert!(result["next_cursor"].as_u64().unwrap() < u64::MAX);
    assert_eq!(revision(&hub).await, before);
    let delivery = hub.delivery(&actor, u64::MAX, 1).await.unwrap().unwrap();
    assert_eq!(delivery["cursor_reset"]["reason"], "cursor_ahead");
    assert!(delivery["cursor"].as_u64().unwrap() < u64::MAX);
}

fn persisted(payload: &Value) -> String {
    format!("Source: sparrow_collaboration\n{payload}")
}

#[tokio::test]
async fn invisible_traffic_does_not_repeat_a_durable_brief() {
    let (_dir, hub, cwd) = setup().await;
    let mut independent = contract("independent review");
    independent.visibility = Visibility::Independent;
    let id = task(&hub, &cwd, independent).await;
    let actor = worker(&hub, &cwd, &id).await;
    let first = hub.delivery(&actor, 0, 0).await.unwrap().unwrap();
    let cursor = first["cursor"].as_u64().unwrap();
    let previous = persisted(&first);
    task(&hub, &cwd, contract("unrelated task")).await;
    assert!(
        hub.delivery_with_context(&actor, cursor, 1, Some(&previous))
            .await
            .unwrap()
            .is_none()
    );
    // Failure to persist the first delivery must not advance any hidden cursor.
    let retry = hub.delivery(&actor, 0, 0).await.unwrap().unwrap();
    assert_eq!(retry["task"]["id"], id);
    assert_eq!(retry["brief"], first["brief"]);
}

#[tokio::test]
async fn changed_brief_is_delivered_until_its_checkpoint_succeeds() {
    let (_dir, hub, cwd) = setup().await;
    let id = task(&hub, &cwd, contract("worker")).await;
    let actor = worker(&hub, &cwd, &id).await;
    let first = hub.delivery(&actor, 0, 0).await.unwrap().unwrap();
    let cursor = first["cursor"].as_u64().unwrap();
    let previous = persisted(&first);
    let mut changed = brief();
    changed.constraints = "New reviewed constraint".into();
    hub.execute(
        Actor::parent(),
        cwd,
        Command::ReviseBrief {
            expected_revision: revision(&hub).await,
            brief: changed,
        },
    )
    .await
    .unwrap();
    for _ in 0..2 {
        let next = hub
            .delivery_with_context(&actor, cursor, 1, Some(&previous))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(next["brief"]["constraints"], "New reviewed constraint");
        assert_eq!(next["brief_revision"], 2);
    }
}
