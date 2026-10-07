use super::{
    render,
    render_test::{app, screen},
};
use crossterm::event::{Event, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{Terminal, backend::TestBackend};
use serde_json::json;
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
    assert_eq!(app.clipboard.as_deref(), Some("/core/project"));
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
    let (bright, dark) = (
        ratatui::style::Color::Rgb(224, 224, 224),
        ratatui::style::Color::Rgb(32, 32, 32),
    );
    let surface = super::theme::Theme::text().bg.unwrap();
    let buffer = terminal.backend().buffer();
    for x in 70..80 {
        assert_eq!(buffer[(x, 0)].symbol(), "▄");
        assert_eq!((buffer[(x, 0)].fg, buffer[(x, 0)].bg), (bright, surface));
        assert_eq!((buffer[(x, 1)].fg, buffer[(x, 1)].bg), (dark, bright));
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
    assert!(screen(&terminal).contains("- Thought ·"));
    app.scroll_from_bottom = 0;
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(screen(&terminal).contains("Thought content"));
    assert!(!screen(&terminal).contains("Thought ·"));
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
    assert!(screen(&terminal).contains("+ Thought ·"));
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
    assert!(screen(&terminal).contains("- Thought ·"));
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
    assert!(screen(&terminal).contains("- Thought ·"));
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
    // The live timer follows the label on the same line, spinner included.
    let heading = running.lines().next().unwrap().trim_end();
    assert!(heading.contains(" Thinking · "));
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
    assert!(screen(&terminal).contains("$ Bash pwd"));
    assert!(!screen(&terminal).contains('✓'));
    app.state.items[0].status = Some("error".into());
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(screen(&terminal).contains("$ Bash pwd"));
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
    let bright = ratatui::style::Color::Rgb(224, 224, 224);
    let left = (0..40)
        .find(|&x| after[(x, label_row)].bg == bright)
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
        assert_eq!(label.bg, ratatui::style::Color::Rgb(224, 224, 224));
        assert_eq!(label.fg, ratatui::style::Color::Rgb(32, 32, 32));
    }
}
