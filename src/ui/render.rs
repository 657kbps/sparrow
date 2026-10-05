use super::app::{App, Screen};
#[cfg(test)]
pub(super) use super::input::editor_height;
pub(super) use super::transcript::TranscriptCache;
use super::{
    input::{InputLayout, editor_rows},
    overlays,
    permission::PermissionLayout,
    theme::{Role, Theme},
    thinking,
};
use ratatui::{
    Frame,
    layout::{Alignment, Position, Rect},
    style::{Color, Style},
    widgets::{Block, Paragraph},
};

#[cfg(test)]
pub(super) fn render(frame: &mut Frame, app: &mut App) {
    // Render tests mutate state directly instead of delivering Update::State.
    app.cache.invalidate();
    if let Some(cursor) = render_frame(frame, app) {
        frame.set_cursor_position(cursor);
    }
}

pub(super) fn render_frame(frame: &mut Frame, app: &mut App) -> Option<Position> {
    if let Some(notice) = app.worktree_creation() {
        let now = super::display::now_ms();
        let elapsed = now.saturating_sub(notice.started_at.unwrap_or(now));
        let label = format!("{} Creating worktree", thinking::spinner(elapsed));
        let area = frame.area();
        frame.render_widget(Block::default().style(Theme::text()), area);
        frame.render_widget(
            Paragraph::new(label)
                .style(Theme::style(Role::Compaction))
                .alignment(Alignment::Center),
            Rect::new(
                area.x,
                area.y + area.height / 2,
                area.width,
                area.height.min(1),
            ),
        );
        app.message_area = Rect::default();
        app.selection.clear();
        return None;
    }
    if let Some(frozen) = app.selection.frozen() {
        if frozen.area == frame.area() {
            *frame.buffer_mut() = frozen.clone();
            app.selection.highlight(frame.buffer_mut());
            draw_notice(frame, app);
            draw_menu(frame, app);
            return None;
        }
        app.selection.clear();
    }

    let (cursor, selectable) = render_content(frame, app);
    app.selection.capture(frame.buffer_mut(), selectable);
    app.selection.highlight(frame.buffer_mut());
    draw_notice(frame, app);
    draw_menu(frame, app);
    cursor
}

fn render_content(frame: &mut Frame, app: &mut App) -> (Option<Position>, Vec<Rect>) {
    let area = frame.area();
    frame.render_widget(Block::default().style(Theme::text()), area);
    if app.state.permission_request.is_some() && !app.permission.pending {
        let input = InputLayout::new(area, editor_rows(&app.editor, area.width), false);
        let popup = PermissionLayout::new(app, area, input.panel.height);
        let transcript = Rect::new(
            area.x,
            area.y,
            area.width,
            popup.area.y.saturating_sub(area.y),
        );
        app.message_area = transcript;
        app.cache.update_with_local_messages(
            &app.state,
            &app.diagnostics,
            app.help.as_ref(),
            transcript,
            &mut app.scroll_from_bottom,
        );
        app.cache.draw(frame, transcript, app.scroll_from_bottom);
        input.draw_directory(frame, app);
        let selectable = vec![transcript, popup.selectable(), input.directory];
        return (popup.draw(frame, app), selectable);
    }
    if !matches!(app.screen, Screen::Conversation) {
        app.message_area = Rect::default();
        app.path_area = Rect::default();
        overlays::render(frame, app, area);
        return (None, vec![area]);
    }

    let layout = InputLayout::new(area, editor_rows(&app.editor, area.width), app.welcome());
    super::slash::sync(app);
    app.message_area = layout.transcript;
    app.cache.update_with_local_messages(
        &app.state,
        &app.diagnostics,
        app.help.as_ref(),
        layout.transcript,
        &mut app.scroll_from_bottom,
    );
    app.cache
        .draw(frame, layout.transcript, app.scroll_from_bottom);
    if !layout.header.is_empty() {
        super::logo::draw(frame, layout.header);
    }
    let cursor = layout.draw(frame, app);
    let mut selectable = layout.selectable();
    // The popup covers messages without changing their viewport or scroll anchor.
    selectable[0].height = selectable[0]
        .height
        .saturating_sub(super::slash::popup(app).height);
    (cursor, selectable)
}

fn draw_menu(frame: &mut Frame, app: &mut App) {
    // Draw last, above messages, selection highlights and notices.
    let area = super::slash::popup(app);
    app.slash.draw(frame, area);
}

/// Blank columns added on each side of the toast label.
const NOTICE_PADDING: usize = 2;

/// The toast is a bright band with dark text at the top right, like a selected menu row.
///
/// The label keeps the middle row; the rows above and below stay blank but for half blocks
/// painted in the toast background, so the band reads as two rows tall around the text.
fn draw_notice(frame: &mut Frame, app: &mut App) {
    let Some(text) = app.notice(std::time::Instant::now()) else {
        return;
    };
    let area = frame.area();
    let label_width = unicode_width::UnicodeWidthStr::width(text) + NOTICE_PADDING * 2;
    let width = usize::from(area.width).min(label_width) as u16;
    let x = area.right().saturating_sub(width);
    let padding = " ".repeat(NOTICE_PADDING);
    let style = Style::default()
        .bg(Color::Rgb(224, 224, 224))
        .fg(Color::Rgb(32, 32, 32));
    let label = Paragraph::new(format!("{padding}{text}{padding}")).style(style);
    if area.height < 3 {
        // A terminal without the room for the half rows keeps the label on the first row.
        frame.render_widget(label, Rect::new(x, area.y, width, 1));
        return;
    }
    let bright = style.bg.expect("toast background must be defined");
    let surface = Theme::text()
        .bg
        .expect("surface background must be defined");
    let half = Style::default().fg(bright).bg(surface);
    for (offset, symbol) in [(0, "▄"), (2, "▀")] {
        frame.render_widget(
            Paragraph::new(symbol.repeat(usize::from(width))).style(half),
            Rect::new(x, area.y + offset, width, 1),
        );
    }
    frame.render_widget(label, Rect::new(x, area.y + 1, width, 1));
}
