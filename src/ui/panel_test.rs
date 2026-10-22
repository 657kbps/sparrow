use super::{
    render,
    render_test::{app, screen},
};
use crossterm::event::{Event, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    Terminal,
    backend::TestBackend,
    style::{Color, Modifier},
};
use serde_json::json;
use tokio::sync::mpsc;

fn mouse(kind: MouseEventKind, x: u16, y: u16) -> Event {
    Event::Mouse(MouseEvent {
        kind,
        column: x,
        row: y,
        modifiers: KeyModifiers::NONE,
    })
}

#[test]
fn messages_and_wrapped_input_have_two_columns_of_horizontal_padding() {
    for kind in ["user", "assistant", "thinking", "toolCall", "notice"] {
        let mut app = app();
        app.state.items =
            vec![serde_json::from_value(json!({"kind":kind,"text":"X".repeat(80)})).unwrap()];
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
        let row = if kind == "user" { 1 } else { 0 };
        assert_ne!(
            terminal.backend().buffer()[(2, row)].symbol(),
            " ",
            "{kind}"
        );
        for x in [0, 1, 78, 79] {
            assert_eq!(
                terminal.backend().buffer()[(x, row)].symbol(),
                " ",
                "{kind}"
            );
        }
        if kind == "user" || kind == "assistant" || kind == "notice" {
            for x in 2..78 {
                assert_eq!(terminal.backend().buffer()[(x, row)].symbol(), "X");
            }
            assert_eq!(terminal.backend().buffer()[(2, row + 1)].symbol(), "X");
        }
    }
    let mut app = app();
    app.editor.insert_str("X".repeat(80));
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    for y in [18, 19, 21] {
        for x in [0, 1, 78, 79] {
            assert_eq!(terminal.backend().buffer()[(x, y)].symbol(), " ");
        }
    }
    for x in 2..78 {
        assert_eq!(terminal.backend().buffer()[(x, 18)].symbol(), "X");
    }
    assert_eq!(terminal.backend().buffer()[(2, 21)].symbol(), "0");
    assert_eq!(terminal.backend().buffer()[(77, 21)].symbol(), "h");
    terminal.backend_mut().assert_cursor_position((6, 19));
}

#[test]
fn unsent_drafts_show_zero_context_without_an_estimate_marker() {
    let mut app = app();
    app.editor.insert_str("unsent draft");
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    for tokens in [Some(0), Some(544), Some(27200), None] {
        app.state.context_tokens = tokens;
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
        assert!(
            screen(&terminal)
                .lines()
                .nth(21)
                .unwrap()
                .contains("0.0%/272K")
        );
        assert!(!screen(&terminal).lines().nth(21).unwrap().contains('~'));
        assert_eq!(app.state.context_tokens, tokens);
    }
}

#[test]
fn sent_messages_show_reported_context_without_a_marker_and_new_sessions_reset_the_display() {
    let mut app = app();
    app.state.items = vec![serde_json::from_value(json!({"kind":"user","text":"sent"})).unwrap()];
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    for (tokens, expected) in [(0, "0.0%/272K"), (27200, "10.0%/272K")] {
        app.state.context_tokens = Some(tokens);
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
        let status = screen(&terminal).lines().nth(21).unwrap().to_owned();
        assert!(status.contains(expected));
        assert!(!status.contains('~'));
    }
    app.state.items.clear();
    app.state.session_id = "fresh".into();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(
        screen(&terminal)
            .lines()
            .nth(21)
            .unwrap()
            .contains("0.0%/272K")
    );
    assert!(!screen(&terminal).lines().nth(21).unwrap().contains('~'));
}

#[test]
fn cache_hit_rate_is_next_to_context_and_hidden_before_the_conversation_starts() {
    use super::theme::{Role, Theme};
    let mut app = app();
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    app.state.cache_hit_rate = Some(92.1);
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(!screen(&terminal).lines().nth(21).unwrap().contains("92.1%"));
    app.state.items = vec![serde_json::from_value(json!({"kind":"user","text":"sent"})).unwrap()];
    for (tokens, rate, expected) in [
        (Some(0), Some(92.1), "0.0%/272K (92.1%)"),
        (Some(27200), Some(0.0), "10.0%/272K (0.0%)"),
        (None, Some(100.0), "?%/272K (100.0%)"),
        (Some(0), None, "0.0%/272K"),
    ] {
        app.state.context_tokens = tokens;
        app.state.cache_hit_rate = rate;
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
        let status = screen(&terminal).lines().nth(21).unwrap().to_string();
        assert!(status.contains(expected), "{status}");
        assert_eq!(status.contains("K ("), rate.is_some());
        assert!(status.contains("Core Model"));
        let row = terminal.backend().buffer();
        let label = status.find('%').unwrap() as u16;
        assert_eq!(
            Some(row[(label, 21)].fg),
            Theme::style(Role::Context).fg,
            "{status}"
        );
        if let Some(cache) = status.find(" (") {
            assert_eq!(
                Some(row[(cache as u16, 21)].fg),
                Theme::style(Role::ContextDetail).fg,
                "{status}"
            );
            // This backend has no OSC replies; both recipes use the terminal
            // foreground until the palette needed for relative mixing is known.
            assert_eq!(Theme::style(Role::ContextDetail).fg, Some(Color::Reset));
        }
    }
    for rate in [f64::NAN, f64::INFINITY, -1.0, 101.0] {
        app.state.cache_hit_rate = Some(rate);
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
        assert!(!screen(&terminal).lines().nth(21).unwrap().contains("K ("));
    }
    app.state.items.clear();
    app.state.cache_hit_rate = Some(92.1);
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(!screen(&terminal).lines().nth(21).unwrap().contains("92.1%"));
}
#[test]
fn compacted_context_displays_a_question_mark_until_usage_is_reported_again() {
    let mut app = app();
    app.state.items = vec![
        serde_json::from_value(json!({"kind":"user","text":"sent"})).unwrap(),
        serde_json::from_value(
            json!({"kind":"notice","text":"Context compacted","status":"compacted"}),
        )
        .unwrap(),
    ];
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    for (tokens, expected) in [
        (None, "?%/272K"),
        (Some(27200), "10.0%/272K"),
        (None, "?%/272K"),
        (Some(0), "0.0%/272K"),
    ] {
        app.state.context_tokens = tokens;
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
        let status = screen(&terminal).lines().nth(21).unwrap().to_owned();
        assert!(status.contains(expected), "{status}");
        let x = status.find(expected).unwrap() as u16;
        assert_eq!(
            Some(terminal.backend().buffer()[(x, 21)].fg),
            super::theme::Theme::style(super::theme::Role::Context).fg
        );
    }
}

#[test]
fn status_labels_bind_their_recipes_and_keep_terminal_defaults_without_probing() {
    use super::theme::{Role, Theme};
    let mut app = app();
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let buffer = terminal.backend().buffer();
    let row: String = (0..buffer.area.width)
        .map(|x| buffer[(x, 21)].symbol())
        .collect();
    let context = row.find("0.0%/272K").unwrap() as u16;
    let model = row.find("Core Model").unwrap() as u16;
    let context_style = Theme::style(Role::Context);
    assert_eq!(context_style.fg, Some(Color::Reset));
    assert_eq!(Some(buffer[(context, 21)].fg), context_style.fg);
    assert_eq!(Some(buffer[(model, 21)].fg), Theme::style(Role::Model).fg);
}

#[test]
fn expanded_thinking_has_body_padding_without_padding_its_collapsed_heading() {
    let mut app = app();
    app.state.items =
        vec![serde_json::from_value(json!({"kind":"thinking","text":"private body"})).unwrap()];
    let (commands, _) = mpsc::channel(8);
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(
        screen(&terminal)
            .lines()
            .next()
            .unwrap()
            .contains("+ Thought")
    );
    assert!(!screen(&terminal).contains("private body"));
    app.handle(
        mouse(MouseEventKind::Up(MouseButton::Left), 2, 0),
        &commands,
    );
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let text = screen(&terminal);
    assert!(text.lines().next().unwrap().contains("- Thought"));
    for (y, symbol) in [(1, "╷"), (3, "╵")] {
        assert_eq!(terminal.backend().buffer()[(2, y)].symbol(), symbol);
        assert_eq!(text.lines().nth(usize::from(y)).unwrap().trim(), symbol);
    }
    assert!(text.lines().nth(2).unwrap().contains("│  private body"));
    assert_eq!(terminal.backend().buffer()[(3, 2)].symbol(), " ");
    assert_eq!(terminal.backend().buffer()[(4, 2)].symbol(), " ");
    assert_eq!(terminal.backend().buffer()[(5, 2)].symbol(), "p");
    for y in 0..4 {
        for x in [0, 1, 78, 79] {
            assert_eq!(terminal.backend().buffer()[(x, y)].symbol(), " ");
        }
    }
    app.handle(
        mouse(MouseEventKind::Up(MouseButton::Left), 5, 2),
        &commands,
    );
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(
        screen(&terminal)
            .lines()
            .next()
            .unwrap()
            .contains("+ Thought")
    );
    assert!(!screen(&terminal).contains("private body"));
}

#[test]
fn panel_padding_cannot_start_a_selection_or_freeze_the_screen() {
    let mut app = app();
    app.editor.insert_str("value");
    let (commands, _) = mpsc::channel(8);
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    for (x, y) in [
        (0, 19),
        (1, 19),
        (78, 19),
        (79, 19),
        (2, 18),
        (2, 20),
        (2, 22),
        (0, 21),
        (79, 21),
    ] {
        app.handle(
            mouse(MouseEventKind::Down(MouseButton::Left), x, y),
            &commands,
        );
        app.handle(
            mouse(MouseEventKind::Drag(MouseButton::Left), 4, 19),
            &commands,
        );
        assert!(app.selection.frozen().is_none());
        app.handle(
            mouse(MouseEventKind::Up(MouseButton::Left), 4, 19),
            &commands,
        );
        assert!(app.clipboard.is_none());
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
        assert!(
            !terminal.backend().buffer()[(x, y)]
                .modifier
                .contains(Modifier::REVERSED)
        );
    }
}

#[test]
fn cross_panel_selection_skips_padding_in_both_highlighting_and_clipboard_text() {
    for reverse in [false, true] {
        let mut app = app();
        app.editor.insert_str("value");
        let (commands, _) = mpsc::channel(8);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
        let status = screen(&terminal).lines().nth(21).unwrap().trim().to_owned();
        let (start, end) = if reverse {
            ((77, 21), (0, 18))
        } else {
            ((2, 19), (79, 22))
        };
        app.handle(
            mouse(MouseEventKind::Down(MouseButton::Left), start.0, start.1),
            &commands,
        );
        app.handle(
            mouse(MouseEventKind::Drag(MouseButton::Left), end.0, end.1),
            &commands,
        );
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
        for y in 18..=22 {
            for x in 0..80 {
                if [18, 20, 22].contains(&y) || [0, 1, 78, 79].contains(&x) {
                    assert!(
                        !terminal.backend().buffer()[(x, y)]
                            .modifier
                            .contains(Modifier::REVERSED)
                    );
                }
            }
        }
        assert!(
            terminal.backend().buffer()[(2, 19)]
                .modifier
                .contains(Modifier::REVERSED)
        );
        assert!(
            terminal.backend().buffer()[(2, 21)]
                .modifier
                .contains(Modifier::REVERSED)
        );
        app.handle(
            mouse(MouseEventKind::Up(MouseButton::Left), end.0, end.1),
            &commands,
        );
        assert_eq!(app.clipboard.take(), Some(format!("value\n{status}")));
    }
}

#[test]
fn selection_keeps_its_original_permissions_when_content_moves_before_dragging() {
    let mut app = app();
    app.editor.insert_str("value");
    let (commands, _) = mpsc::channel(8);
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    app.handle(
        mouse(MouseEventKind::Down(MouseButton::Left), 2, 19),
        &commands,
    );
    app.editor.insert_str("\nnew");
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    app.handle(
        mouse(MouseEventKind::Drag(MouseButton::Left), 77, 18),
        &commands,
    );
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(
        !terminal.backend().buffer()[(77, 18)]
            .modifier
            .contains(Modifier::REVERSED)
    );
    app.handle(
        mouse(MouseEventKind::Up(MouseButton::Left), 77, 18),
        &commands,
    );
    assert_eq!(app.clipboard.as_deref(), Some("v"));
}
