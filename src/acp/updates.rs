//! Translate domain events into ACP updates without exposing ACP to the engine.
use crate::core::{CompactionState, Event, session::Message, skills::loaded_skill};
use agent_client_protocol::v1::schema::{self as acp, ContentBlock, ContentChunk, SessionUpdate};
use std::collections::HashMap;

#[derive(Default)]
struct Content {
    attempt: String,
    version: u64,
    text: String,
    reasoning: String,
}
#[derive(Default)]
pub(super) struct Updates {
    /// The client advertised `session.compaction`; the protocol forbids the
    /// compaction updates before it does.
    compaction: bool,
    content: HashMap<usize, Content>,
    calls: HashMap<String, String>,
    tools: HashMap<String, (acp::ToolCallStatus, String)>,
    compactions: HashMap<String, CompactionState>,
}

fn chunk(id: String, text: String) -> ContentChunk {
    ContentChunk::new(ContentBlock::Text(acp::TextContent::new(text)))
        .message_id(acp::MessageId::new(id))
}
fn kind(name: &str) -> acp::ToolKind {
    match name {
        "read" => acp::ToolKind::Read,
        "write" | "edit" => acp::ToolKind::Edit,
        "bash" => acp::ToolKind::Execute,
        _ => acp::ToolKind::Other,
    }
}
/// A read that loads a skill's instructions is titled by the skill, matching the
/// transcript's heading. The tool name and kind keep describing the reader, so
/// clients still show a read.
fn title(name: &str, input: &serde_json::Value) -> String {
    if name == "read"
        && let Some(skill) = input["path"].as_str().and_then(loaded_skill)
    {
        return format!("Skill [{skill}]");
    }
    name.to_owned()
}
impl Updates {
    pub fn new(compaction: bool) -> Self {
        Self {
            compaction,
            ..Self::default()
        }
    }
    pub fn seed(
        history: &[Message],
        compactions: &[(String, CompactionState)],
        compaction: bool,
    ) -> Self {
        let mut updates = Self::new(compaction);
        updates.replay(history, compactions);
        updates
    }
    /// Replays authoritative history into updates the client has not seen yet.
    /// Transports use this when the advisory event stream lagged and when a turn
    /// ends, since in-place message changes and missed compaction transitions
    /// are not otherwise recovered.
    pub fn replay(
        &mut self,
        history: &[Message],
        compactions: &[(String, CompactionState)],
    ) -> Vec<SessionUpdate> {
        let mut updates = vec![];
        for (id, state) in compactions {
            updates.extend(self.compaction_update(id, state));
        }
        for (index, message) in history.iter().enumerate() {
            updates.extend(self.message(index, message));
        }
        updates
    }
    pub(super) fn call_id(&self, raw: &str) -> String {
        self.calls
            .get(raw)
            .cloned()
            .unwrap_or_else(|| raw.to_owned())
    }
    pub fn event(&mut self, event: &Event) -> Vec<SessionUpdate> {
        match event {
            Event::Content {
                index,
                attempt,
                text,
                reasoning,
                replace,
            } => {
                let current = self.content.entry(*index).or_default();
                if current.attempt != *attempt || *replace {
                    *current = Content {
                        attempt: attempt.clone(),
                        version: if current.attempt == *attempt {
                            current.version + 1
                        } else {
                            0
                        },
                        ..Content::default()
                    };
                }
                let id = format!("message-{}-{}", current.attempt, current.version);
                let mut updates = vec![];
                if !reasoning.is_empty() {
                    updates.push(SessionUpdate::AgentThoughtChunk(chunk(
                        format!("{id}-thought"),
                        reasoning.clone(),
                    )));
                    current.reasoning.push_str(reasoning);
                }
                if !text.is_empty() {
                    updates.push(SessionUpdate::AgentMessageChunk(chunk(id, text.clone())));
                    current.text.push_str(text);
                }
                updates
            }
            Event::Message { index, message } => self.message(*index, message),
            Event::Compaction { id, state } => self.compaction_update(id, state),
        }
    }
    fn compaction_update(&mut self, id: &str, state: &CompactionState) -> Vec<SessionUpdate> {
        if self.compactions.get(id) == Some(state) {
            return vec![];
        }
        self.compactions.insert(id.to_owned(), state.clone());
        if !self.compaction {
            return vec![];
        }
        let status = match state {
            CompactionState::Started => acp::CompactionStatus::InProgress,
            CompactionState::Completed => acp::CompactionStatus::Completed,
            CompactionState::Failed { .. } => acp::CompactionStatus::Failed,
            CompactionState::Cancelled => acp::CompactionStatus::Cancelled,
        };
        let update = acp::CompactionUpdate::new(acp::CompactionId::new(id), status);
        let update = match state {
            CompactionState::Failed { error } => update.error(error.as_str()),
            _ => update,
        };
        vec![SessionUpdate::CompactionUpdate(update)]
    }
    fn content(
        &mut self,
        index: usize,
        attempt: &str,
        text: &str,
        reasoning: &str,
        user: bool,
    ) -> Vec<SessionUpdate> {
        let current = self.content.entry(index).or_default();
        // Failed/replaced model attempts are separate messages. ACP v1 chunks
        // append and cannot retract already displayed output.
        if current.attempt != attempt
            || !text.starts_with(&current.text)
            || !reasoning.starts_with(&current.reasoning)
        {
            *current = Content {
                attempt: attempt.to_owned(),
                version: if current.attempt == attempt {
                    current.version + 1
                } else {
                    0
                },
                ..Content::default()
            };
        }
        let mut updates = vec![];
        let id = format!("message-{}-{}", current.attempt, current.version);
        if reasoning.len() > current.reasoning.len() {
            updates.push(SessionUpdate::AgentThoughtChunk(chunk(
                format!("{id}-thought"),
                reasoning[current.reasoning.len()..].into(),
            )));
        }
        if text.len() > current.text.len() {
            let content = chunk(id, text[current.text.len()..].into());
            updates.push(if user {
                SessionUpdate::UserMessageChunk(content)
            } else {
                SessionUpdate::AgentMessageChunk(content)
            });
        }
        current.text = text.into();
        current.reasoning = reasoning.into();
        updates
    }
    pub fn message(&mut self, index: usize, message: &Message) -> Vec<SessionUpdate> {
        let mut updates = vec![];
        let identity = if message.id.is_empty() {
            format!("legacy-{index}")
        } else {
            message.id.clone()
        };
        if matches!(message.role.as_str(), "user" | "assistant") {
            updates.extend(self.content(
                index,
                &identity,
                message.display_text.as_deref().unwrap_or(&message.text),
                &message.reasoning,
                message.role == "user",
            ));
        }
        // Tool inputs are published only after Rig validates the completed model response.
        if message.role == "assistant" && message.finished_at.is_some() {
            for call in &message.calls {
                let id = format!("tool-{identity}-{}", call.id);
                self.calls.insert(call.id.clone(), id.clone());
                if let std::collections::hash_map::Entry::Vacant(entry) =
                    self.tools.entry(id.clone())
                {
                    let input = serde_json::from_str(&call.arguments)
                        .unwrap_or_else(|_| serde_json::Value::String(call.arguments.clone()));
                    updates.push(SessionUpdate::ToolCall(
                        acp::ToolCall::new(
                            acp::ToolCallId::new(id.as_str()),
                            title(&call.name, &input),
                        )
                        .name(call.name.clone())
                        .kind(kind(&call.name))
                        .raw_input(input),
                    ));
                    entry.insert((acp::ToolCallStatus::Pending, String::new()));
                }
            }
        }
        if message.role == "tool" {
            let id = self.call_id(&message.tool_call_id);
            let status = if message.finished_at.is_none() {
                acp::ToolCallStatus::InProgress
            } else if message.is_error {
                acp::ToolCallStatus::Failed
            } else {
                acp::ToolCallStatus::Completed
            };
            let text = message.result_text();
            if self.tools.get(&id) != Some(&(status, text.clone())) {
                let fields = acp::ToolCallUpdateFields::new()
                    .status(status)
                    .content(vec![acp::ToolCallContent::Content(acp::Content::new(
                        ContentBlock::Text(acp::TextContent::new(&text)),
                    ))])
                    .raw_output(serde_json::Value::String(text.clone()));
                updates.push(SessionUpdate::ToolCallUpdate(acp::ToolCallUpdate::new(
                    acp::ToolCallId::new(id.as_str()),
                    fields,
                )));
                self.tools.insert(id, (status, text));
            }
        }
        updates
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn streams_only_suffixes_and_separates_retries() {
        let mut updates = Updates::default();
        let content = |attempt: &str, text: &str| Event::Content {
            index: 1,
            attempt: attempt.into(),
            text: text.into(),
            reasoning: String::new(),
            replace: false,
        };
        assert_eq!(updates.event(&content("first", "hello")).len(), 1);
        assert!(updates.event(&content("first", "")).is_empty());
        let suffix = serde_json::to_value(updates.event(&content("first", " world"))).unwrap();
        assert_eq!(suffix[0]["content"]["text"], " world");
        let retry = serde_json::to_value(updates.event(&content("second", "hello"))).unwrap();
        assert_eq!(retry[0]["content"]["text"], "hello");
        assert_ne!(suffix[0]["messageId"], retry[0]["messageId"]);
    }
    #[test]
    fn tool_ids_remain_unique_when_models_reuse_ids() {
        let mut updates = Updates::default();
        let mut message = Message::assistant();
        message.finished_at = Some(1);
        message.calls.push(crate::core::session::ToolCall {
            id: "call".into(),
            name: "read".into(),
            arguments: "{}".into(),
        });
        let first = serde_json::to_value(updates.message(0, &message)).unwrap();
        let mut next = message.clone();
        next.id = uuid::Uuid::new_v4().to_string();
        let second = serde_json::to_value(updates.message(0, &next)).unwrap();
        assert_ne!(first[0]["toolCallId"], second[0]["toolCallId"]);
        assert!(updates.message(0, &next).is_empty());
    }
    #[test]
    fn reads_of_skill_files_are_titled_by_the_skill() {
        let mut updates = Updates::default();
        let mut message = Message::assistant();
        message.finished_at = Some(1);
        for (id, name, arguments) in [
            (
                "skill",
                "read",
                r#"{"path":".sparrow/skills/pdf-tools/SKILL.md"}"#,
            ),
            (
                "file",
                "read",
                r#"{"path":".sparrow/skills/pdf-tools/references/formats.md"}"#,
            ),
            (
                "shell",
                "bash",
                r#"{"command":"cat .sparrow/skills/pdf-tools/SKILL.md"}"#,
            ),
        ] {
            message.calls.push(crate::core::session::ToolCall {
                id: id.into(),
                name: name.into(),
                arguments: arguments.into(),
            });
        }
        let updates = serde_json::to_value(updates.message(0, &message)).unwrap();
        let call = |id: &str| {
            updates
                .as_array()
                .unwrap()
                .iter()
                .find(|update| update["toolCallId"].as_str().unwrap().ends_with(id))
                .unwrap()
        };
        let skill = call("skill");
        assert_eq!(skill["title"], "Skill [pdf-tools]");
        // The reader is still the tool that ran, so clients keep the read kind.
        assert_eq!(skill["name"], "read");
        assert_eq!(skill["kind"], "read");
        assert_eq!(call("file")["title"], "read");
        assert_eq!(call("shell")["title"], "bash");
        assert_eq!(call("shell")["kind"], "execute");
    }
    #[test]
    fn compaction_updates_require_the_client_capability() {
        let event = Event::Compaction {
            id: "compaction-1".into(),
            state: CompactionState::Started,
        };
        assert!(Updates::default().event(&event).is_empty());
        let update = serde_json::to_value(Updates::new(true).event(&event)).unwrap();
        assert_eq!(update[0]["sessionUpdate"], "compaction_update");
    }
    #[test]
    fn compaction_lifecycle_maps_to_protocol_statuses() {
        let mut updates = Updates::new(true);
        let states = [
            (CompactionState::Started, "in_progress", None),
            (CompactionState::Completed, "completed", None),
            (
                CompactionState::Failed {
                    error: "summary request failed".into(),
                },
                "failed",
                Some("summary request failed"),
            ),
            (CompactionState::Cancelled, "cancelled", None),
        ];
        for (state, status, error) in states {
            let update = serde_json::to_value(updates.event(&Event::Compaction {
                id: "compaction-1".into(),
                state,
            }))
            .unwrap();
            assert_eq!(update[0]["compactionId"], "compaction-1");
            assert_eq!(update[0]["status"], status);
            assert_eq!(
                update[0].get("error").and_then(|error| error.as_str()),
                error
            );
        }
    }
    #[test]
    fn lag_replay_reconciles_compaction_without_duplicating_unchanged_ones() {
        let mut updates = Updates::seed(&[], &[("old".into(), CompactionState::Completed)], true);
        assert_eq!(
            updates
                .event(&Event::Compaction {
                    id: "current".into(),
                    state: CompactionState::Started,
                })
                .len(),
            1
        );
        let replayed = serde_json::to_value(updates.replay(
            &[],
            &[
                ("old".into(), CompactionState::Completed),
                ("current".into(), CompactionState::Completed),
            ],
        ))
        .unwrap();
        let replayed = replayed.as_array().unwrap();
        assert_eq!(replayed.len(), 1);
        assert_eq!(replayed[0]["compactionId"], "current");
        assert_eq!(replayed[0]["status"], "completed");
        assert!(
            updates
                .event(&Event::Compaction {
                    id: "current".into(),
                    state: CompactionState::Completed,
                })
                .is_empty()
        );
    }
}
