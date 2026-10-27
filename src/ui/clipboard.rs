use base64::{Engine, engine::general_purpose::STANDARD};
use std::io::{self, Write};

/// Successful task completion leaves a persisted `worked` notice. Use that
/// boundary rather than the latest assistant item, which may still be streaming,
/// precede a tool call, or belong to an interrupted turn. This also works after
/// session restoration and rewind, without keeping a second copy of the history.
pub(super) fn last_completed_output(items: &[crate::protocol::ConversationItem]) -> Option<String> {
    use crate::protocol::ItemKind;

    let end = items.iter().rposition(|item| {
        item.kind == ItemKind::Notice && item.status.as_deref() == Some("worked")
    })?;
    let start = items[..end]
        .iter()
        .rposition(|item| {
            matches!(
                item.kind,
                ItemKind::User | ItemKind::ToolCall | ItemKind::ToolResult
            ) || (item.kind == ItemKind::Notice && item.status.as_deref() == Some("worked"))
        })
        .map_or(0, |index| index + 1);
    let parts: Vec<_> = items[start..end]
        .iter()
        .filter(|item| item.kind == ItemKind::Assistant && !item.text.trim().is_empty())
        .map(|item| item.text.as_str())
        .collect();
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

/// OSC 52 works locally and over SSH without a desktop clipboard process.
pub fn copy(text: &str) -> io::Result<()> {
    if text.len() > 1_048_576 {
        return Err(io::Error::other(
            "Selection exceeds the clipboard size limit",
        ));
    }
    let sequence = format!("\x1b]52;c;{}\x07", STANDARD.encode(text));
    let sequence = if std::env::var_os("TMUX").is_some() {
        format!("\x1bPtmux;{}\x1b\\", sequence.replace('\x1b', "\x1b\x1b"))
    } else {
        sequence
    };
    let mut output = io::stdout().lock();
    output.write_all(sequence.as_bytes())?;
    output.flush()
}

#[cfg(test)]
mod tests {
    use super::last_completed_output;
    use crate::protocol::ConversationItem;
    use serde_json::{Value, json};

    fn items(value: Value) -> Vec<ConversationItem> {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn copies_only_final_reply_of_latest_successful_task() {
        let history = items(json!([
            {"kind": "user", "text": "first task"},
            {"kind": "assistant", "text": "old reply"},
            {"kind": "notice", "text": "Worked for", "status": "worked"},
            {"kind": "user", "text": "second task"},
            {"kind": "thinking", "text": "private reasoning"},
            {"kind": "assistant", "text": "intermediate update"},
            {"kind": "toolCall", "text": "bash"},
            {"kind": "toolResult", "text": "tool output"},
            {"kind": "thinking", "text": "more reasoning"},
            {"kind": "assistant", "text": "**结果**\n\n```\n完整内容\n```\n"},
            {"kind": "notice", "text": "Worked for", "status": "worked"},
            {"kind": "user", "text": "third task"},
            {"kind": "assistant", "text": "partial or interrupted reply"},
            {"kind": "notice", "text": "compacted", "status": "compacted"}
        ]));
        assert_eq!(
            last_completed_output(&history).as_deref(),
            Some(history[9].text.as_str())
        );
        // Restoring or rewinding uses the authoritative history, not a cached reply.
        assert_eq!(
            last_completed_output(&history[..3]).as_deref(),
            Some("old reply")
        );
    }

    #[test]
    fn combines_final_text_blocks_without_rendering_or_trimming() {
        let history = items(json!([
            {"kind": "user", "text": "task"},
            {"kind": "assistant", "text": " first block\n"},
            {"kind": "notice", "text": "runtime notice"},
            {"kind": "assistant", "text": "second block "},
            {"kind": "notice", "text": "Worked for", "status": "worked"}
        ]));
        assert_eq!(
            last_completed_output(&history).as_deref(),
            Some(" first block\n\n\nsecond block ")
        );
    }

    #[test]
    fn does_not_copy_unfinished_or_non_final_text() {
        for history in [
            json!([]),
            json!([
                {"kind": "user", "text": "task"},
                {"kind": "assistant", "text": "unfinished"}
            ]),
            json!([
                {"kind": "assistant", "text": "before tool call"},
                {"kind": "toolCall", "text": "bash"},
                {"kind": "notice", "text": "Worked for", "status": "worked"}
            ]),
            json!([
                {"kind": "assistant", "text": "old reply"},
                {"kind": "notice", "text": "Worked for", "status": "worked"},
                {"kind": "user", "text": "task with empty reply"},
                {"kind": "assistant", "text": " \n "},
                {"kind": "notice", "text": "Worked for", "status": "worked"}
            ]),
        ] {
            assert_eq!(last_completed_output(&items(history)), None);
        }
    }
}
