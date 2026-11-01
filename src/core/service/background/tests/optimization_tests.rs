//! Runtime capacity and malformed argument regressions.
use super::*;

#[tokio::test]
async fn complete_malformed_arguments_get_bounded_feedback_without_running_peers() {
    for prompt in ["malformed-batch", "malformed-always", "malformed-mixed"] {
        let (home, service, requests, server) = fixture(json!({"*":"allow"})).await;
        service
            .call("agent.prompt", json!({"text":prompt}))
            .await
            .unwrap();
        until(async || !service.state().await.unwrap().busy).await;
        let state = service.state().await.unwrap();
        assert!(!home.path().join("malformed-peer-must-not-run").exists());
        let requests = requests.lock().await;
        if prompt != "malformed-batch" {
            assert!(state.error.is_some());
            assert_eq!(
                requests.len(),
                3,
                "malformed repair must stop at two followups"
            );
        } else {
            assert!(state.error.is_none(), "{:?}", state.error);
            assert_eq!(requests.len(), 2);
            assert!(
                requests[1]
                    .to_string()
                    .contains("No tools in this batch were executed")
            );
        }
        drop(requests);
        service.close().await.unwrap();
        server.abort();
    }
}

#[test]
fn completed_shells_release_capacity_but_retention_remains_bounded() {
    let tasks = Tasks::default();
    for index in 0..MAX_RETAINED_SHELLS + 32 {
        tasks
            .insert(
                index.to_string(),
                Arc::new(Task {
                    name: String::new(),
                    description: String::new(),
                    cancel: CancellationToken::new(),
                    result: watch::channel(Some(Arc::new(ToolOutput::text("done".into())))).1,
                    job: Mutex::new(None),
                }),
            )
            .unwrap();
    }
    assert_eq!(tasks.0.lock().unwrap().len(), MAX_RETAINED_SHELLS);
    let evicted = tasks.1.lock().unwrap().front().unwrap().clone();
    assert!(
        tasks
            .get(&evicted)
            .err()
            .unwrap()
            .to_string()
            .contains("evicted")
    );
    for index in 0..MAX_TASKS {
        tasks
            .insert(
                format!("running-{index}"),
                Arc::new(Task {
                    name: String::new(),
                    description: String::new(),
                    cancel: CancellationToken::new(),
                    result: watch::channel(None).1,
                    job: Mutex::new(None),
                }),
            )
            .unwrap();
    }
    let extra = Arc::new(Task {
        name: String::new(),
        description: String::new(),
        cancel: CancellationToken::new(),
        result: watch::channel(None).1,
        job: Mutex::new(None),
    });
    assert!(tasks.insert("overflow".into(), extra).is_err());
    assert_eq!(tasks.0.lock().unwrap().len(), MAX_RETAINED_SHELLS);
}
