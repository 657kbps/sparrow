//! Per-worker stop-loss limits. Limits never authorize retries or new workers.
use super::*;
use serde::Deserialize;

#[derive(Clone, Debug, Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Limits {
    pub max_tool_calls: usize,
    pub max_output_tokens: u64,
    pub timeout_seconds: u64,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            max_tool_calls: 128,
            max_output_tokens: 64_000,
            timeout_seconds: 900,
        }
    }
}
impl Limits {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            (1..=4096).contains(&self.max_tool_calls),
            "Invalid subagent tool budget"
        );
        ensure!(
            (1..=1_000_000).contains(&self.max_output_tokens),
            "Invalid subagent output budget"
        );
        ensure!(
            (1..=86_400).contains(&self.timeout_seconds),
            "Invalid subagent time budget"
        );
        Ok(())
    }
}

pub(super) struct Deadline(pub tokio::task::JoinHandle<()>);
impl Drop for Deadline {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub(super) struct Budget {
    pub limits: Limits,
    pub started: Instant,
}
impl Budget {
    pub fn check(&self, session: &Session) -> Result<()> {
        let calls: usize = session.messages.iter().map(|m| m.calls.len()).sum();
        let output = output_tokens(session);
        ensure!(
            calls <= self.limits.max_tool_calls,
            "Subagent budget exhausted: tool calls ({calls}/{}). Partial artifacts are retained; inspect before explicitly increasing the budget or taking over.",
            self.limits.max_tool_calls
        );
        ensure!(
            output < self.limits.max_output_tokens,
            "Subagent budget exhausted: output tokens ({output}/{}). Partial artifacts are retained; do not restart to bypass the budget.",
            self.limits.max_output_tokens
        );
        ensure!(
            self.started.elapsed().as_secs() < self.limits.timeout_seconds,
            "Subagent budget exhausted: elapsed time. Inspect partial results and side effects before continuing."
        );
        Ok(())
    }
}
pub(super) fn output_tokens(session: &Session) -> u64 {
    session
        .messages
        .iter()
        .filter_map(|message| message.usage.as_ref())
        .filter_map(|usage| usage.output_tokens)
        .fold(0u64, u64::saturating_add)
}

impl Service {
    /// Covers the gaps between generations as well as active model/tool work.
    /// Weak ownership prevents the timer from keeping a closed worker alive.
    pub(super) fn arm_budget_deadline(&self) {
        let Some(budget) = &self.shared.budget else {
            return;
        };
        let remaining = Duration::from_secs(budget.limits.timeout_seconds)
            .saturating_sub(budget.started.elapsed());
        let weak = Arc::downgrade(&self.shared);
        let exit = self.shared.exit.clone();
        let timer = tokio::spawn(async move {
            tokio::select! {
                _ = exit.cancelled() => return,
                _ = tokio::time::sleep(remaining) => {},
            }
            let Some(shared) = weak.upgrade() else {
                return;
            };
            if shared.closing.load(Ordering::Relaxed) {
                return;
            }
            let service = Service { shared };
            if let Err(error) = service
                .interrupt_worker("Worker lifetime budget exhausted")
                .await
            {
                log(
                    Level::Warn,
                    "Worker budget cleanup failed",
                    json!({"error":error.to_string()}),
                );
                let mut data = service.shared.data.lock().await;
                if let Some(active) = data.as_mut() {
                    active.error = Some(format!("Budget expired; cleanup failed: {error}"));
                }
            }
            service.task_changed();
        });
        *self.shared.budget_deadline.lock().unwrap() = Some(Deadline(timer));
    }

    pub(super) async fn check_budget(&self) -> Result<()> {
        if let Some(budget) = &self.shared.budget {
            let data = self.shared.data.lock().await;
            budget.check(&data.as_ref().context("Agent unavailable")?.session)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn worker_limits_are_bounded_and_reject_unknown_fields() {
        let default: Limits = serde_json::from_value(json!({})).unwrap();
        default.validate().unwrap();
        assert!(serde_json::from_value::<Limits>(json!({"max_tools":1})).is_err());
        for value in [
            json!({"max_tool_calls":0}),
            json!({"max_output_tokens":0}),
            json!({"timeout_seconds":0}),
        ] {
            assert!(
                serde_json::from_value::<Limits>(value)
                    .unwrap()
                    .validate()
                    .is_err()
            );
        }
    }
}
