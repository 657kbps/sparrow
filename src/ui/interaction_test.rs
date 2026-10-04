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
    assert!(
        screen(&terminal)
            .lines()
            .next()
            .unwrap()
            .ends_with(" Copied ")
    );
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
    let copied_style = terminal.backend().buffer()[(79, 0)].style();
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
            .next()
            .unwrap()
            .ends_with(" Unsupported image format ")
    );
    for x in 54..80 {
        assert_eq!(terminal.backend().buffer()[(x, 0)].style(), copied_style);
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
    for width in [1, 4, 10, 26] {
        let mut terminal = Terminal::new(TestBackend::new(width, 8)).unwrap();
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
        assert!(screen(&terminal).lines().next().unwrap().starts_with(" "));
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
    assert!(screen(&terminal).contains("Thinking"));
    assert!(!screen(&terminal).contains("Thought ·"));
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
