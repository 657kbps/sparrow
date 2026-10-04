use super::{
    render,
    render_test::{app, screen},
};
use ratatui::{Terminal, backend::TestBackend, style::Modifier};
use ratatui_textarea::CursorMove;

/// Rows the editor panel occupies in the 80x24 test terminal once the input has 12 rows.
const EDITOR_TOP: u16 = 8;
const EDITOR_ROWS: u16 = 12;

fn editor_lines(terminal: &Terminal<TestBackend>) -> Vec<String> {
    let text = screen(terminal);
    text.lines()
        .skip(usize::from(EDITOR_TOP))
        .take(usize::from(EDITOR_ROWS))
        .map(|line| line.trim().to_owned())
        .collect()
}

fn numbered(rows: std::ops::RangeInclusive<usize>) -> Vec<String> {
    rows.map(|row| row.to_string()).collect()
}

fn fill_rows(app: &mut super::App, rows: std::ops::RangeInclusive<usize>) {
    for row in rows {
        if row > 1 {
            app.editor.insert_newline();
        }
        app.editor.insert_str(row.to_string());
    }
}

fn reversed_cells(terminal: &Terminal<TestBackend>) -> Vec<(u16, u16)> {
    let mut cells = Vec::new();
    for y in EDITOR_TOP..EDITOR_TOP + EDITOR_ROWS {
        for x in 0..terminal.backend().buffer().area.width {
            if terminal.backend().buffer()[(x, y)]
                .modifier
                .contains(Modifier::REVERSED)
            {
                cells.push((x, y));
            }
        }
    }
    cells
}

#[test]
fn editor_scrolls_back_when_deleting_a_line_frees_the_last_row() {
    let mut app = app();
    fill_rows(&mut app, 1..=12);
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert_eq!(editor_lines(&terminal), numbered(1..=12));

    app.editor.insert_newline();
    app.editor.insert_str("13");
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert_eq!(editor_lines(&terminal), numbered(2..=13));

    app.editor.delete_char();
    app.editor.delete_char();
    app.editor.delete_newline();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert_eq!(editor_lines(&terminal), numbered(1..=12));
    assert_eq!(reversed_cells(&terminal), [(4, 19)]);
}

#[test]
fn editor_view_never_stays_scrolled_past_the_last_line() {
    let mut app = app();
    fill_rows(&mut app, 1..=15);
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert_eq!(editor_lines(&terminal), numbered(4..=15));

    for _ in 0..3 {
        app.editor.delete_line_by_head();
        app.editor.delete_newline();
    }
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert_eq!(editor_lines(&terminal), numbered(1..=12));
    assert_eq!(reversed_cells(&terminal), [(4, 19)]);
}

#[test]
fn editor_keeps_a_scrolled_view_while_the_cursor_stays_in_it() {
    let mut app = app();
    fill_rows(&mut app, 1..=20);
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert_eq!(editor_lines(&terminal), numbered(9..=20));

    for _ in 0..5 {
        app.editor.move_cursor(CursorMove::Up);
    }
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert_eq!(editor_lines(&terminal), numbered(9..=20));
}

#[test]
fn editor_view_fills_the_panel_again_after_the_terminal_grows() {
    let mut app = app();
    fill_rows(&mut app, 1..=13);
    // A short terminal caps the editor to 7 rows, so the view is scrolled to the last line.
    let mut short = Terminal::new(TestBackend::new(80, 15)).unwrap();
    short.draw(|frame| render::render(frame, &mut app)).unwrap();
    let lines = screen(&short)
        .lines()
        .skip(4)
        .take(7)
        .map(|line| line.trim().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(lines, numbered(7..=13));

    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert_eq!(editor_lines(&terminal), numbered(2..=13));
}
