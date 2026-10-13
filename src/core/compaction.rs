//! Codex-style policy and durable replacement history, independent of IO.
//! Behavior baseline: openai/codex 31434401fa3cd111866acdc1bba2a73b561f53d5.
//! Retention/truncation adapted for Sparrow; copyright 2025 OpenAI, Apache-2.0.
//! See assets/licenses/codex-LICENSE and docs/codex-compaction-implementation.md.

use super::{
    config::{CompactionConfig, CompactionMode, Model, Provider, Selection},
    session::{Message, Session},
};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

pub const REFERENCE_COMMIT: &str = "31434401fa3cd111866acdc1bba2a73b561f53d5";
pub const SUMMARY_PROMPT: &str = include_str!("../../assets/compact-prompt.md");
pub const SUMMARY_PREFIX: &str = "The conversation history before this point was compacted into the following summary:\n\n<summary>\n";
pub const SUMMARY_SUFFIX: &str = "\n</summary>";
pub const LOCAL_USER_TOKENS: u64 = 20_000;
pub const REMOTE_USER_TOKENS: u64 = 64_000;

/// Read-only compatibility with pi-era session file lists.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CompactionDetails {
    pub read_files: Vec<String>,
    pub modified_files: Vec<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Strategy {
    Local,
    Remote,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Source {
    pub provider: String,
    pub model: String,
    pub protocol: String,
    pub fingerprint: String,
    pub adapter_version: String,
}

/// Copies contain only replacement context, never a transport body or UI transcript.
pub type ContextCheckpoint = CheckpointRecord<Message>;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CheckpointRecord<M> {
    pub format_version: u32,
    pub id: String,
    pub generation: u64,
    pub created_at: u64,
    pub strategy: Strategy,
    pub source: Source,
    pub covers_through_message_id: String,
    pub replacement: Vec<M>,
    pub estimated_context_tokens: u64,
    pub reference_context_revision: String,
    pub reference_commit: String,
}
impl ContextCheckpoint {
    pub fn boundary(&self, session: &Session) -> Result<usize> {
        ensure!(
            self.format_version == 1 && self.source.adapter_version == "rig-0.44.0/codex-v2-1",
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
        for (index, message) in self.replacement.iter().enumerate() {
            ensure!(
                message.role == "user"
                    || (self.strategy == Strategy::Remote && message.role == "assistant"),
                "Invalid checkpoint replacement role"
            );
            ensure!(
                message.calls.is_empty(),
                "Checkpoint contains executable calls"
            );
            ensure!(
                (message.provider_state.is_none() && message.role == "user")
                    || (self.strategy == Strategy::Remote
                        && index + 1 == self.replacement.len()
                        && message.role == "assistant"),
                "Unexpected native item in checkpoint"
            );
            ensure!(
                self.strategy != Strategy::Local || message.images.is_empty(),
                "Unexpected media in local checkpoint"
            );
        }
        let last = self.replacement.last().expect("Nonempty replacement");
        match self.strategy {
            Strategy::Local => ensure!(
                last.role == "user" && !last.text.trim().is_empty(),
                "Empty compaction summary"
            ),
            Strategy::Remote => {
                let state = last
                    .provider_state
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("Missing native compaction item"))?;
                ensure!(
                    state.format_version == 1
                        && state.protocol == self.source.protocol
                        && state.model == self.source.model
                        && state.source == self.source.fingerprint,
                    "Incompatible native compaction source"
                );
                super::model::validate_compaction_state(state)?;
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum TriggerReason {
    AutomaticBudget,
    EffectiveWindow,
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
        .or_else(|| {
            config.reserve_tokens.and_then(|reserve| {
                (model.context_window > 0).then(|| model.context_window.saturating_sub(reserve))
            })
        })
        .or_else(|| model.auto_compact_limit());
    let window = model.effective_context_window();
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

/// The capability is an explicit model opt-in AND a tested Rig dialect extension,
/// never inferred from a provider label or a URL containing "OpenAI".
pub fn strategy(
    config: &CompactionConfig,
    selection: &Selection,
    provider: &Provider,
) -> Result<Strategy> {
    let supported = provider.api == "openai-codex-responses"
        && selection.model.remote_compaction.as_deref() == Some("codex-v2");
    match config.mode {
        CompactionMode::Local => Ok(Strategy::Local),
        CompactionMode::Auto if !supported => Ok(Strategy::Local),
        CompactionMode::Auto | CompactionMode::Remote if supported => Ok(Strategy::Remote),
        _ => anyhow::bail!("Remote compaction is not enabled for this model/adapter"),
    }
}

/// Keep recent user text (20K local, 64K remote), not assistant/tool suffixes.
/// Remote V2's default image retention preserves user images outside the text budget.
pub fn retained_users(messages: &[Message], budget: u64, remote: bool) -> Vec<Message> {
    let mut remaining = budget;
    let mut retained = Vec::new();
    for message in messages
        .iter()
        .rev()
        .filter(|message| message.role == "user" && !message.text.starts_with(SUMMARY_PREFIX))
    {
        if remaining == 0 {
            break;
        }
        let tokens = (message.text.len() as u64).div_ceil(4);
        let charged = if remote { tokens.max(1) } else { tokens };
        let mut copy = Message::user(truncate_text(&message.text, remaining));
        copy.id.clone_from(&message.id);
        if remote {
            copy.images.clone_from(&message.images);
        }
        retained.push(copy);
        remaining = remaining.saturating_sub(charged);
    }
    retained.reverse();
    retained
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
    fn policy_uses_pinned_model_limits_and_distinguishes_explicit_legacy_config() {
        let models: super::super::config::Models =
            serde_json::from_str(include_str!("../../assets/models.example.json")).unwrap();
        let mut model = models.providers["deepseek"].models[0].clone();
        model.context_window = 100_000;
        let omitted: CompactionConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(omitted.reserve_tokens, None);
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
        let mut legacy: CompactionConfig =
            serde_json::from_str(r#"{"reserveTokens":30000}"#).unwrap();
        assert!(matches!(
            decide(&legacy, &model, 70_000, false),
            Decision::Compact { limit: 70_000, .. }
        ));
        legacy.auto_compact_token_limit = Some(80_000);
        assert_eq!(decide(&legacy, &model, 70_000, false), Decision::Skip);
        assert_eq!(legacy.summary_max_tokens, omitted.summary_max_tokens);
        model.auto_compact_token_limit = Some(50_000);
        assert_eq!(model.auto_compact_limit(), Some(50_000));
        model.context_window = 0;
        model.auto_compact_token_limit = None;
        assert_eq!(decide(&omitted, &model, u64::MAX, false), Decision::Skip);
        legacy.enabled = false;
        assert!(matches!(
            decide(&legacy, &model, 1, true),
            Decision::Compact {
                reason: TriggerReason::Manual,
                phase: Phase::Manual,
                ..
            }
        ));
    }

    #[test]
    fn pinned_retention_keeps_newest_users_and_not_tool_suffixes() {
        assert_eq!(REFERENCE_COMMIT, "31434401fa3cd111866acdc1bba2a73b561f53d5");
        let messages = vec![
            Message::user("old-old".into()),
            Message::assistant(),
            Message::user("middle1234".into()),
            Message::user("new".into()),
        ];
        let kept = retained_users(&messages, 3, false);
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[0].text, "midd…1 tokens truncated…1234");
        assert_eq!(kept[1].text, "new");
    }
    #[test]
    fn local_drops_images_without_mutating_original() {
        let mut message = Message::user("用户任务".into());
        message
            .images
            .push(serde_json::json!({"image_url":{"url":"secret"}}));
        assert!(
            retained_users(&[message.clone()], 1, false)[0]
                .images
                .is_empty()
        );
        assert_eq!(
            retained_users(&[message.clone()], 1, true)[0].images,
            message.images
        );
        assert!(!message.images.is_empty());
    }
}
