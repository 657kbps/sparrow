//! Opt-in reproducible long-history probe; not a wall-clock CI assertion.
use super::*;

#[tokio::test]
#[ignore = "local long-history performance probe; run explicitly with --ignored --nocapture"]
async fn long_history_projection_and_checkpoint_probe() {
    let home = crate::core::test_support::configured_home();
    let (config, models) = crate::core::config::load(home.path()).await.unwrap();
    let mut session = Session::new(
        home.path(),
        &models.default_selection(&config).unwrap(),
        String::new(),
    );
    for index in 0..1600 {
        let mut message = Message::user(format!("{index:08}{}", "x".repeat(4088)));
        if index % 2 != 0 {
            message.role = "assistant".into();
        }
        message.finished_at = Some(now());
        session.messages.push(message);
        if index % 2 == 0 {
            session
                .notices
                .push((index, item(ItemKind::Notice, "Worked for".into())));
        }
    }
    let store = Store::new(home.path(), home.path());
    let mut full_projection = Vec::new();
    let mut incremental_projection = Vec::new();
    let mut base_persistence = Vec::new();
    let mut wal_persistence = Vec::new();

    // Measure initial base compaction and full projection.
    let started = std::time::Instant::now();
    store.save(&session).await.unwrap();
    base_persistence.push(started.elapsed().as_micros());

    let started = std::time::Instant::now();
    let (mut rev, patch, items) = std::hint::black_box(session.projected(&[], None));
    full_projection.push(started.elapsed().as_micros());
    assert_eq!(patch, None);
    assert_eq!(items.len(), 2400);

    // Measure steady-state incremental tail projection + WAL delta append across 7 steps.
    session.messages.push(Message {
        role: "assistant".into(),
        text: "streaming-0".into(),
        started_at: now(),
        ..Message::default()
    });
    for sample in 0..7 {
        let last = session.messages.len() - 1;
        session.messages[last]
            .text
            .push_str(&format!(" chunk-{sample:04}"));
        let started = std::time::Instant::now();
        let (next_rev, next_patch, delta) = std::hint::black_box(session.projected(&[], Some(rev)));
        incremental_projection.push(started.elapsed().as_micros());
        assert!(next_patch.is_some());
        assert_eq!(delta.len(), 1);
        rev = next_rev;

        let started = std::time::Instant::now();
        store.save(&session).await.unwrap();
        wal_persistence.push(started.elapsed().as_micros());
    }
    incremental_projection.sort_unstable();
    wal_persistence.sort_unstable();
    eprintln!(
        "long_history_probe messages=1601 text_bytes=6553600 notices=800 samples=7 full_projection_us={} base_checkpoint_us={} incremental_projection_us_p50={} incremental_projection_us_max={} wal_checkpoint_us_p50={} wal_checkpoint_us_max={}",
        full_projection[0],
        base_persistence[0],
        incremental_projection[3],
        incremental_projection[6],
        wal_persistence[3],
        wal_persistence[6],
    );
    assert_eq!(
        store
            .load(Some(&session.id))
            .await
            .unwrap()
            .unwrap()
            .messages
            .len(),
        1601
    );
}
