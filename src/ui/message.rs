use super::{
    compaction, display, help, markdown,
    message_layout::{Join, MessageLayout},
    source_map::BlockSource,
    theme::{Role, Theme},
    thinking, tool,
};
use crate::protocol::{ConversationItem, FilePreview, ItemKind};
use ratatui::text::{Line, Text};
use std::sync::Arc;

pub(super) struct MessageBlock {
    pub item: ConversationItem,
    pub width: u16,
    pub body_inset: u16,
    pub body: MessageLayout,
    /// Fixed-width file line numbers, aligned with the body's visual rows.
    pub gutter: Vec<Line<'static>>,
    pub padding: usize,
    pub body_padding: usize,
    pub expanded: bool,
    pub heading: Option<Line<'static>>,
    /// The text the body was rendered from, when the block has one to copy back.
    pub source: Option<BlockSource>,
}

impl MessageBlock {
    pub fn rows(&self) -> usize {
        self.body.lines.len()
    }

    pub fn height(&self) -> usize {
        self.rows()
            + self.padding * 2
            + self.body_padding * 2
            + usize::from(self.heading.is_some())
            + 1
    }

    pub fn new(item: &ConversationItem, width: u16, expanded: bool, now: u64) -> Self {
        let expanded = expanded
            && (item.kind == ItemKind::Thinking || (tool::is_tool(item) && tool::finished(item)));
        let heading = heading(item, expanded, width, now);
        // A collapsed block shows its heading alone: do not parse its file preview
        // just to measure a gutter that is hidden, or offer its body for copying.
        let retry_details = tool::is_retry(item) && item.output.is_some();
        let hidden = heading.is_some() && !expanded && !retry_details;
        let body_inset = if hidden { 0 } else { body_inset(item) };
        let body_width = width.saturating_sub(body_inset).max(1);
        let (body, gutter) = if hidden {
            (MessageLayout::default(), Vec::new())
        } else if tool::is_tool(item)
            && let Some(layout) = tool::file_layout(item, body_width)
        {
            (layout.body, layout.gutter)
        } else {
            let (content, joins) = message_content(item, body_width, expanded, now);
            (
                MessageLayout::joined(content, body_width, &joins),
                Vec::new(),
            )
        };
        let source = (!hidden)
            .then(|| block_source(item))
            .flatten()
            .map(|text| BlockSource::new(text, &body));
        Self {
            item: item.clone(),
            width,
            body_inset,
            body,
            gutter,
            padding: usize::from(item.kind == ItemKind::User),
            body_padding: usize::from(heading.is_some() && expanded),
            expanded,
            heading,
            source,
        }
    }

    /// Whether clicking the block expands or collapses it.
    pub fn toggleable(&self) -> bool {
        self.item.kind == ItemKind::Thinking
            || (tool::is_tool(&self.item) && tool::finished(&self.item))
    }

    /// Spinner ticks update only the single-line heading, never the cached body.
    pub fn update_clock(&mut self, now: u64) {
        if tool::is_retry(&self.item) {
            if self.item.status.as_deref() == Some("retrying") {
                self.heading = Some(tool::retry_heading(&self.item, self.width, now));
            }
        } else if compaction::is_compaction(&self.item) {
            self.heading = Some(compaction::heading(&self.item, self.width, now));
        } else if self.item.kind == ItemKind::Thinking {
            self.heading = Some(Line::from(thinking::heading(
                &self.item,
                self.expanded,
                now,
            )));
        }
    }

    pub fn line(&self, index: usize) -> &Line<'static> {
        &self.body.lines[index]
    }

    /// How the body row at `index` continues the row above it.
    pub fn join(&self, index: usize) -> Join {
        self.body.join(index)
    }

    pub fn style(&self) -> ratatui::style::Style {
        item_style(&self.item)
    }
}

pub(super) fn body_inset(item: &ConversationItem) -> u16 {
    if item.kind == ItemKind::Thinking {
        thinking::BODY_INSET
    } else if tool::is_tool(item) {
        tool::body_inset(item)
    } else {
        0
    }
}

fn heading(item: &ConversationItem, expanded: bool, width: u16, now: u64) -> Option<Line<'static>> {
    if item.kind == ItemKind::Thinking {
        Some(Line::from(thinking::heading(item, expanded, now)))
    } else if tool::is_tool(item) {
        Some(tool::heading(item, expanded, width, now))
    } else if tool::is_retry(item) {
        Some(tool::retry_heading(item, width, now))
    } else if compaction::is_compaction(item) {
        Some(compaction::heading(item, width, now))
    } else {
        None
    }
}

fn item_style(item: &ConversationItem) -> ratatui::style::Style {
    match item.kind {
        ItemKind::User if item.status.as_deref() == Some("pending") => {
            let mut style = Theme::user();
            style.fg = Theme::muted().fg;
            style
        }
        ItemKind::User => Theme::user(),
        ItemKind::Thinking => Theme::style(Role::ToolName),
        ItemKind::ToolCall | ItemKind::ToolResult => Theme::tool(),
        ItemKind::Notice if tool::is_retry(item) => Theme::tool(),
        ItemKind::Notice if compaction::is_compaction(item) => Theme::style(Role::Compaction),
        ItemKind::Notice if help::is_help(item) => Theme::text(),
        ItemKind::Notice if item.status.as_deref() == Some("worked") => Theme::style(Role::Worked),
        ItemKind::Notice => Theme::error(),
        _ => Theme::style(Role::Assistant),
    }
}

/// The text a block was rendered from, when it has one of its own: a body the renderer
/// builds (a duration notice, the shortcut list) has none to copy back.
///
/// Its arms mirror [`message_content`], which decides what every kind draws; the two
/// have to agree, or a copy would restore text the rows never showed.
fn block_source(item: &ConversationItem) -> Option<Arc<str>> {
    if help::is_help(item) || item.status.as_deref() == Some("worked") {
        return None;
    }
    let text = match item.kind {
        ItemKind::Notice
            if item.status.as_deref() == Some("worktreeError") || tool::is_retry(item) =>
        {
            markdown::sanitize(item.output.as_deref().unwrap_or(""))
        }
        ItemKind::Thinking => thinking::body(item),
        ItemKind::ToolCall | ItemKind::ToolResult => {
            let text = tool::output(item);
            if matches!(item.file_preview, Some(FilePreview::Diff { .. })) {
                tool::diff_source(&text)
            } else {
                text
            }
        }
        _ => markdown::sanitize(&item.text),
    };
    let text = if item.file_preview.is_some() {
        text.as_str()
    } else {
        text.trim_end()
    };
    (!text.is_empty()).then(|| Arc::from(text))
}

/// The rendered body of a message, and how its lines continue the line above.
fn message_content(
    item: &ConversationItem,
    width: u16,
    expanded: bool,
    now: u64,
) -> (Text<'static>, Vec<Join>) {
    let text = match item.kind {
        ItemKind::Notice if item.status.as_deref() == Some("worked") => {
            let duration = thinking::duration(
                item.finished_at
                    .unwrap_or(0)
                    .saturating_sub(item.started_at.unwrap_or(0)),
            );
            let completed = item
                .finished_at
                .map(|finished| format!(" at {}", display::completion_date(finished, now)))
                .unwrap_or_default();
            Text::from(format!("Worked for {duration}{completed}"))
        }
        ItemKind::Notice
            if item.status.as_deref() == Some("worktreeError") || tool::is_retry(item) =>
        {
            Text::from(markdown::sanitize(item.output.as_deref().unwrap_or("")))
        }
        ItemKind::Notice if help::is_help(item) => help::content(width),
        ItemKind::User | ItemKind::Notice => Text::from(markdown::sanitize(&item.text)),
        ItemKind::Assistant => return markdown::render_joined(&item.text, width),
        ItemKind::Thinking if expanded => Text::from(thinking::body(item)),
        ItemKind::Thinking => Text::default(),
        ItemKind::ToolCall | ItemKind::ToolResult => Text::from(tool::output(item)),
    };
    (text, Vec::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::source_map::Row;
    use serde_json::json;

    fn source_of(value: serde_json::Value) -> Option<String> {
        let item: ConversationItem = serde_json::from_value(value).unwrap();
        block_source(&item).map(|text| text.to_string())
    }

    #[test]
    fn a_block_offers_the_text_it_drew_and_nothing_when_the_body_is_generated() {
        // Markdown keeps its source: the rows drop what the copy has to restore.
        assert_eq!(
            source_of(json!({"kind":"assistant","text":"# Title\n\nA **bold** claim.\n"})),
            Some("# Title\n\nA **bold** claim.".into())
        );
        assert_eq!(
            source_of(json!({"kind":"user","text":"a question"})),
            Some("a question".into())
        );
        assert_eq!(
            source_of(json!({"kind":"thinking","text":"\n\nthoughts\n\n"})),
            Some("thoughts".into())
        );
        assert_eq!(
            source_of(
                json!({"kind":"toolCall","toolName":"bash","text":"","status":"success",
                "output":"one\ntwo\n\n"})
            ),
            Some("one\ntwo".into())
        );
        assert_eq!(
            source_of(
                json!({"kind":"toolCall","toolName":"bash","text":"","status":"success",
                "output":"\n\n"})
            ),
            Some("(no output)".into())
        );
        // A worktree error draws its output, so that is what it copies back, not its title.
        assert_eq!(
            source_of(
                json!({"kind":"notice","status":"worktreeError","text":"Cannot switch",
                "output":"fatal: no such branch"})
            ),
            Some("fatal: no such branch".into())
        );
        // The duration notice and the shortcut list are built by the renderer.
        assert_eq!(
            source_of(json!({"kind":"notice","text":"","status":"worked",
                "startedAt":100,"finishedAt":200})),
            None
        );
        assert_eq!(
            source_of(json!({"kind":"notice","text":"Keyboard shortcuts",
                "status":"uiHelp"})),
            None
        );
        assert_eq!(source_of(json!({"kind":"notice","text":"   \n"})), None);
    }

    #[test]
    fn provider_retry_details_are_visible_and_copyable_without_expanding() {
        let body = "{\n  \"error\": \"apiKey=secret-key; prompt=原始请求\"\n}";
        for status in ["retrying", "retryError"] {
            let item: ConversationItem = serde_json::from_value(json!({
                "kind":"notice", "status":status,
                "text":"Provider error, retrying automatically (1/3)...",
                "output":body, "startedAt":100
            }))
            .unwrap();
            let mut block = MessageBlock::new(&item, 80, false, 150);
            assert!(block.rows() > 0);
            assert!(!block.toggleable());
            assert_eq!(block_source(&item).as_deref(), Some(body));
            assert!(
                block
                    .heading
                    .as_ref()
                    .unwrap()
                    .to_string()
                    .contains("Provider error")
            );
            let rows = block.rows();
            block.update_clock(900);
            assert_eq!(block.rows(), rows);
            assert!(
                block
                    .line(1)
                    .to_string()
                    .contains("apiKey=secret-key; prompt=原始请求")
            );
        }
    }

    #[test]
    fn the_worked_notice_binds_the_worked_role() {
        let item: ConversationItem = serde_json::from_value(json!(
            {"kind":"notice","text":"Worked for","status":"worked",
             "startedAt":100,"finishedAt":200}))
        .unwrap();
        assert_eq!(item_style(&item), Theme::style(Role::Worked));
    }

    #[test]
    fn a_collapsed_block_does_not_offer_the_body_it_hides() {
        let item: ConversationItem = serde_json::from_value(json!({"kind":"thinking",
            "text":"a private thought","startedAt":100}))
        .unwrap();
        assert!(MessageBlock::new(&item, 40, false, 150).source.is_none());
        let source = MessageBlock::new(&item, 40, true, 150)
            .source
            .expect("an expanded block offers its body");
        assert!(
            matches!(source.row(0), Row::Line("a private thought", 1)),
            "an expanded block offers its body"
        );
    }
}
