use super::app::{App, Screen};
#[cfg(test)]
pub(super) use super::input::editor_height;
pub(super) use super::transcript::TranscriptCache;
use super::{
    HORIZONTAL_PADDING,
    input::{InputLayout, editor_rows},
    message_layout::Wraps,
    overlays,
    permission::PermissionLayout,
    source_map::Blocks,
    theme::{Role, Theme},
    thinking,
};
use ratatui::{
    Frame,
    buffer::Buffer,
    layout::{Alignment, Margin, Position, Rect},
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
    if app.login.is_some() {
        app.message_area = Rect::default();
        app.path_area = Rect::default();
        app.path_text_width = 0;
        app.menu_region = Rect::default();
        return super::login::render(frame, app);
    }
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

    let (cursor, selectable, drawn) = render_content(frame, app);
    app.selection
        .capture(frame.buffer_mut(), selectable, drawn.wraps, drawn.blocks);
    app.selection.highlight(frame.buffer_mut());
    draw_notice(frame, app);
    draw_menu(frame, app);
    cursor
}

fn render_content(frame: &mut Frame, app: &mut App) -> (Option<Position>, Vec<Rect>, Drawn) {
    let area = frame.area();
    app.queue.heading_area = Rect::default();
    app.queue.list_area = Rect::default();
    app.menu_region = Rect::default();
    frame.render_widget(Block::default().style(Theme::text()), area);
    if app.state.permission_request.is_some() && !app.permission.pending && !app.queue.expanded {
        let input = InputLayout::new(area, editor_rows(&app.editor, area.width), false);
        let popup = PermissionLayout::new(app, area, input.panel.height);
        let mut transcript = Rect::new(
            area.x,
            area.y,
            area.width,
            popup.area.y.saturating_sub(area.y),
        );
        // Same band rules as the conversation view. A single row above the popup stays
        // with the messages instead of becoming a lone band.
        let band = StatusBand::reserve(transcript.height, transcript.height > 1, 0);
        let resting = StatusBand::resting_rows(transcript.height);
        transcript.height = transcript.height.saturating_sub(band.reserved());
        let band_area = Rect::new(
            area.x + area.width.min(super::HORIZONTAL_PADDING),
            transcript.bottom(),
            area.width.saturating_sub(super::HORIZONTAL_PADDING * 2),
            band.height,
        );
        app.message_area = transcript;
        app.cache.update_with_local_messages(
            &app.state,
            &app.diagnostics,
            app.help.as_ref(),
            transcript,
            resting,
            &mut app.scroll_from_bottom,
        );
        let (wraps, blocks) = app.cache.draw(frame, transcript, app.scroll_from_bottom);
        draw_working_band(frame, app, band_area);
        input.draw_directory(frame, app);
        // The message blocks keep a two-column padding on both sides; it is not text.
        let selectable = vec![
            transcript.inner(Margin::new(HORIZONTAL_PADDING, 0)),
            popup.selectable(),
            input.directory,
        ];
        let cursor = popup.draw(frame, app);
        return (cursor, selectable, Drawn { wraps, blocks });
    }
    if !matches!(app.screen, Screen::Conversation) {
        app.message_area = Rect::default();
        app.path_area = Rect::default();
        app.path_text_width = 0;
        overlays::render(frame, app, area);
        return (None, vec![area], Drawn::default());
    }

    let mut layout = InputLayout::new(area, editor_rows(&app.editor, area.width), app.welcome());
    let working = app.working_visible();
    let has_status = working || !app.queue.messages.is_empty();
    let available = layout.transcript.height;
    let band = StatusBand::reserve(available, has_status, app.queue.height());
    let resting = StatusBand::resting_rows(available);
    layout.transcript.height = available.saturating_sub(band.reserved());
    let status_area = Rect::new(
        layout.transcript.x + layout.transcript.width.min(super::HORIZONTAL_PADDING),
        layout.transcript.bottom(),
        layout
            .transcript
            .width
            .saturating_sub(super::HORIZONTAL_PADDING * 2),
        band.height,
    );
    let queue_area = Rect::new(
        layout.transcript.x,
        status_area.bottom() + band.gap_below,
        layout.transcript.width,
        band.queue,
    );
    if !app.queue.expanded && app.queue.editing.is_none() {
        super::slash::sync(app);
        super::mention::sync(app);
    } else {
        app.slash = super::slash::Menu::default();
        app.mention = super::mention::Menu::default();
    }
    // The candidate popup floats over the transcript and the working band and
    // ends at the input panel: it is a layer above the band, never stacked on
    // top of it. Only the queue list (which replaces the menu) owns its rows.
    app.menu_region = Rect::new(
        layout.transcript.x,
        layout.transcript.y,
        layout.transcript.width,
        layout.panel.y.saturating_sub(layout.transcript.y),
    );
    app.message_area = layout.transcript;
    app.cache.update_with_local_messages(
        &app.state,
        &app.diagnostics,
        app.help.as_ref(),
        layout.transcript,
        resting,
        &mut app.scroll_from_bottom,
    );
    let (wraps, blocks) = app
        .cache
        .draw(frame, layout.transcript, app.scroll_from_bottom);
    if !layout.header.is_empty() {
        super::logo::draw(frame, layout.header);
    }
    draw_working_band(frame, app, status_area);
    app.queue.draw(frame, queue_area);
    let cursor = layout.draw(frame, app);
    let mut selectable = layout.selectable();
    // The popup covers messages without changing their viewport or scroll anchor.
    // Its rows below the viewport hide the working band instead, so only the
    // covered transcript rows leave the selectable region.
    let popup = menu_popup(app);
    if !popup.is_empty() {
        selectable[0].height = popup
            .y
            .saturating_sub(selectable[0].y)
            .min(selectable[0].height);
    }
    (cursor, selectable, Drawn { wraps, blocks })
}

/// What a frame drew for the selection: how the wrapped rows join back into logical
/// lines, and the blocks it drew with the rows of their bodies.
#[derive(Default)]
struct Drawn {
    wraps: Wraps,
    blocks: Blocks,
}

/// Rows the working band and the queue list take out of the transcript viewport.
///
/// Message blocks end with their own blank row, so the band sits directly on the
/// viewport and only reserves one blank row below it. Short terminals shrink the queue
/// list first, then that row, never the input panel.
#[derive(Default)]
struct StatusBand {
    /// The band row itself: the working line and the queue heading.
    height: u16,
    /// Blank row between the band and the queue list or the input panel.
    gap_below: u16,
    /// Rows handed to the expanded queue list, the first thing to shrink.
    queue: u16,
}

impl StatusBand {
    fn reserve(available: u16, visible: bool, queue: u16) -> Self {
        let height = u16::from(visible && available > 0);
        let queue = queue.min(available.saturating_sub(height + 1));
        let gap_below = u16::from(visible && available.saturating_sub(height + queue) > 1);
        Self {
            height,
            gap_below,
            queue,
        }
    }

    fn reserved(&self) -> u16 {
        self.height + self.gap_below + self.queue
    }

    /// Rows the band occupies while it is visible. The conversation may keep the same
    /// number blank below itself once the band goes away, so the messages it shares the
    /// viewport with do not slide down.
    fn resting_rows(available: u16) -> u16 {
        Self::reserve(available, true, 0).reserved()
    }
}

fn draw_working_band(frame: &mut Frame, app: &mut App, area: Rect) {
    if area.is_empty() {
        return;
    }
    let heading = app.queue.heading();
    let heading_width = if app.queue.messages.is_empty() {
        0
    } else {
        (heading.len() as u16).min(area.width)
    };
    if heading_width > 0 {
        let right = Rect::new(area.right() - heading_width, area.y, heading_width, 1);
        frame.render_widget(
            Paragraph::new(heading).style(Theme::text().fg(Color::Cyan)),
            right,
        );
        app.queue.heading_area = right;
    }
    if app.working_visible() {
        let left = Rect::new(
            area.x,
            area.y,
            area.width
                .saturating_sub(heading_width + u16::from(heading_width > 0)),
            1,
        );
        frame.render_widget(
            Paragraph::new(app.working.line(super::display::now_ms())),
            left,
        );
    }
}

fn draw_menu(frame: &mut Frame, app: &mut App) {
    // Draw last, above messages, selection highlights and notices. The rewind
    // picker and the slash popup never show at the same time.
    let area = super::rewind::popup(app);
    if !area.is_empty() {
        if let Some(menu) = app.rewind.as_mut() {
            menu.draw(frame, area);
        }
        return;
    }
    let area = super::slash::popup(app);
    if !area.is_empty() {
        app.slash.draw(frame, area);
    } else {
        app.mention.draw(frame, super::mention::popup(app));
    }
}

/// The candidate popup currently on screen. Rewind, slash commands and `@`
/// file mentions share the menu layer and placement, and never show at once.
pub(super) fn menu_popup(app: &App) -> Rect {
    let rewind = super::rewind::popup(app);
    if !rewind.is_empty() {
        return rewind;
    }
    let slash = super::slash::popup(app);
    if slash.is_empty() {
        super::mention::popup(app)
    } else {
        slash
    }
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
    let rows = if area.height < 3 {
        // A terminal without the room for the half rows keeps the label on the first row.
        frame.render_widget(label, Rect::new(x, area.y, width, 1));
        1
    } else {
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
        3
    };
    if x > area.x {
        let buffer = frame.buffer_mut();
        for y in area.y..area.y + rows {
            erase_split_wide_symbol(buffer, x, y);
        }
    }
}

/// Blanks the leading half of a double-width symbol that an overlay would split.
///
/// When the toast starts on the trailing half of such a symbol, the terminal keeps painting
/// the whole glyph over the toast, and the diff never repaints the covered column. Erasing the
/// leading half turns that column into a plain cell the terminal redraws, so the toast starts
/// on a clean edge.
pub(super) fn erase_split_wide_symbol(buffer: &mut Buffer, x: u16, y: u16) {
    if x <= buffer.area.x || !buffer.area.contains((x - 1, y).into()) {
        return;
    }
    let cell = &mut buffer[(x - 1, y)];
    if unicode_width::UnicodeWidthStr::width(cell.symbol()) > 1 {
        cell.set_symbol(" ");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buffer(text: &str) -> Buffer {
        let mut buffer = Buffer::empty(Rect::new(0, 0, 6, 1));
        buffer.set_string(0, 0, text, Style::default());
        buffer
    }

    #[test]
    fn erases_a_wide_symbol_split_by_the_left_edge() {
        let mut buffer = buffer("中");
        erase_split_wide_symbol(&mut buffer, 1, 0);
        assert_eq!(buffer[(0, 0)].symbol(), " ");
    }

    #[test]
    fn keeps_narrow_symbols_and_symbols_that_end_before_the_left_edge() {
        let mut narrow = buffer("A");
        erase_split_wide_symbol(&mut narrow, 1, 0);
        assert_eq!(narrow[(0, 0)].symbol(), "A");
        // The wide symbol occupies 0..2, so it does not reach the left edge at x = 2.
        let mut trailing = buffer("中A");
        erase_split_wide_symbol(&mut trailing, 2, 0);
        assert_eq!(trailing[(0, 0)].symbol(), "中");
        assert_eq!(trailing[(1, 0)].symbol(), " ");
        assert_eq!(trailing[(2, 0)].symbol(), "A");
    }

    #[test]
    fn does_nothing_when_the_toast_starts_at_the_buffer_edge() {
        let mut buffer = buffer("中");
        erase_split_wide_symbol(&mut buffer, 0, 0);
        assert_eq!(buffer[(0, 0)].symbol(), "中");
    }

    #[test]
    fn does_nothing_outside_the_buffer() {
        let mut buffer = buffer("中");
        erase_split_wide_symbol(&mut buffer, 1, 1);
        assert_eq!(buffer[(0, 0)].symbol(), "中");
        let mut empty = Buffer::empty(Rect::new(0, 0, 6, 0));
        erase_split_wide_symbol(&mut empty, 1, 0);
    }
}
