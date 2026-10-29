use super::theme::Theme;
use crate::protocol::{ConversationItem, ItemKind};
use ratatui::{
    style::Modifier,
    text::{Line, Span, Text},
};
use unicode_width::UnicodeWidthStr;

const STATUS: &str = "uiHelp";
const SHORTCUTS: &[(&str, &str)] = &[
    ("Enter", "Send message / queue while busy"),
    (
        "Alt+Enter",
        "Cancel task and send input / selected queued message",
    ),
    (
        "Ctrl+O",
        "Activity menu: queued messages / subagents / shell",
    ),
    ("Tab / ← / →", "Switch activity-menu tabs"),
    ("Ctrl+A / Del", "Show inactive / stop task in activity menu"),
    ("Ctrl+↓", "Move last queued message to input"),
    ("Ctrl+↑", "Cancel task and send first queued message"),
    ("Shift+Enter / Ctrl+J", "New line"),
    #[cfg(not(windows))]
    ("Ctrl+V", "Paste text or image"),
    #[cfg(windows)]
    ("Ctrl+V / Alt+V", "Paste text or image"),
    ("Ctrl+C", "Copy and clear input"),
    ("↑ / ↓", "Input history"),
    ("", ""),
    ("Ctrl+P", "Switch model"),
    ("Ctrl+Y", "Toggle Full Access"),
    ("Shift+Tab", "Switch thinking"),
    ("Ctrl+R", "Session list"),
    ("Ctrl +`", "MCP servers"),
    ("", ""),
    ("Esc", "Close popup / return to main / cancel generation"),
    ("Esc Esc", "Rewind to an earlier message"),
    ("PageUp / PageDown", "Scroll messages"),
    ("Alt+↓ / Alt+↑", "Jump to bottom / previous message"),
    ("Ctrl+D", "Press twice to exit"),
];

pub(super) fn item() -> ConversationItem {
    ConversationItem {
        kind: ItemKind::Notice,
        text: "Keyboard shortcuts".into(),
        tool_name: None,
        command: None,
        output: None,
        file_preview: None,
        status: Some(STATUS.into()),
        started_at: None,
        finished_at: None,
    }
}

pub(super) fn is_help(item: &ConversationItem) -> bool {
    item.kind == ItemKind::Notice && item.status.as_deref() == Some(STATUS)
}

pub(super) fn content(width: u16) -> Text<'static> {
    let key_width = SHORTCUTS
        .iter()
        .map(|(key, _)| key.width())
        .max()
        .unwrap_or(0);
    let description_width = SHORTCUTS
        .iter()
        .map(|(_, text)| text.width())
        .max()
        .unwrap_or(0);
    let columns = usize::from(width) >= key_width + 2 + description_width;
    let key_style = Theme::text().add_modifier(Modifier::BOLD);
    let mut lines = vec![
        Line::styled("Keyboard shortcuts", key_style),
        Line::from(""),
    ];
    for &(key, description) in SHORTCUTS {
        if key.is_empty() {
            lines.push(Line::from(""));
        } else if columns {
            lines.push(Line::from(vec![
                Span::styled(format!("{key:<key_width$}  "), key_style),
                Span::styled(description, Theme::muted()),
            ]));
        } else {
            lines.push(Line::styled(key, key_style));
            lines.push(Line::styled(format!("  {description}"), Theme::muted()));
        }
    }
    Text::from(lines)
}
