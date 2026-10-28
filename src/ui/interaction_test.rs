use super::{
    Command, render,
    render_test::{app, screen},
};
use crossterm::event::{Event, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{Terminal, backend::TestBackend};
use serde_json::json;
use tokio::sync::mpsc;

fn mouse(kind: MouseEventKind, column: u16, row: u16) -> Event {
    Event::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    })
}
#[test]
fn selects_message_and_directory_text_and_freezes_streaming_during_drag() {
    let mut app = app();
    let (commands, _) = tokio::sync::mpsc::channel(8);
    app.state.items =
        vec![serde_json::from_value(json!({"kind":"assistant","text":"select me"})).unwrap()];
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    app.handle(
        mouse(MouseEventKind::Down(MouseButton::Left), 2, 0),
        &commands,
    );
    app.handle(
        mouse(MouseEventKind::Drag(MouseButton::Left), 7, 0),
        &commands,
    );
    app.state.items[0].text = "changed".into();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(screen(&terminal).contains("select me"));
    app.handle(
        mouse(MouseEventKind::Up(MouseButton::Left), 7, 0),
        &commands,
    );
    assert_eq!(app.clipboard.take().as_deref(), Some("select"));
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(screen(&terminal).contains("changed"));
    app.handle(
        mouse(MouseEventKind::Down(MouseButton::Left), 1, 23),
        &commands,
    );
    app.handle(
        mouse(MouseEventKind::Drag(MouseButton::Left), 13, 23),
        &commands,
    );
    app.handle(
        mouse(MouseEventKind::Up(MouseButton::Left), 13, 23),
        &commands,
    );
    assert_eq!(
        app.clipboard.as_deref(),
        Some(super::display::path_text("/core/project").as_ref())
    );
}
#[test]
fn clicking_or_moving_within_one_cell_does_not_select_or_freeze_output() {
    let mut app = app();
    let (commands, _) = tokio::sync::mpsc::channel(8);
    app.state.items =
        vec![serde_json::from_value(json!({"kind":"assistant","text":"original"})).unwrap()];
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    app.handle(
        mouse(MouseEventKind::Down(MouseButton::Left), 1, 0),
        &commands,
    );
    app.handle(
        mouse(MouseEventKind::Drag(MouseButton::Left), 1, 0),
        &commands,
    );
    assert!(app.selection.frozen().is_none());
    app.state.items[0].text = "updated".into();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(screen(&terminal).contains("updated"));
    assert!(
        !terminal.backend().buffer()[(1, 0)]
            .modifier
            .contains(ratatui::style::Modifier::REVERSED)
    );
    app.handle(
        mouse(MouseEventKind::Up(MouseButton::Left), 1, 0),
        &commands,
    );
    assert!(app.clipboard.is_none());
}
#[test]
fn copied_notice_is_top_right_expires_after_one_second_and_preserves_the_editor() {
    use std::time::{Duration, Instant};
    let mut app = app();
    app.editor.insert_str("draft");
    let now = Instant::now();
    app.copied(now);
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let text = screen(&terminal);
    let mut lines = text.lines();
    assert!(lines.next().unwrap().ends_with(&"▄".repeat(10)));
    assert!(lines.next().unwrap().ends_with("  Copied  "));
    assert!(lines.next().unwrap().ends_with(&"▀".repeat(10)));
    let selected = super::theme::Theme::selected();
    let (bright, dark) = (selected.bg.unwrap(), selected.fg.unwrap());
    let surface = super::theme::Theme::text().bg.unwrap();
    let buffer = terminal.backend().buffer();
    for x in 70..80 {
        assert_eq!(buffer[(x, 0)].symbol(), "▄");
        assert_eq!((buffer[(x, 0)].fg, buffer[(x, 0)].bg), (bright, surface));
        assert_eq!((buffer[(x, 1)].fg, buffer[(x, 1)].bg), (dark, bright));
        assert_eq!(buffer[(x, 1)].modifier, selected.add_modifier);
        assert_eq!(buffer[(x, 2)].symbol(), "▀");
        assert_eq!((buffer[(x, 2)].fg, buffer[(x, 2)].bg), (bright, surface));
    }
    terminal.backend_mut().assert_cursor_position((7, 19));
    assert_eq!(app.notice(now + Duration::from_millis(999)), Some("Copied"));
    assert_eq!(app.notice(now + Duration::from_secs(1)), None);
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(!screen(&terminal).contains("Copied"));
    assert_eq!(app.editor.lines().join("\n"), "draft");
}
#[test]
fn unsupported_image_notice_reuses_copied_style_without_changing_draft_or_transcript() {
    use std::time::{Duration, Instant};
    let mut app = app();
    app.editor.insert_str("draft");
    app.state.items =
        vec![serde_json::from_value(json!({"kind":"assistant","text":"Keep message"})).unwrap()];
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    app.copied(Instant::now());
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let copied_style = terminal.backend().buffer()[(79, 1)].style();
    app.clipboard_paste_pending = true;
    let before = Instant::now();
    app.finish_clipboard_paste(Ok(super::paste::Paste::UnsupportedImage));
    let after = Instant::now();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(
        screen(&terminal)
            .lines()
            .nth(1)
            .unwrap()
            .ends_with("  Unsupported image format  ")
    );
    for x in 52..80 {
        assert_eq!(terminal.backend().buffer()[(x, 0)].symbol(), "▄");
        assert_eq!(terminal.backend().buffer()[(x, 1)].style(), copied_style);
        assert_eq!(terminal.backend().buffer()[(x, 2)].symbol(), "▀");
    }
    terminal.backend_mut().assert_cursor_position((7, 19));
    assert_eq!(app.editor.lines().join("\n"), "draft");
    assert_eq!(app.state.items.len(), 1);
    assert!(app.diagnostics.is_empty());
    assert!(!app.clipboard_paste_pending);
    assert_eq!(
        app.notice(before + Duration::from_millis(999)),
        Some("Unsupported image format")
    );
    assert_eq!(app.notice(after + Duration::from_secs(1)), None);
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(!screen(&terminal).contains("Unsupported image format"));
    assert!(screen(&terminal).contains("Keep message"));
}

#[test]
fn notices_replace_each_other_and_remain_safe_in_narrow_terminals() {
    let mut app = app();
    let now = std::time::Instant::now();
    app.show_notice("Unsupported image format", now);
    app.copied(now);
    assert_eq!(app.notice(now), Some("Copied"));
    app.show_notice("Unsupported image format", now);
    let label = "  Unsupported image format  ";
    for width in [1, 4, 10, 26] {
        let mut terminal = Terminal::new(TestBackend::new(width, 8)).unwrap();
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
        let text = screen(&terminal);
        let mut rows = text.lines();
        let width = usize::from(width);
        assert_eq!(rows.next().unwrap(), "▄".repeat(width));
        assert_eq!(rows.next().unwrap(), &label[..width]);
        assert_eq!(rows.next().unwrap(), "▀".repeat(width));
    }
}

#[test]
fn expanded_thinking_body_collapses_even_when_the_header_is_scrolled_out() {
    let mut app = app();
    let (commands, _) = tokio::sync::mpsc::channel(8);
    app.state.items = vec![
        serde_json::from_value(json!({"kind":"thinking","text":"Thought content\n".repeat(100)}))
            .unwrap(),
    ];
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    app.handle(
        mouse(MouseEventKind::Up(MouseButton::Left), 2, 0),
        &commands,
    );
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    // The header keeps its row while the body unfolds below it.
    assert!(screen(&terminal).contains("Thought content"));
    assert!(screen(&terminal).contains("- Thought"));
    app.scroll_from_bottom = 0;
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(screen(&terminal).contains("Thought content"));
    assert!(!screen(&terminal).contains("- Thought"));
    app.handle(
        mouse(MouseEventKind::Down(MouseButton::Left), 3, 1),
        &commands,
    );
    app.handle(
        mouse(MouseEventKind::Up(MouseButton::Left), 3, 1),
        &commands,
    );
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(screen(&terminal).contains("+ Thought"));
    assert!(!screen(&terminal).contains("Thought content"));
    assert_eq!(app.state.items[0].text.lines().count(), 100);
    assert!(app.clipboard.is_none());
}
#[test]
fn selecting_expanded_thinking_text_does_not_collapse_it() {
    let mut app = app();
    let (commands, _) = tokio::sync::mpsc::channel(8);
    app.state.items = vec![
        serde_json::from_value(json!({"kind":"thinking","text":"Selectable thought"})).unwrap(),
    ];
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    app.handle(
        mouse(MouseEventKind::Up(MouseButton::Left), 2, 0),
        &commands,
    );
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    app.handle(
        mouse(MouseEventKind::Down(MouseButton::Left), 5, 2),
        &commands,
    );
    app.handle(
        mouse(MouseEventKind::Drag(MouseButton::Left), 14, 2),
        &commands,
    );
    app.handle(
        mouse(MouseEventKind::Up(MouseButton::Left), 14, 2),
        &commands,
    );
    assert_eq!(app.clipboard.take().as_deref(), Some("Selectable"));
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(screen(&terminal).contains("- Thought"));
    assert!(screen(&terminal).contains("│  Selectable thought"));
    app.handle(
        mouse(MouseEventKind::Down(MouseButton::Left), 5, 2),
        &commands,
    );
    app.handle(
        mouse(MouseEventKind::Drag(MouseButton::Left), 14, 2),
        &commands,
    );
    app.handle(
        mouse(MouseEventKind::Drag(MouseButton::Left), 5, 2),
        &commands,
    );
    app.handle(
        mouse(MouseEventKind::Up(MouseButton::Left), 5, 2),
        &commands,
    );
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(screen(&terminal).contains("- Thought"));
    assert!(app.clipboard.is_none());
}
#[test]
fn thinking_lifecycle_and_tool_titles_follow_the_confirmed_design() {
    let mut app = app();
    let (commands, _) = tokio::sync::mpsc::channel(8);
    let now = super::display::now_ms();
    app.state.items=vec![serde_json::from_value(json!({"kind":"thinking","text":"Private thought","status":"running","startedAt":now-160})).unwrap()];
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let running = screen(&terminal);
    // The live timer follows the label on the same line, with the running marker.
    let heading = running.lines().next().unwrap().trim_end();
    assert!(heading.starts_with("  ~ Thinking · "));
    assert!(heading.ends_with('s'));
    assert!(!running.contains("+ Thought") && !running.contains("- Thought"));
    app.state.items[0].status = Some("success".into());
    app.state.items[0].finished_at = Some(now - 160 + 1000);
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(screen(&terminal).contains("+ Thought · 1.0s"));
    app.handle(
        mouse(MouseEventKind::Up(MouseButton::Left), 2, 0),
        &commands,
    );
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(screen(&terminal).contains("- Thought · 1.0s"));
    assert!(screen(&terminal).contains("│  Private thought"));
    app.state.items=vec![serde_json::from_value(json!({"kind":"toolCall","text":"","toolName":"bash","command":"pwd","status":"success"})).unwrap()];
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let success = terminal.backend().buffer()[(1, 0)].bg;
    assert!(screen(&terminal).contains("$ Shell pwd"));
    assert!(!screen(&terminal).contains('✓'));
    app.state.items[0].status = Some("error".into());
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(screen(&terminal).contains("$ Shell pwd"));
    assert!(!screen(&terminal).contains('×'));
    assert_eq!(success, super::theme::Theme::text().bg.unwrap());
    assert_eq!(terminal.backend().buffer()[(1, 0)].bg, success);
    assert_eq!(
        terminal.backend().buffer()[(1, 0)].bg,
        terminal.backend().buffer()[(1, 1)].bg
    );
}

#[test]
fn copied_toast_erases_a_double_width_symbol_split_by_its_left_edge() {
    fn width(buffer: &ratatui::buffer::Buffer, x: u16, y: u16) -> usize {
        unicode_width::UnicodeWidthStr::width(buffer[(x, y)].symbol())
    }
    let mut app = app();
    app.state.items = vec![
        serde_json::from_value(json!({"kind":"assistant","text":"开头\n\ny中中中中中中中中中中中中中中中中中中中中中中中中中中"})).unwrap(),
    ];
    let mut terminal = Terminal::new(TestBackend::new(40, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let before = terminal.backend().buffer().clone();
    app.copied(std::time::Instant::now());
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let after = terminal.backend().buffer().clone();
    let label_row = 1;
    let selected = super::theme::Theme::selected();
    let left = (0..40)
        .find(|&x| after[(x, label_row)].modifier == selected.add_modifier)
        .unwrap();
    assert_eq!(left, 30);
    let repainted = before
        .diff(&after)
        .iter()
        .map(|(x, y, _)| (*x, *y))
        .collect::<Vec<_>>();
    let mut split = false;
    for y in [label_row - 1, label_row, label_row + 1] {
        if width(&before, left - 1, y) > 1 {
            // The terminal would paint the whole glyph over the toast, and the diff would skip
            // the covered column, so the leading half must be erased and repainted.
            split = true;
            assert_eq!(after[(left - 1, y)].symbol(), " ");
            assert!(repainted.contains(&(left - 1, y)), "row {y}");
            assert!(repainted.contains(&(left, y)), "row {y}");
        }
        assert!(width(&after, left - 1, y) <= 1, "row {y}");
    }
    assert!(split, "the fixture must straddle the toast's left edge");
    assert!(
        screen(&terminal)
            .lines()
            .nth(1)
            .unwrap()
            .ends_with("  Copied  ")
    );
}

#[test]
fn notices_survive_zero_sized_terminals() {
    let mut app = app();
    app.copied(std::time::Instant::now());
    for (width, height) in [(40_u16, 0_u16), (0, 8)] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
    }
}

#[test]
fn tiny_terminals_keep_the_toast_label_on_the_first_row_without_halves() {
    let mut app = app();
    app.copied(std::time::Instant::now());
    for height in [1_u16, 2] {
        let mut terminal = Terminal::new(TestBackend::new(40, height)).unwrap();
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
        let text = screen(&terminal);
        assert!(!text.contains('▄') && !text.contains('▀'));
        assert!(text.lines().next().unwrap().ends_with("  Copied  "));
        let label = &terminal.backend().buffer()[(39, 0)];
        let selected = super::theme::Theme::selected();
        assert_eq!(label.bg, selected.bg.unwrap());
        assert_eq!(label.fg, selected.fg.unwrap());
        assert_eq!(label.modifier, selected.add_modifier);
    }
}

/// Select the rows of the first message, from its left edge to `to`.
fn drag_over_message(app: &mut super::App, commands: &mpsc::Sender<Command>, to: u16) {
    app.handle(
        mouse(MouseEventKind::Down(MouseButton::Left), 2, 0),
        commands,
    );
    app.handle(
        mouse(MouseEventKind::Drag(MouseButton::Left), 39, to),
        commands,
    );
    app.handle(
        mouse(MouseEventKind::Up(MouseButton::Left), 39, to),
        commands,
    );
}

/// Rows the rendered body of a message needs at the width of a 40 column terminal.
fn wrapped_rows(source: &str) -> u16 {
    let (text, joins) = super::markdown::render_joined(source, 36);
    super::message_layout::MessageLayout::joined(text, 36, &joins)
        .lines
        .len() as u16
}

/// The terminal width is not part of the text: copying a wrapped message must not
/// keep the breaks and the indentation the wrap added.
#[test]
fn copying_a_wrapped_message_joins_the_rows_the_width_split() {
    let paragraph = "Copy me: the quick brown fox jumps over the lazy dog and keeps running";
    // The drag starts inside the first row, so no block is selected whole: the copy is
    // the text the rows show, joined back into the one line the width split.
    let tail = "the quick brown fox jumps over the lazy dog and keeps running";
    for (source, from, expected) in [
        (paragraph.to_owned(), 11, tail.to_owned()),
        // A long list item wraps with an indented continuation row, which shifts the
        // columns its text starts at.
        (format!("- {paragraph}"), 13, tail.to_owned()),
    ] {
        let mut app = app();
        let (commands, _) = tokio::sync::mpsc::channel(8);
        app.state.items = vec![
            serde_json::from_value(json!({"kind":"assistant","text":source.clone()})).unwrap(),
        ];
        let mut terminal = Terminal::new(TestBackend::new(40, 24)).unwrap();
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
        let rows = wrapped_rows(&source);
        assert!(rows > 1, "the fixture must wrap: {source}");
        app.handle(
            mouse(MouseEventKind::Down(MouseButton::Left), from, 0),
            &commands,
        );
        app.handle(
            mouse(MouseEventKind::Drag(MouseButton::Left), 39, rows - 1),
            &commands,
        );
        app.handle(
            mouse(MouseEventKind::Up(MouseButton::Left), 39, rows - 1),
            &commands,
        );
        assert_eq!(app.clipboard.take().as_deref(), Some(expected.as_str()));
    }
}

#[test]
fn selecting_a_whole_message_copies_the_text_it_was_written_in() {
    let source = "# Title\n\nA **bold** claim, an *emphasis* and a [link](https://example.com).";
    let mut app = app();
    let (commands, _) = tokio::sync::mpsc::channel(8);
    app.state.items =
        vec![serde_json::from_value(json!({"kind":"assistant","text":source})).unwrap()];
    let mut terminal = Terminal::new(TestBackend::new(40, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    // The rows show the rendered text: the markers a copy has to restore are gone.
    let rows = screen(&terminal);
    assert!(rows.contains("Title") && !rows.contains("# Title"));
    assert!(rows.contains("A bold claim") && !rows.contains("**bold**"));
    let rows = wrapped_rows(source);
    for (from, to) in [((2, 0), (2, rows)), ((2, 0), (39, rows - 1))] {
        // The drag a user makes over a message runs down it, from its left edge. Both
        // the straight drag and the one that ends on the right edge take the message.
        app.handle(
            mouse(MouseEventKind::Down(MouseButton::Left), from.0, from.1),
            &commands,
        );
        app.handle(
            mouse(MouseEventKind::Drag(MouseButton::Left), to.0, to.1),
            &commands,
        );
        app.handle(
            mouse(MouseEventKind::Up(MouseButton::Left), to.0, to.1),
            &commands,
        );
        assert_eq!(
            app.clipboard.take().as_deref(),
            Some(source),
            "dragging from {from:?} to {to:?}"
        );
    }
    // The copy says which of the two kinds it was.
    app.copied(std::time::Instant::now());
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(screen(&terminal).contains("Copied"));
}

#[test]
fn a_drag_down_a_reply_copies_it_without_the_message_above_it() {
    let source = "# Title\n\nA **bold** claim, an *emphasis* and a [link](https://example.com).";
    let mut app = app();
    let (commands, _) = tokio::sync::mpsc::channel(8);
    app.state.items = vec![
        serde_json::from_value(json!({"kind":"user","text":"copy me back"})).unwrap(),
        serde_json::from_value(json!({"kind":"assistant","text":source})).unwrap(),
    ];
    let mut terminal = Terminal::new(TestBackend::new(40, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    // The reply sits below the message that asked for it: start the drag on the reply's
    // own first row and run it down past the last one.
    let top = screen(&terminal)
        .lines()
        .position(|line| line.contains("Title"))
        .expect("the reply is on screen") as u16;
    let last = top + wrapped_rows(source);
    app.handle(
        mouse(MouseEventKind::Down(MouseButton::Left), 2, top),
        &commands,
    );
    app.handle(
        mouse(MouseEventKind::Drag(MouseButton::Left), 2, last),
        &commands,
    );
    app.handle(
        mouse(MouseEventKind::Up(MouseButton::Left), 2, last),
        &commands,
    );
    assert_eq!(app.clipboard.take().as_deref(), Some(source));
}

#[test]
fn selecting_part_of_a_message_copies_those_lines_as_they_were_written() {
    // The part the user wants sits after a table, which the renderer draws with borders
    // the text does not have: the lines behind them still have to lead back to the text.
    let source = "# Report\n\n| step | state |\n| - | - |\n| one | done |\n\n### Detail\n\n- first **item**\n- second `item`\n- third\n";
    let mut app = app();
    let (commands, _) = tokio::sync::mpsc::channel(8);
    app.state.items =
        vec![serde_json::from_value(json!({"kind":"assistant","text":source})).unwrap()];
    let mut terminal = Terminal::new(TestBackend::new(40, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let rows = screen(&terminal);
    // The rows show the rendered text: neither the markers nor the table borders of the
    // text itself reach the screen.
    assert!(rows.contains("Detail") && !rows.contains("### Detail"));
    assert!(!rows.contains("| - | - |"));
    let find = |what: &str| {
        rows.lines()
            .position(|line| line.contains(what))
            .unwrap_or_else(|| panic!("{what:?} is on screen")) as u16
    };
    let (from, to) = (find("Detail"), find("third"));
    app.handle(
        mouse(MouseEventKind::Down(MouseButton::Left), 2, from),
        &commands,
    );
    app.handle(
        mouse(MouseEventKind::Drag(MouseButton::Left), 39, to),
        &commands,
    );
    app.handle(
        mouse(MouseEventKind::Up(MouseButton::Left), 39, to),
        &commands,
    );
    assert_eq!(
        app.clipboard.take().as_deref(),
        Some("### Detail\n\n- first **item**\n- second `item`\n- third")
    );
    app.copied(std::time::Instant::now());
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(screen(&terminal).contains("Copied"));
}

#[test]
fn selecting_a_table_the_width_wrapped_copies_the_rows_it_was_written_as() {
    // A table the width broke over drawn rows of its own: the borders and the padding the
    // renderer adds are not text, and the cells come back as the lines they were written as.
    let source = "| first | second |\n| - | - |\n| a cell long enough to wrap | another cell |\
\n\nAfter the table **bold** text.";
    let mut app = app();
    let (commands, _) = tokio::sync::mpsc::channel(8);
    app.state.items =
        vec![serde_json::from_value(json!({"kind":"assistant","text":source})).unwrap()];
    let mut terminal = Terminal::new(TestBackend::new(40, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let rows = screen(&terminal);
    assert!(
        !rows.contains("| a cell") && rows.contains("a cell"),
        "the table is drawn, not written: {rows}"
    );
    let find = |what: &str| {
        rows.lines()
            .position(|line| line.contains(what))
            .unwrap_or_else(|| panic!("{what:?} is on screen")) as u16
    };
    // Include every wrapped row of the paragraph below the table.
    let (from, to) = (find("├"), wrapped_rows(source) - 1);
    app.handle(
        mouse(MouseEventKind::Down(MouseButton::Left), 2, from),
        &commands,
    );
    app.handle(
        mouse(MouseEventKind::Drag(MouseButton::Left), 39, to),
        &commands,
    );
    app.handle(
        mouse(MouseEventKind::Up(MouseButton::Left), 39, to),
        &commands,
    );
    assert_eq!(
        app.clipboard.take().as_deref(),
        Some(
            "| - | - |\n| a cell long enough to wrap | another cell |\n\n\
After the table **bold** text."
        )
    );
}

#[test]
fn a_selection_that_opens_inside_a_row_keeps_that_row_as_shown() {
    let source = "# Title\n\nA **bold** claim, an *emphasis* and a [link](https://example.com).";
    let mut app = app();
    let (commands, _) = tokio::sync::mpsc::channel(8);
    app.state.items =
        vec![serde_json::from_value(json!({"kind":"assistant","text":source})).unwrap()];
    let mut terminal = Terminal::new(TestBackend::new(40, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    // The heading is only partially selected; the paragraph below it is selected
    // completely and therefore keeps its original Markdown.
    let last_row = wrapped_rows(source) - 1;
    app.handle(
        mouse(MouseEventKind::Down(MouseButton::Left), 6, 0),
        &commands,
    );
    app.handle(
        mouse(MouseEventKind::Drag(MouseButton::Left), 39, last_row),
        &commands,
    );
    app.handle(
        mouse(MouseEventKind::Up(MouseButton::Left), 39, last_row),
        &commands,
    );
    assert_eq!(
        app.clipboard.take().as_deref(),
        Some("e\n\nA **bold** claim, an *emphasis* and a [link](https://example.com).")
    );
    app.copied(std::time::Instant::now());
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(screen(&terminal).contains("Copied"));
}

#[test]
fn a_message_taller_than_the_viewport_still_copies_whole_lines_as_written() {
    // The rows a viewport shows of a tall message are the rows of the text like any
    // other: the lines they stand for come back as they were written, not as rendered.
    let body = (1..=40)
        .map(|line| format!("- **line {line}**"))
        .collect::<Vec<_>>()
        .join("\n");
    let source = format!("# Title\n\n{body}");
    let mut app = app();
    let (commands, _) = tokio::sync::mpsc::channel(8);
    app.state.items =
        vec![serde_json::from_value(json!({"kind":"assistant","text":source})).unwrap()];
    let mut terminal = Terminal::new(TestBackend::new(40, 12)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    // The viewport rests on the tail of the conversation, so the message starts above it.
    drag_over_message(&mut app, &commands, 3);
    let copied = app.clipboard.take().unwrap();
    assert!(
        copied
            .lines()
            .all(|line| line.starts_with("- **line ") && line.ends_with("**")),
        "the lines are copied as they were written: {copied:?}"
    );
}

#[test]
fn dragging_over_a_tool_name_leaves_the_clipboard_alone() {
    // The name a card is drawn with is Sparrow's label for the call, not the message: it
    // is not selected and there is nothing to copy, open or closed.
    let mut app = app();
    let (commands, _) = tokio::sync::mpsc::channel(8);
    app.state.items = vec![
        serde_json::from_value(json!({"kind":"toolCall","text":"","toolName":"bash",
            "command":"git log","status":"success","output":"one\ntwo"}))
        .unwrap(),
    ];
    let mut terminal = Terminal::new(TestBackend::new(40, 24)).unwrap();
    let draw = |app: &mut super::App, terminal: &mut Terminal<TestBackend>| {
        terminal.draw(|frame| render::render(frame, app)).unwrap();
    };
    let drag = |app: &mut super::App, commands, to: u16| {
        app.handle(
            mouse(MouseEventKind::Down(MouseButton::Left), 2, 0),
            commands,
        );
        app.handle(
            mouse(MouseEventKind::Drag(MouseButton::Left), 39, to),
            commands,
        );
        app.handle(
            mouse(MouseEventKind::Up(MouseButton::Left), 39, to),
            commands,
        );
    };
    draw(&mut app, &mut terminal);
    assert!(screen(&terminal).contains("$ Shell git log"));
    // A drag over the name of the closed card copies nothing.
    drag(&mut app, &commands, 0);
    assert!(app.clipboard.is_none(), "the name is not the message");
    // A click opens the card; a drag over the name still copies nothing.
    app.handle(
        mouse(MouseEventKind::Up(MouseButton::Left), 2, 0),
        &commands,
    );
    draw(&mut app, &mut terminal);
    assert!(screen(&terminal).contains("- Shell git log") && screen(&terminal).contains("one"));
    drag(&mut app, &commands, 0);
    assert!(app.clipboard.is_none(), "the name is not the message");
    // The body the name stands for still is: the drag asks for it through the name.
    drag(&mut app, &commands, 4);
    assert_eq!(app.clipboard.take().as_deref(), Some("one\ntwo"));
}

#[test]
fn selecting_a_whole_block_copies_its_text_without_the_border() {
    let output = "first line of output\nsecond line of output";
    let mut app = app();
    let (commands, _) = tokio::sync::mpsc::channel(8);
    app.state.items = vec![
        serde_json::from_value(json!({"kind":"toolCall","text":"","toolName":"bash",
            "command":"git log","status":"success","output":output}))
        .unwrap(),
    ];
    let mut terminal = Terminal::new(TestBackend::new(40, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    app.handle(
        mouse(MouseEventKind::Up(MouseButton::Left), 2, 0),
        &commands,
    );
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(screen(&terminal).contains("│  first line"));
    // The heading, the border rows and the padded body all belong to the block: dragging
    // down the left edge over the border copies the output without any of them.
    for to in [2, 4] {
        app.handle(
            mouse(MouseEventKind::Down(MouseButton::Left), 2, 0),
            &commands,
        );
        app.handle(
            mouse(MouseEventKind::Drag(MouseButton::Left), to, 4),
            &commands,
        );
        app.handle(
            mouse(MouseEventKind::Up(MouseButton::Left), to, 4),
            &commands,
        );
        assert_eq!(app.clipboard.take().as_deref(), Some(output));
    }
}

#[test]
fn the_message_padding_neither_selects_nor_joins_the_copied_text() {
    let mut app = app();
    let (commands, _) = tokio::sync::mpsc::channel(8);
    app.state.items =
        vec![serde_json::from_value(json!({"kind":"assistant","text":"select me"})).unwrap()];
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    // A drag that starts in the padding cannot start a selection at all.
    app.handle(
        mouse(MouseEventKind::Down(MouseButton::Left), 0, 0),
        &commands,
    );
    app.handle(
        mouse(MouseEventKind::Drag(MouseButton::Left), 1, 3),
        &commands,
    );
    app.handle(
        mouse(MouseEventKind::Up(MouseButton::Left), 1, 3),
        &commands,
    );
    assert!(app.clipboard.is_none());
    assert!(!app.selection.is_dragging());
    // A drag across the row copies the text without the padding columns.
    app.handle(
        mouse(MouseEventKind::Down(MouseButton::Left), 2, 0),
        &commands,
    );
    app.handle(
        mouse(MouseEventKind::Drag(MouseButton::Left), 79, 0),
        &commands,
    );
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    for x in [0, 1, 78, 79] {
        assert!(
            !terminal.backend().buffer()[(x, 0)]
                .modifier
                .contains(ratatui::style::Modifier::REVERSED),
            "column {x} is padding"
        );
    }
    app.handle(
        mouse(MouseEventKind::Up(MouseButton::Left), 79, 0),
        &commands,
    );
    assert_eq!(app.clipboard.take().as_deref(), Some("select me"));
}

/// Locate this fixture's CJK text across wraps, dropping row padding but preserving
/// internal spaces. Record terminal cells, not UTF-8 offsets or wide-glyph filler cells.
fn find_cjk_selection(
    buffer: &ratatui::buffer::Buffer,
    area: ratatui::layout::Rect,
    target: &str,
) -> (ratatui::layout::Position, ratatui::layout::Position) {
    let mut text = String::new();
    let mut positions = Vec::new();
    for y in area.y..area.bottom() {
        let mut row = Vec::new();
        let mut x = area.x;
        while x < area.right() {
            let symbol = buffer[(x, y)].symbol();
            let width = unicode_width::UnicodeWidthStr::width(symbol).max(1) as u16;
            row.push((x, width, symbol));
            x += width;
        }
        let Some(first) = row
            .iter()
            .position(|(_, _, symbol)| !symbol.trim().is_empty())
        else {
            continue;
        };
        let last = row
            .iter()
            .rposition(|(_, _, symbol)| !symbol.trim().is_empty())
            .unwrap();
        for &(x, width, symbol) in &row[first..=last] {
            for character in symbol.chars() {
                text.push(character);
                positions.push(((x, y).into(), (x + width - 1, y).into()));
            }
        }
    }
    let offset = text.find(target).expect("selected text must be visible");
    let first = text[..offset].chars().count();
    let last = first + target.chars().count() - 1;
    (positions[first].0, positions[last].1)
}

#[test]
fn partial_selection_of_cjk_markdown_copies_only_visible_text_forward_and_reverse() {
    let source = "**WSL 下标题不更新的问题尚未修复**；现有标题测试通过，只能确认代码层面的标题输出逻辑，不能替代 Windows Terminal 中的实际验证。";
    for target in [
        "WSL 下标题不更新的问题尚未修复",
        "标题不更新的问题尚未修复；现有标题测试通过，只能确认代码层面",
    ] {
        // Exercise one-row selections, selections spanning wraps, and a paragraph
        // that fits entirely on one row. Both drag directions must behave alike.
        for width in [24, 40, 80, 240] {
            for reverse in [false, true] {
                let mut app = app();
                let (commands, _) = mpsc::channel(8);
                app.state.items = vec![
                    serde_json::from_value(json!({"kind":"assistant","text":source})).unwrap(),
                ];
                let mut terminal = Terminal::new(TestBackend::new(width, 32)).unwrap();
                terminal
                    .draw(|frame| render::render(frame, &mut app))
                    .unwrap();
                let (start, end) =
                    find_cjk_selection(terminal.backend().buffer(), app.message_area, target);
                if width == 24 {
                    assert!(
                        end.y > start.y,
                        "the narrow fixture must wrap the selection"
                    );
                }
                let (from, to) = if reverse { (end, start) } else { (start, end) };
                app.handle(
                    mouse(MouseEventKind::Down(MouseButton::Left), from.x, from.y),
                    &commands,
                );
                app.handle(
                    mouse(MouseEventKind::Drag(MouseButton::Left), to.x, to.y),
                    &commands,
                );
                app.handle(
                    mouse(MouseEventKind::Up(MouseButton::Left), to.x, to.y),
                    &commands,
                );
                assert_eq!(
                    app.clipboard.take().as_deref(),
                    Some(target),
                    "width {width}, reverse {reverse}"
                );
            }
        }
    }
}
