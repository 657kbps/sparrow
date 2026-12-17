use super::*;
use crate::core::{config, session::Store, test_support::configured_home};
use axum::{Json, Router, routing::post};
use serde_json::Value;

#[tokio::test]
async fn tool_images_survive_reload_and_follow_each_protocols_tool_group_rules() {
    for (api, dialect, model) in [
        ("openai-responses", "openai", "gpt-5"),
        ("openai-completions", "openai", "gpt-5"),
        // Sparrow's configured input must win over Rig's model-name/catalog rules.
        ("openai-responses", "openai", "gpt-4"),
        ("openai-completions", "openai", "gpt-4"),
        ("openai-completions", "deepseek", "deepseek-flash"),
        ("openai-completions", "xiaomimimo", "mimo-v2.5-pro"),
        ("openai-completions", "xiaomimimo", "mimo-v2.6-pro"),
        ("openai-completions", "xiaomimimo", "mimo-v2.6-flash"),
        ("anthropic-messages", "anthropic", "claude-sonnet-4-6"),
        ("anthropic-messages", "zai", "glm-5"),
    ] {
        let home = configured_home();
        let (_, models) = config::load(home.path()).await.unwrap();
        let mut selection = models
            .select(
                &config::Config::default(),
                "deepseek",
                "deepseek-flash",
                Some("off"),
            )
            .unwrap();
        selection.provider = "openai-responses".into();
        let mut provider = models.providers["deepseek"].clone();
        provider.api = api.into();
        provider.rig_provider = Some(dialect.into());
        provider.api_key = Some("test-key".into());
        selection.model.id = model.into();
        let captured = Arc::new(Mutex::new(Vec::<Value>::new()));
        let requests = captured.clone();
        let handler = move |Json(body): Json<Value>| {
            let requests = requests.clone();
            let model = model.to_owned();
            async move {
                requests.lock().await.push(body);
                let stream = if api == "anthropic-messages" {
                    format!(
                        "event: message_start\ndata: {}\n\n\
                         event: content_block_start\ndata: {}\n\n\
                         event: content_block_delta\ndata: {}\n\n\
                         event: content_block_stop\ndata: {}\n\n\
                         event: message_delta\ndata: {}\n\n\
                         event: message_stop\ndata: {}\n\n",
                        json!({"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","model":model,"content":[],"stop_reason":null,"stop_sequence":null,"usage":{"input_tokens":10,"output_tokens":0}}}),
                        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
                        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"done"}}),
                        json!({"type":"content_block_stop","index":0}),
                        json!({"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},"usage":{"output_tokens":1}}),
                        json!({"type":"message_stop"}),
                    )
                } else {
                    let event = if api == "openai-completions" {
                        json!({"id":"reply","choices":[{"index":0,"delta":{"content":"done"},"finish_reason":"stop"}]})
                    } else {
                        json!({"type":"response.completed","response":{"id":"reply","status":"completed","output":[
                            {"type":"message","id":"answer","role":"assistant","content":[{"type":"output_text","text":"done","annotations":[]}]}
                        ]}})
                    };
                    format!("data: {event}\n\n")
                };
                ([("content-type", "text/event-stream")], stream)
            }
        };
        let app = Router::new()
            .route("/responses", post(handler.clone()))
            .route("/chat/completions", post(handler.clone()))
            .route("/v1/messages", post(handler));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        provider.base_url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut session = Session::new(home.path(), &selection, String::new());
        let user_url = "data:image/jpeg;base64,/9j/4A==";
        let mut user = Message::user("inspect the image and text".into());
        user.images = vec![json!({"image_url":{"url":user_url}})];
        session.messages.push(user);
        session.messages.push(Message {
            calls: vec![
                ToolCall {
                    id: "call_image".into(),
                    name: "read".into(),
                    arguments: "{\"path\":\"image.png\"}".into(),
                },
                ToolCall {
                    id: "call_text".into(),
                    name: "read".into(),
                    arguments: "{\"path\":\"text.txt\"}".into(),
                },
            ],
            finished_at: Some(now()),
            ..Message::assistant()
        });
        let url = "data:image/png;base64,iVBORw0KGgo=";
        session.messages.push(Message {
            role: "tool".into(),
            text: "Image: image.png".into(),
            tool_call_id: "call_image".into(),
            tool_name: "read".into(),
            images: vec![json!({"type":"image_url","image_url":{"url":url,"detail":"high"}})],
            finished_at: Some(now()),
            ..Message::default()
        });
        session.messages.push(Message {
            role: "tool".into(),
            text: "text result".into(),
            tool_call_id: "call_text".into(),
            tool_name: "read".into(),
            finished_at: Some(now()),
            ..Message::default()
        });
        let store = Store::new(home.path(), home.path());
        store.save(&session).await.unwrap();
        let restored = store.load(Some(&session.id)).await.unwrap().unwrap();
        for images in [true, false] {
            selection.model.input = if images {
                vec!["text".into(), "image".into()]
            } else {
                vec!["text".into()]
            };
            let body = request(&restored, &selection, &provider);
            assert!(
                matches!(&body.inputs[3], Input::ToolResult { images: parts, .. } if parts.len() == usize::from(images))
            );
            stream(
                &reqwest::Client::new(),
                &provider,
                body,
                config::Config::default().agent.timeouts(),
                &CancellationToken::new(),
                |_| async { Ok(()) },
            )
            .await
            .unwrap();
            let requests = captured.lock().await;
            let sent = requests.last().unwrap();
            assert_eq!(
                sent.to_string().contains("iVBORw0KGgo="),
                images,
                "{api}/{dialect}/{model}: {sent}"
            );
            assert_eq!(
                sent.to_string().contains("/9j/4A=="),
                images,
                "{api}/{dialect}/{model}"
            );
            assert!(!sent.to_string().contains("model does not support images"));
            if api == "anthropic-messages" {
                let messages = sent["messages"].as_array().unwrap();
                let user_parts = messages[0]["content"].as_array().unwrap();
                assert_eq!(
                    user_parts.iter().any(|p| p["type"] == "image"
                        && p["source"]["type"] == "base64"
                        && p["source"]["media_type"] == "image/jpeg"
                        && p["source"]["data"] == "/9j/4A=="),
                    images
                );
                let result_msg = messages
                    .iter()
                    .find(|m| {
                        m["role"] == "user"
                            && m["content"]
                                .as_array()
                                .is_some_and(|c| c.iter().any(|p| p["tool_use_id"] == "call_image"))
                    })
                    .unwrap();
                let results = result_msg["content"].as_array().unwrap();
                let img_result = results
                    .iter()
                    .find(|p| p["tool_use_id"] == "call_image")
                    .unwrap();
                assert!(results.iter().any(|p| p["tool_use_id"] == "call_text"));
                if images {
                    let parts = img_result["content"].as_array().unwrap();
                    assert_eq!(parts[0]["text"], "Image: image.png");
                    assert_eq!(parts[1]["type"], "image");
                    assert_eq!(parts[1]["source"]["type"], "base64");
                    assert_eq!(parts[1]["source"]["media_type"], "image/png");
                    assert_eq!(parts[1]["source"]["data"], "iVBORw0KGgo=");
                } else {
                    assert!(
                        !img_result.to_string().contains("\"type\":\"image\""),
                        "{img_result}"
                    );
                }
            } else if api == "openai-completions" {
                let messages = sent["messages"].as_array().unwrap();
                let first = messages
                    .iter()
                    .position(|message| message["tool_call_id"] == "call_image")
                    .unwrap();
                assert_eq!(messages[first]["role"], "tool");
                assert_eq!(messages[first + 1]["tool_call_id"], "call_text");
                if images {
                    let attachment = &messages[first + 2];
                    assert_eq!(attachment["role"], "user");
                    assert_eq!(attachment["content"][1]["image_url"]["url"], url);
                    assert_eq!(attachment["content"][1]["image_url"]["detail"], "high");
                }
            } else {
                let input = sent["input"].as_array().unwrap();
                let first = input
                    .iter()
                    .position(|item| item["type"] == "function_call_output")
                    .unwrap();
                assert_eq!(input[first]["call_id"], "call_image");
                assert_eq!(input[first + 1]["call_id"], "call_text");
                if images {
                    assert_eq!(input[first]["output"][1]["type"], "input_image");
                    assert_eq!(input[first]["output"][1]["image_url"], url);
                    assert_eq!(input[first]["output"][1]["detail"], "high");
                } else {
                    assert_eq!(input[first]["output"], "Image: image.png");
                }
            }
        }
        server.abort();
        let _ = server.await;
    }
}

#[tokio::test]
async fn tool_image_estimates_do_not_count_base64_twice() {
    let home = configured_home();
    let (_, models) = config::load(home.path()).await.unwrap();
    let selection = models
        .select(
            &config::Config::default(),
            "deepseek",
            "deepseek-flash",
            Some("off"),
        )
        .unwrap();
    let provider = &models.providers["deepseek"];
    let mut session = Session::new(home.path(), &selection, String::new());
    session.messages.push(Message {
        role: "tool".into(),
        images: vec![
            json!({"image_url":{"url":format!("data:image/png;base64,{}", "a".repeat(100_000))}}),
        ],
        ..Message::default()
    });
    let first = ContextEstimate::new(&session, &selection, provider)
        .measurement()
        .input_bytes;
    session.messages[0].images[0]["image_url"]["url"] =
        json!(format!("data:image/png;base64,{}", "a".repeat(200_000)));
    assert_eq!(
        ContextEstimate::new(&session, &selection, provider)
            .measurement()
            .input_bytes,
        first
    );
}
