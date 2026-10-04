use super::super::{
    Action, App, Update,
    render::render,
    render_test::{app, screen},
};
use super::*;
use crate::protocol::ConversationItem;
use ratatui::{Terminal, backend::TestBackend};
use serde_json::json;

fn draw_app(app: &mut App) -> Terminal<TestBackend> {
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|frame| render(frame, app)).unwrap();
    terminal
}

fn message(kind: &str, text: &str) -> ConversationItem {
    serde_json::from_value(json!({"kind": kind, "text": text})).unwrap()
}

/// Drawn glyphs of every row, one half block cell per design unit.
fn glyphs() -> Vec<String> {
    (0..ROWS)
        .map(|index| {
            line(MATRIX[index * 2], MATRIX.get(index * 2 + 1).copied())
                .spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect()
        })
        .collect()
}

/// The two design units behind one drawn cell.
fn units(column: usize, row: usize) -> (char, char) {
    let design = |row: usize, column: usize| {
        MATRIX
            .get(row)
            .and_then(|row| row.chars().nth(column))
            .unwrap_or(' ')
    };
    (design(row * 2, column * 2), design(row * 2 + 1, column * 2))
}

#[test]
fn every_row_has_the_declared_width_and_only_solid_inner_or_empty_cells() {
    for (index, row) in MATRIX.iter().enumerate() {
        assert_eq!(
            row.chars().count(),
            usize::from(WIDTH) * 2,
            "row {index}: {row:?}"
        );
        assert!(
            row.chars().all(|cell| matches!(cell, 'F' | 'I' | ' ')),
            "row {index}: {row:?}"
        );
    }
}

#[test]
fn every_stroke_is_two_cells_wide_so_halving_keeps_every_edge() {
    for (index, row) in MATRIX.iter().enumerate() {
        let cells: Vec<char> = row.chars().collect();
        for column in 0..usize::from(WIDTH) {
            assert_eq!(
                cells[column * 2],
                cells[column * 2 + 1],
                "row {index}, unit {column}: {row:?}"
            );
        }
    }
}

#[test]
fn shared_rows_of_s_and_a_are_eight_cells_of_solid_blocks() {
    // The S, and the A next to it, share their top, middle and bottom bars exactly.
    let matrix: Vec<Vec<char>> = MATRIX.iter().map(|row| row.chars().collect()).collect();
    for index in [0, 2, 4] {
        for start in [0, 20] {
            assert_eq!(matrix[index][start..start + 8], ['F'; 8][..], "row {index}");
        }
    }
}

#[test]
fn only_the_p_descender_extends_below_the_wordmark() {
    let column = |row: &str| {
        row.chars()
            .enumerate()
            .filter(|(_, cell)| *cell != ' ')
            .map(|(index, _)| index)
            .collect::<Vec<_>>()
    };
    assert_eq!(column(MATRIX[5]), [10, 11]);
    assert_eq!(column(MATRIX[6]), [10, 11]);
    // The descender is the only content of the last drawn row.
    assert_eq!(glyphs().last().unwrap().trim(), "▀");
}

#[test]
fn solid_units_take_the_bright_shade_and_core_units_the_dim_one() {
    assert_eq!(shade('F'), Some(Shade::Solid));
    assert_eq!(shade('I'), Some(Shade::Inner));
    assert_eq!(shade(' '), None);
}

#[test]
fn the_wordmark_packs_two_design_rows_into_every_half_block_cell() {
    let drawn = glyphs();
    assert_eq!(drawn.len(), ROWS);
    for (row, drawn) in drawn.iter().enumerate() {
        assert_eq!(drawn.chars().count(), usize::from(WIDTH), "row {row}");
        for (column, glyph) in drawn.chars().enumerate() {
            let (top, bottom) = units(column, row);
            // The solid shade is the terminal foreground, which only the ink channel paints:
            // equal halves become one full block and the inked half is solid.
            let expected = match (shade(top), shade(bottom)) {
                (None, None) => ' ',
                (Some(_), None) => UPPER,
                (None, Some(_)) => LOWER,
                (Some(top), Some(bottom)) if top == bottom => FULL,
                (Some(Shade::Solid), Some(_)) => UPPER,
                _ => LOWER,
            };
            assert_eq!(glyph, expected, "cell {column}x{row} {top}/{bottom}");
        }
    }
}

#[test]
fn the_drawn_wordmark_paints_one_theme_color_per_half_cell() {
    let area = Rect::new(0, 0, WIDTH + HORIZONTAL_PADDING * 2, HEIGHT);
    let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
    terminal.draw(|frame| draw(frame, area)).unwrap();
    let buffer = terminal.backend().buffer();
    let x = HORIZONTAL_PADDING;
    let solid = Theme::text().fg.unwrap();
    let inner = Theme::style(Role::Path).fg.unwrap();
    let surface = Theme::text().bg.unwrap();
    for (column, row, symbol, fg, bg) in [
        // The top bar of the S sits on its upper bowl: one solid block, both halves equal.
        (0, 0, '█', solid, surface),
        // One unit further in, the bowl core is dim behind the same bar.
        (1, 0, '▀', solid, inner),
        // The lower bowl of the S leaves its bottom left corner empty.
        (0, 1, '▀', solid, surface),
        (1, 1, '▀', solid, inner),
        // The inner prongs of the W start below the cell top: the lower glyph carries them.
        (29, 1, '▄', inner, surface),
        // The descender of the P reaches the last row on its own.
        (5, ROWS - 1, '▀', solid, surface),
        // Cells outside the letters stay blank.
        (0, ROWS - 1, ' ', surface, surface),
    ] {
        let row = TOP_PADDING + row as u16;
        let cell = &buffer[(x + column as u16, row)];
        assert_eq!(cell.symbol(), symbol.to_string(), "cell {column}x{row}");
        assert_eq!(cell.fg, fg, "cell {column}x{row}");
        assert_eq!(cell.bg, bg, "cell {column}x{row}");
    }
    // The band is empty above the wordmark and below it.
    for column in 0..area.width {
        assert_eq!(buffer[(column, 0)].symbol(), " ");
        assert_eq!(buffer[(column, HEIGHT - 1)].symbol(), " ");
    }
    // Every row of the wordmark is drawn.
    for row in 0..ROWS as u16 {
        assert!(
            (0..usize::from(WIDTH))
                .any(|column| buffer[(x + column as u16, TOP_PADDING + row)].symbol() != " "),
            "row {row} must be drawn"
        );
    }
}

#[test]
fn the_wordmark_only_paints_the_two_gray_shades_and_the_background() {
    let area = Rect::new(0, 0, WIDTH + HORIZONTAL_PADDING * 2, HEIGHT);
    let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
    terminal.draw(|frame| draw(frame, area)).unwrap();
    let buffer = terminal.backend().buffer();
    let own = [
        Shade::Solid.color(),
        Shade::Inner.color(),
        Theme::text().bg.unwrap_or(Color::Reset),
    ];
    for row in TOP_PADDING..TOP_PADDING + ROWS as u16 {
        for column in 0..area.width {
            let cell = &buffer[(column, row)];
            for color in [cell.fg, cell.bg] {
                assert!(
                    own.contains(&color) || cell.symbol() == " ",
                    "cell {column}x{row} paints {color:?}"
                );
            }
            assert!(
                matches!(
                    cell.symbol().chars().next(),
                    Some(' ') | Some(FULL | UPPER | LOWER)
                ),
                "cell {column}x{row} draws {:?}",
                cell.symbol()
            );
        }
    }
}

#[test]
fn the_wordmark_only_reserves_rows_when_it_fits_completely() {
    let wide = WIDTH + HORIZONTAL_PADDING * 2;
    assert_eq!(height(false, 200, 200), 0);
    assert_eq!(
        height(true, wide - 1, 200),
        0,
        "a clipped wordmark stays hidden"
    );
    assert_eq!(height(true, wide, 200), HEIGHT);
    assert_eq!(
        height(true, wide, HEIGHT),
        0,
        "the transcript keeps one row"
    );
    assert_eq!(height(true, wide, HEIGHT + 1), HEIGHT);
}

#[test]
fn a_new_session_shows_the_wordmark_and_the_first_message_takes_its_rows() {
    let mut app = app();
    let terminal = draw_app(&mut app);
    // A 24-row terminal gives 18 rows to the conversation, minus the wordmark band.
    assert_eq!(app.message_area.y, HEIGHT);
    assert_eq!(app.message_area.height, 18 - HEIGHT);
    let text = screen(&terminal);
    // The wordmark starts one empty row below the top of the terminal.
    assert!(text.lines().next().unwrap().trim().is_empty());
    for y in 1..1 + ROWS {
        assert!(
            text.lines()
                .nth(y)
                .unwrap()
                .chars()
                .skip(usize::from(HORIZONTAL_PADDING))
                .any(|cell| cell != ' '),
            "the wordmark must fill row {y}"
        );
    }
    assert!(
        text.lines()
            .nth(usize::from(HEIGHT) - 1)
            .unwrap()
            .trim()
            .is_empty()
    );

    app.state.items = vec![message("user", "hello")];
    let text = screen(&draw_app(&mut app));
    assert_eq!(app.message_area.y, 0);
    assert_eq!(app.message_area.height, 18);
    assert!(text.lines().nth(1).unwrap().contains("hello"));
    for line in text.lines().take(usize::from(HEIGHT)) {
        assert!(
            !line.contains(UPPER) && !line.contains(LOWER),
            "the wordmark must leave the transcript: {line:?}"
        );
    }
}

#[test]
fn a_resumed_conversation_never_shows_the_wordmark() {
    let mut app = app();
    app.state.items = vec![message("user", "earlier question")];
    let terminal = draw_app(&mut app);
    assert_eq!(app.message_area.y, 0);
    assert!(screen(&terminal).contains("earlier question"));
}

#[test]
fn a_local_message_hides_the_wordmark_until_the_next_session() {
    let mut app = app();
    draw_app(&mut app);
    assert_eq!(app.message_area.y, HEIGHT);

    app.record_error("it failed".into());
    let terminal = draw_app(&mut app);
    assert_eq!(app.message_area.y, 0);
    assert!(screen(&terminal).contains("it failed"));

    let mut state = app.state.clone();
    state.session_id = "next".into();
    state.items.clear();
    app.update(Update::Applied(Action::Session, state));
    let terminal = draw_app(&mut app);
    assert_eq!(app.message_area.y, HEIGHT);
    assert!(
        screen(&terminal)
            .lines()
            .take(usize::from(HEIGHT))
            .any(|line| line.contains(UPPER) || line.contains(LOWER)),
        "a new session shows the wordmark again"
    );
}

#[test]
fn the_wordmark_never_clips_itself_or_the_transcript_in_small_terminals() {
    for (width, height, rows) in [
        (1, 1, 0),
        (20, 24, 0),
        (WIDTH + HORIZONTAL_PADDING * 2 - 1, 24, 0),
        (WIDTH + HORIZONTAL_PADDING * 2, 24, HEIGHT),
        (80, 9, 0),
    ] {
        let mut app = app();
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| render(frame, &mut app)).unwrap();
        assert_eq!(app.message_area.y, rows, "{width}x{height}");
    }
}
