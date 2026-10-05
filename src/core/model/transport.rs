//! Shared bounded HTTP/JSON/SSE transport. It knows no provider wire format.
use super::{protocol::PreparedCall, types::*};
use crate::{
    core::config::{Provider, Timeouts},
    logging::Level,
};
use anyhow::{Context, Result, ensure};
use eventsource_stream::{EventStreamError, Eventsource};
use futures_util::StreamExt;
use serde_json::Value;
#[path = "transport_diagnostics.rs"]
mod diagnostics;
use diagnostics::Diagnostics;
use std::{future::Future, time::Duration};
use tokio_util::sync::CancellationToken;

/// Typed retry eligibility: never infer network failures from error text.
#[derive(Debug)]
pub(super) enum NetworkFailure {
    Connection,
    HeadersTimeout,
    Body,
    IdleTimeout,
    IncompleteStream,
}

impl std::fmt::Display for NetworkFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Connection => "Model connection failed",
            Self::HeadersTimeout => "Model request timed out",
            Self::Body => "Failed to read model response body",
            Self::IdleTimeout => "Model stream idle timeout",
            Self::IncompleteStream => "Model stream ended before completion",
        })
    }
}

fn idle_timeout(idle: Duration) -> anyhow::Error {
    anyhow::anyhow!("no data received for {idle:?}").context(NetworkFailure::IdleTimeout)
}

fn connection_error(error: reqwest::Error) -> anyhow::Error {
    let retryable = !error.is_builder() && !error.is_redirect();
    let error = anyhow::Error::new(error.without_url());
    if retryable {
        error.context(NetworkFailure::Connection)
    } else {
        error.context("Model connection failed")
    }
}

fn stream_error(error: EventStreamError<anyhow::Error>) -> anyhow::Error {
    match error {
        // EventStreamError does not expose its transport error through source().
        // Unwrap it so the network error chain remains available to the UI/log.
        EventStreamError::Transport(error) => error.context("Model stream read failed"),
        EventStreamError::Utf8(error) => {
            anyhow::Error::new(error.utf8_error()).context("Model stream is not valid UTF-8")
        }
        // nom's Display includes the input. Only expose the parser's error code.
        EventStreamError::Parser(error) => {
            anyhow::anyhow!("Invalid model SSE framing ({:?})", error.code)
        }
    }
}

pub async fn run<F, Fut>(
    client: &reqwest::Client,
    provider: &Provider,
    prepared: PreparedCall,
    timeouts: Timeouts,
    cancel: &CancellationToken,
    mut on_event: F,
) -> Result<FinishReason>
where
    F: FnMut(StreamEvent) -> Fut,
    Fut: Future<Output = Result<()>>,
{
    let diagnostics = Diagnostics::new(prepared.request.protocol, prepared.request.model.clone());
    diagnostics.log(Level::Info, "Model request started");
    let progress = diagnostics.clone();
    let operation = async move {
        let mut decoder = prepared.protocol.decoder(prepared.request.decoder);
        let request = client
            .post(prepared.endpoint)
            .headers(prepared.protocol.headers(provider)?)
            .json(&prepared.request.body);
        progress.phase("waiting_headers");
        let response = tokio::time::timeout(timeouts.response, request.send())
            .await
            .context(NetworkFailure::HeadersTimeout)?
            .map_err(connection_error)?;
        progress.headers(
            response.status().as_u16(),
            response
                .headers()
                .get("x-request-id")
                .and_then(|value| value.to_str().ok()),
        );
        progress.phase("reading_body");
        progress.log(Level::Info, "Model response headers received");
        // Raw server errors may echo credentials or prompts. Do not include them in errors.
        ensure!(
            response.status().is_success(),
            "Model request failed: HTTP {}",
            response.status().as_u16()
        );
        let mut finish = None;
        if !response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.contains("text/event-stream"))
        {
            let mut bytes = Vec::new();
            let mut stream = response.bytes_stream();
            loop {
                let next = match timeouts.idle {
                    Some(idle) => tokio::time::timeout(idle, stream.next())
                        .await
                        .map_err(|_| idle_timeout(idle))?,
                    None => stream.next().await,
                };
                let Some(chunk) = next else {
                    break;
                };
                let chunk = chunk
                    .map_err(reqwest::Error::without_url)
                    .context(NetworkFailure::Body)?;
                progress.bytes(chunk.len());
                bytes.extend_from_slice(&chunk);
            }
            let value: Value = serde_json::from_slice(&bytes).context("Invalid model response")?;
            ensure!(
                value.get("error").is_none_or(Value::is_null),
                "Model API returned an error"
            );
            progress.phase("decoding");
            progress.wire_event(&value);
            for event in decoder.response(value)? {
                progress.event(&event);
                if let StreamEvent::Finish(reason) = &event {
                    finish = Some(reason.clone());
                }
                progress.phase("callback");
                on_event(event).await?;
            }
            progress.transport_end("http_eof");
        } else {
            let mut transport_done = false;
            let received = progress.clone();
            let idle = timeouts.idle;
            // Bodies are bounded by the provider and the idle timeout, never by size:
            // long reasoning is legitimate and per-frame overhead is provider-specific.
            let chunks = futures_util::stream::unfold(response.bytes_stream(), move |mut bytes| {
                let received = received.clone();
                async move {
                    let next = match idle {
                        Some(idle) => match tokio::time::timeout(idle, bytes.next()).await {
                            Ok(next) => next,
                            Err(_) => return Some((Err(idle_timeout(idle)), bytes)),
                        },
                        None => bytes.next().await,
                    };
                    let chunk = match next {
                        Some(Ok(chunk)) => chunk,
                        Some(Err(error)) => {
                            let error = anyhow::Error::new(error.without_url())
                                .context(NetworkFailure::Body);
                            return Some((Err(error), bytes));
                        }
                        None => return None,
                    };
                    received.bytes(chunk.len());
                    Some((Ok(chunk), bytes))
                }
            });
            let events = chunks.eventsource();
            tokio::pin!(events);
            while let Some(event) = events.next().await {
                let event = event
                    .map_err(stream_error)
                    .context("Invalid model event stream")?;
                if event.data.trim() == "[DONE]" {
                    transport_done = true;
                    progress.transport_end("sse_done");
                    break;
                }
                if event.data.is_empty() {
                    continue;
                }
                progress.phase("decoding");
                let value: Value =
                    serde_json::from_str(&event.data).context("Invalid JSON in model stream")?;
                progress.wire_event(&value);
                ensure!(
                    value.get("error").is_none_or(Value::is_null),
                    "Model API returned a stream error"
                );
                for event in decoder.decode(value)? {
                    progress.event(&event);
                    if let StreamEvent::Finish(reason) = &event {
                        finish = Some(reason.clone());
                    }
                    progress.phase("callback");
                    on_event(event).await?;
                }
                progress.phase("reading_body");
                if decoder.terminal() {
                    // A protocol completion is not HTTP EOF. Give the gateway time
                    // to finish its body instead of reporting a successful turn as
                    // client_gone. Never wait indefinitely for a broken peer, and
                    // never decode trailing frames or revoke a completed response.
                    progress.phase("draining");
                    let drained = tokio::time::timeout(Duration::from_secs(1), async {
                        while let Some(event) = events.next().await {
                            if event.is_err() {
                                return "cleanup_error";
                            }
                        }
                        "http_eof"
                    })
                    .await;
                    let end = drained.unwrap_or("cleanup_timeout");
                    progress.transport_end(end);
                    if end != "http_eof" {
                        progress.log(
                            Level::Warn,
                            "Model HTTP cleanup incomplete after protocol completion",
                        );
                    }
                    break;
                }
            }
            progress.http_eof_if_unset();
            if !transport_done && finish.is_none() {
                return Err(anyhow::Error::msg(NetworkFailure::IncompleteStream));
            }
        }
        // [DONE] is transport framing, not evidence of a completed generation.
        progress.phase("validating_completion");
        decoder.finish()?;
        finish.context("Model stream ended before completion")
    };
    tokio::pin!(operation);
    // Poll diagnostics even when headers, SSE framing, or the consumer stalls.
    // This is observation only: long reasoning keeps its existing timeout policy.
    let mut heartbeat = tokio::time::interval(Duration::from_secs(10));
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    heartbeat.tick().await;
    let result = loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                diagnostics.transport_end("cancelled");
                break Err(anyhow::anyhow!("Generation cancelled"));
            }
            result = &mut operation => break result,
            _ = heartbeat.tick() => diagnostics.log(Level::Info, "Model stream progress"),
        }
    };
    match &result {
        Ok(_) => diagnostics.log(Level::Info, "Model request finished"),
        Err(error) => diagnostics.log_error("Model request interrupted", error),
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_typed_network_failures_are_retryable() {
        for failure in [
            NetworkFailure::Connection,
            NetworkFailure::HeadersTimeout,
            NetworkFailure::Body,
            NetworkFailure::IdleTimeout,
            NetworkFailure::IncompleteStream,
        ] {
            let error = anyhow::anyhow!("underlying cause")
                .context(failure)
                .context("Invalid model event stream");
            assert!(crate::core::model::is_network_error(&error));
        }
        for message in [
            "Model request timed out",
            "Connection reset by peer",
            "Model API returned a stream error",
            "Invalid JSON in model stream",
            "Generation cancelled",
        ] {
            assert!(!crate::core::model::is_network_error(&anyhow::anyhow!(
                message
            )));
        }
    }

    #[test]
    fn sse_errors_preserve_network_causes_without_echoing_invalid_bytes() {
        let cause = std::io::Error::new(
            std::io::ErrorKind::ConnectionReset,
            "Connection reset by peer",
        );
        let error = stream_error(EventStreamError::Transport(anyhow::Error::new(cause)))
            .context("Invalid model event stream");
        assert!(crate::logging::error(&error).ends_with("Connection reset by peer"));
        assert!(error.chain().any(|cause| cause.is::<std::io::Error>()));

        let invalid = String::from_utf8(b"private-prompt\xff".to_vec()).unwrap_err();
        let error =
            stream_error(EventStreamError::Utf8(invalid)).context("Invalid model event stream");
        let details = crate::logging::error(&error);
        assert!(
            details.contains("Model stream is not valid UTF-8"),
            "{details}"
        );
        assert!(details.contains("invalid utf-8 sequence"), "{details}");
        assert!(!details.contains("private-prompt"), "{details}");
    }
}
