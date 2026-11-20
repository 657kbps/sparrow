//! An abrupt executable exit must not lose a completed tool or replay its effects.
use serde_json::{Value, json};
mod common;
use common::{Core, SHELL_TOOL, SHELL_WRITE_EFFECT};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

#[tokio::test]
async fn completed_tools_survive_abrupt_exit_without_replay_on_resume() {
    let home = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let requests = Arc::new(AtomicUsize::new(0));
    let count = requests.clone();
    let app = axum::Router::new().route(
        "/chat/completions",
        axum::routing::post(move || {
            let count = count.clone();
            async move {
                if count.fetch_add(1, Ordering::SeqCst) > 0 {
                    // Keep the turn open: kill must bypass all normal finalization saves.
                    return std::future::pending::<([(&str, &str); 1], String)>().await;
                }
                let call = json!({"choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[{"index":0,
                    "id":"effect-call","type":"function","function":{"name":SHELL_TOOL,"arguments":json!({"command":SHELL_WRITE_EFFECT}).to_string()}
                }]}}]});
                let finish = json!({"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]});
                ([("content-type", "text/event-stream")], format!("data: {call}\n\ndata: {finish}\n\ndata: [DONE]\n\n"))
            }
        }),
    );
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let config = home.path().join(".config/sparrow");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("config.json"),
        serde_json::to_vec(&json!({
            "defaultModel":"test/test/off",
            "compaction":{"enabled":false}
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(config.join("models.json"), serde_json::to_vec(&json!({
        "providers":{"test":{"api":"openai-completions","baseUrl":format!("http://{address}"),
            "models":[{"id":"test","name":"test","reasoning":false,"contextWindow":100000,"maxTokens":10000}]}}
    })).unwrap()).unwrap();

    let mut core = Core::start(home.path()).await;
    let session_id = core.new_session(home.path()).await;
    core.request(
        "session/prompt",
        json!({"sessionId":session_id,"prompt":[{"type":"text","text":"record an effect"}]}),
    )
    .await;
    core.approve_next_permission().await;
    tokio::time::timeout(Duration::from_secs(3), async {
        while requests.load(Ordering::SeqCst) < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(home.path().join("effects.txt")).unwrap(),
        "x"
    );
    core.child.kill().await.unwrap();
    assert!(!core.child.wait().await.unwrap().success());

    // Directory identity is platform-specific (Windows folds case and verbatim
    // prefixes). Locate the externally observable snapshot, not a copied hash.
    let paths: Vec<_> = std::fs::read_dir(home.path().join(".local/share/sparrow/sessions"))
        .unwrap()
        .map(|entry| entry.unwrap().path().join(format!("{session_id}.jsonl")))
        .filter(|path| path.is_file())
        .collect();
    assert_eq!(paths.len(), 1, "expected one session snapshot: {paths:?}");
    let path = &paths[0];
    let saved_text = std::fs::read_to_string(path).unwrap();
    assert!(
        !path.parent().unwrap().join("runs").exists(),
        "AgentRun must not duplicate saved history"
    );
    // The first line is the summary header; the base snapshot follows it, and
    // mid-turn checkpoints are durably appended as epoch-linked WAL delta frames.
    let (header_line, snapshot) = saved_text.split_once('\n').unwrap();
    let header: Value = serde_json::from_str(header_line).unwrap();
    let epoch = header["journalEpoch"]
        .as_str()
        .expect("base snapshot must carry journalEpoch");
    let saved: Value = serde_json::from_str(snapshot).unwrap();
    let mut messages: Vec<(Value, Value)> = saved["record"]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .cloned()
        .map(|message| (message, saved["payloads"].clone()))
        .collect();
    let wal_path = path.with_extension("wal");
    if wal_path.is_file() {
        let wal_text = std::fs::read_to_string(&wal_path).unwrap();
        let mut previous_digest = String::new();
        for (expected_sequence, line) in (1u64..).zip(wal_text.lines()) {
            let frame: Value = serde_json::from_str(line).unwrap();
            assert_eq!(frame["epoch"], epoch);
            assert_eq!(frame["sequence"].as_u64(), Some(expected_sequence));
            assert_eq!(frame["previous"].as_str(), Some(previous_digest.as_str()));
            previous_digest = frame["digest"].as_str().unwrap().to_owned();
            assert!(!previous_digest.is_empty());

            let delta: Value = serde_json::from_str(frame["payload"].as_str().unwrap()).unwrap();
            let length = delta["length"].as_u64().unwrap() as usize;
            messages.truncate(length);
            let indices = delta["indices"].as_array().unwrap();
            let carrier = &delta["carrier"];
            let changed = carrier["record"]["messages"].as_array().unwrap();
            assert_eq!(indices.len(), changed.len());
            for (index, message) in indices.iter().zip(changed.iter()) {
                let index = index.as_u64().unwrap() as usize;
                let entry = (message.clone(), carrier["payloads"].clone());
                if index == messages.len() {
                    messages.push(entry);
                } else {
                    messages[index] = entry;
                }
            }
            assert_eq!(messages.len(), length);
        }
    }
    assert_eq!(messages.len(), 3);
    let text_ref = messages[0].0["body"]["text"].as_u64().unwrap() as usize;
    assert_eq!(messages[0].1[text_ref], "record an effect");
    assert_eq!(messages[1].0["body"]["content"]["kind"], "native");
    assert!(
        messages[1]
            .1
            .as_array()
            .unwrap()
            .iter()
            .any(|value| value == "effect-call")
    );
    assert_eq!(messages[2].0["body"]["call_id"], "effect-call");
    assert!(messages[2].0["metadata"]["finished_at"].is_number());
    assert_eq!(messages[2].0["body"]["is_error"], false);

    let mut resumed = Core::start(home.path()).await;
    resumed
        .call(
            "session/load",
            json!({"sessionId":session_id,"cwd":home.path(),"mcpServers":[]}),
        )
        .await;
    let restored = resumed
        .extension(&session_id, json!({"type":"state"}))
        .await;
    assert_eq!(restored["sessionId"], session_id);
    assert_eq!(restored["busy"], false);
    assert!(
        restored["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| { item["kind"] == "toolCall" && item["status"] == "success" })
    );
    assert_eq!(requests.load(Ordering::SeqCst), 2);
    assert_eq!(
        std::fs::read_to_string(home.path().join("effects.txt")).unwrap(),
        "x"
    );
    resumed.stop().await;
    server.abort();
    let _ = server.await;
}
