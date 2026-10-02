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
        let body_width = if heading.is_some() {
            width.saturating_sub(thinking::BODY_INSET).max(1)
        } else {
            width
        };
        let text = message_content(item, body_width, second, expanded);
        let widget = Paragraph::new(text)
            .style(item_style(item))
            .wrap(Wrap { trim: false });
        let tool = matches!(item.kind, ItemKind::ToolCall | ItemKind::ToolResult);
        let padding = usize::from(tool || item.kind == ItemKind::User);
        let cap = tool.then_some(usize::from(ui.tool_max_lines));
        let total = if item.kind == ItemKind::Thinking && !expanded {
            0
        } else {
            widget.line_count(body_width).max(1)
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
        item_style(&self.item)
    }
}

fn item_style(item: &ConversationItem) -> ratatui::style::Style {
    match item.kind {
        ItemKind::User => Theme::user(),
        ItemKind::Thinking => Theme::thinking(),
        ItemKind::ToolCall | ItemKind::ToolResult => Theme::tool(item.status.as_deref()),
        ItemKind::Notice => Theme::error(),
        _ => Theme::text(),
    }
}

fn message_content(
    item: &ConversationItem,
    width: u16,
    second: Option<u64>,
    expanded: bool,
) -> Text<'static> {
    match item.kind {
        ItemKind::User | ItemKind::Notice => Text::from(markdown::sanitize(&item.text)),
        ItemKind::Assistant => markdown::render(&item.text, width),
        ItemKind::Thinking if expanded => markdown::render(&item.text, width),
        ItemKind::Thinking => Text::default(),
        ItemKind::ToolCall | ItemKind::ToolResult => tool_content(item, second),
    }
}

fn tool_content(item: &ConversationItem, second: Option<u64>) -> Text<'static> {
    let status = item.status.as_deref().unwrap_or("pending");
    let suffix = if status == "error" { " ×" } else { "" };
    let name = markdown::sanitize(item.tool_name.as_deref().unwrap_or("Tool"));
    let mut lines = vec![Line::styled(
        format!("{name}{suffix}"),
        Theme::tool_name(status == "error"),
    )];

    let fallback = item.tool_name.is_none().then_some(&item.text);
    for value in [item.command.as_ref(), item.output.as_ref(), fallback]
        .into_iter()
        .flatten()
    {
        lines.extend(
            markdown::sanitize(value)
                .lines()
                .map(|line| Line::from(line.to_owned())),
        );
    }
    match status {
        "running" => lines.push(Line::from(format!(
            "(Running for {}s)",
            second.unwrap_or(0)
        ))),
        "pending" => lines.push(Line::from("(Pending)")),
        _ => {}
    }
    Text::from(lines)
}
