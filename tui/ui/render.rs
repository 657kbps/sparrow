use super::app::{App, Screen};
#[cfg(test)]
pub(super) use super::input::editor_height;
pub(super) use super::transcript::TranscriptCache;
use super::{
    input::{InputLayout, editor_rows},
    overlays,
    permission::PermissionLayout,
    theme::Theme,
};
use ratatui::{
    Frame,
    layout::{Position, Rect},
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
    if let Some(frozen) = app.selection.frozen() {
        if frozen.area == frame.area() {
            *frame.buffer_mut() = frozen.clone();
            app.selection.highlight(frame.buffer_mut());
            draw_notice(frame, app);
            return None;
        }
        app.selection.clear();
    }

    let (cursor, selectable) = render_content(frame, app);
    app.selection.capture(frame.buffer_mut(), selectable);
    app.selection.highlight(frame.buffer_mut());
    draw_notice(frame, app);
    cursor
}

fn render_content(frame: &mut Frame, app: &mut App) -> (Option<Position>, Vec<Rect>) {
    let area = frame.area();
    frame.render_widget(Block::default().style(Theme::text()), area);
    if app.state.permission_request.is_some() {
        let input = InputLayout::new(area, editor_rows(&app.editor, area.width));
        let popup = PermissionLayout::new(app, area, input.panel.height);
        let transcript = Rect::new(
            area.x,
            area.y,
            area.width,
            popup.area.y.saturating_sub(area.y),
        );
        app.message_area = transcript;
        app.cache.update_with_diagnostics(
            &app.state,
            &app.diagnostics,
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
        overlays::render(frame, app, area);
        return (None, vec![area]);
    }

    let layout = InputLayout::new(area, editor_rows(&app.editor, area.width));
    app.message_area = layout.transcript;
    app.cache.update_with_diagnostics(
        &app.state,
        &app.diagnostics,
        layout.transcript,
        &mut app.scroll_from_bottom,
    );
    app.cache
        .draw(frame, layout.transcript, app.scroll_from_bottom);
    (layout.draw(frame, app), layout.selectable())
}

fn draw_notice(frame: &mut Frame, app: &mut App) {
    let Some(text) = app.notice(std::time::Instant::now()) else {
        return;
    };
    let area = frame.area();
    let width = usize::from(area.width).min(unicode_width::UnicodeWidthStr::width(text) + 2) as u16;
    frame.render_widget(
        Paragraph::new(format!(" {text} ")).style(Theme::panel()),
        Rect::new(
            area.right().saturating_sub(width),
            area.y,
            width,
            area.height.min(1),
        ),
    );
}
