use super::{
    config::{Provider, Selection},
    model,
};
use anyhow::{Result, ensure};
use std::{sync::Arc, time::Duration};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

pub(super) async fn generate(
    client: &reqwest::Client,
    provider: &Provider,
    selection: &Selection,
    user: &str,
    assistant: &str,
    timeout: Duration,
    cancel: &CancellationToken,
) -> Result<String> {
    let text = Arc::new(Mutex::new(String::new()));
    model::stream(
        client,
        provider,
        model::title_request(user, assistant, selection, provider),
        timeout,
        cancel,
        |chunk| {
            let text = text.clone();
            async move {
                let delta = &chunk["choices"][0]["delta"];
                ensure!(
                    delta.get("tool_calls").is_none_or(
                        |calls| calls.is_null() || calls.as_array().is_some_and(Vec::is_empty)
                    ) && delta["function_call"].is_null(),
                    "Title model returned a tool call"
                );
                ensure!(
                    chunk["choices"][0]["finish_reason"].is_null()
                        || chunk["choices"][0]["finish_reason"] == "stop",
                    "Title model did not finish its answer"
                );
                // Reasoning, usage and all other output are deliberately ignored.
                if let Some(content) = delta["content"].as_str() {
                    let mut text = text.lock().await;
                    ensure!(
                        text.len() + content.len() <= 4096,
                        "Title response too large"
                    );
                    text.push_str(content);
                }
                Ok(())
            }
        },
    )
    .await?;
    ensure!(!cancel.is_cancelled(), "Title generation cancelled");
    let text = text.lock().await;
    let title = text
        .trim()
        .trim_matches(['"', '\'', '`'])
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    ensure!(!title.is_empty(), "Title model returned an empty title");
    Ok(title.chars().take(80).collect())
}
