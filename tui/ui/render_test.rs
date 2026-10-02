use super::{App, Screen, render};
use crate::protocol::{AgentState, ConversationItem};
use ratatui::{
    Terminal,
    backend::TestBackend,
    style::{Color, Modifier},
};
use serde_json::json;

pub(super) fn app() -> App {
    App::new(
        serde_json::from_value::<AgentState>(json!({
            "sessionId":"test", "cwd":"/core/project", "ui":{"thinkingMaxLines":3,"toolMaxLines":4},
            "revision":0,"busy":false,"items":[],"modelName":"Core Model","thinkingLevel":"high",
            "contextWindow":272000,"contextTokens":27200,"error":null
        }))
        .unwrap(),
    )
}
fn item(kind: &str, text: &str) -> ConversationItem {
    serde_json::from_value(json!({"kind":kind,"text":text})).unwrap()
}
pub(super) fn screen(terminal: &Terminal<TestBackend>) -> String {
    let area = terminal.backend().buffer().area;
    (0..area.height)
        .map(|y| {
            let mut line = String::new();
            let mut x = 0;
            while x < area.width {
                let symbol = terminal.backend().buffer()[(x, y)].symbol();
                line.push_str(symbol);
                x += unicode_width::UnicodeWidthStr::width(symbol).max(1) as u16;
            }
            line
        })
        .collect::<Vec<_>>()
        .join("\n")
}
#[test]
fn compaction_notice_uses_its_recipe_without_recoloring_errors_or_changing_text() {
    let mut app = app();
    let mut compacting = item("notice", "Compacting context...");
    compacting.status = Some("compacting".into());
    app.state.items = vec![
        compacting,
        item("notice", "Compacting context..."),
        item("notice", "Request failed"),
    ];
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let text = screen(&terminal);
    let rows = text
        .lines()
        .enumerate()
        .filter_map(|(y, line)| {
            (line.contains("Compacting context...") || line.contains("Request failed")).then_some(y)
        })
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 3);
    for (y, foreground) in rows.into_iter().zip([7, 1, 1]) {
        assert_eq!(
            terminal.backend().buffer()[(2, y as u16)].fg,
            Color::Indexed(foreground)
        );
    }
    assert!(!text.contains("Compacted"));
}

#[test]
fn reference_layout_has_status_inside_input_path_below_and_no_hints_or_welcome() {
    let mut app = app();
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let text = screen(&terminal);
    assert!(text.contains("0.0%/272K"));
    assert!(text.contains("Core Model · high"));
    assert!(text.lines().nth(23).unwrap().starts_with(" /core/project"));
    assert!(text.lines().nth(21).unwrap().contains("0.0%/272K"));
    for absent in ["Enter send", "Ctrl+", "Sparrow", "welcome", "/help", "┌"] {
        assert!(!text.contains(absent), "{absent}");
    }
    for cell in terminal.backend().buffer().content.iter() {
        assert!(!matches!(cell.fg, Color::Rgb(..)));
        assert!(!matches!(cell.bg, Color::Rgb(..)));
    }
}
#[test]
fn hardware_cursor_handles_empty_input_wide_glyph_wrapping_and_resize() {
    use ratatui_textarea::CursorMove;
    let mut app = app();
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    terminal.backend_mut().assert_cursor_position((2, 19));
    app.editor.insert_str("ＡＢ");
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    terminal.backend_mut().assert_cursor_position((6, 19));
    app.editor.insert_str(format!("{}Ｃ", "\nline".repeat(20)));
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    terminal.backend_mut().assert_cursor_position((8, 19));
    app.editor.move_cursor(CursorMove::Top);
    app.editor.move_cursor(CursorMove::Head);
    terminal.backend_mut().resize(20, 12);
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(terminal.backend().cursor_visible());
    let (x, y) = terminal.get_cursor_position().unwrap().into();
    assert!(x < 20 && y < 12);
}
#[test]
fn thinking_click_toggles_full_content_and_survives_streaming_but_resets_for_new_sessions() {
    use crossterm::event::{Event, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    let (tx, _) = tokio::sync::mpsc::channel(8);
    let mut app = app();
    app.state.items = vec![item("thinking", "PRIVATE_THOUGHT")];
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    let click = |row| {
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: 2,
            row,
            modifiers: KeyModifiers::NONE,
        })
    };
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(
        screen(&terminal)
            .lines()
            .next()
            .unwrap()
            .contains("+ Thought · 0.0s")
    );
    assert!(!screen(&terminal).contains("PRIVATE_THOUGHT"));
    app.handle(click(0), &tx);
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(screen(&terminal).contains("PRIVATE_THOUGHT"));
    app.state.items[0].text.push_str("\n\nSTREAM_UPDATE");
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(screen(&terminal).contains("STREAM_UPDATE"));
    app.handle(click(2), &tx);
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(!screen(&terminal).contains("PRIVATE_THOUGHT"));
    app.handle(click(0), &tx);
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    app.state.session_id = "another".into();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(!screen(&terminal).contains("PRIVATE_THOUGHT"));
}

#[test]
fn editor_has_full_row_padding_and_status_keeps_half_height_padding() {
    let mut app = app();
    app.editor.insert_str("DRAFT");
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let text = screen(&terminal);
    assert!(text.lines().nth(19).unwrap().contains("DRAFT"));
    assert!(text.lines().nth(21).unwrap().contains("0.0%/272K"));
    assert_eq!(app.message_area.height, 18);
    for y in [18, 20] {
        assert!(text.lines().nth(usize::from(y)).unwrap().trim().is_empty());
        for x in 0..80 {
            let cell = &terminal.backend().buffer()[(x, y)];
            assert_eq!(cell.symbol(), " ");
            assert_eq!(cell.bg, super::theme::Theme::panel().bg.unwrap());
        }
    }
    for x in 0..80 {
        let cell = &terminal.backend().buffer()[(x, 22)];
        assert_eq!(cell.symbol(), "▀");
        assert_eq!(cell.fg, super::theme::Theme::panel().bg.unwrap());
        assert_eq!(cell.bg, super::theme::Theme::text().bg.unwrap());
    }
    for y in [19, 21] {
        assert_eq!(
            terminal.backend().buffer()[(0, y)].bg,
            super::theme::Theme::panel().bg.unwrap()
        );
    }
    assert!(text.lines().nth(23).unwrap().starts_with(" /core/project"));
}

#[test]
fn help_is_fullscreen_and_hides_editor_without_losing_the_draft() {
    let mut app = app();
    app.editor.insert_str("Private draft");
    app.screen = Screen::Help { scroll: 0 };
    let mut terminal = Terminal::new(TestBackend::new(80, 30)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let text = screen(&terminal);
    assert!(text.contains("Help") && text.contains("Ctrl+P") && text.contains("Ctrl+D"));
    assert!(!text.contains("Private draft") && !text.contains("/core/project"));
    assert!(!terminal.backend().cursor_visible());
    assert_eq!(app.editor.lines().join("\n"), "Private draft");
}
#[test]
fn markdown_updates_in_place_and_tool_thinking_content_is_capped() {
    let mut app = app();
    app.state.items = vec![
        item("thinking", &"Thought content\n".repeat(100)),
        item("assistant", "# Header\n\n```rust\nlet value = 1;"),
    ];
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(screen(&terminal).contains("+ Thought · 0.0s"));
    assert!(!screen(&terminal).contains("Thought content"));
    assert!(screen(&terminal).contains("let value = 1;"));
    app.state.items[1].text.push_str("\n```\n\n**Done**");
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let text = screen(&terminal);
    assert_eq!(text.matches("Header").count(), 1);
    assert!(text.contains("Done"));
    assert!(!text.contains("**Done**"));
    assert!(
        terminal
            .backend()
            .buffer()
            .content
            .iter()
            .any(|cell| cell.modifier.contains(Modifier::BOLD))
    );
}
#[test]
fn tool_cards_show_status_runtime_and_capped_results() {
    let mut app = app();
    app.state.items = vec![serde_json::from_value(json!({ "kind":"toolCall", "text":"", "toolName":"bash", "command":"date", "output":"line\n".repeat(100), "status":"error" })).unwrap()];
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(screen(&terminal).contains("bash ×") && screen(&terminal).contains("hidden"));
    app.state.items[0].status = Some("running".into());
    app.state.items[0].output = None;
    app.state.items[0].started_at = Some(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64
            - 1500,
    );
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(screen(&terminal).contains("Running for"));
}

#[test]
fn scrolled_streaming_view_keeps_its_anchor_and_tail_follow_can_resume() {
    let mut app = app();
    app.state.items = vec![item(
        "assistant",
        &(0..60)
            .map(|i| format!("line-{i:02}\n"))
            .collect::<String>(),
    )];
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    app.scroll_from_bottom = 10;
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let before = screen(&terminal).lines().nth(1).unwrap().to_owned();
    app.state.items[0].text.push_str("new-output\n");
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert_eq!(screen(&terminal).lines().nth(1).unwrap(), before);
    app.scroll_from_bottom = 0;
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(screen(&terminal).contains("new-output"));
}
#[test]
fn small_windows_and_long_input_remain_safe_and_height_is_bounded() {
    let mut app = app();
    app.editor.insert_str("ＡＢ".repeat(100));
    for (w, h) in [(1, 1), (10, 4), (20, 8), (80, 24)] {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
    }
    assert_eq!(render::editor_height(40, 100), 12);
    assert_eq!(render::editor_height(10, 100), 2);
}
