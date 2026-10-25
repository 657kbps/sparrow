use super::*;
use ratatui::{
    Terminal,
    backend::TestBackend,
    style::{Color, Modifier},
    widgets::ListState,
};

fn draw_setup(
    width: u16,
    height: u16,
    title: &str,
    rows: &[Row],
    state: &mut ListState,
    shortcuts: &str,
    error: &str,
) -> Terminal<TestBackend> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| {
            render(frame, title, rows, state, shortcuts, error);
        })
        .unwrap();
    terminal
}

fn row_text(terminal: &Terminal<TestBackend>, y: u16) -> String {
    let buffer = terminal.backend().buffer();
    if y >= buffer.area.height {
        return String::new();
    }
    (0..buffer.area.width)
        .map(|x| buffer[(x, y)].symbol())
        .collect()
}

fn cell_at(terminal: &Terminal<TestBackend>, x: u16, y: u16) -> &ratatui::buffer::Cell {
    &terminal.backend().buffer()[(x, y)]
}

fn screen_text(terminal: &Terminal<TestBackend>) -> String {
    let buffer = terminal.backend().buffer();
    (0..buffer.area.height)
        .map(|y| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn borderless_layout_and_positions() {
    let rows = vec![
        Row::new("Provider", true),
        Row::new("Model", false),
        Row::new("API Key", false),
        Row::new("Endpoint", false),
    ];
    let mut state = ListState::default();
    state.select(Some(0));

    let terminal = draw_setup(
        100,
        24,
        "Provider Selection",
        &rows,
        &mut state,
        "Enter: choose",
        "",
    );
    let buffer = terminal.backend().buffer();

    // Title "[ Setup Wizard ]" at x=2, row 0
    assert_eq!(cell_at(&terminal, 0, 0).symbol(), " ");
    assert_eq!(cell_at(&terminal, 1, 0).symbol(), " ");
    let line0 = row_text(&terminal, 0);
    assert!(line0.starts_with("  [ Setup Wizard ]"), "row 0: {line0}");

    // Row 1 is blank
    assert!(row_text(&terminal, 1).trim().is_empty());

    // Step title at x=2, row 2
    assert_eq!(cell_at(&terminal, 0, 2).symbol(), " ");
    assert_eq!(cell_at(&terminal, 1, 2).symbol(), " ");
    let line2 = row_text(&terminal, 2);
    assert!(line2.starts_with("  Provider Selection"), "row 2: {line2}");

    // Row 3 is blank
    assert!(row_text(&terminal, 3).trim().is_empty());

    // First field starts at y=4
    // Selected marker '›' at x=0 gutter, space at x=1, label at x=2
    assert_eq!(cell_at(&terminal, 0, 4).symbol(), "›");
    assert_eq!(cell_at(&terminal, 1, 4).symbol(), " ");
    assert_eq!(cell_at(&terminal, 2, 4).symbol(), "P");
    let line4 = row_text(&terminal, 4);
    assert!(line4.starts_with("› Provider"), "row 4: {line4}");

    // Unselected rows: spaces in gutter at x=0..2, label at x=2
    for (i, expected_char) in [(5, "M"), (6, "A"), (7, "E")] {
        assert_eq!(cell_at(&terminal, 0, i).symbol(), " ", "row {i} x0");
        assert_eq!(cell_at(&terminal, 1, i).symbol(), " ", "row {i} x1");
        assert_eq!(
            cell_at(&terminal, 2, i).symbol(),
            expected_char,
            "row {i} x2"
        );
    }

    // No borders anywhere in the buffer (no box drawing characters)
    for y in 0..buffer.area.height {
        for x in 0..buffer.area.width {
            let sym = buffer[(x, y)].symbol();
            assert!(
                !sym.chars().any(|c| matches!(
                    c,
                    '─' | '│'
                        | '┌'
                        | '┐'
                        | '└'
                        | '┘'
                        | '╭'
                        | '╮'
                        | '╯'
                        | '╰'
                        | '━'
                        | '┃'
                )),
                "unexpected border character '{sym}' at ({x}, {y})"
            );
        }
    }

    // No REVERSED modifiers in the buffer
    for y in 0..buffer.area.height {
        for x in 0..buffer.area.width {
            assert!(
                !buffer[(x, y)].modifier.contains(Modifier::REVERSED),
                "cell at ({x}, {y}) must not have REVERSED modifier"
            );
        }
    }

    // Footer at bottom: row 22 is shortcuts, row 23 is exit without saving
    let line22 = row_text(&terminal, 22);
    assert!(line22.starts_with("  Enter: choose"), "row 22: {line22}");
    let line23 = row_text(&terminal, 23);
    assert!(
        line23.starts_with("  Esc / Ctrl+C: exit without saving"),
        "row 23: {line23}"
    );
}

#[test]
fn row_styles_and_colors() {
    let rows = vec![
        Row::new("Configured Row", true),
        Row::new("Unconfigured Selected", false),
        Row::new("Unconfigured Unselected", false),
        Row::new("", false),
    ];
    let mut state = ListState::default();
    state.select(Some(1));

    let terminal = draw_setup(100, 24, "Styling", &rows, &mut state, "Tab: next", "");

    let text_fg = Theme::text().fg.expect("Theme::text fg must be known");
    let muted_fg = Theme::muted().fg.expect("Theme::muted fg must be known");
    // Unprobed terminal defaults may both resolve to Reset. Compare semantic
    // styles, not guessed RGB values; real palettes and user themes supply them.

    // Row 0: unselected, configured -> Theme::text
    let r0_cell = cell_at(&terminal, 2, 4);
    assert_eq!(r0_cell.symbol(), "C");
    assert_eq!(
        r0_cell.fg, text_fg,
        "unselected configured text uses Theme::text"
    );

    // Row 1: selected, unconfigured -> Theme::text
    let r1_marker = cell_at(&terminal, 0, 5);
    assert_eq!(r1_marker.symbol(), "›");
    assert_eq!(r1_marker.fg, text_fg, "selected marker uses Theme::text");
    let r1_cell = cell_at(&terminal, 2, 5);
    assert_eq!(r1_cell.symbol(), "U");
    assert_eq!(
        r1_cell.fg, text_fg,
        "selected unconfigured text uses Theme::text"
    );

    // Row 2: unselected, unconfigured -> Theme::muted
    let r2_cell = cell_at(&terminal, 2, 6);
    assert_eq!(r2_cell.symbol(), "U");
    assert_eq!(
        r2_cell.fg, muted_fg,
        "unselected unconfigured text uses Theme::muted"
    );

    // Row 3 when selected: selected empty row
    state.select(Some(3));
    let terminal = draw_setup(100, 24, "Styling", &rows, &mut state, "Tab: next", "");
    let r3_marker = cell_at(&terminal, 0, 7);
    assert_eq!(r3_marker.symbol(), "›");
    assert_eq!(
        r3_marker.fg, text_fg,
        "selected empty row marker uses Theme::text fg"
    );

    // Verify no cell in the list rows has a highlight background or REVERSED modifier
    let default_bg = Theme::text().bg.unwrap_or(Color::Reset);
    for y in 4..8 {
        for x in 0..100 {
            let cell = cell_at(&terminal, x, y);
            assert!(
                !cell.modifier.contains(Modifier::REVERSED),
                "cell at ({x}, {y}) must not be REVERSED"
            );
            assert_eq!(
                cell.bg, default_bg,
                "cell at ({x}, {y}) background must not use highlight style"
            );
        }
    }

    if let Some(selected_bg) = Theme::selected().bg
        && selected_bg != default_bg
    {
        for y in 4..8 {
            for x in 0..100 {
                assert_ne!(
                    cell_at(&terminal, x, y).bg,
                    selected_bg,
                    "cell at ({x}, {y}) should not have highlight background"
                );
            }
        }
    }

    // Footer shortcuts uses Theme::muted
    let footer_cell = cell_at(&terminal, 2, 22);
    assert_eq!(
        footer_cell.fg, muted_fg,
        "footer shortcuts text uses Theme::muted"
    );
}

#[test]
fn error_positioning_and_wrapping() {
    let rows = vec![
        Row::new("Row 0", true),
        Row::new("Row 1", false),
        Row::new("Row 2", false),
        Row::new("Row 3", false),
    ];
    let mut state = ListState::default();
    state.select(Some(0));

    let error_msg = "Invalid API key provided";
    let terminal = draw_setup(100, 24, "Error Test", &rows, &mut state, "", error_msg);

    // Fields occupy y=4..8 (lines 4, 5, 6, 7)
    for y in 4..8 {
        assert!(
            !row_text(&terminal, y).trim().is_empty(),
            "field row {y} should not be empty"
        );
    }

    // Blank line after last field: y=8
    let line8 = row_text(&terminal, 8);
    assert!(line8.trim().is_empty(), "row 8 must be blank, got: {line8}");

    // Error starts at y=9, at x=2
    assert_eq!(cell_at(&terminal, 0, 9).symbol(), " ");
    assert_eq!(cell_at(&terminal, 1, 9).symbol(), " ");
    assert_eq!(cell_at(&terminal, 2, 9).symbol(), "I");
    let line9 = row_text(&terminal, 9);
    assert!(
        line9.starts_with("  Invalid API key provided"),
        "row 9: {line9}"
    );

    // Error style uses Theme::error fg
    let error_fg = Theme::error().fg.expect("Theme::error fg must be known");
    assert_eq!(
        cell_at(&terminal, 2, 9).fg,
        error_fg,
        "error cell uses Theme::error fg"
    );

    // Wrapping and x=2 continuation on narrow terminal
    let long_error = "Authentication failed: token has expired and must be renewed immediately";
    let terminal = draw_setup(35, 24, "Error Wrap", &rows, &mut state, "", long_error);

    // Line 9 is first line of wrapped error
    assert_eq!(cell_at(&terminal, 0, 9).symbol(), " ");
    assert_eq!(cell_at(&terminal, 1, 9).symbol(), " ");
    assert_eq!(cell_at(&terminal, 2, 9).fg, error_fg);

    // Line 10 is second line (continuation of wrapped error)
    // Continuation maintains x=2 indentation (x=0 and x=1 are spaces)
    assert_eq!(
        cell_at(&terminal, 0, 10).symbol(),
        " ",
        "continuation row x0 must be space"
    );
    assert_eq!(
        cell_at(&terminal, 1, 10).symbol(),
        " ",
        "continuation row x1 must be space"
    );
    let line10 = row_text(&terminal, 10);
    assert!(
        line10[2..].contains("renewed"),
        "continuation row must contain wrapped text"
    );
    let first_char_idx = line10.char_indices().find(|&(_, c)| c != ' ').unwrap().0;
    assert!(
        first_char_idx >= 2,
        "continuation must start at or after x=2"
    );
    assert_eq!(
        cell_at(&terminal, first_char_idx as u16, 10).fg,
        error_fg,
        "continuation must use Theme::error fg"
    );
}

#[test]
fn footer_wrapping_and_inset() {
    let mut state = ListState::default();

    // Case 1: Empty shortcuts -> single line at the bottom, inset at x=2
    let terminal_empty = draw_setup(100, 24, "Footer Empty", &[], &mut state, "", "");
    let last_line = row_text(&terminal_empty, 23);
    assert!(
        last_line.starts_with("  Esc / Ctrl+C: exit without saving"),
        "last line: {last_line}"
    );
    assert!(
        row_text(&terminal_empty, 22).trim().is_empty(),
        "separator row 22 must be blank"
    );

    // Case 2: Wrapping shortcuts on narrow terminal
    let long_shortcuts = "Enter: save changes  Tab: switch field  Ctrl+R: refresh provider list";
    let terminal = draw_setup(35, 24, "Footer Wrap", &[], &mut state, long_shortcuts, "");
    let muted_fg = Theme::muted().fg.expect("Theme::muted fg must be known");

    // Final line at y=23 is always exit without saving
    assert_eq!(cell_at(&terminal, 0, 23).symbol(), " ");
    assert_eq!(cell_at(&terminal, 1, 23).symbol(), " ");
    let exit_line = row_text(&terminal, 23);
    assert!(
        exit_line.starts_with("  Esc / Ctrl+C: exit without saving"),
        "exit line: {exit_line}"
    );

    // All footer rows must be inset at x=2 (x=0 and x=1 are spaces) and use Theme::muted fg
    for y in 20..24 {
        let line = row_text(&terminal, y);
        if !line.trim().is_empty() {
            assert_eq!(
                cell_at(&terminal, 0, y).symbol(),
                " ",
                "footer row {y} x0 must be space"
            );
            assert_eq!(
                cell_at(&terminal, 1, y).symbol(),
                " ",
                "footer row {y} x1 must be space"
            );
            let first_char = line.char_indices().find(|&(_, c)| c != ' ').unwrap().0;
            assert_eq!(
                cell_at(&terminal, first_char as u16, y).fg,
                muted_fg,
                "footer row {y} fg must be muted"
            );
        }
    }
}

#[test]
fn many_rows_scroll_to_selected() {
    let rows: Vec<Row> = (0..30)
        .map(|i| Row::new(format!("Option {i:02}"), false))
        .collect();
    let mut state = ListState::default();
    state.select(Some(25));

    let terminal = draw_setup(100, 24, "Scroll Test", &rows, &mut state, "", "");
    let text = screen_text(&terminal);

    // Selected item 25 must be visible in the buffer
    assert!(
        text.contains("Option 25"),
        "selected Option 25 must be visible"
    );

    // Earlier items that scrolled off must not be visible
    assert!(
        !text.contains("Option 00"),
        "scrolled-off Option 00 must not be visible"
    );
    assert!(
        !text.contains("Option 01"),
        "scrolled-off Option 01 must not be visible"
    );

    // Locate the line containing Option 25
    let selected_y = (0..24)
        .find(|&y| row_text(&terminal, y).contains("Option 25"))
        .expect("Option 25 row must be found");

    // The selected marker '›' must be at x=0 of that row, followed by space at x=1, label at x=2
    assert_eq!(cell_at(&terminal, 0, selected_y).symbol(), "›");
    assert_eq!(cell_at(&terminal, 1, selected_y).symbol(), " ");
    assert_eq!(cell_at(&terminal, 2, selected_y).symbol(), "O");
}

#[test]
fn tiny_terminal_sizes_do_not_panic() {
    let rows = vec![
        Row::new("First", true),
        Row::new("Second", false),
        Row::new("Third", false),
    ];
    let mut state = ListState::default();
    state.select(Some(1));

    let sizes = [
        (1, 1),
        (2, 2),
        (3, 4),
        (5, 5),
        (10, 3),
        (10, 4),
        (15, 6),
        (20, 8),
    ];

    for (w, h) in sizes {
        let _ = draw_setup(
            w,
            h,
            "Wizard",
            &rows,
            &mut state,
            "Enter: next",
            "Error occurred",
        );
        let mut empty_state = ListState::default();
        let _ = draw_setup(w, h, "", &[], &mut empty_state, "", "");
    }
}
