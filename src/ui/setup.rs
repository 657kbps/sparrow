//! Borderless setup presentation and the same terminal palette pipeline as the UI.
use super::{
    HORIZONTAL_PADDING,
    terminal_responses::{ColorResponses, Input},
    theme::{self, ColorProbe, Theme},
};
use anyhow::{Context, Result};
use crossterm::event::{Event, EventStream};
use futures_util::StreamExt;
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    text::Line,
    widgets::{Block, List, ListItem, ListState, Paragraph, Wrap},
};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

pub(crate) struct Row {
    pub text: String,
    pub configured: bool,
}
impl Row {
    pub(crate) fn new(text: impl Into<String>, configured: bool) -> Self {
        Self {
            text: text.into(),
            configured,
        }
    }
}

/// Labels share the UI's two-column inset; the selection marker occupies its gutter.
fn inset(area: Rect) -> Rect {
    let padding = HORIZONTAL_PADDING.min(area.width);
    Rect::new(area.x + padding, area.y, area.width - padding, area.height)
}

pub(crate) fn render(
    frame: &mut Frame,
    title: &str,
    rows: &[Row],
    state: &mut ListState,
    shortcuts: &str,
    error: &str,
) {
    let area = frame.area();
    frame.render_widget(Block::default().style(Theme::text()), area);
    let footer = if shortcuts.is_empty() {
        "Esc / Ctrl+C: exit without saving".to_owned()
    } else {
        format!("{shortcuts}\nEsc / Ctrl+C: exit without saving")
    };
    let footer = Paragraph::new(footer)
        .style(Theme::muted())
        .wrap(Wrap { trim: false });
    let width = inset(area).width;
    let footer_rows = footer.line_count(width).min(usize::from(u16::MAX)) as u16;
    let areas = Layout::vertical([
        Constraint::Length(4),
        Constraint::Min(0),
        Constraint::Length(1),
        Constraint::Length(footer_rows),
    ])
    .split(area);
    frame.render_widget(
        Paragraph::new(vec![
            Line::from("[ Setup Wizard ]"),
            Line::default(),
            Line::from(title),
        ])
        .style(Theme::text()),
        inset(areas[0]),
    );

    let error_widget = Paragraph::new(error)
        .style(Theme::error())
        .wrap(Wrap { trim: false });
    let error_rows = if error.is_empty() {
        0
    } else {
        error_widget
            .line_count(width)
            .min(usize::from(u16::MAX - 1)) as u16
    };
    let list_rows = (rows.len().min(usize::from(u16::MAX)) as u16).min(
        areas[1]
            .height
            .saturating_sub(error_rows.saturating_add(u16::from(!error.is_empty()))),
    );
    let body = Layout::vertical([
        Constraint::Length(list_rows),
        Constraint::Length(u16::from(!error.is_empty())),
        Constraint::Min(0),
    ])
    .split(areas[1]);
    let selected = state.selected();
    let items = rows
        .iter()
        .enumerate()
        .map(|(index, row)| {
            ListItem::new(row.text.as_str()).style(if row.configured || selected == Some(index) {
                Theme::text()
            } else {
                Theme::muted()
            })
        })
        .collect::<Vec<_>>();
    // Always reserve the gutter, even on the discovery screen without a selection.
    frame.render_stateful_widget(
        List::new(items)
            .style(Theme::text())
            .highlight_symbol("› ")
            .highlight_spacing(ratatui::widgets::HighlightSpacing::Always),
        body[0],
        state,
    );
    frame.render_widget(error_widget, inset(body[2]));
    frame.render_widget(footer, inset(areas[3]));
}

/// Own palette responses before exposing keyboard events to the setup form.
/// OSC replies must never become provider names, keys or Escape shortcuts.
pub(crate) struct Events {
    stream: EventStream,
    colors: ColorProbe,
    responses: ColorResponses,
    pending: VecDeque<Event>,
    tick: tokio::time::Interval,
}
impl Events {
    pub(crate) fn new() -> Self {
        for (message, result) in [
            (
                "Cannot load theme.json; using default theme",
                theme::load_user_theme(),
            ),
            (
                "Terminal palette unavailable; using fallback colors",
                theme::initialize(),
            ),
        ] {
            if let Err(error) = result {
                crate::logging::log(
                    crate::logging::Level::Warn,
                    message,
                    serde_json::json!({"error": error.to_string()}),
                );
            }
        }
        Self {
            stream: EventStream::new(),
            colors: ColorProbe::default(),
            responses: ColorResponses::new(
                std::env::var_os("SSH_CONNECTION").is_some()
                    || std::env::var_os("SSH_TTY").is_some(),
            ),
            pending: VecDeque::new(),
            tick: tokio::time::interval(Duration::from_millis(50)),
        }
    }

    fn route(&mut self, inputs: Vec<Input>) -> bool {
        let mut changed = false;
        for input in inputs {
            match input {
                Input::Color(body) => changed |= self.colors.apply(&body),
                Input::Event(event) => self.pending.push_back(event),
            }
        }
        changed
    }

    /// None requests a redraw after a palette update, not end of input.
    pub(crate) async fn next(&mut self) -> Result<Option<Event>> {
        loop {
            if let Some(event) = self.pending.pop_front() {
                if matches!(event, Event::FocusGained)
                    && let Err(error) = self.colors.refresh()
                {
                    crate::logging::log(
                        crate::logging::Level::Warn,
                        "Cannot refresh terminal palette",
                        serde_json::json!({"error": error.to_string()}),
                    );
                }
                return Ok(Some(event));
            }
            let inputs = tokio::select! {
                input = self.stream.next() => {
                    let event = input.context("Terminal input closed during setup")?.context("Cannot read setup input")?;
                    self.responses.push(event, Instant::now())
                }
                _ = self.tick.tick() => self.responses.expire(Instant::now()),
            };
            if self.route(inputs) {
                return Ok(None);
            }
        }
    }
}

#[cfg(test)]
#[path = "setup_test.rs"]
mod tests;
