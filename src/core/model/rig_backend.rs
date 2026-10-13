//! Rig owns provider encoding, response folding and stream framing. This module
//! projects Sparrow's persisted conversation and maps provisional/final UI content.
use super::*;
use anyhow::Context;
use futures_util::StreamExt;
use rig_core::{
    completion::{CompletionRequest as RigRequest, CompletionResponse, ToolDefinition},
    message::{
        AssistantContent, AssistantMessage, Message as RigMessage, ToolFunction, ToolName,
        UserContent,
    },
    providers::{chatgpt, openai::OpenAIConfig},
    streaming::{Item, StreamEvent as RigEvent},
};
use std::collections::HashMap;

pub(super) fn source(provider: &Provider, name: &str) -> String {
    let identity = if provider.api == "openai-codex-responses" && provider.api_key.is_none() {
        provider
            .auth_path
            .as_deref()
            .and_then(|path| super::super::auth::stored(path).ok())
            .map(|credential| credential.account_id)
    } else {
        super::super::config::credential(provider.api_key.as_deref())
            .ok()
            .flatten()
    };
    fingerprint(provider, name, identity.as_deref())
}

fn fingerprint(provider: &Provider, name: &str, identity: Option<&str>) -> String {
    format!(
        "{:x}",
        Sha256::digest(format!(
            "{name}:{}:{}:{:?}:{identity:?}",
            provider.api, provider.base_url, provider.rig_provider
        ))
    )
}

fn image_part(image: &types::Image) -> rig_core::message::Image {
    rig_core::message::Image {
        data: rig_core::message::DocumentSourceKind::Url(image.url.clone()),
        media_type: None,
        detail: serde_json::from_value(json!(image.detail)).ok(),
        native: None,
    }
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
            Input::CompactionTrigger => {
                ensure!(
                    provider.api == "openai-codex-responses",
                    "Unsupported native compaction adapter"
                );
                messages.push(RigMessage::Assistant(
                    AssistantMessage::new(vec![AssistantContent::Opaque(
                        rig_core::message::Opaque {
                            item: json!({"type": "compaction_trigger"}),
                            replay: true,
                        },
                    )])
                    .with_origin(rig_core::message::Origin::new(
                        "openai.responses",
                        "chatgpt",
                        request.model.clone(),
                    )),
                ));
            }
            Input::Instructions { .. } => {}
            Input::User(content) => {
                let content = content
                    .iter()
                    .map(|content| match content {
                        Content::Text(text) => UserContent::text(text),
                        Content::Image(image) => UserContent::Image(image_part(image)),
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
                        !opaque_checkpoint || replay.is_some(),
                        "Native compaction checkpoint is incompatible with this model or account; switch back or rewind before compaction"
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
            Reasoning::Effort(
                serde_json::from_value::<Effort>(json!(effort))
                    .context("Unsupported reasoning effort")?,
            )
        };
        result.options.reasoning = Some(reasoning);
        result.options.on_unsupported = Some(OnUnsupported::Ignore);
    }
    if let Some(key) = &request.cache_key {
        result.additional_params = Some(json!({"prompt_cache_key": key}));
    }
    Ok(result)
}

async fn client(
    client: &reqwest::Client,
    provider: &Provider,
    name: &str,
) -> Result<(OpenAIConfig, String)> {
    let mut identity = super::super::config::credential(provider.api_key.as_deref())?;
    let key = identity.clone().unwrap_or_default();
    let dialect = provider.rig_provider.as_deref().unwrap_or(match name {
        "deepseek" => "deepseek",
        "xiaomi" | "xiaomimimo" => "xiaomimimo",
        _ => "openai",
    });
    let config = if provider.api == "openai-codex-responses" {
        OpenAIConfig::with_key(&chatgpt::DIALECT, key)
    } else {
        match dialect {
            "deepseek" => OpenAIConfig::with_key(&rig_core::providers::openai::wire::DEEPSEEK, key),
            "xiaomimimo" => {
                OpenAIConfig::with_key(&rig_core::providers::openai::wire::XIAOMIMIMO, key)
            }
            _ => OpenAIConfig::new(key),
        }
    };
    let mut config = config.with_base_url(&provider.base_url).with_route(
        if provider.api == "openai-completions" {
            rig_core::providers::openai::Route::Chat
        } else {
            rig_core::providers::openai::Route::Responses
        },
    );
    if provider.api == "openai-codex-responses" && provider.api_key.is_none() {
        let credential = super::super::auth::resolve(
            client,
            provider
                .auth_path
                .as_deref()
                .context("Missing OAuth cache path")?,
        )
        .await?;
        config.api_key = credential.access.into();
        identity = Some(credential.account_id.clone());
        config.account_id = Some(credential.account_id);
    }
    // The cache/environment may change while this request is running. Replay
    // and persisted state must use the identity of the actual resolved credential.
    let request_source = fingerprint(provider, name, identity.as_deref());
    Ok((config, request_source))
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
            client(
                client_http,
                provider,
                &request.provider_name,
            ),
        ) => result.context("Authentication timed out")??,
    };
    let body = project_with_source(&request, provider, &request_source)?;
    // Only Codex uses the session header as the conversation's cache scope.
    let session = if provider.api == "openai-codex-responses" {
        request.cache_key.as_deref()
    } else {
        None
    };
    let timed =
        super::rig_http::TimedClient::new(client_http.clone(), timeouts).with_session(session);
    let wire = super::rig_wire::ConfiguredWire::new(
        rig_core::providers::openai::wire::OpenAiWire::new(config, &request.model),
        request.supports_images,
    );
    let model = rig_core::driver::Model::new(wire, timed);
    // Rig owns framing; TimedClient bounds headers and raw bytes, not the
    // decoded content events (which may omit lifecycle frames and keepalives).
    let mut stream = model.stream(body).map_err(safe_error)?;
    loop {
        let item = tokio::select! {
            biased;
            _ = cancel.cancelled() => bail!("Generation cancelled"),
            result = stream.next() => result,
        };
        let Some(item) = item else { break };
        if let Item::Event(event) = item.map_err(safe_error)? {
            match event {
                RigEvent::Text { text, .. } => on_event(StreamEvent::Text(text)).await?,
                RigEvent::Reasoning { text, .. } => on_event(StreamEvent::Reasoning(text)).await?,
                _ => {}
            }
        }
    }
    let response = stream.finish().await.map_err(safe_error)?;
    validate_response(&response)?;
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
            arguments: serde_json::to_string(&call.function.arguments)?,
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

/// Rig's supported opaque extension preserves the exact native item and origin.
/// No Sparrow HTTP/SSE/OAuth implementation is involved.
pub(super) fn compaction_item(state: &ProviderState) -> Result<serde_json::Value> {
    ensure!(
        state.format_version == 1 && state.items.len() == 1,
        "Unsupported native compaction payload version"
    );
    let head: AssistantMessage = serde_json::from_value(state.items[0].clone())
        .context("Invalid native compaction payload")?;
    ensure!(
        matches!(head.stop, Some(rig_core::message::StopReason::Stop)),
        "Native compaction response did not complete normally"
    );
    let items = head
        .content
        .iter()
        .filter_map(|part| match part {
            AssistantContent::Opaque(item) if item.replay && item.kind() == Some("compaction") => {
                Some(&item.item)
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    ensure!(
        items.len() == 1,
        "Remote compaction expected exactly one compaction output item"
    );
    ensure!(
        items[0]["encrypted_content"]
            .as_str()
            .is_some_and(|text| !text.is_empty()),
        "Remote compaction returned empty encrypted content"
    );
    ensure!(
        head.origin
            .as_ref()
            .is_some_and(|origin| origin.api.as_str() == "openai.responses"
                && origin.provider == "chatgpt"
                && origin.model == state.model),
        "Invalid native compaction origin"
    );
    Ok(items[0].clone())
}

pub(super) fn compaction_only_state(mut state: ProviderState) -> Result<ProviderState> {
    compaction_item(&state)?;
    let head: AssistantMessage = serde_json::from_value(state.items[0].clone())?;
    let content = head.content.iter().filter(|part| matches!(part, AssistantContent::Opaque(item) if item.kind() == Some("compaction"))).cloned().collect();
    state.items = vec![serde_json::to_value(head.with_content(content))?];
    Ok(state)
}

pub(super) fn validate_response(response: &CompletionResponse) -> Result<()> {
    // Rig allows complete tool calls at a token-limit finish. Sparrow deliberately
    // uses a stricter side-effect policy, before feeding any turn to AgentRun.
    match response.finish_reason() {
        Some(FinishReason::Stop | FinishReason::ToolCalls) => {}
        Some(FinishReason::Length) => {
            return Err(anyhow::Error::new(OutputTokenLimit));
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
    ensure!(
        response
            .tool_calls()
            .all(|call| call.function.invalid_arguments.is_none()),
        "Incomplete or invalid tool arguments; tool calls were not executed"
    );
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

fn safe_error(error: rig_core::error::ProviderError) -> anyhow::Error {
    if let rig_core::error::ProviderError::Http(http) = &error
        && let rig_core::http_client::Error::Instance(source) = http.as_ref()
        && let Some(timeout) = source.downcast_ref::<super::rig_http::DeadlineExceeded>()
    {
        return anyhow::Error::new(NetworkFailure(timeout.to_string()));
    }
    // Provider errors can contain arbitrary response bodies. Do not expose them.
    let report = error.report();
    if report.code.as_deref() == Some("context_length_exceeded") {
        return anyhow::Error::new(super::InputContextLimit);
    }
    if matches!(
        report.code.as_deref(),
        Some("compaction_not_supported" | "unsupported_compaction")
    ) {
        return anyhow::Error::new(super::CompactionUnsupported);
    }
    let message = format!(
        "Rig model request failed ({}, status={:?})",
        error.kind().code(),
        error.report().http_status
    );
    if matches!(error, rig_core::error::ProviderError::Truncated)
        || (error.kind() == rig_core::error::ErrorKind::Http && error.is_retryable())
    {
        anyhow::Error::new(NetworkFailure(message))
    } else {
        anyhow::anyhow!(message)
    }
}

#[derive(Debug)]
pub(super) struct NetworkFailure(pub String);
impl std::fmt::Display for NetworkFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for NetworkFailure {}
