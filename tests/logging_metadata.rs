//! Real-process default logs: correlate turns/tools without recording bodies.
mod common;
use common::Core;
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

fn field<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let prefix = format!("{name}=");
    line.split_whitespace()
        .find_map(|part| part.strip_prefix(&prefix))
        .map(|value| value.trim_matches('"'))
}

#[tokio::test]
async fn generation_outcomes_and_tools_are_correlated_without_upstream_or_user_bodies() {
    const PROVIDER_BODY: &str =
        "private upstream prose without JSON markers: CUSTOMER_BODY_SENTINEL";
    let home = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let requests = count.clone();
    let app = axum::Router::new().route("/chat/completions", axum::routing::post(move || {
        let count = count.clone();
        async move {
            use axum::response::IntoResponse;
            match count.fetch_add(1, Ordering::SeqCst) {
                0 => (axum::http::StatusCode::TOO_MANY_REQUESTS, PROVIDER_BODY).into_response(),
                at => {
                    let delta = if at == 1 {
                        json!({"tool_calls":[{"index":0,"id":"metadata-read","type":"function","function":{"name":"bash","arguments":"{\"command\":\"cat source.txt\"}"}}]})
                    } else { json!({"content":"complete"}) };
                    let reason = if at == 1 { "tool_calls" } else { "stop" };
                    let part = json!({"choices":[{"index":0,"delta":delta}]});
                    let finish = json!({"choices":[{"index":0,"delta":{},"finish_reason":reason}]});
                    ([("content-type", "text/event-stream")], format!("data: {part}\n\ndata: {finish}\n\ndata: [DONE]\n\n")).into_response()
                }
            }
        }
    }));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let directory = home.path().join(".config/sparrow");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        directory.join("config.json"),
        serde_json::to_vec(&json!({
            "defaultModel":"test/test/off", "compaction":{"enabled":false}
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(directory.join("models.json"), serde_json::to_vec(&json!({
        "providers":{"test":{"api":"openai-completions","baseUrl":format!("http://{address}"),"models":[{"id":"test","name":"test","reasoning":false,"contextWindow":100000,"maxTokens":10000}]}}
    })).unwrap()).unwrap();
    std::fs::write(home.path().join("source.txt"), "PRIVATE_TOOL_BODY_SENTINEL").unwrap();
    let mut core = Core::start(home.path()).await;
    let id = core.new_session(home.path()).await;
    let failed = core.request("session/prompt", json!({"sessionId":id,"prompt":[{"type":"text","text":"PRIVATE_USER_PROMPT_SENTINEL"}]})).await;
    let response = core.response(failed).await;
    assert!(
        response.to_string().contains("CUSTOMER_BODY_SENTINEL"),
        "raw upstream diagnostic remains user-visible: {response}"
    );
    let successful = core
        .request(
            "session/prompt",
            json!({"sessionId":id,"prompt":[{"type":"text","text":"read the source"}]}),
        )
        .await;
    assert!(core.response(successful).await.get("error").is_none());
    core.stop().await;
    server.abort();
    assert_eq!(
        requests.load(Ordering::SeqCst),
        3,
        "429 must not be retried"
    );

    let log = std::fs::read_dir(home.path().join("logs"))
        .unwrap()
        .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
        .collect::<String>();
    for secret in [
        "CUSTOMER_BODY_SENTINEL",
        "PRIVATE_USER_PROMPT_SENTINEL",
        "PRIVATE_TOOL_BODY_SENTINEL",
    ] {
        assert!(
            !log.contains(secret),
            "private payload entered the default log"
        );
    }
    let startup = log
        .lines()
        .find(|line| line.contains("Sparrow starting"))
        .unwrap();
    for key in [
        "version",
        "platform",
        "architecture",
        "buildSha",
        "buildTarget",
    ] {
        assert!(field(startup, key).is_some(), "missing {key}");
    }
    let finished: Vec<_> = log
        .lines()
        .filter(|line| line.contains("Generation finished"))
        .collect();
    assert_eq!(finished.len(), 2);
    assert_eq!(field(finished[0], "outcome"), Some("failed"));
    assert_eq!(field(finished[1], "outcome"), Some("succeeded"));
    assert_eq!(field(finished[0], "failureStage"), Some("run"));
    let failed_id = field(finished[0], "generationId").unwrap();
    let succeeded_id = field(finished[1], "generationId").unwrap();
    assert_ne!(failed_id, succeeded_id);
    for line in &finished {
        assert_eq!(field(line, "sessionId"), Some(id.as_str()));
        assert!(uuid::Uuid::parse_str(field(line, "generationId").unwrap()).is_ok());
    }
    let failed_log = log
        .lines()
        .find(|line| line.contains("Generation failed"))
        .unwrap();
    assert_eq!(field(failed_log, "generationId"), Some(failed_id));
    assert_eq!(field(failed_log, "error.httpStatus"), Some("429"));
    let tool_logs: Vec<_> = log
        .lines()
        .filter(|line| line.contains("callId=\"metadata-read\""))
        .collect();
    assert!(tool_logs.len() >= 5, "tool stages must remain observable");
    for line in tool_logs {
        assert_eq!(field(line, "generationId"), Some(succeeded_id));
        assert_eq!(field(line, "sessionId"), Some(id.as_str()));
    }
}
