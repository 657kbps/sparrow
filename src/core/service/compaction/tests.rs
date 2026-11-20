use super::*;
use serde_json::json;
use std::cell::Cell;
use tokio::time::{Instant, sleep};

#[tokio::test(start_paused = true)]
async fn compaction_allows_a_summary_taking_longer_than_the_old_deadline() {
    assert_eq!(COMPACTION_ATTEMPT_TIMEOUT, Duration::from_secs(600));
    let attempts = Cell::new(0);
    let started = Instant::now();
    let summary = summarize_with_timeout("test", &CancellationToken::new(), || async {
        attempts.set(attempts.get() + 1);
        sleep(Duration::from_secs(599)).await;
        Ok("complete summary".into())
    })
    .await
    .unwrap();
    assert_eq!(summary, "complete summary");
    assert_eq!(attempts.get(), 1);
    assert_eq!(started.elapsed(), Duration::from_secs(599));
}

#[tokio::test(start_paused = true)]
async fn compaction_timeout_retries_once_with_a_fresh_deadline_and_buffer() {
    struct AttemptGuard<'a>(&'a Cell<bool>);
    impl Drop for AttemptGuard<'_> {
        fn drop(&mut self) {
            self.0.set(false);
        }
    }
    let attempts = Cell::new(0);
    let running = Cell::new(false);
    let started = Instant::now();
    let summary = summarize_with_timeout("test", &CancellationToken::new(), || async {
        assert!(!running.replace(true), "Previous attempt must be dropped");
        let _guard = AttemptGuard(&running);
        attempts.set(attempts.get() + 1);
        let mut summary = String::new();
        if attempts.get() == 1 {
            summary.push_str("partial summary that must not be committed");
            std::future::pending::<()>().await;
        }
        sleep(Duration::from_secs(599)).await;
        summary.push_str("fresh complete summary");
        Ok(summary)
    })
    .await
    .unwrap();
    assert_eq!(summary, "fresh complete summary");
    assert_eq!(attempts.get(), 2);
    assert!(!running.get());
    assert_eq!(started.elapsed(), Duration::from_secs(1199));
}

#[tokio::test(start_paused = true)]
async fn compaction_reports_total_timeout_after_exactly_two_attempts() {
    let attempts = Cell::new(0);
    let started = Instant::now();
    let error = summarize_with_timeout("test", &CancellationToken::new(), || async {
        attempts.set(attempts.get() + 1);
        std::future::pending::<Result<String>>().await
    })
    .await
    .unwrap_err();
    assert_eq!(attempts.get(), 2);
    assert_eq!(started.elapsed(), Duration::from_secs(1200));
    assert_eq!(
        error.to_string(),
        "Compaction exceeded its total time limit after 2 attempts (600 seconds each)"
    );
    assert!(error.is::<tokio::time::error::Elapsed>());
}

#[tokio::test(start_paused = true)]
async fn compaction_does_not_retry_other_errors_even_after_a_total_timeout() {
    for timeout_first in [false, true] {
        let attempts = Cell::new(0);
        let error = summarize_with_timeout("test", &CancellationToken::new(), || async {
            attempts.set(attempts.get() + 1);
            if timeout_first && attempts.get() == 1 {
                std::future::pending::<()>().await;
            }
            bail!("Provider rejected summary")
        })
        .await
        .unwrap_err();
        assert_eq!(error.to_string(), "Provider rejected summary");
        assert_eq!(attempts.get(), if timeout_first { 2 } else { 1 });
    }
}

#[tokio::test(start_paused = true)]
async fn compaction_cancellation_stops_either_attempt_without_retrying() {
    for seconds in [1, 600, 601] {
        let cancel = CancellationToken::new();
        let attempts = Cell::new(0);
        let started = Instant::now();
        let operation = summarize_with_timeout("test", &cancel, || async {
            attempts.set(attempts.get() + 1);
            std::future::pending::<Result<String>>().await
        });
        let cancellation = async {
            sleep(Duration::from_secs(seconds)).await;
            cancel.cancel();
        };
        // Poll cancellation first so it wins when cancellation and timeout coincide.
        let (_, result) = tokio::join!(biased; cancellation, operation);
        assert_eq!(result.unwrap_err().to_string(), "Compaction cancelled");
        assert_eq!(attempts.get(), if seconds > 600 { 2 } else { 1 });
        assert_eq!(started.elapsed(), Duration::from_secs(seconds));
    }
}

#[tokio::test(start_paused = true)]
async fn already_cancelled_compaction_does_not_start_a_summary() {
    let cancel = CancellationToken::new();
    cancel.cancel();
    let result =
        summarize_with_timeout("test", &cancel, || -> std::future::Ready<Result<String>> {
            panic!("Cancelled compaction must not start a request");
        })
        .await;
    assert_eq!(result.unwrap_err().to_string(), "Compaction cancelled");
}

#[tokio::test]
async fn successful_compaction_clears_notices_left_by_an_abandoned_attempt() {
    use axum::{Router, routing::post};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let app = Router::new().route(
        "/v1/chat/completions",
        post(|| async {
            (
                [("content-type", "text/event-stream")],
                format!(
                    "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                    json!({"choices":[{"index":0,"delta":{"content":"complete summary"},"finish_reason":null}]}),
                    json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}),
                ),
            )
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let root = crate::core::test_support::configured_home();
    let service = Service::new(root.path().into(), root.path().into()).unwrap();
    service.call("agent.initialize", json!({})).await.unwrap();
    let (selection, provider, config) = {
        let mut data = service.shared.data.lock().await;
        let active = data.as_mut().unwrap();
        let provider = active
            .models
            .providers
            .get_mut(&active.selection.provider)
            .unwrap();
        provider.base_url = url;
        provider.rig_provider = Some("openai".into());
        provider.api_key = Some("test".into());
        let provider = provider.clone();
        active.selection.thinking = "off".into();
        active.session.messages.push(Message::user("first".into()));
        // Dropping retry_model at the total deadline can leave an in-flight
        // network-retry notice. The next attempt succeeds without network retries.
        let mut notice = item(ItemKind::Notice, "Abandoned retry".into());
        notice.status = Some("retrying".into());
        active
            .retry_notices
            .push((active.session.messages.len(), notice));
        (active.selection.clone(), provider, active.config.clone())
    };
    service
        .compact(
            &selection,
            &provider,
            &config,
            &CancellationToken::new(),
            true,
        )
        .await
        .unwrap();
    {
        let data = service.shared.data.lock().await;
        let active = data.as_ref().unwrap();
        assert!(active.retry_notices.is_empty());
        assert_eq!(active.session.checkpoints.len(), 1);
        assert_eq!(active.session.context_generation, 1);
        assert_eq!(
            active.session.notices.last().unwrap().1.status.as_deref(),
            Some("compacted")
        );
    }
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn automatic_noops_leave_session_and_revision_unchanged() {
    let root = crate::core::test_support::configured_home();
    let service = Service::new(root.path().into(), root.path().into()).unwrap();
    service.call("agent.initialize", json!({})).await.unwrap();
    let (mut selection, provider, mut config, before) = {
        let data = service.shared.data.lock().await;
        let active = data.as_ref().unwrap();
        (
            active.selection.clone(),
            active.models.providers[&active.selection.provider].clone(),
            active.config.clone(),
            serde_json::to_value(&active.session).unwrap(),
        )
    };
    let revision = service.state().await.unwrap().revision;
    let cancel = CancellationToken::new();
    // Disabled, unknown context window, comfortably below threshold, and no
    // eligible cut even when above threshold all avoid publishing a notice.
    for (enabled, window) in [(false, 1), (true, 0), (true, 1_000_000), (true, 1)] {
        config.compaction.enabled = enabled;
        config.compaction.auto_compact_token_limit = Some(1);
        selection.model.context_window = window;
        service
            .compact(&selection, &provider, &config, &cancel, false)
            .await
            .unwrap();
        let data = service.shared.data.lock().await;
        assert_eq!(
            serde_json::to_value(&data.as_ref().unwrap().session).unwrap(),
            before
        );
        drop(data);
        assert_eq!(service.state().await.unwrap().revision, revision);
    }
    service.close().await.unwrap();
}

#[tokio::test]
async fn manual_compaction_bypasses_disabled_setting_but_requires_a_cut() {
    let root = crate::core::test_support::configured_home();
    let service = Service::new(root.path().into(), root.path().into()).unwrap();
    service.call("agent.initialize", json!({})).await.unwrap();
    let (selection, provider, mut config) = {
        let data = service.shared.data.lock().await;
        let active = data.as_ref().unwrap();
        (
            active.selection.clone(),
            active.models.providers[&active.selection.provider].clone(),
            active.config.clone(),
        )
    };
    config.compaction.enabled = false;
    let revision = service.state().await.unwrap().revision;
    let error = service
        .compact(
            &selection,
            &provider,
            &config,
            &CancellationToken::new(),
            true,
        )
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "No conversation to compact");
    assert_eq!(service.state().await.unwrap().revision, revision);
    assert!(
        service
            .shared
            .data
            .lock()
            .await
            .as_ref()
            .unwrap()
            .session
            .notices
            .is_empty()
    );
    service.close().await.unwrap();
}
