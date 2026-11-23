//! Turn lifecycle as transports observe it: the advisory event stream and the
//! authoritative job status.
use super::*;
use crate::core::{
    JobState, config,
    session::{Message, Session, Store, now},
};

#[tokio::test]
async fn a_long_transcript_is_not_replayed_onto_the_event_stream() {
    let (home, service, _, server) = fixture("normal", json!({"*":"allow"})).await;
    // Arrange: resume a conversation larger than the event channel buffer.
    let (config, models) = config::load(home.path()).await.unwrap();
    let selection = models.default_selection(&config).unwrap();
    let mut saved = Session::new(home.path(), &selection, String::new());
    for index in 0..1200 {
        saved
            .messages
            .push(Message::user(format!("message {index}")));
        saved.messages.push(Message {
            text: "ok".into(),
            finished_at: Some(now()),
            ..Message::assistant()
        });
    }
    let store = Store::new(home.path(), home.path());
    store.save(&saved).await.unwrap();
    service
        .call("session.resume", json!({"id":saved.id}))
        .await
        .unwrap();
    let mut events = service.subscribe_events();

    // Act
    service
        .call("agent.prompt", json!({"text":"continue"}))
        .await
        .unwrap();
    let mut job = service.job_state().await.unwrap();
    let state = job
        .wait_for(|state| matches!(state, JobState::Finished(_)))
        .await
        .unwrap();
    let outcome = match &*state {
        JobState::Finished(outcome) => outcome.clone(),
        JobState::Idle | JobState::Running => panic!("the turn must report an outcome"),
    };
    drop(state);

    // Assert: the turn streams only its own updates. The final transcript is
    // reconciled from session state, never replayed through the bounded channel.
    let (mut forwarded, mut lagged) = (0, 0);
    loop {
        match events.try_recv() {
            Ok(_) => forwarded += 1,
            Err(tokio::sync::broadcast::error::TryRecvError::Lagged(skipped)) => lagged += skipped,
            Err(tokio::sync::broadcast::error::TryRecvError::Empty) => break,
            Err(tokio::sync::broadcast::error::TryRecvError::Closed) => break,
        }
    }
    assert_eq!(lagged, 0, "the turn overflowed the event stream");
    assert!(
        forwarded < 32,
        "the turn streamed {forwarded} transcript events for a 2400-message session"
    );
    assert_eq!(outcome.error, None);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}
