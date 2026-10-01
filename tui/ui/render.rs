use super::app::{App, Screen};
pub(super) use super::transcript::TranscriptCache;
use super::{
    HORIZONTAL_PADDING, display, overlays,
    theme::{Role, Theme},
};
use crate::protocol::ItemKind;
use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Layout, Margin, Position, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Padding, Paragraph},
};

#[cfg(test)]
pub(super) fn render(frame: &mut Frame, app: &mut App) {
    if let Some(cursor) = render_frame(frame, app) {
        frame.set_cursor_position(cursor);
    }
}
pub(super) fn render_frame(frame: &mut Frame, app: &mut App) -> Option<Position> {
    if let Some(frozen) = app.selection.frozen() {
        if frozen.area == frame.area() {
            *frame.buffer_mut() = frozen.clone();
            app.selection.highlight(frame.buffer_mut());
            draw_copy_notice(frame, app);
            return None;
        }
        app.selection.clear();
    }
    let (cursor, selectable) = render_content(frame, app);
    app.selection.capture(frame.buffer_mut(), selectable);
    app.selection.highlight(frame.buffer_mut());
    draw_copy_notice(frame, app);
    cursor
}
fn draw_copy_notice(frame: &mut Frame, app: &mut App) {
    if !app.copy_notice_visible(std::time::Instant::now()) {
        return;
    }
    let area = frame.area();
    let width = area.width.min(8);
    frame.render_widget(
        Paragraph::new(" Copied ").style(Theme::panel()),
        Rect::new(
            area.right().saturating_sub(width),
            area.y,
            width,
            area.height.min(1),
        ),
    );
}
fn render_content(frame: &mut Frame, app: &mut App) -> (Option<Position>, Vec<Rect>) {
    let area = frame.area();
    frame.render_widget(Block::default().style(Theme::text()), area);
    if !matches!(app.screen, Screen::Conversation) {
        app.message_area = Rect::default();
        overlays::render(frame, app, area);
        return (None, vec![area]);
    }
    // Full-row editor padding and the half-block status edge all occupy whole rows.
    let padding_height = u16::from(area.height >= 6);
    let content_width = area.width.saturating_sub(HORIZONTAL_PADDING * 2).max(1);
    let max_editor_height = editor_height(area.height, usize::MAX);
    app.editor.set_style(Theme::panel());
    app.editor
        .set_cursor_style(Theme::panel().add_modifier(Modifier::REVERSED));
    app.editor.set_cursor_line_style(Theme::panel());
    app.editor.set_placeholder_style(Theme::muted());
    app.editor.set_block(
        Block::default()
            .style(Theme::panel())
            .padding(Padding::horizontal(HORIZONTAL_PADDING)),
    );
    let rows = Paragraph::new(app.editor.lines().join("\n"))
        .wrap(ratatui::widgets::Wrap { trim: false })
        .line_count(content_width);
    let height = editor_height(area.height, rows).min(max_editor_height);
    let input_height = height.saturating_add(1 + padding_height * 3);
    let top_height = area.height.saturating_sub(input_height.saturating_add(1));
    let transcript_area = Rect::new(area.x, area.y, area.width, top_height);
    app.message_area = transcript_area;
    frame.render_widget(Block::default().style(Theme::text()), transcript_area);
    app.cache
        .update(&app.state, transcript_area, &mut app.scroll_from_bottom);
    app.cache
        .draw(frame, transcript_area, app.scroll_from_bottom);
    let input_area = Rect::new(
        area.x,
        area.y.saturating_add(top_height),
        area.width,
        area.height.saturating_sub(top_height.saturating_add(1)),
    );
    frame.render_widget(Block::default().style(Theme::panel()), input_area);
    let input_parts = Layout::vertical([
        Constraint::Length(padding_height),
        Constraint::Min(1),
        Constraint::Length(padding_height),
        Constraint::Length(1),
        Constraint::Length(padding_height),
    ])
    .split(input_area);
    frame.render_widget(&app.editor, input_parts[1]);
    let cursor = cursor_position(frame, input_parts[1]);
    draw_status_padding(frame, input_parts[4]);
    let status_rect = input_parts[3].inner(Margin::new(HORIZONTAL_PADDING, 0));
    draw_status(frame, app, status_rect);
    let directory = Rect::new(
        area.x.saturating_add(area.width.min(1)),
        area.bottom().saturating_sub(1),
        area.width.saturating_sub(1),
        area.height.min(1),
    );
    let path = display::home_path(&app.state.cwd, dirs::home_dir().as_deref());
    frame.render_widget(
        Paragraph::new(super::markdown::sanitize(&path)).style(Theme::style(Role::Path)),
        directory,
    );
    (
        cursor,
        vec![
            transcript_area,
            input_parts[1].inner(Margin::new(HORIZONTAL_PADDING, 0)),
            status_rect,
            directory,
        ],
    )
}
fn draw_status_padding(frame: &mut Frame, area: Rect) {
    let style = Style::default()
        .fg(Theme::panel()
            .bg
            .expect("input background must be resolved"))
        .bg(Theme::text()
            .bg
            .expect("surface background must be defined"));
    frame.render_widget(
        Paragraph::new("▀".repeat(usize::from(area.width))).style(style),
        area,
    );
}
fn draw_status(frame: &mut Frame, app: &App, rect: Rect) {
    let state = &app.state;
    let has_user_message = state.items.iter().any(|item| item.kind == ItemKind::User);
    let left = if let Some(notice) = app.notice.as_ref() {
        Line::styled(super::markdown::sanitize(notice), Theme::error())
    } else if let Some(error) = state.error.as_ref() {
        Line::styled(super::markdown::sanitize(error), Theme::error())
    } else {
        Line::styled(
            format!(
                "{}{:.1}%/{}",
                if has_user_message && state.context_estimated {
                    "~"
                } else {
                    ""
                },
                if has_user_message {
                    state.context_tokens as f64 / state.context_window.max(1) as f64 * 100.0
                } else {
                    0.0
                },
                token_count(state.context_window)
            ),
            Theme::style(Role::Context),
        )
    };
    let thinking = if state.thinking_level == "off" {
        "".into()
    } else {
        format!(" · {}", state.thinking_level)
    };
    let right = format!(
        "{}{}",
        super::markdown::sanitize(&state.model_name),
        super::markdown::sanitize(&thinking)
    );
    frame.render_widget(Paragraph::new(left).style(Theme::panel()), rect);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(right, Theme::style(Role::Model))))
            .alignment(Alignment::Right)
            .style(Theme::panel()),
        rect,
    );
}
pub(super) fn editor_height(terminal_height: u16, rows: usize) -> u16 {
    rows.min(usize::from(terminal_height.saturating_sub(8).clamp(1, 12)))
        .max(1) as u16
}
fn cursor_position(frame: &mut Frame, area: Rect) -> Option<Position> {
    for y in area.y..area.bottom() {
        for x in area.x..area.right() {
            if frame.buffer_mut()[(x, y)]
                .modifier
                .contains(Modifier::REVERSED)
            {
                return Some(Position::new(x, y));
            }
        }
    }
    None
}
fn token_count(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        format!("{:.1}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 1000 {
        format!("{:.0}K", tokens as f64 / 1000.0)
    } else {
        tokens.to_string()
    }
}
