use super::*;
use crate::core::config::{Provider, Selection};
use axum::{Router, extract::State, routing::post};
use serde_json::json;
use std::sync::Arc;
use tokio::sync::{Semaphore, mpsc};

// Advance the model's clock, not wall time, to exercise the full three-minute
// deadline. Resume time for local HTTP I/O so Tokio cannot auto-advance past it.
#[tokio::test]
async fn retries_share_a_hard_three_minute_deadline() {
    let (requests, mut received) = mpsc::unbounded_channel();
    let release = Arc::new(Semaphore::new(0));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = Router::new()
        .route(
            "/chat/completions",
            post(
                |State((requests, release)): State<(
                    mpsc::UnboundedSender<()>,
                    Arc<Semaphore>,
                )>| async move {
                    requests.send(()).unwrap();
                    release.acquire().await.unwrap().forget();
                    axum::Json(json!({"choices":[{"message":{"role":"assistant","content":"invalid"},"finish_reason":"stop"}]}))
                },
            ),
        )
        .with_state((requests, release.clone()));
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let provider: Provider = serde_json::from_value(json!({
        "api": "openai-completions",
        "baseUrl": format!("http://{address}"),
        "apiKey": "test",
        "models": [{
            "id": "test", "name": "test", "reasoning": false,
            "contextWindow": 8192, "maxTokens": 1024
        }]
    }))
    .unwrap();
    let selection = Selection {
        provider: "test".into(),
        model: provider.models[0].clone(),
        thinking: "off".into(),
    };
    let generation = tokio::spawn(async move {
        generate(
            &reqwest::Client::new(),
            &provider,
            &selection,
            "add a feature",
            Timeouts {
                response: Duration::from_secs(600),
                idle: None,
            },
            &CancellationToken::new(),
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(5), received.recv())
        .await
        .unwrap()
        .unwrap();

    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(120)).await;
    assert!(
        !generation.is_finished(),
        "generation must allow more than 60 seconds"
    );
    // The first invalid result takes two minutes; the correction must not get
    // a fresh three-minute window or the old half-budget extension.
    tokio::time::resume();
    release.add_permits(1);
    tokio::time::timeout(Duration::from_secs(5), received.recv())
        .await
        .unwrap()
        .unwrap();

    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(50)).await;
    assert!(!generation.is_finished());
    tokio::time::advance(Duration::from_secs(10)).await;
    let error = generation.await.unwrap().unwrap_err();
    assert!(format!("{error:#}").contains("timed out after 3 minutes"));
    assert!(
        received.try_recv().is_err(),
        "deadline must prevent further retries"
    );
    server.abort();
    let _ = server.await;
}
