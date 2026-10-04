//! Shared bounded HTTP/JSON/SSE transport. It knows no provider wire format.
use super::{protocol::PreparedCall, types::*};
use crate::core::config::Provider;
use anyhow::{Context, Result, bail, ensure};
use eventsource_stream::Eventsource;
use futures_util::StreamExt;
use serde_json::Value;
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
    let operation = async {
        let mut decoder = prepared.protocol.decoder(prepared.request.decoder);
        let request = client
            .post(prepared.endpoint)
            .headers(prepared.protocol.headers(provider)?)
            .json(&prepared.request.body);
        let response = tokio::time::timeout(timeout, request.send())
            .await
            .context("Model request timed out")?
            .context("Model connection failed")?;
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
            for event in decoder.response(value)? {
                if let StreamEvent::Finish(reason) = &event {
                    finish = Some(reason.clone());
                }
                on_event(event).await?;
            }
        } else {
            let mut event_bytes = 0usize;
            let mut total = 0usize;
            let mut newline = false;
            let bounded = response.bytes_stream().map(move |chunk| -> Result<_> {
                let chunk = chunk?;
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
                    break;
                }
                if event.data.is_empty() {
                    continue;
                }
                let value: Value =
                    serde_json::from_str(&event.data).context("Invalid JSON in model stream")?;
                ensure!(
                    value.get("error").is_none_or(Value::is_null),
                    "Model API returned a stream error"
                );
                for event in decoder.decode(value)? {
                    if let StreamEvent::Finish(reason) = &event {
                        finish = Some(reason.clone());
                    }
                    on_event(event).await?;
                }
                if decoder.terminal() {
                    break;
                }
            }
        }
        // [DONE] is transport framing, not evidence of a completed generation.
        decoder.finish()?;
        finish.context("Model stream ended before completion")
    };
    tokio::select! {
        biased;
        _ = cancel.cancelled() => bail!("Generation cancelled"),
        result = operation => result,
    }
}
