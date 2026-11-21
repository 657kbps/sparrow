//! Codex-style policy and durable replacement history, independent of IO.
//! Behavior baseline: openai/codex 31434401fa3cd111866acdc1bba2a73b561f53d5.
//! Retention/truncation adapted for Sparrow; copyright 2025 OpenAI, Apache-2.0.
//! See assets/licenses/codex-LICENSE.

use super::{
    config::{CompactionConfig, Model},
    session::{Message, Session},
};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

pub const SUMMARY_PROMPT: &str = include_str!("../../assets/compact-prompt.md");
pub const SUMMARY_PREFIX: &str = "The conversation history before this point was compacted into the following summary:\n\n<summary>\n";
pub const SUMMARY_SUFFIX: &str = "\n</summary>";
pub const MIN_OUTPUT_TOKENS: u64 = 4096;

/// Source identity used to decide whether a recorded usage measurement is compatible.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Source {
    pub provider: String,
    pub model: String,
    pub protocol: String,
    pub fingerprint: String,
}

/// Copies contain only replacement context, never a transport body or UI transcript.
pub type ContextCheckpoint = CheckpointRecord<Message>;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckpointRecord<M> {
    pub format_version: u32,
    pub id: String,
    pub generation: u64,
    pub covers_through_message_id: String,
    pub replacement: Vec<M>,
    pub estimated_context_tokens: u64,
}
impl ContextCheckpoint {
    pub fn boundary(&self, session: &Session) -> Result<usize> {
        ensure!(
            self.format_version == 1,
            "Unsupported context checkpoint version"
        );
        session
            .messages
            .iter()
            .position(|message| message.id == self.covers_through_message_id)
            .map(|index| index + 1)
            .ok_or_else(|| anyhow::anyhow!("Invalid checkpoint message boundary"))
    }
    pub fn validate(&self, session: &Session) -> Result<()> {
        let boundary = self.boundary(session)?;
        ensure!(
            session
                .messages
                .get(boundary)
                .is_none_or(|message| message.role != "tool"),
            "Checkpoint splits a tool call group"
        );
        for (index, message) in session.messages[..boundary].iter().enumerate() {
            for call in &message.calls {
                ensure!(
                    session.messages[index + 1..boundary]
                        .iter()
                        .take_while(|result| result.role == "tool")
                        .any(|result| result.tool_call_id == call.id),
                    "Checkpoint covers an incomplete tool call group"
                );
            }
        }
        ensure!(
            !self.replacement.is_empty(),
            "Empty checkpoint replacement history"
        );
        for message in &self.replacement {
            ensure!(
                message.role == "user",
                "Invalid checkpoint replacement role"
            );
            ensure!(
                message.calls.is_empty(),
                "Checkpoint contains executable calls"
            );
            ensure!(
                message.provider_state.is_none(),
                "Unexpected native item in checkpoint"
            );
            ensure!(
                message.images.is_empty(),
                "Unexpected media in local checkpoint"
            );
        }
        let last = self.replacement.last().expect("Nonempty replacement");
        ensure!(
            last.role == "user" && !last.text.trim().is_empty(),
            "Empty compaction summary"
        );
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum TriggerReason {
    AutomaticBudget,
    EffectiveWindow,
    OutputBudget,
    SmallerWindow,
    Manual,
}
#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Phase {
    BeforeModel,
    Manual,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Skip,
    Compact {
        reason: TriggerReason,
        phase: Phase,
        limit: u64,
        usage: u64,
    },
}

/// Maximum input context budget that still leaves a usable output floor
/// inside the physical context window.
pub fn usable_context_window(model: &Model) -> u64 {
    let reserve = MIN_OUTPUT_TOKENS
        .min(model.max_tokens)
        .min(model.context_window / 10);
    model
        .effective_context_window()
        .min(model.context_window.saturating_sub(reserve))
}

pub fn decide(config: &CompactionConfig, model: &Model, usage: u64, force: bool) -> Decision {
    if force {
        return Decision::Compact {
            reason: TriggerReason::Manual,
            phase: Phase::Manual,
            limit: 0,
            usage,
        };
    }
    if !config.enabled {
        return Decision::Skip;
    }
    let limit = config
        .auto_compact_token_limit
        .or_else(|| model.auto_compact_limit());
    let window = usable_context_window(model);
    let reason_limit = if window > 0 && usage >= window {
        Some((TriggerReason::EffectiveWindow, window))
    } else {
        limit
            .filter(|limit| usage >= *limit)
            .map(|limit| (TriggerReason::AutomaticBudget, limit))
    };
    reason_limit.map_or(Decision::Skip, |(reason, limit)| Decision::Compact {
        reason,
        phase: Phase::BeforeModel,
        limit,
        usage,
    })
}

pub fn decide_with_previous_window(
    config: &CompactionConfig,
    model: &Model,
    usage: u64,
    force: bool,
    previous_window: Option<u64>,
) -> Decision {
    let decision = decide(config, model, usage, force);
    match decision {
        Decision::Compact {
            phase,
            limit,
            usage,
            ..
        } if !force
            && model.effective_context_window() > 0
            && previous_window
                .is_some_and(|previous| previous > model.effective_context_window()) =>
        {
            Decision::Compact {
                reason: TriggerReason::SmallerWindow,
                phase,
                limit,
                usage,
            }
        }
        decision => decision,
    }
}

/// Find the start of a recent raw tail that fits `budget` and begins at a user
/// message, so compaction never splits a tool-call group. Returns the message
/// count when the tail should not be retained (no user boundary, budget 0, or
/// the whole active history already fits).
pub fn recent_tail_start<'a>(
    messages: impl DoubleEndedIterator<Item = &'a Message> + ExactSizeIterator,
    budget: u64,
) -> usize {
    let len = messages.len();
    if budget == 0 || len == 0 {
        return len;
    }
    let mut suffix = 0u64;
    let mut start = len;
    for (index, message) in messages.enumerate().rev() {
        suffix = suffix.saturating_add(message_tokens(message));
        if message.role != "user" {
            continue;
        }
        if suffix > budget {
            break;
        }
        start = index;
    }
    if start == 0 { len } else { start }
}

/// The summary must leave room for old history, the raw tail, and output.
pub fn tail_budget(configured: u64, model: &Model) -> u64 {
    let window = model.effective_context_window();
    if window == 0 {
        configured
    } else {
        configured.min(window / 3)
    }
}

fn message_tokens(message: &Message) -> u64 {
    let bytes = message.text.len()
        + message.reasoning.len()
        + message
            .calls
            .iter()
            .map(|call| call.name.len().saturating_add(call.arguments.len()))
            .sum::<usize>()
        + message.images.len().saturating_mul(4096);
    (bytes as u64).div_ceil(4)
}

/// Baseline middle truncation, UTF-8 safe; the marker is outside the content budget.
pub fn truncate_text(text: &str, tokens: u64) -> String {
    let bytes = usize::try_from(tokens.saturating_mul(4)).unwrap_or(usize::MAX);
    if text.len() <= bytes {
        return text.into();
    }
    let left = text.floor_char_boundary(bytes / 2);
    let right = text.ceil_char_boundary(text.len().saturating_sub(bytes - bytes / 2));
    let removed = (text.len().saturating_sub(bytes) as u64).div_ceil(4);
    format!(
        "{}…{removed} tokens truncated…{}",
        &text[..left],
        &text[right..]
    )
}

#[cfg(test)]
pub fn serialize_conversation(messages: &[Message]) -> String {
    messages
        .iter()
        .map(Message::result_text)
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn policy_uses_pinned_model_limits_and_ignores_removed_legacy_fields() {
        let models: super::super::config::Models =
            serde_json::from_str(include_str!("../../tests/fixtures/models.json")).unwrap();
        let mut model = models.providers["deepseek"].models[0].clone();
        model.context_window = 100_000;
        let omitted: CompactionConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(model.auto_compact_limit(), Some(90_000));
        assert_eq!(model.effective_context_window(), 95_000);
        assert_eq!(decide(&omitted, &model, 89_999, false), Decision::Skip);
        assert!(matches!(
            decide(&omitted, &model, 90_000, false),
            Decision::Compact {
                reason: TriggerReason::AutomaticBudget,
                limit: 90_000,
                ..
            }
        ));
        assert!(matches!(
            decide(&omitted, &model, 95_000, false),
            Decision::Compact {
                reason: TriggerReason::EffectiveWindow,
                ..
            }
        ));
        let configured: CompactionConfig =
            serde_json::from_str(r#"{"autoCompactTokenLimit":80000,"reserveTokens":30000}"#)
                .unwrap();
        assert!(matches!(
            decide(&configured, &model, 80_000, false),
            Decision::Compact { limit: 80_000, .. }
        ));
        model.auto_compact_token_limit = Some(50_000);
        assert_eq!(model.auto_compact_limit(), Some(50_000));
        model.context_window = 0;
        model.auto_compact_token_limit = None;
        assert_eq!(decide(&omitted, &model, u64::MAX, false), Decision::Skip);
        let mut disabled = omitted.clone();
        disabled.enabled = false;
        assert!(matches!(
            decide(&disabled, &model, 1, true),
            Decision::Compact {
                reason: TriggerReason::Manual,
                phase: Phase::Manual,
                ..
            }
        ));
    }

    #[test]
    fn usable_window_reserves_minimum_output_floor_when_effective_window_is_100_percent() {
        let models: super::super::config::Models =
            serde_json::from_str(include_str!("../../tests/fixtures/models.json")).unwrap();
        let mut model = models.providers["deepseek"].models[0].clone();
        model.context_window = 100_000;
        model.effective_context_window_percent = 100;
        assert_eq!(usable_context_window(&model), 100_000 - MIN_OUTPUT_TOKENS);
        let high_limit: CompactionConfig =
            serde_json::from_str(r#"{"autoCompactTokenLimit":99950}"#).unwrap();
        assert_eq!(
            decide(&high_limit, &model, 100_000 - MIN_OUTPUT_TOKENS - 1, false),
            Decision::Skip
        );
        assert!(matches!(
            decide(&high_limit, &model, 100_000 - MIN_OUTPUT_TOKENS, false),
            Decision::Compact {
                reason: TriggerReason::EffectiveWindow,
                limit: 95_904,
                ..
            }
        ));
    }

    #[test]
    fn recent_tail_keeps_whole_user_turns_and_never_splits_tool_groups() {
        let messages = [
            Message::user("old-old".into()),
            Message::assistant(),
            Message::user("middle1234".into()),
            Message::assistant(),
            Message::user("new".into()),
        ];
        assert_eq!(recent_tail_start(messages.iter(), 3), 4);
        assert_eq!(recent_tail_start(messages.iter(), 10), messages.len());
        assert_eq!(recent_tail_start(messages.iter(), 0), messages.len());
        assert_eq!(recent_tail_start([].iter(), 100), 0);
    }

    #[test]
    fn tail_budget_is_bounded_by_the_effective_window() {
        let models: super::super::config::Models =
            serde_json::from_str(include_str!("../../tests/fixtures/models.json")).unwrap();
        let mut model = models.providers["deepseek"].models[0].clone();
        model.context_window = 32_000;
        model.effective_context_window_percent = 90;
        assert_eq!(tail_budget(20_000, &model), 9_600);
        model.context_window = 0;
        assert_eq!(tail_budget(20_000, &model), 20_000);
    }
}
