//! Shared bounded HTTP/JSON/SSE transport. It knows no provider wire format.
use super::{protocol::PreparedCall, types::*};
use crate::{core::config::Provider, logging::Level};
use anyhow::{Context, Result, ensure};
use eventsource_stream::Eventsource;
use futures_util::StreamExt;
use serde_json::Value;
#[path = "transport_diagnostics.rs"]
mod diagnostics;
use diagnostics::Diagnostics;
use std::{future::Future, time::Duration};
use tokio_util::sync::CancellationToken;

pub(super) const EVENT_LIMIT: usize = 2 * 1024 * 1024;
pub(super) const RESPONSE_LIMIT: usize = 8 * 1024 * 1024;

pub async fn run<F, Fut>(
    client: &reqwest::Client,
    provider: &Provider,
    prepared: PreparedCall,
    timeout: Duration,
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
        let response = tokio::time::timeout(timeout, request.send())
            .await
            .context("Model request timed out")?
            .context("Model connection failed")?;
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
            while let Some(chunk) = stream.next().await {
                let chunk = chunk?;
                progress.bytes(chunk.len());
                ensure!(
                    bytes.len() + chunk.len() <= RESPONSE_LIMIT,
                    "Model response too large"
                );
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
            let mut event_bytes = 0usize;
            let mut total = 0usize;
            let mut newline = false;
            let received = progress.clone();
            let bounded = response.bytes_stream().map(move |chunk| -> Result<_> {
                let chunk = chunk?;
                received.bytes(chunk.len());
                total += chunk.len();
                ensure!(total <= RESPONSE_LIMIT, "Model response exceeds 8 MiB");
                for byte in &chunk {
                    event_bytes += 1;
                    if *byte == b'\n' {
                        if newline {
                            event_bytes = 0;
                        }
                        newline = true;
                    } else if *byte != b'\r' {
                        newline = false;
                    }
                    ensure!(
                        event_bytes <= EVENT_LIMIT,
                        "Model stream event exceeds 2 MiB"
                    );
                }
                Ok(chunk)
            });
            let events = bounded.eventsource();
            tokio::pin!(events);
            while let Some(event) = events.next().await {
                let event = event.context("Invalid model event stream")?;
                if event.data.trim() == "[DONE]" {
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
    diagnostics.log(
        if result.is_ok() {
            Level::Info
        } else {
            Level::Warn
        },
        if result.is_ok() {
            "Model request finished"
        } else {
            "Model request interrupted"
        },
    );
    result
}
