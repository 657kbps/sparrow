use super::{
    commands::Update,
    render,
    render_test::{app, screen},
    theme::{Role, Theme},
};
use crossterm::event::{Event, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{Terminal, backend::TestBackend};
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

fn click(app: &mut super::App, x: u16, y: u16) {
    let (commands, _) = mpsc::channel(8);
    app.handle(
        mouse(MouseEventKind::Up(MouseButton::Left), x, y),
        &commands,
    );
}

#[test]
fn completed_tool_titles_share_colors_padding_and_capitalization_in_every_state() {
    for (name, title, marker) in [
        ("bash", "Shell", "$"),
        ("pwsh", "Shell", "$"),
        ("read", "Read", "%"),
        ("write", "Write", "!"),
        ("edit", "Edit", "&"),
        ("mcp", "MCP", "#"),
        ("web_search", "WebSearch", "+"),
        ("web_fetch", "WebFetch", "+"),
    ] {
        for status in ["success", "error"] {
            let mut app = app();
            app.state.items = vec![
                serde_json::from_value(json!({"kind":"toolCall", "text":"",
                "toolName":name, "command":"git log", "status":status, "output":"RESULT"}))
                .unwrap(),
            ];
            app.state
                .items
                .push(serde_json::from_value(json!({"kind":"assistant", "text":"NEXT"})).unwrap());
            let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
            terminal
                .draw(|frame| render::render(frame, &mut app))
                .unwrap();
            assert!(
                screen(&terminal)
                    .lines()
                    .next()
                    .unwrap()
                    .starts_with(&format!("  {marker} {title} git log"))
            );
            assert!(!screen(&terminal).contains("RESULT"));
            assert_eq!(
                terminal.backend().buffer()[(2, 0)].fg,
                Theme::tool_name().fg.unwrap()
            );
            assert_eq!(
                terminal.backend().buffer()[(4, 0)].fg,
                Theme::tool_name().fg.unwrap()
            );
            assert_eq!(
                terminal.backend().buffer()[(title.len() as u16 + 5, 0)].fg,
                Theme::tool_command().fg.unwrap()
            );
            for x in 0..80 {
                assert_eq!(
                    terminal.backend().buffer()[(x, 0)].bg,
                    Theme::text().bg.unwrap()
                );
            }
            click(&mut app, 4, 0);
            terminal
                .draw(|frame| render::render(frame, &mut app))
                .unwrap();
            let text = screen(&terminal);
            assert!(
                text.lines()
                    .next()
                    .unwrap()
                    .contains(&format!("- {title} git log"))
            );
            assert_eq!(text.lines().nth(1).unwrap().trim(), "╷");
            assert!(text.lines().nth(2).unwrap().starts_with("  │  RESULT"));
            assert_eq!(text.lines().nth(3).unwrap().trim(), "╵");
            assert!(text.lines().nth(4).unwrap().trim().is_empty());
            assert!(text.lines().nth(5).unwrap().contains("NEXT"));
            assert_eq!(text.matches('╵').count(), 1);
            assert_eq!(
                terminal.backend().buffer()[(5, 2)].fg,
                Theme::tool().fg.unwrap()
            );
            assert_eq!(
                terminal.backend().buffer()[(5, 2)].bg,
                Theme::text().bg.unwrap()
            );
            for y in [1, 2, 3] {
                assert_eq!(
                    terminal.backend().buffer()[(2, y)].fg,
                    Theme::style(Role::ToolName).fg.unwrap()
                );
                for x in [3, 4] {
                    assert_eq!(terminal.backend().buffer()[(x, y)].symbol(), " ");
                }
            }
        }
    }
}

#[test]
fn tool_borders_share_thinking_wrapping_and_remain_safe_when_resized() {
    let mut app = app();
    app.state.items = vec![serde_json::from_value(json!({"kind":"toolCall", "text":"", "toolName":"read", "status":"success", "output":"X".repeat(74)})).unwrap()];
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    click(&mut app, 4, 0);
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert_eq!(terminal.backend().buffer()[(2, 1)].symbol(), "╷");
    assert_eq!(terminal.backend().buffer()[(2, 2)].symbol(), "│");
    assert_eq!(terminal.backend().buffer()[(2, 3)].symbol(), "│");
    assert_eq!(terminal.backend().buffer()[(2, 4)].symbol(), "╵");
    assert_eq!(screen(&terminal).matches('╵').count(), 1);
    for x in 5..78 {
        assert_eq!(terminal.backend().buffer()[(x, 2)].symbol(), "X");
    }
    assert_eq!(terminal.backend().buffer()[(5, 3)].symbol(), "X");
    for width in [1, 2, 3, 4, 5, 8, 20, 80] {
        terminal.backend_mut().resize(width, 24);
        terminal
            .resize(ratatui::layout::Rect::new(0, 0, width, 24))
            .unwrap();
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
    }
}

#[test]
fn unfinished_tools_are_not_clickable_and_completed_tools_keep_expansion_until_a_new_session() {
    let mut app = app();
    app.state.items = vec![
        serde_json::from_value(json!({"kind":"toolCall", "text":"",
        "toolName":"bash", "command":"git log", "status":"pending", "output":"RESULT"}))
        .unwrap(),
    ];
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    for status in ["pending", "running"] {
        app.state.items[0].status = Some(status.into());
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
        click(&mut app, 4, 0);
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
        assert!(screen(&terminal).contains("Shell git log"));
        assert!(!screen(&terminal).contains("RESULT"));
        assert!(!screen(&terminal).contains("$ Shell"));
        if status == "pending" {
            assert!(screen(&terminal).contains("~ Shell git log"));
        }
    }
    app.state.items[0].status = Some("success".into());
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(screen(&terminal).contains("$ Shell git log"));
    click(&mut app, 4, 0);
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(screen(&terminal).contains("RESULT"));
    let mut next = app.state.clone();
    next.items[0].output.as_mut().unwrap().push_str("\nUPDATE");
    app.update(Update::State(next.clone()));
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(screen(&terminal).contains("- Shell git log"));
    assert!(screen(&terminal).contains("UPDATE"));
    next.session_id = "new".into();
    app.update(Update::State(next));
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(screen(&terminal).contains("$ Shell git log"));
    assert!(!screen(&terminal).contains("UPDATE"));
}

#[test]
fn expanding_a_tool_keeps_its_name_row_while_the_details_unfold_below() {
    let mut app = app();
    app.state.items = vec![
        serde_json::from_value(json!({"kind":"user","text":"USER\n".repeat(40)})).unwrap(),
        serde_json::from_value(json!({"kind":"toolCall", "text":"","toolName":"bash",
            "command":"git log", "output":"OUT\n".repeat(10), "status":"success"}))
        .unwrap(),
        serde_json::from_value(json!({"kind":"assistant","text":"AFTER"})).unwrap(),
    ];
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    // Pinned to the bottom of a transcript taller than the viewport.
    assert_eq!(app.scroll_from_bottom, 0);
    let before = screen(&terminal);
    let name_row = before
        .lines()
        .position(|line| line.contains("$ Shell git log"))
        .unwrap();
    click(&mut app, 4, name_row as u16);
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    // The name keeps its row and the details unfold right below it.
    let after = screen(&terminal);
    assert!(
        after
            .lines()
            .nth(name_row)
            .unwrap()
            .contains("- Shell git log")
    );
    assert!(after.lines().nth(name_row + 1).unwrap().contains("╷"));
    assert!(after.lines().nth(name_row + 2).unwrap().contains("OUT"));
    // Collapsing brings the name back to the same row again.
    click(&mut app, 4, name_row as u16);
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(
        screen(&terminal)
            .lines()
            .nth(name_row)
            .unwrap()
            .contains("$ Shell git log")
    );
}

#[test]
fn expanded_results_are_plain_text_and_can_scroll_through_all_rows() {
    let mut app = app();
    let output = (0..100)
        .map(|index| format!("row-{index:03} **literal** `code`\n"))
        .collect::<String>();
    app.state.items = vec![
        serde_json::from_value(json!({"kind":"toolCall", "text":"",
        "toolName":"bash", "command":"git log", "status":"success", "output":output}))
        .unwrap(),
    ];
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    click(&mut app, 4, 0);
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    // The details unfold below the name, which keeps its row on screen.
    let text = screen(&terminal);
    assert!(text.lines().next().unwrap().contains("- Shell git log"));
    assert!(text.contains("row-000 **literal** `code`"));
    assert!(!text.contains("row-099"));
    assert_eq!(text.matches('╷').count(), 1);
    assert_eq!(terminal.backend().buffer()[(2, 1)].symbol(), "╷");
    assert_eq!(terminal.backend().buffer()[(2, 17)].symbol(), "│");
    assert!(!text.contains('╵'));
    app.scroll_from_bottom = 20;
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(!screen(&terminal).contains('╷'));
    assert!(!screen(&terminal).contains('╵'));
    assert_eq!(terminal.backend().buffer()[(2, 0)].symbol(), "│");
    assert!(!screen(&terminal).contains("- Shell"));
    click(&mut app, 5, 3);
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(screen(&terminal).contains("$ Shell git log"));
    assert!(!screen(&terminal).contains("row-"));
    click(&mut app, 4, 0);
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    app.scroll_from_bottom = usize::MAX;
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(screen(&terminal).contains("- Shell git log"));
    assert!(screen(&terminal).contains("row-000 **literal** `code`"));
    assert!(!screen(&terminal).contains("row-099"));
    assert_eq!(terminal.backend().buffer()[(2, 1)].symbol(), "╷");
    assert_eq!(terminal.backend().buffer()[(2, 17)].symbol(), "│");
    assert!(!screen(&terminal).contains('╵'));
    click(&mut app, 4, 0);
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(screen(&terminal).contains("$ Shell git log"));
    assert!(!screen(&terminal).contains("row-000"));
}

#[test]
fn colored_tool_output_renders_as_plain_text_without_escape_residue() {
    let mut app = app();
    app.state.items = vec![serde_json::from_value(json!({"kind":"toolCall", "text":"",
        "toolName":"bash", "command":"cargo fmt --check", "status":"success",
        "output":"Diff in file.rs:1:\n\u{1b}[31m-let old = 1;\u{1b}(B\u{1b}[m\n\u{1b}[32m+let new = 1;\u{1b}(B\u{1b}[m\n"}))
    .unwrap()];
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    click(&mut app, 4, 0);
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let text = screen(&terminal);
    assert!(text.contains("-let old = 1;"));
    assert!(text.contains("+let new = 1;"));
    for residue in ["\u{1b}", "[31m", "[32m", "(B", "[m"] {
        assert!(!text.contains(residue), "{residue}");
    }
}

#[test]
fn tool_borders_use_half_lines_only_on_the_padding_rows_never_on_results() {
    let full_line_with_spaces = format!("{}   ", "X".repeat(73));
    for (output, body_rows) in [
        ("FMT_OK", 1u16),
        ("one\ntwo\nthree", 3),
        ("\n\nFMT_OK\n\n", 1),
        ("\none\ntwo\nthree\n\n\n", 3),
        (full_line_with_spaces.as_str(), 1),
        ("", 1),
        ("\n\n\n", 1),
    ] {
        let mut app = app();
        app.state.items = vec![
            serde_json::from_value(json!({"kind":"toolCall", "text":"",
            "toolName":"bash", "command":"cargo fmt --check", "status":"success",
            "output":output}))
            .unwrap(),
        ];
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
        click(&mut app, 4, 0);
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
        assert_eq!(terminal.backend().buffer()[(2, 1)].symbol(), "╷");
        assert!(
            !terminal.backend().buffer()[(5, 2)]
                .symbol()
                .trim()
                .is_empty()
        );
        for row in 2..2 + body_rows {
            assert_eq!(
                terminal.backend().buffer()[(2, row)].symbol(),
                "│",
                "{output}"
            );
        }
        assert_eq!(
            terminal.backend().buffer()[(2, 2 + body_rows)].symbol(),
            "╵"
        );
        assert!(
            terminal.backend().buffer()[(2, 3 + body_rows)]
                .symbol()
                .trim()
                .is_empty()
        );
        let text = screen(&terminal);
        assert_eq!(text.matches('╷').count(), 1, "{output}");
        assert_eq!(text.matches('╵').count(), 1, "{output}");
        if output.trim().is_empty() {
            assert!(
                text.lines().nth(2).unwrap().starts_with("  │  (no output)"),
                "{text}"
            );
        }
    }
}

#[test]
fn clicking_tool_output_collapses_it_but_selecting_text_keeps_it_expanded() {
    let mut app = app();
    app.state.items = vec![
        serde_json::from_value(json!({"kind":"toolResult", "toolName":"read",
        "text":"Selectable output", "status":"error"}))
        .unwrap(),
    ];
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    click(&mut app, 4, 0);
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    click(&mut app, 5, 2);
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(screen(&terminal).contains("% Read"));
    assert!(!screen(&terminal).contains("Selectable output"));
    click(&mut app, 4, 0);
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let (commands, _) = mpsc::channel(8);
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Drag(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        app.handle(
            mouse(
                kind,
                if matches!(kind, MouseEventKind::Down(_)) {
                    5
                } else {
                    14
                },
                2,
            ),
            &commands,
        );
    }
    assert_eq!(app.clipboard.take().as_deref(), Some("Selectable"));
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(screen(&terminal).contains("- Read"));
    assert!(screen(&terminal).contains("Selectable output"));
}
