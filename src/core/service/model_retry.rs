//! Session-visible retries and upstream diagnostics live in Active, never in
//! persisted model context. Provider replies without a status join the existing
//! network retry flow; HTTP status policies (including terminal 429) are unchanged.
use super::*;
use crate::protocol::ConversationItem;
use std::future::Future;

const MAX_RETRIES: usize = 3;

fn retry_delay(attempt: usize) -> Duration {
    Duration::from_millis(500 * (1 << (attempt - 1)))
}

impl Service {
    pub(super) async fn retry_model<T, F, Fut>(
        &self,
        at: usize,
        cancel: &CancellationToken,
        mut operation: F,
    ) -> Result<T>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        let initial_message = self
            .shared
            .data
            .lock()
            .await
            .as_ref()
            .context("Agent unavailable")?
            .session
            .messages
            .get(at)
            .filter(|message| message.role == "assistant")
            .cloned();
        let mut attempt = 0;
        let mut notices: Vec<ConversationItem> = Vec::new();
        loop {
            let result = operation().await;
            let mut data = self.shared.data.lock().await;
            let active = data.as_mut().context("Agent unavailable")?;
            if attempt > 0 {
                if result.is_ok() {
                    active.retry_notices.retain(|(index, _)| *index != at);
                    log(
                        Level::Info,
                        "Model retry succeeded",
                        json!({"sessionId":active.session.id,"messageIndex":at,"attempt":attempt}),
                    );
                } else if let Err(error) = &result {
                    if !cancel.is_cancelled() {
                        if let Some(notice) = notices.last_mut() {
                            notice.status = Some("retryError".into());
                            notice.finished_at = Some(now());
                        }
                        active.retry_notices.retain(|(index, _)| *index != at);
                        active
                            .retry_notices
                            .extend(notices.iter().cloned().map(|notice| (at, notice)));
                    } else if let Some((_, notice)) =
                        active
                            .retry_notices
                            .iter_mut()
                            .rev()
                            .find(|(index, notice)| {
                                *index == at && notice.status.as_deref() == Some("retrying")
                            })
                    {
                        notice.status = Some("retryError".into());
                        notice.finished_at = Some(now());
                    }
                    log(
                        Level::Warn,
                        "Model retry failed",
                        json!({"sessionId":active.session.id,"messageIndex":at,
                            "attempt":attempt,"error":model::error_for_log(error)}),
                    );
                }
                self.changed();
            }
            let error = match result {
                Ok(value) => return Ok(value),
                Err(error) => error,
            };
            if cancel.is_cancelled() || !model::is_retryable_error(&error) {
                return Err(error);
            }
            if attempt == MAX_RETRIES {
                return Err(error.context("Model request failed after 3 automatic retries"));
            }
            attempt += 1;
            // Remove failed text, reasoning, usage, provider state and partial
            // tool calls before backoff. Compaction has no assistant at this index.
            if let Some(initial_message) = &initial_message {
                let mut message = initial_message.clone();
                message.started_at = now();
                active.session.messages[at] = message;
            }
            let delay = retry_delay(attempt);
            let provider_error = model::is_provider_error(&error);
            let reason = if provider_error {
                "Provider error"
            } else {
                "Network error"
            };
            let mut notice = item(
                ItemKind::Notice,
                format!("{reason}, retrying automatically ({attempt}/{MAX_RETRIES})..."),
            );
            if provider_error {
                notice.output = Some(model::error_for_user(&error));
            }
            notice.status = Some("retrying".into());
            notice.started_at = Some(now());
            notices.push(notice.clone());
            active.retry_notices.retain(|(index, _)| *index != at);
            active
                .retry_notices
                .extend(notices.iter().cloned().map(|notice| (at, notice)));
            log(
                Level::Warn,
                "Model retry scheduled",
                json!({
                    "sessionId":active.session.id,"messageIndex":at,
                    "attempt":attempt,"maxRetries":MAX_RETRIES,
                    "delayMs":delay.as_millis(),"error":model::error_for_log(&error),
                }),
            );
            drop(data);
            self.changed();
            tokio::select! {
                biased;
                _ = cancel.cancelled() => bail!("Generation cancelled"),
                _ = tokio::time::sleep(delay) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_backoff_is_bounded() {
        assert_eq!(MAX_RETRIES, 3);
        assert_eq!(retry_delay(1), Duration::from_millis(500));
        assert_eq!(retry_delay(2), Duration::from_secs(1));
        assert_eq!(retry_delay(3), Duration::from_secs(2));
    }
}
