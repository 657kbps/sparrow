//! Context compaction, ported from pi (`packages/coding-agent/src/core/compaction`).
//!
//! The cut-point walk, split-turn handling, structured prompts, conversation
//! serialization and cumulative file tracking follow that reference:
//!
//! - Valid cut points are user and assistant messages. Tool results are never a
//!   cut point: they must stay next to the call that answers them.
//! - Walking backwards, the kept suffix starts at the closest cut point at or
//!   after the message that exceeded the recent-token budget. When trailing tool
//!   results exceed the budget by themselves, their preceding assistant call is
//!   kept instead.
//! - Cutting at an assistant message splits a user-message span. The early part
//!   of the span is summarized separately and merged into the checkpoint.
//! - Summaries use pi's structured format, merge the previous checkpoint through
//!   its update prompt, and track read and modified files cumulatively.
//!
//! Like pi, the trigger reserves `reserve_tokens`, not the model's maximum
//! output, and summary requests retain the selected thinking level. Sparrow
//! additionally retries output-limited summaries with a growing budget, bounded
//! by the model cap and estimated remaining context (see model::summarize).
//! Truncated summaries are never committed.

use super::session::{Message, Session, ToolCall};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;

pub const SUMMARY_SYSTEM_PROMPT: &str = "You are a context summarization assistant. Your task is to read a conversation between a user and an AI assistant, then produce a structured summary following the exact format specified.\n\nDo NOT continue the conversation. Do NOT respond to any questions in the conversation. ONLY output the structured summary.";

pub const SUMMARY_PROMPT: &str = r#"The messages above are a conversation to summarize. Create a structured context checkpoint summary that another LLM will use to continue the work.

Use this EXACT format:

## Goal
[What is the user trying to accomplish? Can be multiple items if the session covers different tasks.]

## Constraints & Preferences
- [Any constraints, preferences, or requirements mentioned by user]
- [Or "(none)" if none were mentioned]

## Progress
### Done
- [x] [Completed tasks/changes]

### In Progress
- [ ] [Current work]

### Blocked
- [Issues preventing progress, if any]

## Key Decisions
- **[Decision]**: [Brief rationale]

## Next Steps
1. [Ordered list of what should happen next]

## Critical Context
- [Any data, examples, or references needed to continue]
- [Or "(none)" if not applicable]

Keep each section concise. Preserve exact file paths, function names, and error messages."#;

pub const UPDATE_SUMMARY_PROMPT: &str = r#"The messages above are NEW conversation messages to incorporate into the existing summary provided in <previous-summary> tags.

Update the existing structured summary with new information. RULES:
- PRESERVE all existing information from the previous summary
- ADD new progress, decisions, and context from the new messages
- UPDATE the Progress section: move items from "In Progress" to "Done" when completed
- UPDATE "Next Steps" based on what was accomplished
- PRESERVE exact file paths, function names, and error messages
- If something is no longer relevant, you may remove it

Use this EXACT format:

## Goal
[Preserve existing goals, add new ones if the task expanded]

## Constraints & Preferences
- [Preserve existing, add new ones discovered]

## Progress
### Done
- [x] [Include previously done items AND newly completed items]

### In Progress
- [ ] [Current work - update based on progress]

### Blocked
- [Current blockers - remove if resolved]

## Key Decisions
- **[Decision]**: [Brief rationale] (preserve all previous, add new)

## Next Steps
1. [Update based on current state]

## Critical Context
- [Preserve important context, add new if needed]

Keep each section concise. Preserve exact file paths, function names, and error messages."#;

pub const TURN_PREFIX_PROMPT: &str = r#"The messages above are earlier context from an ongoing conversation. Later messages are stored separately and do not need to be reconstructed.

Create a concise checkpoint of the user's request and the progress shown above. This checkpoint will be placed before the later messages so the conversation can continue with the necessary context.

## Original Request
[What did the user ask for?]

## Progress So Far
- [Key decisions and work completed in these messages]

## Context Needed to Continue
- [Information from these messages needed to understand the later work]

Only summarize information explicitly present above. Do not infer or recreate later messages."#;

/// The summary inserted into model context after compaction, exactly as pi
/// projects a `compactionSummary` message.
pub const SUMMARY_PREFIX: &str = "The conversation history before this point was compacted into the following summary:\n\n<summary>\n";

pub const SUMMARY_SUFFIX: &str = "\n</summary>";

/// Pi keeps the turn prefix summary merged into the checkpoint under this marker.
pub const SPLIT_TURN_MARKER: &str = "**Turn Context (split turn):**";

pub const NO_PRIOR_HISTORY: &str = "No prior history.";

/// Maximum characters of one tool result kept in the serialized conversation.
const TOOL_RESULT_MAX_CHARS: usize = 2000;

/// pi estimates every image block as this many characters during cut selection.
const ESTIMATED_IMAGE_CHARS: u64 = 4800;

/// File lists stored with a checkpoint, matching pi's `CompactionDetails`.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CompactionDetails {
    pub read_files: Vec<String>,
    pub modified_files: Vec<String>,
}

/// Cumulative file operations across compactions, matching pi's `FileOperations`.
#[derive(Clone, Debug, Default)]
pub struct FileOperations {
    read: BTreeSet<String>,
    written: BTreeSet<String>,
    edited: BTreeSet<String>,
}

impl FileOperations {
    /// Carry the previous checkpoint's file lists forward. Summarized messages
    /// are dropped from context, so their operations only survive this way.
    pub fn from_details(details: Option<&CompactionDetails>) -> Self {
        let mut operations = Self::default();
        if let Some(details) = details {
            operations.read.extend(details.read_files.iter().cloned());
            operations
                .edited
                .extend(details.modified_files.iter().cloned());
        }
        operations
    }
    /// Extract read/write/edit paths from the tool calls of assistant messages.
    pub fn extract(&mut self, messages: &[Message]) {
        for message in messages {
            if message.role != "assistant" {
                continue;
            }
            for call in &message.calls {
                let Some(path) = tool_path(call) else {
                    continue;
                };
                match call.name.as_str() {
                    "read" => {
                        self.read.insert(path);
                    }
                    "write" => {
                        self.written.insert(path);
                    }
                    "edit" => {
                        self.edited.insert(path);
                    }
                    _ => {}
                }
            }
        }
    }
    pub fn lists(&self) -> CompactionDetails {
        let modified: BTreeSet<&String> = self.written.union(&self.edited).collect();
        let read_files = self
            .read
            .iter()
            .filter(|path| !modified.contains(path))
            .cloned()
            .collect();
        CompactionDetails {
            read_files,
            modified_files: modified.into_iter().cloned().collect(),
        }
    }
}

fn tool_path(call: &ToolCall) -> Option<String> {
    let arguments: Value = serde_json::from_str(&call.arguments).ok()?;
    arguments
        .get("path")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

pub fn format_file_operations(details: &CompactionDetails) -> String {
    let mut sections = Vec::new();
    if !details.read_files.is_empty() {
        sections.push(format!(
            "<read-files>\n{}\n</read-files>",
            details.read_files.join("\n")
        ));
    }
    if !details.modified_files.is_empty() {
        sections.push(format!(
            "<modified-files>\n{}\n</modified-files>",
            details.modified_files.join("\n")
        ));
    }
    if sections.is_empty() {
        String::new()
    } else {
        format!("\n\n{}", sections.join("\n\n"))
    }
}

/// Where compaction cuts the transcript and whether that splits a turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CutPoint {
    /// Index of the first message to keep.
    pub first_kept: usize,
    /// User message that starts the turn being split, if the cut is mid-turn.
    pub turn_start: Option<usize>,
}

fn is_cut_point(message: &Message) -> bool {
    matches!(message.role.as_str(), "user" | "assistant")
}

fn is_turn_start(message: &Message) -> bool {
    message.role == "user"
}

/// Find the cut point that keeps approximately `keep_recent_tokens`, ported
/// from pi's `findCutPoint`.
pub fn find_cut_point(session: &Session, keep_recent_tokens: u64) -> CutPoint {
    let start = session.first_kept;
    let end = session.messages.len();
    let cut_points: Vec<usize> = (start..end)
        .filter(|&index| is_cut_point(&session.messages[index]))
        .collect();
    let Some(&first) = cut_points.first() else {
        return CutPoint {
            first_kept: start,
            turn_start: None,
        };
    };
    let mut accumulated = 0;
    let mut cut = first;
    for index in (start..end).rev() {
        let tokens = estimate_message_tokens(&session.messages[index]);
        if tokens == 0 {
            continue;
        }
        accumulated += tokens;
        if accumulated >= keep_recent_tokens {
            // Prefer the closest valid cut point at or after this message. If
            // trailing tool results exceed the budget by themselves, keep their
            // preceding assistant tool call instead of falling back to the first
            // message.
            cut = cut_points
                .iter()
                .copied()
                .find(|&candidate| candidate >= index)
                .unwrap_or_else(|| *cut_points.last().unwrap());
            break;
        }
    }
    let turn_start = if is_turn_start(&session.messages[cut]) {
        None
    } else {
        (start..=cut)
            .rev()
            .find(|&index| is_turn_start(&session.messages[index]))
    };
    CutPoint {
        first_kept: cut,
        turn_start,
    }
}

/// pi's conservative `estimateTokens` heuristic, used for the recent-token
/// budget during cut selection. The compaction threshold instead uses the
/// usage-calibrated context estimate.
fn estimate_message_tokens(message: &Message) -> u64 {
    let chars = match message.role.as_str() {
        "user" | "tool" => {
            message.text.chars().count() as u64
                + message
                    .structured
                    .as_ref()
                    .map_or(0, |value| value.to_string().chars().count() as u64)
                + message.images.len() as u64 * ESTIMATED_IMAGE_CHARS
        }
        "assistant" => {
            message.text.chars().count() as u64
                + message.reasoning.chars().count() as u64
                + message
                    .calls
                    .iter()
                    .map(|call| {
                        call.name.chars().count() as u64 + call.arguments.chars().count() as u64
                    })
                    .sum::<u64>()
        }
        _ => 0,
    };
    chars.div_ceil(4)
}

/// Serialize messages to text for summarization, matching pi's
/// `serializeConversation`: it prevents the model from treating the transcript
/// as a conversation to continue, and truncates tool results.
pub fn serialize_conversation(messages: &[Message]) -> String {
    let mut parts = Vec::new();
    for message in messages {
        match message.role.as_str() {
            "user" => {
                if !message.text.is_empty() {
                    parts.push(format!("[User]: {}", message.text));
                }
            }
            "assistant" => {
                if !message.reasoning.is_empty() {
                    parts.push(format!("[Assistant thinking]: {}", message.reasoning));
                }
                if !message.text.is_empty() {
                    parts.push(format!("[Assistant]: {}", message.text));
                }
                if !message.calls.is_empty() {
                    let calls = message
                        .calls
                        .iter()
                        .map(format_tool_call)
                        .collect::<Vec<_>>()
                        .join("; ");
                    parts.push(format!("[Assistant tool calls]: {calls}"));
                }
            }
            "tool" if !message.text.is_empty() || message.structured.is_some() => {
                parts.push(format!(
                    "[Tool result]: {}",
                    truncate_for_summary(&message.result_text(), TOOL_RESULT_MAX_CHARS)
                ));
            }
            _ => {}
        }
    }
    parts.join("\n\n")
}

fn format_tool_call(call: &ToolCall) -> String {
    let arguments = match serde_json::from_str::<Value>(&call.arguments) {
        Ok(Value::Object(arguments)) => arguments
            .iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect::<Vec<_>>()
            .join(", "),
        Ok(value) => value.to_string(),
        Err(_) => call.arguments.trim().to_owned(),
    };
    if arguments.is_empty() {
        call.name.clone()
    } else {
        format!("{}({arguments})", call.name)
    }
}

fn truncate_for_summary(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let kept: String = text.chars().take(max_chars).collect();
    let truncated = text.chars().count() - max_chars;
    format!("{kept}\n\n[... {truncated} more characters truncated]")
}

/// Prompt for a fresh checkpoint, wrapping the transcript like pi does.
pub fn initial_summary_prompt(conversation: &str) -> String {
    format!("<conversation>\n{conversation}\n</conversation>\n\n{SUMMARY_PROMPT}")
}

/// Prompt that updates the previous checkpoint, wrapping the transcript like pi does.
pub fn update_summary_prompt(previous: &str, conversation: &str) -> String {
    format!(
        "<conversation>\n{conversation}\n</conversation>\n\n<previous-summary>\n{previous}\n</previous-summary>\n\n{UPDATE_SUMMARY_PROMPT}"
    )
}

/// Prompt for the early part of a split user-message span.
pub fn turn_prefix_prompt(conversation: &str) -> String {
    format!("# Conversation\n{conversation}\n\n# Instructions\n{TURN_PREFIX_PROMPT}")
}

/// Merge the history checkpoint and a split turn prefix like pi's `compact`.
pub fn merge_split_summary(history: &str, turn_prefix: &str) -> String {
    format!("{history}\n\n---\n\n{SPLIT_TURN_MARKER}\n\n{turn_prefix}")
}

/// Summarization output budget: 80% of the compaction reserve, capped by the
/// model's own output limit.
pub fn summary_max_tokens(reserve_tokens: u64, model_max_tokens: u64) -> u64 {
    let budget = reserve_tokens.saturating_mul(4) / 5;
    if model_max_tokens > 0 {
        budget.min(model_max_tokens)
    } else {
        budget
    }
}

/// Turn prefix summaries use half the reserve.
pub fn turn_prefix_max_tokens(reserve_tokens: u64, model_max_tokens: u64) -> u64 {
    let budget = reserve_tokens / 2;
    if model_max_tokens > 0 {
        budget.min(model_max_tokens)
    } else {
        budget
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn call(name: &str, arguments: Value) -> ToolCall {
        ToolCall {
            id: format!("{name}-call"),
            name: name.into(),
            arguments: arguments.to_string(),
        }
    }

    #[test]
    fn serialized_conversation_matches_pi_format_and_truncates_tool_results() {
        let messages = vec![
            Message::user("inspect the project".into()),
            Message {
                reasoning: "think first".into(),
                calls: vec![call("read", json!({"path": "a.txt"}))],
                ..Message::assistant()
            },
            Message {
                role: "tool".into(),
                text: "x".repeat(2_100),
                ..Message::default()
            },
            Message {
                text: "fixed".into(),
                ..Message::assistant()
            },
        ];
        let serialized = serialize_conversation(&messages);
        assert!(serialized.starts_with("[User]: inspect the project"));
        assert!(serialized.contains("[Assistant thinking]: think first"));
        assert!(serialized.contains(r#"[Assistant tool calls]: read(path="a.txt")"#));
        assert!(serialized.contains("[Tool result]: x"));
        assert!(serialized.ends_with("[Assistant]: fixed"));
        assert!(serialized.contains("[... 100 more characters truncated]"));
        assert!(!serialized.contains(&"x".repeat(2_000 + 1)));
    }

    #[test]
    fn file_operations_accumulate_read_only_and_modified_paths() {
        let first = vec![Message {
            calls: vec![
                call("read", json!({"path": "read.txt"})),
                call("read", json!({"path": "changed.txt"})),
                call("edit", json!({"path": "changed.txt"})),
                call("write", json!({"path": "created.txt"})),
                call("bash", json!({"command": "ls"})),
            ],
            ..Message::assistant()
        }];
        let mut operations = FileOperations::from_details(Some(&CompactionDetails {
            read_files: vec!["old-read.txt".into()],
            modified_files: vec!["old-modified.txt".into()],
        }));
        operations.extract(&first);
        let details = operations.lists();
        assert_eq!(
            details.read_files,
            vec!["old-read.txt".to_string(), "read.txt".to_string()]
        );
        assert_eq!(
            details.modified_files,
            vec![
                "changed.txt".to_string(),
                "created.txt".to_string(),
                "old-modified.txt".to_string()
            ]
        );
        assert_eq!(
            format_file_operations(&details),
            "\n\n<read-files>\nold-read.txt\nread.txt\n</read-files>\n\n<modified-files>\nchanged.txt\ncreated.txt\nold-modified.txt\n</modified-files>"
        );
        // Carrying the previous lists forward keeps summarized operations visible.
        let mut again = FileOperations::from_details(Some(&details));
        again.extract(&[Message {
            calls: vec![call("read", json!({"path": "later.txt"}))],
            ..Message::assistant()
        }]);
        assert_eq!(again.lists().read_files.len(), 3);
    }

    fn fixture() -> Session {
        let models: crate::core::config::Models =
            serde_json::from_str(include_str!("../../assets/models.example.json")).unwrap();
        let provider = models.providers["deepseek"].clone();
        let selection = crate::core::config::Selection {
            provider: "deepseek".into(),
            model: provider.models[0].clone(),
            thinking: "max".into(),
        };
        Session::new(
            std::path::Path::new("/repo"),
            &selection,
            "instructions".into(),
        )
    }

    #[test]
    fn cut_point_matches_pi_rules() {
        let mut session = fixture();

        // Everything fits the budget: keep the whole boundary and summarize nothing.
        session.messages = vec![
            Message::user("hi".into()),
            Message {
                text: "hello".into(),
                ..Message::assistant()
            },
        ];
        let cut = find_cut_point(&session, 1_000_000);
        assert_eq!(cut.first_kept, 0);
        assert_eq!(cut.turn_start, None);

        // Oversized trailing tool results keep their preceding assistant tool call
        // and split the turn that requested them (pi regression #9740).
        session.messages = vec![
            Message::user("old history".into()),
            Message {
                text: "old answer".into(),
                ..Message::assistant()
            },
            Message::user("read the large file".into()),
            Message {
                calls: vec![ToolCall {
                    id: "call-1".into(),
                    name: "read".into(),
                    arguments: r#"{"path":"big.txt"}"#.into(),
                }],
                ..Message::assistant()
            },
            Message {
                role: "tool".into(),
                tool_call_id: "call-1".into(),
                text: "x".repeat(8_000),
                ..Message::default()
            },
        ];
        let cut = find_cut_point(&session, 1_000);
        assert_eq!(cut.first_kept, 3);
        assert_eq!(cut.turn_start, Some(2));
        assert_ne!(session.messages[cut.first_kept].role, "tool");

        // A long autonomous tool turn with no user message at its end is split at
        // the closest assistant cut point instead of retaining the whole turn.
        session.messages = vec![
            Message::user("start".into()),
            Message {
                text: "ok".into(),
                ..Message::assistant()
            },
            Message::user("run a long autonomous task".into()),
        ];
        for round in 0..40 {
            session.messages.push(Message {
                calls: vec![ToolCall {
                    id: format!("call-{round}"),
                    name: "bash".into(),
                    arguments: "{}".into(),
                }],
                ..Message::assistant()
            });
            session.messages.push(Message {
                role: "tool".into(),
                tool_call_id: format!("call-{round}"),
                text: "output ".repeat(1_000),
                ..Message::default()
            });
        }
        let keep = 10_000;
        let cut = find_cut_point(&session, keep);
        assert!(cut.first_kept > 2, "cut did not pass the last user message");
        assert_ne!(session.messages[cut.first_kept].role, "tool");
        assert_eq!(cut.turn_start, Some(2));
        // Crossing at a tool result moves the cut forward to the next assistant,
        // so the kept suffix stays within the budget apart from the message at the cut.
        let suffix: u64 = session.messages[cut.first_kept..]
            .iter()
            .map(estimate_message_tokens)
            .sum();
        assert!(suffix < keep + estimate_message_tokens(&session.messages[cut.first_kept]));
    }

    #[test]
    fn summary_budgets_follow_the_compaction_reserve() {
        assert_eq!(summary_max_tokens(16_384, 10_000), 10_000);
        assert_eq!(summary_max_tokens(16_384, 0), 13_107);
        assert_eq!(summary_max_tokens(1_024, 4_096), 819);
        assert_eq!(turn_prefix_max_tokens(16_384, 0), 8_192);
        assert_eq!(turn_prefix_max_tokens(1_024, 4_096), 512);
    }
}
