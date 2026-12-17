//! Rig owns provider encoding, response folding and stream framing. This module
//! projects Sparrow's persisted conversation and maps provisional/final UI content.
use super::super::provider_registry::Protocol;
use super::*;
use anyhow::{Context, bail};
use futures_util::StreamExt;
use rig_core::message::{ImageMediaType, MimeType};
use rig_core::{
    completion::{CompletionRequest as RigRequest, CompletionResponse, ToolDefinition},
    message::{
        AssistantContent, AssistantMessage, DocumentMediaType, Message as RigMessage, ToolFunction,
        ToolName, UserContent,
    },
    providers::registry::ProviderConfig,
    streaming::{Item, StreamEvent as RigEvent},
};
use std::collections::HashMap;

pub(super) fn source(provider: &Provider, name: &str) -> String {
    let identity = super::super::config::credential(provider.api_key.as_deref())
        .ok()
        .flatten();
    fingerprint(provider, name, identity.as_deref())
}

fn fingerprint(provider: &Provider, name: &str, identity: Option<&str>) -> String {
    crate::core::digest_hex(format!(
        "{name}:{}:{}:{:?}:{identity:?}",
        provider.api, provider.base_url, provider.rig_provider
    ))
}

fn parse_data_url(
    url: &str,
) -> (
    rig_core::message::DocumentSourceKind,
    Option<ImageMediaType>,
) {
    let Some(rest) = url.strip_prefix("data:") else {
        return (
            rig_core::message::DocumentSourceKind::Url(url.to_owned()),
            None,
        );
    };
    let Some((mime, data)) = rest.split_once(";base64,") else {
        return (
            rig_core::message::DocumentSourceKind::Base64(String::new()),
            None,
        );
    };
    if data.is_empty() {
        return (
            rig_core::message::DocumentSourceKind::Base64(String::new()),
            None,
        );
    }
    let normalized = match mime.trim().to_ascii_lowercase().as_str() {
        "image/jpg" => "image/jpeg".to_owned(),
        other => other.to_owned(),
    };
    let media_type = ImageMediaType::from_mime_type(&normalized);
    (
        rig_core::message::DocumentSourceKind::Base64(data.to_owned()),
        media_type,
    )
}

fn image_part(image: &types::Image) -> rig_core::message::Image {
    let (data, media_type) = parse_data_url(&image.url);
    rig_core::message::Image {
        data,
        media_type,
        detail: serde_json::from_value(json!(image.detail)).ok(),
        native: None,
    }
}

fn audio_part(audio: &types::Audio) -> UserContent {
    let media_type = rig_core::message::AudioMediaType::from_mime_type(&audio.media_type);
    UserContent::Audio(rig_core::message::Audio {
        data: rig_core::message::DocumentSourceKind::Base64(audio.data.clone()),
        media_type,
    })
}

fn document_part(document: &types::Document) -> UserContent {
    let Some(media_type) = DocumentMediaType::from_mime_type(&document.media_type) else {
        return UserContent::text(format!(
            "[Document attachment omitted: unsupported MIME type {}]",
            document.media_type
        ));
    };
    UserContent::Document(rig_core::message::Document {
        data: rig_core::message::DocumentSourceKind::Base64(document.data.clone()),
        media_type: Some(media_type),
        additional_params: None,
    })
}

pub(super) fn project(request: &CompletionRequest, provider: &Provider) -> Result<RigRequest> {
    project_with_source(request, provider, &source(provider, &request.provider_name))
}

fn project_with_source(
    request: &CompletionRequest,
    provider: &Provider,
    request_source: &str,
) -> Result<RigRequest> {
    let mut messages = Vec::new();
    if let Some(text) = request.inputs.iter().rev().find_map(|input| match input {
        Input::Instructions { text, .. } if !text.is_empty() => Some(text),
        _ => None,
    }) {
        messages.push(RigMessage::System {
            content: text.clone(),
        });
    }
    let mut names = HashMap::new();
    for input in &request.inputs {
        match input {
            Input::Instructions { .. } => {}
            Input::User(content) => {
                let content = content
                    .iter()
                    .map(|content| match content {
                        Content::Text(text) => UserContent::text(text),
                        Content::Image(image) => UserContent::Image(image_part(image)),
                        Content::Audio(audio) => audio_part(audio),
                        Content::Document(document) => document_part(document),
                    })
                    .collect();
                messages.push(RigMessage::User { content });
            }
            Input::Assistant {
                text,
                reasoning,
                calls,
                state,
            } => {
                for call in calls {
                    names.insert(call.id.clone(), call.name.clone());
                }
                let replay = state.as_ref().filter(|state| {
                    state.protocol == provider.api
                        && state.model == request.model
                        && state.source == request_source
                });
                if let Some(state) = state {
                    let head = state.items.first().and_then(|item| {
                        serde_json::from_value::<AssistantMessage>(item.clone()).ok()
                    });
                    let opaque_checkpoint = head.as_ref().is_some_and(|head| head.content.iter().any(|part| matches!(part, AssistantContent::Opaque(item) if item.kind() == Some("compaction"))));
                    ensure!(
                        !opaque_checkpoint,
                        "Native remote compaction is no longer supported; rewind before compaction or start a new session"
                    );
                }
                let head = if let Some(state) = replay {
                    ensure!(
                        state.items.len() == 1,
                        "Unsupported legacy provider state; start a new session"
                    );
                    serde_json::from_value::<AssistantMessage>(state.items[0].clone())
                        .context("Unsupported provider state; start a new session")?
                } else {
                    let mut content = Vec::new();
                    if !reasoning.is_empty() {
                        content.push(AssistantContent::Reasoning(
                            rig_core::message::Reasoning::new(reasoning),
                        ));
                    }
                    if !text.is_empty() {
                        content.push(AssistantContent::text(text));
                    }
                    for call in calls {
                        content.push(AssistantContent::ToolCall(
                            rig_core::message::ToolCall::from_wire(
                                &call.id,
                                ToolFunction::parse(ToolName::new(&call.name)?, &call.arguments),
                            ),
                        ));
                    }
                    AssistantMessage::new(content)
                };
                if !head.content.is_empty() {
                    messages.push(RigMessage::Assistant(head));
                }
            }
            Input::ToolResult {
                id,
                text,
                structured,
                images,
                is_error,
            } => {
                let name = names
                    .get(id)
                    .context("Tool result has no matching declared call")?;
                let mut content = vec![rig_core::message::ToolResultContent::Text(
                    rig_core::message::Text::new(text),
                )];
                if let Some(value) = structured {
                    content.push(rig_core::message::ToolResultContent::Json {
                        value: value.clone(),
                    });
                }
                content.extend(
                    images.iter().map(|image| {
                        rig_core::message::ToolResultContent::Image(image_part(image))
                    }),
                );
                let result = rig_core::message::ToolResult {
                    call: rig_core::message::CallId::from_wire(id),
                    name: ToolName::new(name)?,
                    content,
                    is_error: *is_error,
                };
                messages.push(RigMessage::tool_results(vec![result]));
            }
        }
    }
    let tools = request
        .current_tools()
        .into_iter()
        .map(|tool| ToolDefinition {
            name: ToolName::new(tool.name).expect("Validated tool name"),
            description: tool.description,
            parameters: tool.parameters,
        })
        .collect();
    let mut result = RigRequest::new("");
    result.chat_history = messages;
    result.tools = tools;
    result.max_tokens = Some(request.max_output_tokens);
    if let Some(effort) = &request.reasoning {
        use rig_core::completion::{Effort, OnUnsupported, Reasoning};
        let reasoning = if matches!(effort.as_str(), "off" | "none") {
            Reasoning::Off
        } else {
            let parsed = serde_json::from_value::<Effort>(json!(effort))
                .context("Unsupported reasoning effort")?;
            anthropic_budget_reasoning(provider, request, parsed)
                .unwrap_or(Reasoning::Effort(parsed))
        };
        result.options.reasoning = Some(reasoning);
        result.options.on_unsupported = Some(OnUnsupported::Ignore);
    }
    Ok(result)
}

fn anthropic_budget_reasoning(
    provider: &Provider,
    request: &CompletionRequest,
    effort: rig_core::completion::Effort,
) -> Option<rig_core::completion::Reasoning> {
    use rig_core::completion::{Effort, Reasoning};
    if Protocol::parse(&provider.api).ok()? != Protocol::AnthropicMessages {
        return None;
    }
    let dialect = provider.rig_provider.as_deref().unwrap_or_else(|| {
        super::super::provider_registry::default_dialect(
            &request.provider_name,
            Protocol::AnthropicMessages,
        )
    });
    let vendor = super::super::provider_registry::resolve(dialect, Protocol::AnthropicMessages)
        .ok()?
        .vendor();
    if vendor != "anthropic" {
        return None;
    }
    let spec = rig_core::providers::anthropic::completion::claude_spec(&request.model)?;
    if !spec.reasoning.levels.is_empty() {
        return None;
    }
    let range = spec.reasoning.budget.as_ref()?;
    let max_allowed =
        u32::try_from(request.max_output_tokens.saturating_sub(1)).unwrap_or(u32::MAX);
    let upper = (*range.end()).min(max_allowed);
    let lower = (*range.start()).max(1024);
    if lower > upper {
        return None;
    }
    let desired = match effort {
        Effort::Minimal | Effort::Low => request.max_output_tokens / 4,
        Effort::Medium => request.max_output_tokens / 2,
        Effort::High => request.max_output_tokens.saturating_mul(3) / 4,
        Effort::XHigh | Effort::Max => request.max_output_tokens.saturating_mul(4) / 5,
        _ => request.max_output_tokens / 2,
    };
    let tokens = u32::try_from(desired)
        .unwrap_or(u32::MAX)
        .clamp(lower, upper);
    Some(Reasoning::Budget { tokens })
}

async fn client(provider: &Provider, name: &str) -> Result<(ProviderConfig, String)> {
    let protocol = Protocol::parse(&provider.api)?;
    let identity = super::super::config::credential(provider.api_key.as_deref())?;
    let key = identity.clone().unwrap_or_default();
    let dialect = provider
        .rig_provider
        .as_deref()
        .unwrap_or_else(|| super::super::provider_registry::default_dialect(name, protocol));
    let config = super::super::provider_registry::config(dialect, protocol, &key)?;
    let config = match config {
        ProviderConfig::OpenAi(mut cfg) => {
            cfg = cfg.with_base_url(&provider.base_url);
            // Some dialects (Copilot) choose Chat vs Responses from the model ID.
            // Preserve that SDK default for their completions preset instead of forcing
            // every discovered model onto Chat; an explicit Responses selection wins.
            let model_routing = cfg
                .dialect
                .quirks
                .hooks
                .is_some_and(|hooks| hooks.model_route.is_some());
            if !model_routing || protocol != Protocol::OpenAiCompletions {
                cfg = cfg.with_route(match protocol {
                    Protocol::OpenAiCompletions => rig_core::providers::openai::Route::Chat,
                    Protocol::OpenAiResponses => rig_core::providers::openai::Route::Responses,
                    Protocol::AnthropicMessages => {
                        bail!("OpenAI configuration cannot be used with anthropic-messages")
                    }
                });
            }
            ProviderConfig::OpenAi(cfg)
        }
        ProviderConfig::Anthropic(cfg) => {
            ProviderConfig::Anthropic(cfg.with_base_url(&provider.base_url))
        }
        _ => bail!("Unsupported Rig provider configuration family"),
    };
    // The cache/environment may change while this request is running. Replay
    // and persisted state must use the identity of the actual resolved credential.
    let request_source = fingerprint(provider, name, identity.as_deref());
    Ok((config, request_source))
}

fn build_model(
    config: ProviderConfig,
    model_name: &str,
    supports_images: bool,
    timed: super::rig_http::TimedClient,
) -> Result<rig_core::driver::DynModel<rig_core::operation::Completion>> {
    use rig_core::driver::Model;
    match config {
        ProviderConfig::OpenAi(cfg) => {
            let wire = super::rig_wire::ConfiguredWire::new(
                rig_core::providers::openai::wire::OpenAiWire::new(cfg, model_name),
                supports_images,
            );
            Ok(Model::new(wire, timed).erase())
        }
        ProviderConfig::Anthropic(cfg) => {
            let prompt_caching = matches!(cfg.dialect.name, "anthropic" | "minimax");
            let mut wire = cfg.connect(timed.clone()).completion(model_name).wire;
            if prompt_caching {
                wire = wire.with_prompt_caching();
            }
            let wire = super::rig_wire::ConfiguredWire::new(wire, supports_images);
            Ok(Model::new(wire, timed).erase())
        }
        _ => bail!("Unsupported Rig provider configuration family"),
    }
}

pub(super) async fn run<F, Fut>(
    client_http: &reqwest::Client,
    provider: &Provider,
    request: CompletionRequest,
    timeouts: Timeouts,
    cancel: &CancellationToken,
    mut on_event: F,
) -> Result<CompletionResponse>
where
    F: FnMut(StreamEvent) -> Fut,
    Fut: Future<Output = Result<()>>,
{
    let (config, request_source) = tokio::select! {
        biased;
        _ = cancel.cancelled() => bail!("Generation cancelled"),
        result = tokio::time::timeout(
            timeouts.response,
            client(provider, &request.provider_name),
        ) => result.context("Authentication timed out")??,
    };
    let body = project_with_source(&request, provider, &request_source)?;
    let timed = super::rig_http::TimedClient::new(client_http.clone(), timeouts);
    let model = build_model(config, &request.model, request.supports_images, timed)?;
    // Rig owns framing; TimedClient bounds headers and raw bytes, not the
    // decoded content events (which may omit lifecycle frames and keepalives).
    let mut stream = model.stream(body).map_err(request_error)?;
    loop {
        let item = tokio::select! {
            biased;
            _ = cancel.cancelled() => bail!("Generation cancelled"),
            result = stream.next() => result,
        };
        let Some(item) = item else { break };
        if let Item::Event(event) = item.map_err(request_error)? {
            match event {
                RigEvent::Text { text, .. } => on_event(StreamEvent::Text(text)).await?,
                RigEvent::Reasoning { text, .. } => on_event(StreamEvent::Reasoning(text)).await?,
                _ => {}
            }
        }
    }
    let response = stream.finish().await.map_err(request_error)?;
    validate_response_with_limit(&response, Some(request.max_output_tokens))?;
    // Deltas are provisional: a provider can restate a part at its end or
    // finalize parts in a different order. Use Rig's authoritative fold rather
    // than maintaining a second part state machine for UI/auxiliary consumers.
    on_event(StreamEvent::Content {
        text: response.text(),
        reasoning: response.reasoning(),
    })
    .await?;
    let usage = Usage {
        input_tokens: response.usage.input_tokens,
        output_tokens: response.usage.output_tokens,
        total_tokens: response.usage.total_tokens,
        cached_input_tokens: response.usage.cached_input_tokens,
        reasoning_tokens: response.usage.reasoning_tokens,
    };
    on_event(StreamEvent::Usage(usage)).await?;
    on_event(StreamEvent::State(ProviderState {
        format_version: 1,
        protocol: provider.api.clone(),
        model: request.model.clone(),
        source: request_source,
        items: vec![serde_json::to_value(
            response.head().with_content(response.choice.clone()),
        )?],
    }))
    .await?;
    for (index, call) in response.tool_calls().enumerate() {
        on_event(StreamEvent::ToolCall {
            index,
            id: call.id.to_string(),
            name: call.function.name.to_string(),
            arguments: call
                .function
                .invalid_arguments
                .clone()
                .unwrap_or(serde_json::to_string(&call.function.arguments)?),
        })
        .await?;
    }
    on_event(StreamEvent::Finish(
        if response.tool_calls().next().is_some() {
            FinishReason::ToolCalls
        } else {
            FinishReason::Stop
        },
    ))
    .await?;
    Ok(response)
}

#[cfg(test)]
pub(super) fn validate_response(response: &CompletionResponse) -> Result<()> {
    validate_response_with_limit(response, None)
}

pub(super) fn validate_response_with_limit(
    response: &CompletionResponse,
    max_output_tokens: Option<u64>,
) -> Result<()> {
    ensure!(
        !response.choice.iter().any(|part| matches!(part, AssistantContent::Opaque(item) if item.kind() == Some("compaction"))),
        "Native remote compaction is no longer supported"
    );
    // Rig allows complete tool calls at a token-limit finish. Sparrow deliberately
    // uses a stricter side-effect policy, before feeding any turn to AgentRun.
    match response.finish_reason() {
        Some(FinishReason::Stop | FinishReason::ToolCalls) => {}
        Some(FinishReason::Length) => {
            return Err(anyhow::Error::new(OutputTokenLimit {
                max_output_tokens,
                has_tool_calls: response.tool_calls().next().is_some(),
            }));
        }
        Some(FinishReason::ContentFilter) => {
            bail!("Model response was blocked by content filtering; tool calls were not executed")
        }
        None => {
            return Err(anyhow::Error::new(NetworkFailure(
                "Model response ended without a finish reason; tool calls were not executed".into(),
            )));
        }
        _ => bail!("Model response did not complete normally; tool calls were not executed"),
    }
    // Complete turns with malformed arguments reach the coordinator only for
    // bounded error feedback. It rejects the WHOLE batch before authorization.
    // Truncation and abnormal finish reasons above remain terminal.
    let mut ids = std::collections::HashSet::new();
    for call in response.tool_calls() {
        ensure!(
            matches!(call.id, rig_core::message::CallId::Provider(_)),
            "Missing provider tool call ID; tools were not executed"
        );
        ensure!(
            ids.insert(call.id.to_string()),
            "Duplicate tool call ID; tools were not executed"
        );
    }
    Ok(())
}

fn request_error(error: rig_core::error::ProviderError) -> anyhow::Error {
    if let rig_core::error::ProviderError::Http(http) = &error
        && let rig_core::http_client::Error::Instance(source) = http.as_ref()
        && let Some(timeout) = source.downcast_ref::<super::rig_http::DeadlineExceeded>()
    {
        return anyhow::Error::new(NetworkFailure(timeout.to_string()));
    }
    let report = error.report();
    let mut message = format!(
        "Rig model request failed ({}, status={:?})",
        error.kind().code(),
        report.http_status
    );
    if matches!(
        error.kind(),
        rig_core::error::ErrorKind::Provider | rig_core::error::ErrorKind::ProviderResponse
    ) {
        // Keep the exact upstream body for the user, not just its classification.
        // This typed error must never be turned into model-facing tool feedback.
        let body = error.provider_response_body().unwrap_or(&report.message);
        message.push('\n');
        message.push_str(body);
        let input_limit = is_input_limit_error(&report, body);
        let failure = ProviderFailure {
            message,
            http_status: report.http_status,
            // Only missing-status provider errors gain retries. Keep existing
            // HTTP and input-recovery policies, including terminal HTTP 429.
            retryable: report.http_status.is_none()
                || (!input_limit && report.http_status != Some(429) && error.is_retryable()),
        };
        // HTTP 429 remains terminal, not oversized-input recovery, even when
        // its body misleadingly names context_length_exceeded.
        return if input_limit {
            anyhow::Error::new(super::InputContextLimit).context(failure)
        } else {
            anyhow::Error::new(failure)
        };
    }
    if matches!(error, rig_core::error::ProviderError::Truncated) || error.is_retryable() {
        message.push_str(&format!("; transport={}", transport_category(&error)));
        anyhow::Error::new(NetworkFailure(message))
    } else {
        anyhow::anyhow!(message)
    }
}

fn is_input_limit_error(report: &rig_core::error::ErrorReport, body: &str) -> bool {
    if report.http_status == Some(429) {
        return false;
    }
    if report.code.as_deref() == Some("context_length_exceeded") {
        return true;
    }
    if report.code.as_deref() == Some("invalid_request_error") {
        let lower = body.to_ascii_lowercase();
        return lower.contains("prompt is too long")
            || lower.contains("exceed context limit")
            || lower.contains("context_length_exceeded");
    }
    false
}

/// Classify typed transport causes without logging URLs, headers or bodies.
fn transport_category(error: &rig_core::error::ProviderError) -> &'static str {
    if matches!(error, rig_core::error::ProviderError::Truncated) {
        return "stream_truncated";
    }
    let mut cause: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(error) = cause {
        if let Some(error) = error.downcast_ref::<reqwest::Error>() {
            return if error.is_timeout() {
                "timeout"
            } else if error.is_connect() {
                "connect"
            } else if error.is_body() {
                "body"
            } else if error.is_decode() {
                "decode"
            } else if error.is_request() {
                "request"
            } else {
                "http"
            };
        }
        cause = error.source();
    }
    "unknown"
}

/// User-only upstream diagnostic. Its body is deliberately not redacted or
/// truncated; model-facing summaries must not include this diagnostic.
#[derive(Debug)]
pub(super) struct ProviderFailure {
    message: String,
    pub(super) http_status: Option<u16>,
    pub(super) retryable: bool,
}
impl std::fmt::Display for ProviderFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for ProviderFailure {}

#[derive(Debug)]
pub(super) struct NetworkFailure(pub String);
impl std::fmt::Display for NetworkFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for NetworkFailure {}

#[cfg(test)]
mod registry_tests {
    use super::*;
    use rig_core::providers::openai::Route;

    #[test]
    fn provider_error_bodies_are_verbatim_and_only_missing_status_adds_retries() {
        let body = format!(
            "  {{\n  \"error\": {{\"message\": \"apiKey=secret-key; prompt=原始请求 {}\"}}\n}}  ",
            "x".repeat(6000)
        );
        for (status, retryable) in [
            (None, true),
            (Some(reqwest::StatusCode::OK), false),
            (Some(reqwest::StatusCode::BAD_REQUEST), false),
            (Some(reqwest::StatusCode::UNAUTHORIZED), false),
            (Some(reqwest::StatusCode::TOO_MANY_REQUESTS), false),
            (Some(reqwest::StatusCode::SERVICE_UNAVAILABLE), true),
        ] {
            let error = match status {
                Some(status) => {
                    rig_core::error::ProviderError::from_http_response(status, body.clone())
                }
                None => rig_core::error::ProviderError::from_provider_body(body.clone()),
            };
            let error = request_error(error);
            assert!(super::super::is_provider_error(&error));
            assert_eq!(super::super::is_retryable_error(&error), retryable);
            assert!(super::super::error_for_user(&error).ends_with(&body));
            let log = super::super::error_for_log(&error);
            assert_eq!(log["kind"], "provider");
            assert_eq!(log["retryable"], retryable);
            assert!(!log.to_string().contains("secret-key"));
            assert!(!log.to_string().contains("原始请求"));
        }
    }

    #[test]
    fn unstructured_upstream_prose_never_enters_default_model_error_logs() {
        let body = "The rejected input was a private customer question with no JSON markers";
        let error = request_error(rig_core::error::ProviderError::from_provider_body(body));
        assert!(super::super::error_for_user(&error).contains(body));
        assert!(
            !super::super::error_for_log(&error)
                .to_string()
                .contains("private customer")
        );
        let error = request_error(rig_core::error::ProviderError::Truncated);
        assert!(
            super::super::error_for_log(&error)
                .to_string()
                .contains("stream_truncated")
        );
    }

    #[test]
    fn context_limit_recovery_keeps_the_original_provider_diagnostic() {
        let body =
            r#"{"error":{"code":"context_length_exceeded","message":"original input diagnostic"}}"#;
        for status in [
            None,
            Some(reqwest::StatusCode::BAD_REQUEST),
            Some(reqwest::StatusCode::SERVICE_UNAVAILABLE),
        ] {
            let error = match status {
                Some(status) => rig_core::error::ProviderError::from_http_response(status, body),
                None => rig_core::error::ProviderError::from_provider_body(body),
            };
            let error = request_error(error);
            assert!(error.is::<super::super::InputContextLimit>());
            assert!(super::super::is_provider_error(&error));
            assert_eq!(super::super::is_retryable_error(&error), status.is_none());
            assert!(super::super::error_for_user(&error).contains(body));
        }
    }

    #[tokio::test]
    async fn registry_client_preserves_model_routing_and_explicit_routes() {
        for (kind, api, route) in [
            ("copilot", "openai-completions", None),
            ("copilot", "openai-responses", Some(Route::Responses)),
            ("openai", "openai-completions", Some(Route::Chat)),
            ("groq", "openai-completions", Some(Route::Chat)),
            ("xai", "openai-responses", Some(Route::Responses)),
        ] {
            let provider = Provider {
                rig_provider: Some(kind.into()),
                api: api.into(),
                base_url: "https://example.com/prefix".into(),
                api_key: Some("test-key".into()),
                models: vec![],
            };
            let (ProviderConfig::OpenAi(config), _) =
                client(&provider, "custom-label").await.unwrap()
            else {
                panic!("expected OpenAi config for {kind}");
            };
            assert_eq!(config.dialect.name, kind);
            assert_eq!(config.base_url, provider.base_url);
            assert_eq!(config.route, route);
            if kind == "copilot" {
                let route = config.dialect.quirks.hooks.unwrap().model_route.unwrap();
                assert_eq!(route("gpt-4o"), Route::Chat);
                assert_eq!(route("gpt-5.3-codex"), Route::Responses);
            }
        }
    }

    #[tokio::test]
    async fn anthropic_client_normalizes_urls_and_resolves_defaults() {
        for (rig_provider, name, base_url, expected_dialect, expected_url) in [
            (
                Some("anthropic"),
                "claude",
                "https://api.anthropic.com/v1/messages",
                "anthropic",
                "https://api.anthropic.com",
            ),
            (
                Some("zai"),
                "glm",
                "https://api.z.ai/api/anthropic/v1",
                "zai",
                "https://api.z.ai/api/anthropic",
            ),
            (
                Some("xiaomi"),
                "mimo",
                "https://api.xiaomimimo.com/anthropic/",
                "xiaomimimo",
                "https://api.xiaomimimo.com/anthropic",
            ),
            (
                None,
                "custom",
                "http://127.0.0.1:4000/v1",
                "anthropic",
                "http://127.0.0.1:4000",
            ),
            (
                None,
                "minimax",
                "https://api.minimax.io/anthropic/messages",
                "minimax",
                "https://api.minimax.io/anthropic",
            ),
        ] {
            let provider = Provider {
                rig_provider: rig_provider.map(str::to_string),
                api: "anthropic-messages".into(),
                base_url: base_url.into(),
                api_key: Some("test-key".into()),
                models: vec![],
            };
            let (ProviderConfig::Anthropic(config), _) = client(&provider, name).await.unwrap()
            else {
                panic!("expected Anthropic config for {name}");
            };
            assert_eq!(config.dialect.name, expected_dialect);
            assert_eq!(config.base_url, expected_url);
        }
    }

    #[test]
    fn anthropic_reasoning_projects_budget_for_legacy_claude_and_effort_for_adaptive() {
        use crate::core::config::{Model as ConfigModel, Selection};
        use rig_core::completion::{Effort, Reasoning};
        let provider = Provider {
            rig_provider: Some("anthropic".into()),
            api: "anthropic-messages".into(),
            base_url: "https://api.anthropic.com".into(),
            api_key: Some("test-key".into()),
            models: vec![],
        };
        let make_selection = |id: &str, thinking: &str| Selection {
            provider: "anthropic".into(),
            model: ConfigModel {
                id: id.into(),
                name: id.into(),
                reasoning: true,
                context_window: 200_000,
                auto_compact_token_limit: None,
                effective_context_window_percent: 90,
                max_tokens: 16384,
                input: vec!["text".into()],
                thinking_level_map: Default::default(),
                input_limits: None,
            },
            thinking: thinking.into(),
        };

        let legacy_sel = make_selection("claude-sonnet-4-5", "medium");
        let legacy = CompletionRequest::new(&legacy_sel, &provider, 16384);
        let projected = project_with_source(&legacy, &provider, "src").unwrap();
        assert_eq!(
            projected.options.reasoning,
            Some(Reasoning::Budget { tokens: 8192 })
        );

        let short_cap = CompletionRequest::new(&legacy_sel, &provider, 256);
        let projected_short = project_with_source(&short_cap, &provider, "src").unwrap();
        assert_eq!(
            projected_short.options.reasoning,
            Some(Reasoning::Effort(Effort::Medium))
        );

        let adaptive_sel = make_selection("claude-sonnet-4-6", "high");
        let adaptive = CompletionRequest::new(&adaptive_sel, &provider, 16384);
        let projected_adaptive = project_with_source(&adaptive, &provider, "src").unwrap();
        assert_eq!(
            projected_adaptive.options.reasoning,
            Some(Reasoning::Effort(Effort::High))
        );
    }

    #[test]
    fn anthropic_prompt_too_long_maps_to_input_context_limit_unless_rate_limited() {
        let body = r#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 215420 tokens > 200000 maximum"}}"#;
        let too_long = request_error(rig_core::error::ProviderError::from_http_response(
            reqwest::StatusCode::BAD_REQUEST,
            body,
        ));
        assert!(too_long.is::<super::super::InputContextLimit>());
        assert!(super::super::is_provider_error(&too_long));
        assert!(!super::super::is_retryable_error(&too_long));

        let rate_limited = request_error(rig_core::error::ProviderError::from_http_response(
            reqwest::StatusCode::TOO_MANY_REQUESTS,
            body,
        ));
        assert!(!rate_limited.is::<super::super::InputContextLimit>());
        assert!(!super::super::is_retryable_error(&rate_limited));
    }

    #[test]
    fn image_part_decodes_data_urls_and_keeps_http_urls() {
        let png = image_part(&types::Image {
            url: "data:image/png;base64,iVBORw0KGgo=".into(),
            detail: "auto".into(),
        });
        assert_eq!(
            png.data,
            rig_core::message::DocumentSourceKind::Base64("iVBORw0KGgo=".into())
        );
        assert_eq!(png.media_type, Some(ImageMediaType::PNG));

        let jpg = image_part(&types::Image {
            url: "data:image/jpg;base64,/9j/4AAQ".into(),
            detail: "high".into(),
        });
        assert_eq!(
            jpg.data,
            rig_core::message::DocumentSourceKind::Base64("/9j/4AAQ".into())
        );
        assert_eq!(jpg.media_type, Some(ImageMediaType::JPEG));

        let unknown = image_part(&types::Image {
            url: "data:image/tiff;base64,SUkqAA==".into(),
            detail: "auto".into(),
        });
        assert_eq!(unknown.media_type, None);

        let remote = image_part(&types::Image {
            url: "https://example.com/cat.png".into(),
            detail: "low".into(),
        });
        assert_eq!(
            remote.data,
            rig_core::message::DocumentSourceKind::Url("https://example.com/cat.png".into())
        );
        assert_eq!(remote.media_type, None);
    }
}
