//! End-to-end Rig ChatGPT opaque extension tests, with an ephemeral HTTP listener.
use super::*;
use crate::core::{
    config::CompactionMode,
    session::{Message, Store},
};
use axum::{Json, Router, extract::State, response::IntoResponse, routing::post};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::sync::Mutex;

#[derive(Clone)]
struct Mock {
    requests: Arc<Mutex<Vec<Value>>>,
    mode: &'static str,
}
async fn respond(State(mock): State<Mock>, Json(body): Json<Value>) -> axum::response::Response {
    let remote = body["input"].as_array().is_some_and(|items| {
        items
            .iter()
            .any(|item| item["type"] == "compaction_trigger")
    });
    let count = {
        let mut requests = mock.requests.lock().await;
        requests.push(body.clone());
        requests.len()
    };
    if mock.mode == "delayed" {
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    if mock.mode == "slow" {
        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
    }
    if (remote && matches!(mock.mode, "unsupported" | "auth" | "context"))
        || (!remote && mock.mode == "local-context")
    {
        let (status, code) = match mock.mode {
            "unsupported" => (400, "compaction_not_supported"),
            "auth" => (401, "invalid_api_key"),
            _ if count <= 2 => (400, "context_length_exceeded"),
            _ => (200, ""),
        };
        if status != 200 {
            return (
                axum::http::StatusCode::from_u16(status).unwrap(),
                Json(json!({"error":{"code":code,"message":"PRIVATE_PROVIDER_CONTENT"}})),
            )
                .into_response();
        }
    }
    let output = if remote {
        let item = json!({"type":"compaction", "id":"cmp_1", "encrypted_content":"OPAQUE_PRIVATE_PAYLOAD"});
        match mock.mode {
            "missing" => vec![],
            "duplicate" => vec![
                item.clone(),
                json!({"type":"compaction", "id":"cmp_2", "encrypted_content":"OTHER_PRIVATE_PAYLOAD"}),
            ],
            "empty" => vec![json!({"type":"compaction", "id":"cmp_1", "encrypted_content":""})],
            _ => vec![item],
        }
    } else {
        vec![
            json!({"type":"message", "role":"assistant", "id":"msg_1", "status":"completed", "content":[{"type":"output_text", "text":"handoff summary"}]}),
        ]
    };
    let response = json!({"id":"resp_1", "model":body["model"], "status":"completed", "output":output, "usage":{"input_tokens":100, "output_tokens":10, "total_tokens":110}});
    let mut frames = String::new();
    for (index, item) in output.iter().enumerate() {
        frames.push_str(&format!(
            "data: {}\n\n",
            json!({"type":"response.output_item.done", "output_index": index, "item":item})
        ));
    }
    if mock.mode != "unfinished" {
        frames.push_str(&format!(
            "data: {}\n\n",
            json!({"type":"response.completed", "response":response})
        ));
    }
    (
        [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
        frames,
    )
        .into_response()
}

struct Fixture {
    root: tempfile::TempDir,
    service: Service,
    selection: Selection,
    provider: config::Provider,
    config: Config,
    mock: Mock,
    server: tokio::task::JoinHandle<()>,
}
impl Fixture {
    async fn new(mode: &'static str) -> Self {
        let root = tempfile::tempdir().unwrap();
        let mock = Mock {
            requests: Default::default(),
            mode,
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let router = Router::new()
            .route("/responses", post(respond))
            .with_state(mock.clone());
        let server = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        let service = Service::new(root.path().into(), root.path().into()).unwrap();
        service.call("agent.initialize", json!({})).await.unwrap();
        let (selection, provider, config) = {
            let mut data = service.shared.data.lock().await;
            let active = data.as_mut().unwrap();
            let mut provider = active.models.providers[&active.selection.provider].clone();
            provider.api = "openai-codex-responses".into();
            provider.rig_provider = Some("chatgpt".into());
            provider.base_url = format!("http://{address}");
            provider.api_key = Some("PRIVATE_CREDENTIAL".into());
            provider.models[0].remote_compaction = Some("codex-v2".into());
            let selection = Selection {
                provider: "test".into(),
                model: provider.models[0].clone(),
                thinking: "off".into(),
            };
            active
                .models
                .providers
                .insert("test".into(), provider.clone());
            active.selection = selection.clone();
            active.session.select(&selection);
            active.session.messages = vec![
                Message::user("old task".into()),
                Message {
                    text: "old progress".into(),
                    finished_at: Some(now()),
                    ..Message::assistant()
                },
                Message::user("current task".into()),
                Message {
                    text: "new progress".into(),
                    finished_at: Some(now()),
                    ..Message::assistant()
                },
            ];
            (selection, provider, active.config.clone())
        };
        Self {
            root,
            service,
            selection,
            provider,
            config,
            mock,
            server,
        }
    }
    async fn compact(&self) -> Result<()> {
        self.service
            .compact(
                &self.selection,
                &self.provider,
                &self.config,
                &CancellationToken::new(),
                true,
            )
            .await
    }
    async fn stop(self) {
        self.service.close().await.unwrap();
        self.server.abort();
        let _ = self.server.await;
    }
}

#[tokio::test]
async fn codex_v2_trigger_checkpoint_restore_and_replay_use_rig_native_items() {
    let fixture = Fixture::new("normal").await;
    fixture.compact().await.unwrap();
    let saved = Store::new(fixture.root.path(), fixture.root.path())
        .load(None)
        .await
        .unwrap()
        .unwrap();
    let checkpoint = saved.active_checkpoint().unwrap();
    assert_eq!(checkpoint.strategy, Strategy::Remote);
    assert_eq!(saved.messages.len(), 4);
    assert_eq!(checkpoint.replacement.len(), 3);
    assert_eq!(checkpoint.replacement[0].text, "old task");
    assert_eq!(checkpoint.replacement[1].text, "current task");
    assert_eq!(
        model::ContextEstimate::new(&saved, &fixture.selection, &fixture.provider).usage_source(),
        model::UsageSource::Estimated
    );
    // Auxiliary usage is not the foreground window measurement.
    assert_eq!(saved.tokens(), None);
    let original = fixture.mock.requests.lock().await[0].clone();
    assert_eq!(
        original["input"].as_array().unwrap().last().unwrap(),
        &json!({"type":"compaction_trigger"})
    );
    assert!(original.get("tools").is_some());
    assert!(
        !serde_json::to_string(&fixture.service.state().await.unwrap())
            .unwrap()
            .contains("OPAQUE_PRIVATE_PAYLOAD")
    );
    let replay = model::request(&saved, &fixture.selection, &fixture.provider);
    model::stream(
        &reqwest::Client::new(),
        &fixture.provider,
        replay,
        fixture.config.agent.timeouts(),
        &CancellationToken::new(),
        |_| async { Ok(()) },
    )
    .await
    .unwrap();
    let requests = fixture.mock.requests.lock().await;
    let input = requests[1]["input"].as_array().unwrap();
    assert_eq!(
        input
            .iter()
            .filter(|item| item["type"] == "compaction")
            .count(),
        1
    );
    assert_eq!(
        input.last().unwrap()["encrypted_content"],
        "OPAQUE_PRIVATE_PAYLOAD"
    );
    assert!(
        !input
            .iter()
            .any(|item| item["type"] == "compaction_trigger")
    );
    drop(requests);
    let mut selection = fixture.selection.clone();
    selection.model.id = "different-model".into();
    assert!(
        model::rig_request(
            &model::request(&saved, &selection, &fixture.provider),
            &fixture.provider
        )
        .unwrap_err()
        .to_string()
        .contains("incompatible")
    );
    let mut provider = fixture.provider.clone();
    provider.api_key = Some("different-account".into());
    assert!(
        model::rig_request(
            &model::request(&saved, &fixture.selection, &provider),
            &provider
        )
        .is_err()
    );
    provider = fixture.provider.clone();
    provider.base_url.push_str("/another-endpoint");
    assert!(
        model::rig_request(
            &model::request(&saved, &fixture.selection, &provider),
            &provider
        )
        .is_err()
    );
    fixture.stop().await;
}

#[tokio::test]
async fn invalid_remote_output_and_auth_failure_do_not_commit_or_fallback() {
    for mode in ["missing", "duplicate", "empty", "auth", "unfinished"] {
        let fixture = Fixture::new(mode).await;
        let error = fixture.compact().await.unwrap_err();
        assert!(!format!("{error:#}").contains("PRIVATE_PROVIDER_CONTENT"));
        let data = fixture.service.shared.data.lock().await;
        assert!(
            data.as_ref().unwrap().session.checkpoints.is_empty(),
            "{mode}"
        );
        assert_eq!(data.as_ref().unwrap().session.messages.len(), 4);
        drop(data);
        assert_eq!(
            fixture.mock.requests.lock().await.len(),
            if mode == "unfinished" { 4 } else { 1 },
            "{mode}"
        );
        fixture.stop().await;
    }
}

#[tokio::test]
async fn unsupported_auto_falls_back_but_remote_mode_is_strict() {
    for strict in [false, true] {
        let mut fixture = Fixture::new("unsupported").await;
        if strict {
            fixture.config.compaction.mode = CompactionMode::Remote;
        }
        let result = fixture.compact().await;
        assert_eq!(result.is_err(), strict);
        let requests = fixture.mock.requests.lock().await;
        assert_eq!(requests.len(), if strict { 1 } else { 2 });
        if !strict {
            assert!(requests[1].get("tools").is_none());
            let data = fixture.service.shared.data.lock().await;
            assert_eq!(
                data.as_ref()
                    .unwrap()
                    .session
                    .active_checkpoint()
                    .unwrap()
                    .strategy,
                Strategy::Local
            );
        }
        drop(requests);
        fixture.stop().await;
    }
}

#[tokio::test]
async fn no_capability_means_no_probe_and_explicit_local_never_sends_a_trigger() {
    for local in [false, true] {
        let mut fixture = Fixture::new("normal").await;
        if local {
            fixture.config.compaction.mode = CompactionMode::Local;
        } else {
            fixture.selection.model.remote_compaction = None;
        }
        fixture.compact().await.unwrap();
        let requests = fixture.mock.requests.lock().await;
        assert_eq!(requests.len(), 1);
        assert!(!requests[0].to_string().contains("compaction_trigger"));
        assert!(requests[0].get("tools").is_none());
        drop(requests);
        fixture.stop().await;
    }
}

#[tokio::test]
async fn remote_context_limit_trims_only_temporary_history_and_keeps_current_task() {
    let fixture = Fixture::new("context").await;
    fixture.compact().await.unwrap();
    let requests = fixture.mock.requests.lock().await;
    assert_eq!(requests.len(), 3);
    let lengths = requests
        .iter()
        .map(|body| body["input"].as_array().unwrap().len())
        .collect::<Vec<_>>();
    assert!(lengths.windows(2).all(|pair| pair[0] > pair[1]));
    assert!(
        requests
            .iter()
            .all(|body| body.to_string().contains("current task"))
    );
    drop(requests);
    assert_eq!(fixture.service.history().await.unwrap().len(), 4);
    fixture.stop().await;
}

#[tokio::test]
async fn local_input_overflow_recovers_without_changing_transcript() {
    let mut fixture = Fixture::new("local-context").await;
    fixture.config.compaction.mode = CompactionMode::Local;
    fixture.compact().await.unwrap();
    assert_eq!(fixture.mock.requests.lock().await.len(), 3);
    assert_eq!(fixture.service.history().await.unwrap().len(), 4);
    assert_eq!(
        fixture
            .service
            .shared
            .data
            .lock()
            .await
            .as_ref()
            .unwrap()
            .session
            .active_checkpoint()
            .unwrap()
            .strategy,
        Strategy::Local
    );
    fixture.stop().await;
}

#[tokio::test]
async fn an_automatic_candidate_that_still_exceeds_the_window_is_not_committed() {
    let mut fixture = Fixture::new("normal").await;
    fixture.selection.model.context_window = 50;
    let error = fixture
        .service
        .compact(
            &fixture.selection,
            &fixture.provider,
            &fixture.config,
            &CancellationToken::new(),
            false,
        )
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("effective window") || error.to_string().contains("progress")
    );
    assert!(
        fixture
            .service
            .shared
            .data
            .lock()
            .await
            .as_ref()
            .unwrap()
            .session
            .checkpoints
            .is_empty()
    );
    assert_eq!(fixture.mock.requests.lock().await.len(), 1);
    fixture.stop().await;
}

#[tokio::test]
async fn capability_downgrade_cache_is_bound_to_account_and_adapter_source() {
    let mut fixture = Fixture::new("unsupported").await;
    fixture.compact().await.unwrap();
    fixture.compact().await.unwrap();
    let requests = fixture.mock.requests.lock().await;
    assert_eq!(requests.len(), 3);
    assert!(!requests[2].to_string().contains("compaction_trigger"));
    drop(requests);
    fixture.provider.api_key = Some("ANOTHER_PRIVATE_ACCOUNT".into());
    {
        let mut data = fixture.service.shared.data.lock().await;
        data.as_mut()
            .unwrap()
            .models
            .providers
            .insert("test".into(), fixture.provider.clone());
    }
    fixture.compact().await.unwrap();
    let requests = fixture.mock.requests.lock().await;
    assert_eq!(requests.len(), 5);
    assert!(requests[3].to_string().contains("compaction_trigger"));
    drop(requests);
    fixture.stop().await;
}

fn spawn_compact(fixture: &Fixture) -> tokio::task::JoinHandle<Result<()>> {
    let service = fixture.service.clone();
    let selection = fixture.selection.clone();
    let provider = fixture.provider.clone();
    let config = fixture.config.clone();
    tokio::spawn(async move {
        service
            .compact(
                &selection,
                &provider,
                &config,
                &CancellationToken::new(),
                true,
            )
            .await
    })
}
async fn wait_for_request(fixture: &Fixture) {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while fixture.mock.requests.lock().await.is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn late_results_never_overwrite_session_generation_source_or_context_changes() {
    for change in ["session", "generation", "source", "instructions"] {
        let fixture = Fixture::new("delayed").await;
        let task = spawn_compact(&fixture);
        wait_for_request(&fixture).await;
        {
            let mut data = fixture.service.shared.data.lock().await;
            let active = data.as_mut().unwrap();
            match change {
                "session" => active.session.id = uuid::Uuid::new_v4().to_string(),
                "generation" => active.session.context_generation += 1,
                "source" => {
                    active.models.providers.get_mut("test").unwrap().api_key =
                        Some("NEW_PRIVATE_ACCOUNT".into())
                }
                _ => active
                    .session
                    .context_changes
                    .push(crate::core::context::Change {
                        at: active.session.messages.len(),
                        instructions: Some("updated instructions".into()),
                        ..Default::default()
                    }),
            }
        }
        assert!(
            task.await
                .unwrap()
                .unwrap_err()
                .to_string()
                .contains("stale"),
            "{change}"
        );
        let data = fixture.service.shared.data.lock().await;
        assert!(
            data.as_ref().unwrap().session.checkpoints.is_empty(),
            "{change}"
        );
        drop(data);
        fixture.stop().await;
    }
}

#[tokio::test]
async fn failed_checkpoint_save_does_not_install_candidate_or_publish_success() {
    let fixture = Fixture::new("delayed").await;
    let task = spawn_compact(&fixture);
    wait_for_request(&fixture).await;
    let id = fixture.service.state().await.unwrap().session_id;
    let directory = std::fs::read_dir(fixture.root.path().join(".local/share/sparrow/sessions"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let path = directory.join(format!("{id}.jsonl"));
    let backup = directory.join("original-backup.jsonl");
    tokio::fs::rename(&path, &backup).await.unwrap();
    tokio::fs::create_dir(&path).await.unwrap();
    assert!(task.await.unwrap().is_err());
    {
        let data = fixture.service.shared.data.lock().await;
        let session = &data.as_ref().unwrap().session;
        assert!(session.checkpoints.is_empty());
        assert_eq!(session.context_generation, 0);
        assert!(
            session
                .notices
                .iter()
                .all(|(_, notice)| notice.status.as_deref() != Some("compacted"))
        );
    }
    // Restore the fault-injection fixture without deleting or overwriting files.
    tokio::fs::rename(&path, directory.join("blocked-target"))
        .await
        .unwrap();
    tokio::fs::rename(&backup, &path).await.unwrap();
    let persisted = Store::new(fixture.root.path(), fixture.root.path())
        .load(Some(&id))
        .await
        .unwrap()
        .unwrap();
    assert!(persisted.checkpoints.is_empty());
    fixture.stop().await;
}

#[tokio::test]
async fn rewind_uses_earlier_checkpoint_or_original_history_and_rejects_future_versions() {
    let fixture = Fixture::new("normal").await;
    fixture.compact().await.unwrap();
    {
        let mut data = fixture.service.shared.data.lock().await;
        data.as_mut()
            .unwrap()
            .session
            .messages
            .push(Message::user("later task".into()));
    }
    fixture.compact().await.unwrap();
    let mut saved = Store::new(fixture.root.path(), fixture.root.path())
        .load(None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(saved.checkpoints.len(), 2);
    let first_id = saved.checkpoints[0].id.clone();
    let mut future = saved.clone();
    future.checkpoints[1].format_version = 999;
    assert!(
        future
            .active_checkpoint()
            .unwrap()
            .validate(&future)
            .unwrap_err()
            .to_string()
            .contains("Unsupported")
    );
    saved.rewind_to(4);
    assert_eq!(saved.checkpoints.len(), 1);
    assert_eq!(saved.active_checkpoint().unwrap().id, first_id);
    assert_eq!(saved.first_kept, 4);
    saved.rewind_to(2);
    assert!(saved.checkpoints.is_empty());
    assert_eq!(saved.first_kept, 0);
    assert!(saved.summary.is_empty());
    let wire = model::rig_request(
        &model::request(&saved, &fixture.selection, &fixture.provider),
        &fixture.provider,
    )
    .unwrap();
    assert!(
        !serde_json::to_string(&wire.chat_history)
            .unwrap()
            .contains("OPAQUE_PRIVATE_PAYLOAD")
    );
    fixture.stop().await;
}

#[tokio::test]
async fn zero_local_summary_capacity_preserves_the_native_checkpoint_and_current_task() {
    let mut fixture = Fixture::new("normal").await;
    fixture.compact().await.unwrap();
    let before = Store::new(fixture.root.path(), fixture.root.path())
        .load(None)
        .await
        .unwrap()
        .unwrap();
    fixture.config.compaction.mode = CompactionMode::Local;
    fixture.selection.model.context_window = 2000;
    let error = fixture.compact().await.unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Cannot safely reduce compaction input")
    );
    // No local summary request is sent with a fictitious one-token budget.
    assert_eq!(fixture.mock.requests.lock().await.len(), 1);
    let after = Store::new(fixture.root.path(), fixture.root.path())
        .load(Some(&before.id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after.checkpoints.len(), before.checkpoints.len());
    assert_eq!(
        serde_json::to_value(after.active_checkpoint().unwrap()).unwrap(),
        serde_json::to_value(before.active_checkpoint().unwrap()).unwrap()
    );
    assert_eq!(
        serde_json::to_value(&after.messages).unwrap(),
        serde_json::to_value(&before.messages).unwrap()
    );
    fixture.stop().await;
}

#[tokio::test]
async fn cancellation_during_remote_request_preserves_previous_context() {
    let fixture = Fixture::new("slow").await;
    let cancel = CancellationToken::new();
    let task = {
        let service = fixture.service.clone();
        let selection = fixture.selection.clone();
        let provider = fixture.provider.clone();
        let config = fixture.config.clone();
        let cancel = cancel.clone();
        tokio::spawn(async move {
            service
                .compact(&selection, &provider, &config, &cancel, true)
                .await
        })
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while fixture.mock.requests.lock().await.is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    cancel.cancel();
    assert!(task.await.unwrap().is_err());
    let saved = Store::new(fixture.root.path(), fixture.root.path())
        .load(None)
        .await
        .unwrap()
        .unwrap();
    assert!(saved.checkpoints.is_empty());
    assert_eq!(saved.messages.len(), 4);
    assert_eq!(
        saved.notices.last().unwrap().1.text,
        "Context compaction cancelled"
    );
    fixture.stop().await;
}
