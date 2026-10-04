use super::{
    render,
    render_test::{app, screen},
};
use crossterm::event::{Event, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{Terminal, backend::TestBackend};
use serde_json::json;

fn expand(app: &mut super::App) {
    let (commands, _) = tokio::sync::mpsc::channel(8);
    app.handle(
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: 2,
            row: 0,
            modifiers: KeyModifiers::NONE,
        }),
        &commands,
    );
}

#[test]
fn body_wraps_at_the_width_remaining_after_the_wider_border_gap() {
    let mut app = app();
    app.state.items =
        vec![serde_json::from_value(json!({"kind":"thinking","text":"X".repeat(74)})).unwrap()];
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    expand(&mut app);
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    for y in [2, 3] {
        assert_eq!(terminal.backend().buffer()[(2, y)].symbol(), "│");
        for x in [3, 4, 78, 79] {
            assert_eq!(terminal.backend().buffer()[(x, y)].symbol(), " ");
        }
    }
    for x in 5..78 {
        assert_eq!(terminal.backend().buffer()[(x, 2)].symbol(), "X");
    }
    assert_eq!(terminal.backend().buffer()[(5, 3)].symbol(), "X");
    assert_eq!(terminal.backend().buffer()[(6, 3)].symbol(), " ");
    assert_eq!(terminal.backend().buffer()[(2, 4)].symbol(), "╵");
    assert_eq!(screen(&terminal).matches('╵').count(), 1);
    assert_eq!(terminal.backend().buffer()[(2, 1)].symbol(), "╷");
    assert_eq!(screen(&terminal).matches('╷').count(), 1);
}

#[test]
fn only_the_actual_padding_edges_use_half_lines_not_the_viewport_cutoffs() {
    let mut app = app();
    let text = (0..60)
        .map(|index| format!("line-{index:02}"))
        .collect::<Vec<_>>()
        .join("  \n");
    app.state.items = vec![serde_json::from_value(json!({"kind":"thinking","text":text})).unwrap()];
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    expand(&mut app);
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert_eq!(screen(&terminal).matches('╵').count(), 1);
    assert_eq!(terminal.backend().buffer()[(2, 16)].symbol(), "╵");
    app.scroll_from_bottom = 20;
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(!screen(&terminal).contains('╵'));
    assert!(!screen(&terminal).contains('╷'));
    assert_eq!(terminal.backend().buffer()[(2, 0)].symbol(), "│");
    assert_eq!(terminal.backend().buffer()[(2, 17)].symbol(), "│");
    assert!(
        screen(&terminal)
            .lines()
            .nth(17)
            .unwrap()
            .contains("line-41")
    );
    app.scroll_from_bottom = usize::MAX;
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert_eq!(screen(&terminal).matches('╷').count(), 1);
    assert_eq!(terminal.backend().buffer()[(2, 1)].symbol(), "╷");
    assert_eq!(terminal.backend().buffer()[(2, 17)].symbol(), "│");
    assert!(!screen(&terminal).contains('╵'));
    app.scroll_from_bottom = 0;
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert_eq!(screen(&terminal).matches('╵').count(), 1);
    assert_eq!(terminal.backend().buffer()[(2, 16)].symbol(), "╵");
}

#[test]
fn expanded_thinking_keeps_markdown_syntax_literal_while_model_replies_render_markdown() {
    use super::theme::Theme;
    use ratatui::style::Modifier;
    let mut app = app();
    let thought = "# Heading\n**bold** and `code`\n```rust\nlet x = 1;\n```\n- item";
    app.state.items = vec![
        serde_json::from_value(json!({"kind":"thinking", "text":thought})).unwrap(),
        serde_json::from_value(json!({"kind":"assistant", "text":"**model bold**"})).unwrap(),
    ];
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    expand(&mut app);
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let text = screen(&terminal);
    for (index, line) in thought.lines().enumerate() {
        assert!(
            text.lines()
                .nth(index + 2)
                .unwrap()
                .contains(&format!("│  {line}"))
        );
        for x in 5..78 {
            let cell = &terminal.backend().buffer()[(x, index as u16 + 2)];
            assert_eq!(cell.fg, Theme::thinking().fg.unwrap());
            assert!(
                !cell
                    .modifier
                    .intersects(Modifier::BOLD | Modifier::ITALIC | Modifier::UNDERLINED)
            );
        }
    }
    assert!(text.contains("model bold"));
    assert!(!text.contains("**model bold**"));
    assert!(
        terminal.backend().buffer()[(2, 10)]
            .modifier
            .contains(Modifier::BOLD)
    );
}
