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

/// The design unit at `column`x`row`, or a space outside the grid.
fn unit(column: usize, row: usize) -> char {
    MATRIX
        .get(row)
        .and_then(|line| line.chars().nth(column * 2))
        .unwrap_or(' ')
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
    (unit(column, row * 2), unit(column, row * 2 + 1))
}

#[test]
fn every_row_has_the_declared_width_and_only_solid_shadow_or_empty_cells() {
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
fn every_shadow_unit_is_cast_by_the_solid_unit_above_it() {
    for row in 1..MATRIX.len() {
        for column in 0..usize::from(WIDTH) {
            if unit(column, row) == 'I' {
                assert_eq!(
                    unit(column, row - 1),
                    'F',
                    "the shadow at {column}x{row} is cast by nothing"
                );
            }
        }
    }
}

#[test]
fn every_solid_unit_casts_a_shadow_on_the_unit_below_it() {
    // A missing shadow is what made the old wordmark look half shaded, so every underside has
    // to be dimmed: inside a letter, under the baseline and under the descender alike.
    for row in 0..MATRIX.len() - 1 {
        for column in 0..usize::from(WIDTH) {
            if unit(column, row) == 'F' {
                assert_ne!(
                    unit(column, row + 1),
                    ' ',
                    "the unit at {column}x{row} casts no shadow"
                );
            }
        }
    }
}

#[test]
fn only_the_p_descender_extends_below_the_wordmark() {
    // Below the baseline the descender is the only ink; everywhere else the shadow row is dim.
    let ink: Vec<usize> = (0..usize::from(WIDTH))
        .filter(|&column| unit(column, 5) == 'F' || unit(column, 6) == 'F')
        .collect();
    assert_eq!(ink, [6], "the descender is the only ink below the baseline");
    // The descender is the only content of the last drawn row, above its own shadow.
    assert_eq!(glyphs().last().unwrap().trim(), "▀");
}

#[test]
fn solid_units_take_the_bright_shade_and_shadow_units_the_dim_one() {
    assert_eq!(shade('F'), Some(Shade::Solid));
    assert_eq!(shade('I'), Some(Shade::Shadow));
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
    let area = Rect::new(0, 0, WIDTH, HEIGHT);
    let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
    terminal.draw(|frame| draw(frame, area)).unwrap();
    let buffer = terminal.backend().buffer();
    let solid = Theme::text().fg.unwrap();
    let shadow = Theme::style(Role::Path).fg.unwrap();
    let surface = Theme::text().bg.unwrap();
    for (column, row, symbol, fg, bg) in [
        // The left stem of the S is solid in both halves of the cell.
        (0, 0, '█', solid, surface),
        // The top bar of the S shades the notch right below it.
        (1, 0, '▀', solid, shadow),
        // The shadow reaches into the counters: the top of the O's hole is dim.
        (29, 0, '▀', solid, shadow),
        // Every letter is shaded under the baseline as well.
        (0, 2, '▀', solid, shadow),
        // The descender of the P reaches the last row with its own shadow underneath.
        (6, 3, '▀', solid, shadow),
        // Cells outside the letters stay blank.
        (5, 3, ' ', surface, surface),
    ] {
        let cell = &buffer[(column as u16, row as u16)];
        assert_eq!(cell.symbol(), symbol.to_string(), "cell {column}x{row}");
        assert_eq!(cell.fg, fg, "cell {column}x{row}");
        assert_eq!(cell.bg, bg, "cell {column}x{row}");
    }
    // Every row of the wordmark is drawn.
    for row in 0..ROWS as u16 {
        assert!(
            (0..usize::from(WIDTH)).any(|column| buffer[(column as u16, row)].symbol() != " "),
            "row {row} must be drawn"
        );
    }
}

#[test]
fn the_wordmark_only_paints_the_two_gray_shades_and_the_background() {
    let area = Rect::new(0, 0, WIDTH, HEIGHT);
    let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
    terminal.draw(|frame| draw(frame, area)).unwrap();
    let buffer = terminal.backend().buffer();
    let own = [
        Shade::Solid.color(),
        Shade::Shadow.color(),
        Theme::text().bg.unwrap_or(Color::Reset),
    ];
    for row in 0..HEIGHT {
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
fn the_wordmark_only_shows_when_it_fits_completely() {
    let wide = WIDTH + HORIZONTAL_PADDING * 2;
    let bounds = Rect::new(0, 0, wide, 200);
    assert!(area(false, bounds).is_empty());
    assert!(
        area(true, Rect::new(0, 0, wide - 1, 200)).is_empty(),
        "a clipped wordmark stays hidden"
    );
    assert_eq!(
        area(true, bounds),
        Rect::new(HORIZONTAL_PADDING, (200 - HEIGHT) / 2, WIDTH, HEIGHT)
    );
    assert!(
        area(true, Rect::new(0, 0, wide, HEIGHT - 1)).is_empty(),
        "too short to fit wordmark"
    );
    assert_eq!(
        area(true, Rect::new(0, 0, wide, HEIGHT)),
        Rect::new(HORIZONTAL_PADDING, 0, WIDTH, HEIGHT)
    );
}

#[test]
fn a_new_session_shows_the_wordmark_and_the_first_message_takes_its_rows() {
    let mut app = app();
    let terminal = draw_app(&mut app);
    assert_eq!(app.message_area.y, 0);
    assert_eq!(app.message_area.height, 18);
    let text = screen(&terminal);
    let logo_y = usize::from((18 - HEIGHT) / 2);
    let logo_x = usize::from((80 - WIDTH) / 2);
    for y in 0..logo_y {
        assert!(text.lines().nth(y).unwrap().trim().is_empty());
    }
    for y in logo_y..logo_y + usize::from(HEIGHT) {
        let line = text.lines().nth(y).unwrap();
        assert!(
            line.chars()
                .skip(logo_x)
                .take(usize::from(WIDTH))
                .any(|cell| cell != ' '),
            "the wordmark must fill row {y}"
        );
        assert!(line.chars().take(logo_x).all(|cell| cell == ' '));
        assert!(
            line.chars()
                .skip(logo_x + usize::from(WIDTH))
                .all(|cell| cell == ' ')
        );
    }
    for y in logo_y + usize::from(HEIGHT)..18 {
        assert!(text.lines().nth(y).unwrap().trim().is_empty());
    }

    app.state.items = vec![message("user", "hello")];
    let text = screen(&draw_app(&mut app));
    assert_eq!(app.message_area.y, 0);
    assert_eq!(app.message_area.height, 18);
    assert!(text.lines().nth(1).unwrap().contains("hello"));
    for line in text.lines().take(18) {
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
    let terminal = draw_app(&mut app);
    let logo_y = usize::from((18 - HEIGHT) / 2);
    assert!(
        screen(&terminal)
            .lines()
            .nth(logo_y)
            .unwrap()
            .contains(UPPER)
    );

    app.record_error("it failed".into());
    let terminal = draw_app(&mut app);
    assert_eq!(app.message_area.y, 0);
    assert!(screen(&terminal).contains("it failed"));
    assert!(
        !screen(&terminal)
            .lines()
            .nth(logo_y)
            .unwrap()
            .contains(UPPER)
    );

    let mut state = app.state.clone();
    state.session_id = "next".into();
    state.items.clear();
    app.update(Update::Applied(Action::Session, state));
    let terminal = draw_app(&mut app);
    assert!(
        screen(&terminal)
            .lines()
            .nth(logo_y)
            .unwrap()
            .contains(UPPER),
        "a new session shows the wordmark again"
    );
}

#[test]
fn the_wordmark_never_clips_itself_or_the_transcript_in_small_terminals() {
    for (width, height, visible) in [
        (1, 1, false),
        (20, 24, false),
        (WIDTH + HORIZONTAL_PADDING * 2 - 1, 24, false),
        (WIDTH + HORIZONTAL_PADDING * 2, 24, true),
        (80, 9, false),
    ] {
        let mut app = app();
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| render(frame, &mut app)).unwrap();
        let text = screen(&terminal);
        let has_wordmark = text.contains(UPPER) || text.contains(LOWER);
        assert_eq!(has_wordmark, visible, "{width}x{height}");
    }
}

#[test]
fn wordmark_is_centered_horizontally_and_vertically_between_display_top_and_input_top() {
    let mut app = app();
    for (width, height) in [(80, 24), (100, 30), (81, 25)] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| render(frame, &mut app)).unwrap();
        let text = screen(&terminal);
        let layout = super::super::input::InputLayout::new(
            terminal.backend().buffer().area,
            1,
            app.welcome(),
        );
        let display_top = 0;
        let input_top = layout.panel.y;
        let top_height = input_top - display_top;

        let expected_y = display_top + (top_height - HEIGHT) / 2;
        let expected_x = (width - WIDTH) / 2;

        assert_eq!(layout.header.x, expected_x);
        assert_eq!(layout.header.y, expected_y);
        assert_eq!(layout.header.width, WIDTH);
        assert_eq!(layout.header.height, HEIGHT);

        for y in 0..expected_y {
            assert!(
                text.lines().nth(usize::from(y)).unwrap().trim().is_empty(),
                "row {y} must be empty"
            );
        }
        for y in expected_y..expected_y + HEIGHT {
            let line = text.lines().nth(usize::from(y)).unwrap();
            let wordmark_chars: String = line
                .chars()
                .skip(usize::from(expected_x))
                .take(usize::from(WIDTH))
                .collect();
            assert!(
                wordmark_chars.chars().any(|c| c != ' '),
                "row {y} must have wordmark"
            );
            assert!(line.chars().take(usize::from(expected_x)).all(|c| c == ' '));
            assert!(
                line.chars()
                    .skip(usize::from(expected_x + WIDTH))
                    .all(|c| c == ' ')
            );
        }
        for y in expected_y + HEIGHT..input_top {
            assert!(
                text.lines().nth(usize::from(y)).unwrap().trim().is_empty(),
                "row {y} must be empty"
            );
        }
    }
}
