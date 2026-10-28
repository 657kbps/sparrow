use super::{
    render,
    render_test::{app, edge_symbol, screen},
};
use ratatui::{Terminal, backend::TestBackend};

#[test]
fn multiline_editor_keeps_full_padding_and_half_status_edge_outside_editable_rows() {
    let mut app = app();
    app.editor.insert_str("first\nsecond\nthird");
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let text = screen(&terminal);
    assert!(text.lines().nth(17).unwrap().contains("first"));
    assert!(text.lines().nth(18).unwrap().contains("second"));
    assert!(text.lines().nth(19).unwrap().contains("third"));
    for (y, symbol) in [(16, " "), (20, " "), (22, edge_symbol("▀"))] {
        assert_eq!(terminal.backend().buffer()[(0, y)].symbol(), symbol);
    }
    assert!(text.lines().nth(21).unwrap().contains("0.0%/272K"));
    let directory = format!(" {}", super::display::path_text("/core/project").as_ref());
    assert!(text.lines().nth(23).unwrap().starts_with(&directory));
    terminal.backend_mut().assert_cursor_position((7, 19));
    assert_eq!(app.editor.lines(), ["first", "second", "third"]);
}
#[test]
fn directory_has_only_left_padding_and_keeps_the_leaf_in_narrow_windows() {
    let mut app = app();
    app.state.cwd = format!("/{}", "x".repeat(80));
    for (width, expected) in [
        (1_u16, " ".to_owned()),
        (2, " …".to_owned()),
        (3, " …x".to_owned()),
        (5, " …xxx".to_owned()),
        (80, format!(" …{}", "x".repeat(78))),
    ] {
        let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
        assert_eq!(screen(&terminal).lines().nth(23).unwrap(), expected);
    }
}

#[test]
fn tiny_terminals_drop_decoration_and_keep_the_input_cursor() {
    let mut app = app();
    app.editor.insert_str("tiny");
    for height in 3..=5 {
        let mut terminal = Terminal::new(TestBackend::new(40, height)).unwrap();
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
        let text = screen(&terminal);
        assert!(text.contains("tiny"));
        assert!(!text.contains('▀') && !text.contains('▄'));
        assert!(terminal.backend().cursor_visible());
        terminal
            .backend_mut()
            .assert_cursor_position((6, height - 3));
        assert!(
            text.lines()
                .nth(usize::from(height - 2))
                .unwrap()
                .contains("0.0%/272K")
        );
    }
}
#[test]
fn resizing_across_the_padding_threshold_keeps_content_and_cursor_valid() {
    let mut app = app();
    app.editor.insert_str("draft");
    let mut terminal = Terminal::new(TestBackend::new(40, 6)).unwrap();
    for (height, cursor_y, padded) in [(6, 1, true), (5, 2, false), (24, 19, true)] {
        terminal.backend_mut().resize(40, height);
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
        let text = screen(&terminal);
        assert!(text.contains("draft"));
        // Only the input panel and the path row hold half blocks in this state: the wordmark
        // of a fresh session has half blocks of its own.
        let panel = text
            .lines()
            .skip(text.lines().count().saturating_sub(6))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!panel.contains('▄'));
        assert_eq!(panel.contains('▀'), padded && edge_symbol("▀") == "▀");
        if padded {
            assert_eq!(
                terminal.backend().buffer()[(0, height - 2)].symbol(),
                edge_symbol("▀")
            );
        }
        terminal.backend_mut().assert_cursor_position((7, cursor_y));
    }
}
