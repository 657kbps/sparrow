use super::{
    compaction, help, markdown,
    message_layout::MessageLayout,
    theme::{Role, Theme},
    thinking, tool,
};
use crate::protocol::{ConversationItem, ItemKind};
use ratatui::text::{Line, Text};

pub(super) struct MessageBlock {
    pub item: ConversationItem,
    pub width: u16,
    pub body: MessageLayout,
    pub padding: usize,
    pub body_padding: usize,
    pub expanded: bool,
    pub heading: Option<Line<'static>>,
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
        let body_width = width.saturating_sub(body_inset(item)).max(1);
        let body = if heading.is_some() && !expanded {
            MessageLayout::default()
        } else {
            MessageLayout::new(message_content(item, body_width, expanded), body_width)
        };
        Self {
            item: item.clone(),
            width,
            body,
            padding: usize::from(item.kind == ItemKind::User),
            body_padding: usize::from(heading.is_some() && expanded),
            expanded,
            heading,
        }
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
        } else if tool::is_tool(&self.item)
            && self.item.status.as_deref() == Some("running")
            // At three columns or less, the heading contains only ellipsis dots.
            && self.width > 3
            && let Some(span) = self
                .heading
                .as_mut()
                .and_then(|line| line.spans.first_mut())
            && let Some(first) = span.content.chars().next()
        {
            span.content.to_mut().replace_range(
                ..first.len_utf8(),
                thinking::spinner(now.saturating_sub(self.item.started_at.unwrap_or(0))),
            );
        }
    }

    pub fn line(&self, index: usize) -> &Line<'static> {
        &self.body.lines[index]
    }

    pub fn style(&self) -> ratatui::style::Style {
        item_style(&self.item)
    }
}

pub(super) fn body_inset(item: &ConversationItem) -> u16 {
    if item.kind == ItemKind::Thinking {
        thinking::BODY_INSET
    } else if tool::is_tool(item) {
        tool::BODY_INSET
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
        ItemKind::User => Theme::user(),
        ItemKind::Thinking => Theme::thinking(),
        ItemKind::ToolCall | ItemKind::ToolResult => Theme::tool(),
        ItemKind::Notice if tool::is_retry(item) => Theme::tool(),
        ItemKind::Notice if compaction::is_compaction(item) => Theme::style(Role::Compaction),
        ItemKind::Notice if help::is_help(item) => Theme::text(),
        ItemKind::Notice => Theme::error(),
        _ => Theme::style(Role::Assistant),
    }
}

fn message_content(item: &ConversationItem, width: u16, expanded: bool) -> Text<'static> {
    match item.kind {
        ItemKind::Notice if item.status.as_deref() == Some("worktreeError") => {
            Text::from(markdown::sanitize(item.output.as_deref().unwrap_or("")))
        }
        ItemKind::Notice if help::is_help(item) => help::content(width),
        ItemKind::User | ItemKind::Notice => Text::from(markdown::sanitize(&item.text)),
        ItemKind::Assistant => markdown::render(&item.text, width),
        ItemKind::Thinking if expanded => Text::from(markdown::sanitize(&item.text)),
        ItemKind::Thinking => Text::default(),
        ItemKind::ToolCall | ItemKind::ToolResult => Text::from(tool::output(item)),
    }
}
