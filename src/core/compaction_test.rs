use super::*;
use crate::core::{
    config,
    model::ContextEstimate,
    session::{Message, Session, Store, now},
};

#[tokio::test]
async fn automatic_compaction_and_output_budget_use_measured_input_after_resume() {
    for (total_tokens, should_compact) in [(313_966, false), (367_700, true)] {
        let (home, service, mock, server) = fixture("normal", json!({"*":"allow"})).await;
        service.close().await.unwrap();
        let (mut config, mut models) = config::load(home.path()).await.unwrap();
        config.compaction.reserve_tokens = 16_384;
        config.compaction.keep_recent_tokens = 20_000;
        let model = &mut models.providers.get_mut("test").unwrap().models[0];
        model.context_window = 384_000;
        model.max_tokens = 100_000;
        model
            .compat
            .requires_reasoning_content_on_assistant_messages = Some(true);
        for (file, value) in [
            ("config.json", serde_json::to_value(&config).unwrap()),
            ("models.json", serde_json::to_value(&models).unwrap()),
        ] {
            tokio::fs::write(
                home.path().join(".config/sparrow").join(file),
                serde_json::to_vec(&value).unwrap(),
            )
            .await
            .unwrap();
        }
        let selection = models.default_selection(&config).unwrap();
        let provider = &models.providers["test"];
        let mut saved = Session::new(home.path(), &selection, String::new());
        saved.messages.push(Message::user("code".repeat(275_000)));
        let mut usage = ContextEstimate::new(&saved, &selection, provider).measurement();
        usage.prompt_tokens = total_tokens - 10;
        saved.messages.push(Message {
            text: "answer".into(),
            tokens: Some(total_tokens),
            context_usage: Some(usage),
            finished_at: Some(now()),
            ..Message::assistant()
        });
        let store = Store::new(home.path(), home.path());
        store.save(&saved).await.unwrap();
        let service = Service::new(home.path().into(), home.path().into()).unwrap();
        initialize(&service).await;
        service
            .call("session.resume", json!({"id":saved.id}))
            .await
            .unwrap();
        saved.messages.push(Message::user("continue".into()));
        let estimate = ContextEstimate::new(&saved, &selection, provider).tokens();
        assert_eq!(estimate >= 384_000 - 16_384, should_compact);
        prompt_and_wait(&service, "continue").await;
        let snapshot = state(&service).await;
        assert_eq!(
            snapshot
                .items
                .iter()
                .any(|i| i.status.as_deref() == Some("compacted")),
            should_compact
        );
        let requests = mock.requests.lock().await;
        assert_eq!(requests.len(), if should_compact { 2 } else { 1 });
        if should_compact {
            assert!(requests[0].get("tools").is_none());
            assert!(requests[1]["messages"].as_array().unwrap().iter().any(|m| {
                m["content"]
                    .as_str()
                    .is_some_and(|s| s.contains("Previous conversation summary"))
            }));
        } else {
            assert_eq!(requests[0]["max_completion_tokens"], 384_000 - estimate);
            assert!(requests[0]["max_completion_tokens"].as_u64().unwrap() > 69_000);
        }
        drop(requests);
        // The resumed turn persists the new request's own input usage, not summary usage.
        let saved = store.load(Some(&saved.id)).await.unwrap().unwrap();
        assert_eq!(
            saved
                .messages
                .last()
                .unwrap()
                .context_usage
                .as_ref()
                .unwrap()
                .prompt_tokens,
            30
        );
        service.close().await.unwrap();
        server.abort();
        let _ = server.await;
    }
}
