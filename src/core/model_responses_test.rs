use super::*;
use crate::core::config::{Models, Timeouts};
use axum::{Json, Router, http::HeaderMap, routing::post};
use std::{sync::Arc, time::Duration};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

fn fixture() -> (Selection, Provider) {
    let models: Models =
        serde_json::from_str(include_str!("../../assets/models.example.json")).unwrap();
    let mut provider = models.providers["deepseek"].clone();
    provider.api = API.into();
    provider.compat = Default::default();
    let mut model = provider.models[0].clone();
    model.compat = Default::default();
    (
        Selection {
            provider: "responses".into(),
            model,
            thinking: "high".into(),
        },
        provider,
    )
}

#[test]
fn endpoint_resolution_uses_standard_responses_path() {
    for (base, expected) in [
        (
            "https://api.openai.com/v1/",
            "https://api.openai.com/v1/responses",
        ),
        (
            "http://localhost/v1/responses/",
            "http://localhost/v1/responses",
        ),
        (
            "http://localhost/custom?api-version=test",
            "http://localhost/custom/responses?api-version=test",
        ),
    ] {
        assert_eq!(
            super::super::adapter::endpoint(base, "/responses")
                .unwrap()
                .as_str(),
            expected
        );
    }
}

#[test]
fn requests_convert_tools_images_history_and_auxiliary_prompts() {
    let (mut selection, provider) = fixture();
    let mut session = Session::new(std::path::Path::new("/tmp"), &selection, "rules".into());
    session.messages.push(Message::user("read image".into()));
    session.messages.push(Message {
        role: "assistant".into(),
        calls: vec![ToolCall {
            id: "call_1".into(),
            name: "read".into(),
            arguments: "{\"path\":\"x.png\"}".into(),
        }],
        ..Message::default()
    });
    session.messages.push(Message {
        role: "tool".into(),
        tool_call_id: "call_1".into(),
        text: "image".into(),
        images: vec![json!({"type":"image_url","image_url":{"url":"data:image/png;base64,abc"}})],
        ..Message::default()
    });
    let body = super::super::test_support::encoded_request(&session, &selection, &provider);
    assert!(body["instructions"].as_str().unwrap().contains("rules"));
    assert_eq!(body["prompt_cache_key"], session.id);
    assert_eq!(body["store"], false);
    assert_eq!(body["reasoning"], json!({"effort":"high","summary":"auto"}));
    assert_eq!(body["input"][1]["type"], "function_call");
    assert_eq!(body["input"][2]["type"], "function_call_output");
    assert_eq!(body["input"][3]["content"][1]["type"], "input_image");
    assert_eq!(body["tools"][0]["name"], "read");
    assert!(body["tools"][0].get("function").is_none());
    for key in [
        "messages",
        "max_tokens",
        "max_completion_tokens",
        "stream_options",
    ] {
        assert!(body.get(key).is_none(), "{key}");
    }
    selection.thinking = "off".into();
    for body in [
        super::super::test_support::encoded_title_request("u", &selection, &provider),
        super::super::test_support::encoded_summary_request(
            "old",
            "transcript",
            &selection,
            &provider,
        ),
    ] {
        assert_eq!(body["reasoning"]["effort"], "none");
        assert!(body.get("tools").is_none());
        assert_eq!(body["input"].as_array().unwrap().len(), 1);
    }
}

#[test]
fn mid_conversation_system_messages_are_preserved_or_collapsed() {
    let (mut selection, provider) = fixture();
    let mut request = CompletionRequest::new(&selection, &provider, 32);
    request.inputs = vec![
        Input::instructions("initial".into()),
        Input::user("hello".into()),
        Input::instructions("update".into()),
    ];
    let body = super::super::protocol::prepare(&provider, &request)
        .unwrap()
        .request
        .body;
    assert_eq!(body["instructions"], "update");
    assert_eq!(body["input"].as_array().unwrap().len(), 1);
    selection.model.compat.supports_mid_convo_system_messages = Some(true);
    request.compat.supports_mid_convo_system_messages = Some(true);
    let body = super::super::protocol::prepare(&provider, &request)
        .unwrap()
        .request
        .body;
    assert_eq!(body["instructions"], "initial");
    assert_eq!(
        body["input"][1],
        json!({"role":"developer","content":"update"})
    );
}

fn tool_item() -> Value {
    json!({"type":"function_call","id":"fc_1","call_id":"call_1","name":"read","arguments":"{\"path\":\"foo\"}"})
}
fn reasoning_item() -> Value {
    json!({"type":"reasoning","id":"rs_1","summary":[{"type":"summary_text","text":"think"}],"encrypted_content":"encrypted"})
}
fn text_item() -> Value {
    json!({"type":"message","id":"msg_1","role":"assistant","status":"completed","phase":"commentary",
        "content":[{"type":"output_text","text":"hello","annotations":[]}]})
}
fn response_value() -> Value {
    json!({"status":"completed","error":null,"output":[reasoning_item(), text_item(), tool_item()],
        "usage":{"input_tokens":20,"output_tokens":7,"total_tokens":27}})
}

#[test]
fn decoder_maps_deltas_usage_and_replays_encrypted_reasoning_and_phases() {
    let (selection, provider) = fixture();
    let mut decoder = Decoder::default();
    let mut message = Message::assistant();
    let events = [
        json!({"type":"response.output_item.added","output_index":0,"item":{"type":"reasoning","id":"rs_1"}}),
        json!({"type":"response.reasoning_summary_text.delta","output_index":0,"delta":"think"}),
        json!({"type":"response.output_item.added","output_index":1,"item":{"type":"message","id":"msg_1"}}),
        json!({"type":"response.output_text.delta","output_index":1,"delta":"hel"}),
        json!({"type":"response.output_item.added","output_index":2,"item":{"type":"function_call","id":"fc_1","call_id":"call_1","name":"read","arguments":""}}),
        json!({"type":"response.function_call_arguments.delta","output_index":2,"delta":"{\"path\":"}),
        json!({"type":"response.output_item.done","output_index":1,"item":text_item()}),
        json!({"type":"response.function_call_arguments.done","output_index":2,"arguments":"{\"path\":\"foo\"}"}),
        json!({"type":"response.output_item.done","output_index":2,"item":tool_item()}),
        json!({"type":"response.done","response":response_value()}),
    ];
    for event in events {
        for chunk in decoder
            .event(event, &selection.model.id, &provider)
            .unwrap()
        {
            super::super::apply_event(&mut message, &chunk).unwrap();
        }
    }
    assert_eq!(message.text, "hello");
    assert_eq!(message.reasoning, "think");
    assert_eq!(message.tokens, Some(27));
    assert_eq!(message.calls.len(), 1);
    assert_eq!(message.calls[0].id, "call_1");
    assert_eq!(message.calls[0].arguments, "{\"path\":\"foo\"}");
    let persisted: Message =
        serde_json::from_value(serde_json::to_value(&message).unwrap()).unwrap();
    let mut session = Session::new(std::path::Path::new("/tmp"), &selection, String::new());
    session.messages.push(persisted);
    let body = super::super::test_support::encoded_request(&session, &selection, &provider);
    assert_eq!(body["input"][0]["encrypted_content"], "encrypted");
    assert_eq!(body["input"][1]["phase"], "commentary");
    assert_eq!(body["input"][2]["id"], "fc_1");
    let mut foreign = selection.clone();
    foreign.model.id = "another-model".into();
    let body = super::super::test_support::encoded_request(&session, &foreign, &provider);
    assert!(!body["input"].to_string().contains("encrypted"));
    assert!(body["input"][1].get("id").is_none());
}

#[test]
fn failures_incomplete_responses_and_missing_slots_are_not_successful() {
    let (_, provider) = fixture();
    for event in [
        json!({"type":"error","message":"secret"}),
        json!({"type":"response.failed","response":{"error":{"message":"secret"}}}),
        json!({"type":"response.completed","response":{"status":"in_progress"}}),
        json!({"type":"response.output_text.delta","output_index":2,"delta":"secret"}),
    ] {
        let error = Decoder::default().event(event, "m", &provider).unwrap_err();
        assert!(!error.to_string().contains("secret"));
    }
    for (detail, expected) in [
        ("max_output_tokens", "length"),
        ("content_filter", "content_filter"),
    ] {
        let chunks = Decoder::default()
            .event(
                json!({"type":"response.incomplete","response":{
            "status":"incomplete","incomplete_details":{"reason":detail},"output":[tool_item()]}}),
                "m",
                &provider,
            )
            .unwrap();
        assert_eq!(
            match chunks.last().unwrap() {
                StreamEvent::Finish(reason) => reason.as_str(),
                _ => panic!("Expected terminal event"),
            },
            expected
        );
    }
}

#[tokio::test]
async fn responses_transport_handles_sse_json_headers_and_truncated_streams() {
    for (kind, response, expected) in [
        (
            "application/json",
            response_value().to_string(),
            Some("tool_calls"),
        ),
        (
            "text/event-stream",
            format!(
                "data: {}\n\n",
                json!({"type":"response.completed","response":response_value()})
            ),
            Some("tool_calls"),
        ),
        ("text/event-stream", "data: [DONE]\n\n".into(), None),
    ] {
        let (selection, mut provider) = fixture();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        provider.base_url = format!("http://{}", listener.local_addr().unwrap());
        provider.api_key = Some("test-key".into());
        let app = Router::new().route(
            "/responses",
            post(move |headers: HeaderMap, Json(body): Json<Value>| {
                let response = response.clone();
                async move {
                    assert_eq!(headers["authorization"], "Bearer test-key");
                    for key in [
                        "chatgpt-account-id",
                        "openai-beta",
                        "session-id",
                        "originator",
                    ] {
                        assert!(!headers.contains_key(key));
                    }
                    assert_eq!(body["prompt_cache_key"], "session");
                    assert_eq!(body["max_output_tokens"], 64);
                    assert!(body.get("messages").is_none());
                    ([("content-type", kind)], response)
                }
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let message = Arc::new(Mutex::new(Message::assistant()));
        let mut body = CompletionRequest::new(&selection, &provider, 64);
        body.cache_key = Some("session".into());
        let result = super::super::stream(
            &reqwest::Client::new(),
            &provider,
            body,
            Timeouts::new(Duration::from_secs(2)),
            &CancellationToken::new(),
            |chunk| {
                let message = message.clone();
                async move { super::super::apply_event(&mut *message.lock().await, &chunk) }
            },
        )
        .await;
        server.abort();
        let _ = server.await;
        if let Some(expected) = expected {
            assert_eq!(result.unwrap().as_str(), expected);
            assert_eq!(message.lock().await.text, "hello");
            assert_eq!(message.lock().await.tokens, Some(27));
        } else {
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("before completion")
            );
        }
    }
}

#[test]
fn decoder_preserves_multiple_reasoning_parts_and_backfills_signatures() {
    let (_, provider) = fixture();
    let mut decoder = Decoder::default();
    let mut message = Message::assistant();
    let item = json!({"type":"reasoning","id":"rs_1","summary":[
        {"type":"summary_text","text":"first"},{"type":"summary_text","text":"second"}],
        "encrypted_content":"signature"});
    let mut terminal = item.clone();
    terminal
        .as_object_mut()
        .unwrap()
        .shift_remove("encrypted_content");
    for event in [
        json!({"type":"response.output_item.added","output_index":0,"item":{"type":"reasoning","id":"rs_1"}}),
        json!({"type":"response.reasoning_summary_text.delta","output_index":0,"summary_index":0,"delta":"first"}),
        json!({"type":"response.reasoning_summary_part.done","output_index":0,"summary_index":0}),
        json!({"type":"response.reasoning_summary_text.delta","output_index":0,"summary_index":1,"delta":"second"}),
        json!({"type":"response.output_item.done","output_index":0,"item":item}),
        json!({"type":"response.completed","response":{"status":"completed","output":[terminal]}}),
    ] {
        for chunk in decoder.event(event, "model", &provider).unwrap() {
            super::super::apply_event(&mut message, &chunk).unwrap();
        }
    }
    assert_eq!(message.reasoning, "first\n\nsecond");
    assert_eq!(
        message.provider_state.unwrap().items[0]["encrypted_content"],
        "signature"
    );
}

#[test]
fn decoder_requires_finalized_items_and_bounds_tool_indices() {
    let (_, provider) = fixture();
    let mut decoder = Decoder::default();
    let chunks = decoder
        .event(
            json!({"type":"response.output_item.done","output_index":300,"item":tool_item()}),
            "m",
            &provider,
        )
        .unwrap();
    assert_eq!(
        match &chunks[0] {
            StreamEvent::ToolCall { index, .. } => *index,
            _ => panic!("Expected tool delta"),
        },
        0
    );
    assert!(
        decoder
            .event(
                json!({"type":"response.output_item.added","output_index":1024,"item":tool_item()}),
                "m",
                &provider
            )
            .is_err()
    );
    let mut decoder = Decoder::default();
    decoder
        .event(
            json!({"type":"response.output_item.added","output_index":0,"item":tool_item()}),
            "m",
            &provider,
        )
        .unwrap();
    assert!(
        decoder
            .event(
                json!({"type":"response.completed","response":{"status":"completed"}}),
                "m",
                &provider
            )
            .is_err()
    );
}

#[test]
fn context_estimate_includes_stateless_replay_and_does_not_persist_endpoint_secrets() {
    let (selection, mut provider) = fixture();
    provider.base_url = "https://user:password@example.com/backend-api".into();
    let mut session = Session::new(std::path::Path::new("/tmp"), &selection, String::new());
    let before = super::super::ContextEstimate::new(&session, &selection, &provider)
        .measurement()
        .input_bytes;
    session.messages.push(Message {
        role: "assistant".into(),
        provider_state: Some(ProviderState {
            protocol: API.into(),
            model: selection.model.id.clone(),
            source: source(&provider),
            items: vec![json!({"type":"reasoning","encrypted_content":"x".repeat(9000)})],
        }),
        ..Message::default()
    });
    let after = super::super::ContextEstimate::new(&session, &selection, &provider)
        .measurement()
        .input_bytes;
    assert!(after - before > 9000);
    assert!(
        !serde_json::to_string(&session)
            .unwrap()
            .contains("password")
    );
}

#[test]
fn foreign_base_url_does_not_replay_provider_items() {
    let (selection, provider) = fixture();
    let mut request = CompletionRequest::new(&selection, &provider, 32);
    request.inputs.push(Input::Assistant {
        text: "text".into(),
        reasoning: String::new(),
        calls: Vec::new(),
        state: Some(ProviderState {
            protocol: API.into(),
            model: selection.model.id.clone(),
            source: "other-endpoint".into(),
            items: vec![reasoning_item()],
        }),
    });
    let body = super::super::protocol::prepare(&provider, &request)
        .unwrap()
        .request
        .body;
    assert_eq!(body["input"][0]["content"][0]["text"], "text");
}
