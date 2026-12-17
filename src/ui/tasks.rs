//! Compact, input-anchored picker for queued messages.
use super::{
    App, Command, HORIZONTAL_PADDING, Screen, candidate_menu::CandidateMenu, theme::Theme,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Margin, Rect},
    widgets::{Block, Clear, Paragraph},
};
use tokio::sync::mpsc;

/// Clickable label closing the menu.
const CLOSE_LABEL: &str = "Esc";

/// Most entry rows the list shows at once; longer lists scroll.
const MAX_ROWS: usize = 8;
/// Rows the container spends on chrome: one blank row below the list, the hint
/// row, and the half-block row that blends it downward. The list starts directly
/// below its opening half-block row.
const CHROME_ROWS: usize = 3;
/// Rows the container spends on chrome while editing: one blank row below the
/// list. The editing list opens directly below its half-block edge and joins the
/// input panel directly, so it has neither a top gap, closing edge, nor a hint
/// row that duplicates the status row.
const EDIT_CHROME_ROWS: usize = 1;

#[derive(Default)]
pub(super) struct Menu {
    close: Rect,
    list: Rect,
    pub(super) region: Rect,
    /// Row the half-block row that opens the container goes on, when the layout
    /// reserved a blank one directly above it.
    pub(super) opening: Option<u16>,
}

pub(super) fn summary(app: &App) -> Option<String> {
    // Only queued user input belongs in this summary.
    (!app.queue.messages.is_empty()).then(|| app.queue.heading())
}

pub(super) fn open(app: &mut App) {
    app.close_queue();
    app.rewind = None;
    app.queue.expanded = true;
    app.slash = super::slash::Menu::default();
    app.mention = super::mention::Menu::default();
    app.selection.clear();
}

pub(super) fn handle(app: &mut App, key: KeyEvent, commands: &mpsc::Sender<Command>) -> bool {
    if !app.queue.expanded || app.queue.editing.is_some() {
        return false;
    }
    // Alt+Up / Alt+Down never move the list selection: they jump through the
    // transcript the menu is showing, exactly like they do with the menu closed.
    if key.modifiers == KeyModifiers::ALT && super::keyboard::jump(app, key.code) {
        return true;
    }
    match key.code {
        KeyCode::Esc => app.close_queue(),
        KeyCode::Up | KeyCode::Down => {
            app.queue
                .select(if key.code == KeyCode::Up { -1 } else { 1 });
        }
        KeyCode::PageUp | KeyCode::PageDown => {
            app.queue
                .select(if key.code == KeyCode::PageUp { -8 } else { 8 });
        }
        KeyCode::Enter if key.modifiers == KeyModifiers::ALT => {
            app.steer_selected(commands);
        }
        KeyCode::Enter if key.modifiers.is_empty() => {
            app.edit_queued();
        }
        // Ctrl+D belongs exclusively to the terminal's double-press exit gesture.
        KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => return false,
        _ => {}
    }
    true
}

/// Entry rows the list shows, including the placeholder of an empty list.
fn visible_rows(app: &App) -> usize {
    app.queue.messages.len().clamp(1, MAX_ROWS)
}

/// Height the expanded menu wants: one row per entry plus its chrome. `None`
/// while it is closed or another screen owns the terminal.
pub(super) fn requested_height(app: &App) -> Option<u16> {
    let chrome = if app.queue.editing.is_some() {
        EDIT_CHROME_ROWS
    } else {
        CHROME_ROWS
    };
    (app.queue.expanded && matches!(app.screen, Screen::Conversation))
        .then(|| (visible_rows(app) + chrome) as u16)
}

/// Transcript rows the expanded menu takes above the input panel, so exactly
/// one blank row is left between the working band and its container. `available`
/// bounds the reservation to the rows the transcript can spare.
pub(super) fn reserved_rows(app: &App, panel_height: u16, available: u16) -> u16 {
    let wanted = requested_height(app).unwrap_or(0);
    if app.queue.editing.is_some() {
        // While editing, the list stays above the input panel so the edited draft
        // keeps every row visible; the transcript shrinks to make room for it.
        return wanted.min(available);
    }
    wanted.saturating_sub(panel_height).min(available)
}

pub(super) fn popup(app: &App) -> Rect {
    let Some(wanted) = requested_height(app) else {
        return Rect::default();
    };
    let region = app.tasks.region;
    let height = wanted.min(region.height);
    Rect::new(
        region.x,
        region.bottom().saturating_sub(height),
        region.width,
        height,
    )
}

/// The blank row below the list and the hint row, from the outside in. A
/// container too short for both drops the blank row first and keeps the hint
/// row as long as it can.
fn section_rows(height: u16, hints: bool) -> (u16, u16) {
    let hints = height.min(u16::from(hints));
    let gap_below = height.saturating_sub(hints).min(1);
    (gap_below, hints)
}

pub(super) fn draw(frame: &mut Frame, app: &mut App, area: Rect) {
    app.tasks.close = Rect::default();
    app.tasks.list = Rect::default();
    if area.is_empty() {
        return;
    }
    frame.render_widget(Clear, area);
    frame.render_widget(Block::default().style(Theme::panel()), area);
    // The container opens in the blank row the layout keeps free right above it:
    // the band's gap row or a transcript row reserved beside the container, never a
    // message row or a line of the draft. When it overlays the input panel it also
    // closes on the panel's own edge row; while editing it stays above the panel
    // and joins the panel surface directly.
    let editing = app.queue.editing.is_some();
    let blend = u16::from(!editing && area.height > 1);
    let content = Rect::new(area.x, area.y, area.width, area.height - blend);
    if blend > 0 {
        super::input::draw_edge(
            frame,
            Rect::new(area.x, content.bottom(), area.width, 1),
            "▀",
        );
    }
    if let Some(row) = app.tasks.opening {
        super::input::draw_edge(frame, Rect::new(area.x, row, area.width, 1), "▄");
    }
    let (gap_below, hints_rows) = section_rows(content.height, !editing);
    let list = Rect::new(
        content.x,
        content.y,
        content.width,
        content.height.saturating_sub(gap_below + hints_rows),
    );
    let hints_area = Rect::new(
        content.x,
        list.bottom() + gap_below,
        content.width,
        hints_rows,
    );
    app.tasks.list = list;
    let menu = CandidateMenu { rows: list };
    app.queue.draw(frame, &menu);
    if app.queue.messages.is_empty() && !list.is_empty() {
        frame.render_widget(
            Paragraph::new("No entries").style(Theme::muted()),
            list.inner(Margin::new(HORIZONTAL_PADDING, 0)),
        );
    }
    if !hints_area.is_empty() {
        let inset = if hints_area.width >= HORIZONTAL_PADDING * 2 + 6 {
            HORIZONTAL_PADDING
        } else {
            0
        };
        let room = hints_area.width.saturating_sub(inset * 2);
        // The close label yields to the hint on extremely narrow rows rather
        // than drawing a partial, unclickable Esc.
        let close = (room >= CLOSE_LABEL.len() as u16 + 2).then_some(CLOSE_LABEL);
        let close_width = close.map_or(0, |label| label.chars().count() as u16);
        if let Some(close) = close {
            let close_x = hints_area.right().saturating_sub(inset + close_width);
            app.tasks.close = Rect::new(close_x, hints_area.y, close_width, hints_area.height);
            frame.render_widget(Paragraph::new(close).style(Theme::muted()), app.tasks.close);
        }
        let hint = super::slash::fit_detail(
            "Enter edit · Alt+Enter steer",
            usize::from(room.saturating_sub(close_width + u16::from(close_width > 0))),
            None,
        );
        frame.render_widget(
            Paragraph::new(hint).style(Theme::muted()),
            Rect::new(
                hints_area.x + inset,
                hints_area.y,
                room.saturating_sub(close_width),
                hints_area.height,
            ),
        );
    }
}

pub(super) fn mouse(app: &mut App, event: crossterm::event::MouseEvent) {
    use crossterm::event::{MouseButton, MouseEventKind};
    match event.kind {
        MouseEventKind::Up(MouseButton::Left) => {
            if app.tasks.close.contains((event.column, event.row).into()) {
                app.close_queue();
            } else if app.tasks.list.contains((event.column, event.row).into()) {
                app.queue.click(event.row);
            }
        }
        MouseEventKind::ScrollUp => app.queue.select(-1),
        MouseEventKind::ScrollDown => app.queue.select(1),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::{keyboard, render, render_test};
    use ratatui::{Terminal, backend::TestBackend};

    fn row(buffer: &ratatui::buffer::Buffer, y: u16) -> String {
        (0..buffer.area.width)
            .map(|x| buffer[(x, y)].symbol())
            .collect()
    }

    #[test]
    fn activity_menu_rejects_pastes_and_delayed_clipboard_results() {
        let mut app = render_test::app();
        app.queue.messages.push_back(super::super::input::draft());
        app.editor.insert_str("main draft");
        let (tx, _rx) = mpsc::channel(8);
        // A clipboard request started before the modal menu opened may finish later.
        app.request_clipboard_paste();
        assert!(app.clipboard_paste_pending);
        open(&mut app);
        app.handle(crossterm::event::Event::Paste("hidden paste".into()), &tx);
        assert_eq!(app.editor.expanded_text(), "main draft");
        app.finish_clipboard_paste(Ok(super::super::paste::Paste::Text("late paste".into())));
        assert_eq!(app.editor.expanded_text(), "main draft");
        assert!(!app.clipboard_paste_pending);
        app.request_clipboard_paste();
        assert!(!app.clipboard_paste_pending);
        app.close_queue();
        assert_eq!(app.editor.expanded_text(), "main draft");
    }

    #[test]
    fn queue_editing_and_main_composer_still_accept_pastes() {
        let mut app = render_test::app();
        let (tx, _rx) = mpsc::channel(8);
        app.editor.insert_str("queued");
        app.enqueue_input();
        app.editor.insert_str("main draft");
        open(&mut app);
        app.edit_queued();
        app.handle(crossterm::event::Event::Paste(" terminal".into()), &tx);
        app.request_clipboard_paste();
        assert!(app.clipboard_paste_pending);
        app.finish_clipboard_paste(Ok(super::super::paste::Paste::Text(" clipboard".into())));
        assert_eq!(app.editor.expanded_text(), "queued terminal clipboard");
        app.save_queued();
        app.close_queue();
        assert_eq!(
            app.queue.messages[0].expanded_text(),
            "queued terminal clipboard"
        );
        assert_eq!(app.editor.expanded_text(), "main draft");
        app.handle(crossterm::event::Event::Paste(" terminal".into()), &tx);
        app.request_clipboard_paste();
        assert!(app.clipboard_paste_pending);
        app.finish_clipboard_paste(Ok(super::super::paste::Paste::Text(" clipboard".into())));
        assert_eq!(app.editor.expanded_text(), "main draft terminal clipboard");
    }

    #[test]
    fn summary_reports_queued_messages_only() {
        let mut app = render_test::app();
        assert_eq!(summary(&app), None);
        app.queue.messages.push_back(super::super::input::draft());
        assert_eq!(summary(&app).as_deref(), Some("[+] 1 queued message"));
        app.queue.messages.push_back(super::super::input::draft());
        assert_eq!(summary(&app).as_deref(), Some("[+] 2 queued messages"));
    }

    #[test]
    fn the_container_opens_with_a_half_block_row_without_a_working_band() {
        let mut app = render_test::app();
        app.state.busy = false;
        app.queue.messages.push_back(super::super::input::draft());
        open(&mut app);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
        let popup = popup(&app);
        let buffer = terminal.backend().buffer();
        for x in 0..80 {
            assert_eq!(
                buffer[(x, popup.y - 1)].symbol(),
                render_test::edge_symbol("▄")
            );
            assert_eq!(buffer[(x, popup.y - 1)].fg, Theme::panel().bg.unwrap());
            assert_eq!(buffer[(x, popup.y - 1)].bg, Theme::text().bg.unwrap());
        }
        // The row belongs to the container: the messages end at or above it.
        assert!(
            app.message_area.bottom() < popup.y,
            "{:?}",
            app.message_area
        );
    }

    #[test]
    fn a_container_inside_the_input_panel_keeps_the_draft_line_above_it() {
        let mut app = render_test::app();
        // A long draft makes the input panel taller than the container, which then
        // sits inside the panel. There the panel's own surface already continues
        // above it, so it blends nothing and leaves the draft readable.
        app.editor.insert_str(
            (1..=12)
                .map(|line| format!("draft line {line}"))
                .collect::<Vec<_>>()
                .join("\n"),
        );
        app.queue.messages.push_back(super::super::input::draft());
        open(&mut app);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
        let popup = popup(&app);
        assert!(app.tasks.opening.is_none());
        let row: String = (0..80)
            .map(|x| terminal.backend().buffer()[(x, popup.y - 1)].symbol())
            .collect();
        assert!(row.contains("draft line 11"), "{row}");
    }

    #[test]
    fn a_container_covering_every_draft_row_opens_with_the_half_block_row() {
        // One draft row is fully covered; longer drafts keep their first line
        // visible above the container, so only the covered case needs the edge.
        for (lines, covers) in [(1, true), (2, false), (3, false), (4, false)] {
            let mut app = render_test::app();
            app.editor.insert_str(
                (1..=lines)
                    .map(|line| format!("draft line {line}"))
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
            open(&mut app);
            let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
            terminal
                .draw(|frame| render::render(frame, &mut app))
                .unwrap();
            let popup = popup(&app);
            let buffer = terminal.backend().buffer();
            let above = row(buffer, popup.y - 1);
            if covers {
                assert_eq!(app.tasks.opening, Some(popup.y - 1), "{lines} draft lines");
                let edge = render_test::edge_symbol("▄");
                let bottom = popup.bottom() - 1;
                for x in 0..80 {
                    assert_eq!(buffer[(x, popup.y - 1)].symbol(), edge, "{lines}: x={x}");
                    // The top edge mirrors the container's own bottom edge.
                    assert_eq!(buffer[(x, popup.y - 1)].fg, buffer[(x, bottom)].fg);
                    assert_eq!(buffer[(x, popup.y - 1)].bg, buffer[(x, bottom)].bg);
                }
                assert!(
                    !render_test::screen(&terminal).contains("draft line"),
                    "{lines}"
                );
            } else {
                assert!(app.tasks.opening.is_none(), "{lines} draft lines");
                assert!(
                    above.contains(&format!("draft line {}", lines - 1)),
                    "{lines}: {above}"
                );
            }
        }
    }

    #[test]
    fn expanded_menu_fills_the_band_gap_and_blends_below_like_the_input_panel() {
        let mut app = render_test::app();
        app.state.busy = true;
        app.queue.messages.push_back(super::super::input::draft());
        open(&mut app);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let band = app.queue.heading_area;
        let area = popup(&app);
        assert!(row(buffer, band.y).ends_with("[-] 1 queued message  "));
        // The band gap stays blank and the container opens through one half-block
        // row directly above the list, without a full-height gap row of its own.
        assert_eq!(app.tasks.opening, Some(band.y + 2));
        assert_eq!(area.y, band.y + 3);
        for x in 0..80 {
            assert_eq!(
                buffer[(x, band.y + 2)].symbol(),
                render_test::edge_symbol("▄")
            );
            assert_eq!(buffer[(x, band.y + 2)].fg, Theme::panel().bg.unwrap());
            assert_eq!(buffer[(x, band.y + 2)].bg, Theme::text().bg.unwrap());
        }
        // The list starts immediately below the edge; one blank row, hints and a
        // clickable close label follow it.
        let list = app.tasks.list;
        assert_eq!(list.y, area.y);
        assert!(row(buffer, list.bottom()).trim().is_empty());
        let hint = row(buffer, list.bottom() + 1);
        assert!(hint.starts_with("  Enter edit"), "{hint}");
        assert!(hint.ends_with("Esc  "), "{hint}");
        // The container closes on the input panel's own half-block blend row.
        assert_eq!(area.bottom(), 23);
        for x in 0..80 {
            assert_eq!(
                buffer[(x, area.bottom() - 1)].symbol(),
                render_test::edge_symbol("▀")
            );
            assert_eq!(
                buffer[(x, area.bottom() - 1)].fg,
                Theme::panel().bg.unwrap()
            );
            assert_eq!(buffer[(x, area.bottom() - 1)].bg, Theme::text().bg.unwrap());
        }
    }

    #[test]
    fn esc_hit_target_disappears_when_the_row_cannot_fit_the_label() {
        let mut app = render_test::app();
        app.queue.messages.push_back(super::super::input::draft());
        open(&mut app);
        for width in [80, 1] {
            let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
            terminal
                .draw(|frame| render::render(frame, &mut app))
                .unwrap();
            assert_eq!(app.tasks.close.is_empty(), width == 1);
        }
    }

    #[test]
    fn clicking_esc_closes_the_menu_and_returns_to_the_main_conversation() {
        use crossterm::event::{Event, MouseButton, MouseEvent, MouseEventKind};
        for width in [5, 20, 80] {
            for offset in 0..3 {
                let mut app = render_test::app();
                app.queue.messages.push_back(super::super::input::draft());
                app.editor.insert_str("main draft");
                app.scroll_from_bottom = 9;
                let (tx, mut rx) = mpsc::channel(8);
                open(&mut app);
                let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
                terminal
                    .draw(|frame| render::render(frame, &mut app))
                    .unwrap();
                let close = app.tasks.close;
                assert_eq!(close.width, 3);
                let event = |kind| {
                    Event::Mouse(MouseEvent {
                        kind,
                        column: close.x + offset,
                        row: close.y,
                        modifiers: KeyModifiers::NONE,
                    })
                };
                app.handle(event(MouseEventKind::Down(MouseButton::Left)), &tx);
                assert!(app.queue.expanded);
                app.handle(event(MouseEventKind::Up(MouseButton::Left)), &tx);
                assert!(!app.queue.expanded);
                assert_eq!(app.editor.expanded_text(), "main draft");
                assert!(rx.try_recv().is_err());
            }
        }
    }

    #[test]
    fn steering_the_last_queued_message_ends_the_menu() {
        let mut app = render_test::app();
        app.queue.messages.push_back(super::super::input::draft());
        let (tx, mut rx) = mpsc::channel(8);
        open(&mut app);
        app.steer_selected(&tx);
        assert!(matches!(
            rx.try_recv().unwrap(),
            Command::QueuedPrompt { steer: true, .. }
        ));
        assert!(!app.queue.expanded);
    }

    #[test]
    fn popup_covers_input_not_entire_screen_and_tiny_terminals_are_safe() {
        for width in [1, 5, 20, 80] {
            for height in 1..=24 {
                let mut app = render_test::app();
                app.queue.messages.push_back(super::super::input::draft());
                open(&mut app);
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                terminal
                    .draw(|frame| render::render(frame, &mut app))
                    .unwrap();
                if width == 80 && height == 24 {
                    let area = popup(&app);
                    assert_eq!(area.bottom(), 23);
                    assert!(area.height < 12);
                    let text = terminal
                        .backend()
                        .buffer()
                        .content
                        .iter()
                        .map(|cell| cell.symbol())
                        .collect::<String>();
                    assert!(text.contains("Esc"));
                    assert!(matches!(app.screen, Screen::Conversation));
                }
            }
        }
    }

    #[test]
    fn ctrl_d_only_confirms_exit_in_the_queue_menu() {
        for status in ["running", "completed", "closed", "empty"] {
            let mut app = render_test::app();
            if status != "empty" {
                app.state.busy = true;
            }
            app.queue.messages.push_back(super::super::input::draft());
            app.editor.insert_str("main draft");
            let (tx, mut rx) = mpsc::channel(8);
            open(&mut app);
            let key = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL);
            assert!(!keyboard::handle(&mut app, key, &tx));
            assert!(app.exit_until.is_some());
            assert!(rx.try_recv().is_err());
            assert_eq!(app.editor.expanded_text(), "main draft");
            assert!(app.queue.expanded);
            let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
            terminal
                .draw(|frame| render::render(frame, &mut app))
                .unwrap();
            assert!(row(terminal.backend().buffer(), 23).contains("Press Ctrl+D again to exit"));
            assert!(keyboard::handle(&mut app, key, &tx));
            assert!(rx.try_recv().is_err());
        }
    }
}
