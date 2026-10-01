use super::{markdown, theme::Theme, thinking};
use crate::protocol::{ConversationItem, ItemKind, UiOptions};
use ratatui::{
    text::{Line, Text},
    widgets::{Paragraph, Wrap},
};

pub(super) struct MessageBlock {
    pub item: ConversationItem,
    pub second: Option<u64>,
    pub width: u16,
    pub widget: Paragraph<'static>,
    pub rows: usize,
    pub padding: usize,
    pub body_padding: usize,
    pub hidden: usize,
    pub expanded: bool,
    pub heading: Option<String>,
}
impl MessageBlock {
    pub fn height(&self) -> usize {
        self.rows
            + self.padding * 2
            + self.body_padding * 2
            + usize::from(self.hidden > 0)
            + usize::from(self.heading.is_some())
            + 1
    }
    pub fn new(
        item: &ConversationItem,
        width: u16,
        ui: &UiOptions,
        second: Option<u64>,
        expanded: bool,
        now: u64,
    ) -> Self {
        let heading =
            (item.kind == ItemKind::Thinking).then(|| thinking::heading(item, expanded, now));
        let (text, style, padding, cap) = match item.kind {
            ItemKind::User => (
                Text::from(markdown::sanitize(&item.text)),
                Theme::user(),
                1,
                None,
            ),
            ItemKind::Assistant => (markdown::render(&item.text, width), Theme::text(), 0, None),
            ItemKind::Thinking => (
                if expanded {
                    markdown::render(
                        &item.text,
                        width.saturating_sub(thinking::BODY_INSET).max(1),
                    )
                } else {
                    Text::default()
                },
                Theme::thinking(),
                0,
                None,
            ),
            ItemKind::ToolCall | ItemKind::ToolResult => {
                let status = item.status.as_deref().unwrap_or("pending");
                let suffix = if status == "error" { " ×" } else { "" };
                let mut lines = vec![Line::styled(
                    format!(
                        "{}{suffix}",
                        markdown::sanitize(item.tool_name.as_deref().unwrap_or("Tool"))
                    ),
                    Theme::tool_name(status == "error"),
                )];
                for value in [item.command.as_ref(), item.output.as_ref()]
                    .into_iter()
                    .flatten()
                {
                    lines.extend(
                        markdown::sanitize(value)
                            .lines()
                            .map(|line| Line::from(line.to_owned())),
                    );
                }
                if item.tool_name.is_none() {
                    lines.extend(
                        markdown::sanitize(&item.text)
                            .lines()
                            .map(|line| Line::from(line.to_owned())),
                    );
                }
                if status == "running" {
                    lines.push(Line::from(format!(
                        "(Running for {}s)",
                        second.unwrap_or(0)
                    )));
                } else if status == "pending" {
                    lines.push(Line::from("(Pending)"));
                }
                (
                    Text::from(lines),
                    Theme::tool(item.status.as_deref()),
                    1,
                    Some(usize::from(ui.tool_max_lines)),
                )
            }
            ItemKind::Notice => (
                Text::from(markdown::sanitize(&item.text)),
                Theme::error(),
                0,
                None,
            ),
        };
        let widget = Paragraph::new(text).style(style).wrap(Wrap { trim: false });
        let total = if item.kind == ItemKind::Thinking && !expanded {
            0
        } else {
            widget
                .line_count(if heading.is_some() {
                    width.saturating_sub(thinking::BODY_INSET).max(1)
                } else {
                    width
                })
                .max(1)
        };
        let rows = cap.map_or(total, |cap| total.min(cap));
        Self {
            item: item.clone(),
            second,
            width,
            widget,
            rows,
            padding,
            body_padding: usize::from(item.kind == ItemKind::Thinking && expanded),
            hidden: total.saturating_sub(rows),
            expanded,
            heading,
        }
    }
    pub fn style(&self) -> ratatui::style::Style {
        match self.item.kind {
            ItemKind::User => Theme::user(),
            ItemKind::Thinking => Theme::thinking(),
            ItemKind::ToolCall | ItemKind::ToolResult => Theme::tool(self.item.status.as_deref()),
            _ => Theme::text(),
        }
    }
}
