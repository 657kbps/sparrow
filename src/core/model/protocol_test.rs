use super::*;
use super::{
    adapter::{ProtocolAdapter, StreamDecoder},
    types::{Capabilities, DecoderOptions, PreparedRequest},
};
use axum::{Json, Router, routing::post};
use serde_json::Value;
use std::time::Duration;

// A non-OpenAI adapter demonstrates that neither framing nor the agent needs
// choices/delta or Responses item types when adding another protocol.
struct Native;
impl ProtocolAdapter for Native {
    fn id(&self) -> &'static str {
        "test-native"
    }
    fn capabilities(&self, _: &crate::core::config::Compat) -> Capabilities {
        Capabilities::default()
    }
    fn endpoint(&self, provider: &Provider) -> Result<reqwest::Url> {
        adapter::endpoint(&provider.base_url, "/native")
    }
    fn prepare(
        &self,
        request: &CompletionRequest,
        options: &DecoderOptions,
    ) -> Result<PreparedRequest> {
        Ok(PreparedRequest {
            protocol: self.id(),
            model: request.model.clone(),
            body: json!({"prompt":request.instructions()}),
            decoder: options.clone(),
        })
    }
    fn decoder(&self, _: DecoderOptions) -> Box<dyn StreamDecoder> {
        Box::new(NativeDecoder(false))
    }
}
struct NativeDecoder(bool);
impl StreamDecoder for NativeDecoder {
    fn decode(&mut self, value: Value) -> Result<Vec<StreamEvent>> {
        self.0 = true;
        Ok(vec![
            StreamEvent::Text(value["answer"].as_str().unwrap().into()),
            StreamEvent::Finish(FinishReason::Stop),
        ])
    }
    fn response(&mut self, value: Value) -> Result<Vec<StreamEvent>> {
        self.decode(value)
    }
    fn finish(&mut self) -> Result<()> {
        ensure!(self.0, "Unfinished test-native response");
        Ok(())
    }
}
#[tokio::test]
async fn registered_protocol_uses_shared_transport_and_normalized_events() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider = Provider {
        api: "test-native".into(),
        base_url: format!("http://{}", listener.local_addr().unwrap()),
        api_key: None,
        compat: Default::default(),
        models: Vec::new(),
    };
    let app = Router::new().route(
        "/native",
        post(|Json(body): Json<Value>| async move {
            assert_eq!(body, json!({"prompt":"rules"}));
            Json(json!({"answer":"native reply"}))
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut registry = protocol::ProtocolRegistry::default();
    registry.register(Arc::new(Native)).unwrap();
    assert!(registry.register(Arc::new(Native)).is_err());
    let mut request = empty_request();
    request.inputs.push(Input::instructions("rules".into()));
    let prepared = protocol::prepare_with(&registry, &provider, &request).unwrap();
    let message = Arc::new(Mutex::new(Message::assistant()));
    let result = transport::run(
        &reqwest::Client::new(),
        &provider,
        prepared,
        Timeouts::new(Duration::from_secs(2)),
        &CancellationToken::new(),
        |event| {
            let message = message.clone();
            async move { apply_event(&mut *message.lock().await, &event) }
        },
    )
    .await;
    server.abort();
    let _ = server.await;
    assert_eq!(result.unwrap(), FinishReason::Stop);
    assert_eq!(message.lock().await.text, "native reply");
}
#[test]
fn registry_only_accepts_supported_apis_and_old_codex_is_rejected() {
    assert!(supported_api("openai-completions"));
    assert!(supported_api("openai-responses"));
    assert!(!supported_api("openai-codex-responses"));
    assert!(!supported_api("unknown"));
}
#[test]
fn partial_usage_events_do_not_discard_cached_and_reasoning_counts() {
    let mut message = Message::assistant();
    apply_event(
        &mut message,
        &StreamEvent::Usage(Usage {
            input_tokens: Some(20),
            output_tokens: Some(7),
            cached_input_tokens: Some(12),
            reasoning_tokens: Some(3),
            ..Default::default()
        }),
    )
    .unwrap();
    apply_event(
        &mut message,
        &StreamEvent::Usage(Usage {
            total_tokens: Some(27),
            ..Default::default()
        }),
    )
    .unwrap();
    let saved: Message = serde_json::from_value(serde_json::to_value(&message).unwrap()).unwrap();
    assert_eq!(saved.tokens, Some(27));
    assert_eq!(saved.usage.unwrap(), message.usage.unwrap());
}
#[test]
fn chat_never_replays_responses_state_and_grammar_falls_back_to_function_tools() {
    let models: crate::core::config::Models =
        serde_json::from_str(include_str!("../../../assets/models.example.json")).unwrap();
    let provider = &models.providers["deepseek"];
    let selection = Selection {
        provider: "deepseek".into(),
        model: provider.models[0].clone(),
        thinking: "off".into(),
    };
    let mut session = Session::new(std::path::Path::new("/tmp"), &selection, String::new());
    let mut config = crate::core::config::Config::default();
    config.tool_grammars.insert(
        "bash".into(),
        crate::core::registry::Grammar {
            syntax: "regex".into(),
            definition: ".+".into(),
            input_property: "command".into(),
        },
    );
    session.sync_tools(crate::core::registry::configured(tools::definitions(), &config).unwrap());
    session.messages.push(Message {
        text: "public text".into(),
        provider_state: Some(ProviderState {
            protocol: "openai-responses".into(),
            model: selection.model.id.clone(),
            source: protocol::source(provider),
            items: vec![json!({"encrypted_content":"private-state"})],
        }),
        ..Message::assistant()
    });
    let body = encoded_request(&session, &selection, provider);
    assert!(!body.to_string().contains("private-state"));
    assert!(
        body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .all(|tool| tool["type"] == "function")
    );
    assert!(
        body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message["content"] == "public text")
    );
}
#[test]
fn changing_origin_invalidates_context_calibration() {
    let models: crate::core::config::Models =
        serde_json::from_str(include_str!("../../../assets/models.example.json")).unwrap();
    let mut provider = models.providers["deepseek"].clone();
    let selection = Selection {
        provider: "deepseek".into(),
        model: provider.models[0].clone(),
        thinking: "off".into(),
    };
    let session = Session::new(std::path::Path::new("/tmp"), &selection, String::new());
    provider.api_key = Some("first-account".into());
    let first = ContextEstimate::new(&session, &selection, &provider).measurement();
    provider.api_key = Some("second-account".into());
    assert_ne!(
        first.key,
        ContextEstimate::new(&session, &selection, &provider)
            .measurement()
            .key
    );
    assert!(!serde_json::to_string(&session).unwrap().contains("account"));
}
