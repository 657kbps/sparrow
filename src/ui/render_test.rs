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
            "sessionId":"test", "cwd":"/core/project",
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
pub(crate) fn rendered_screen(app: &mut App) -> String {
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal
        .draw(|frame| {
            render::render_frame(frame, app);
        })
        .unwrap();
    screen(&terminal)
}

#[test]
fn worktree_creation_replaces_everything_with_a_centered_spinner() {
    let mut app = app();
    app.state.items = vec![item("user", "previous history")];
    app.editor.insert_str("/");
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    app.record_error("old error".into());
    app.show_help();
    app.copied(std::time::Instant::now());
    app.screen = Screen::Sessions {
        entries: vec![],
        selected: 0,
        loading: true,
    };
    let mut creating = item("notice", "Creating worktree");
    creating.status = Some("creatingWorktree".into());
    creating.started_at = Some(super::display::now_ms());
    app.state.items.push(creating);
    app.state.busy = true;
    app.selection.start((2, 0).into());
    app.selection.drag((5, 0).into());
    assert!(app.selection.frozen().is_some());
    terminal
        .draw(|frame| {
            assert_eq!(render::render_frame(frame, &mut app), None);
        })
        .unwrap();

    let text = screen(&terminal);
    let rows: Vec<_> = text
        .lines()
        .enumerate()
        .filter(|(_, row)| !row.trim().is_empty())
        .collect();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, 12);
    let label = rows[0].1.trim();
    let spinner = label.strip_suffix(" Creating worktree").unwrap();
    assert!((0..10).any(|index| super::thinking::spinner(index * 80) == spinner));
    let left = rows[0].1.chars().take_while(|c| *c == ' ').count();
    let right = 80 - left - unicode_width::UnicodeWidthStr::width(label);
    assert!(left.abs_diff(right) <= 1);
    assert!(!terminal.backend().cursor_visible());
    assert!(app.message_area.is_empty());
    assert!(app.selection.frozen().is_none());
    assert_eq!(app.editor.lines(), &["/"]);
}

#[test]
fn worktree_creation_handles_tiny_terminals_and_returns_to_normal_generation() {
    let mut app = app();
    let mut notice = item("notice", "Creating worktree");
    notice.status = Some("creatingWorktree".into());
    app.state.items.push(notice);
    app.state.busy = true;
    for (width, height) in [(1, 1), (10, 2), (80, 24), (81, 25)] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
        let text = screen(&terminal);
        assert_eq!(text.lines().filter(|row| !row.trim().is_empty()).count(), 1);
        assert!(!terminal.backend().cursor_visible());
    }

    app.state.items[0].status = Some("worktreeCreated".into());
    app.state.items[0].text = "Worktree created (title-style)".into();
    app.state.items.push(item("user", "/worktree title task"));
    app.state
        .items
        .push(item("assistant", "working on the title"));
    app.editor.insert_str("next draft");
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let text = screen(&terminal);
    assert!(!text.contains("Creating worktree"));
    assert!(!text.contains("Worktree created"));
    for visible in [
        "/worktree title task",
        "working on the title",
        "next draft",
        "Core Model",
        "/core/project",
    ] {
        assert!(text.contains(visible), "missing {visible}: {text}");
    }
    assert_eq!(
        app.state.items[0].status.as_deref(),
        Some("worktreeCreated")
    );
    app.state.busy = false;
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(!screen(&terminal).contains("Worktree created"));
}

#[test]
fn failed_worktree_creation_restores_the_normal_view_and_error_details() {
    let mut app = app();
    let mut notice = item("notice", "Worktree creation failed");
    notice.status = Some("worktreeError".into());
    notice.output = Some("retained branch and worktree".into());
    app.state.items.push(notice);
    app.editor.insert_str("/worktree retry task");
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let text = screen(&terminal);
    for visible in [
        "retained branch and worktree",
        "/worktree retry task",
        "Core Model",
    ] {
        assert!(text.contains(visible), "missing {visible}: {text}");
    }
    // The failure is one error message: no divider repeats its status above the
    // details, and no transient error repeats them below.
    assert!(!text.contains("Worktree creation failed"));
    assert_eq!(text.matches("retained branch and worktree").count(), 1);
}

#[test]
fn wheel_bursts_move_the_visible_transcript_by_the_report_count_not_six_times_that_count() {
    use crossterm::event::{Event, KeyModifiers, MouseEvent, MouseEventKind};
    let mut app = app();
    app.state.items = vec![item(
        "user",
        &(0..200)
            .map(|i| format!("row_{i:03}"))
            .collect::<Vec<_>>()
            .join("\n"),
    )];
    let mut terminal = Terminal::new(TestBackend::new(60, 24)).unwrap();
    let first_row = |terminal: &Terminal<TestBackend>| {
        screen(terminal)
            .lines()
            .find_map(|line| {
                line.trim()
                    .strip_prefix("row_")
                    .and_then(|number| number.parse::<usize>().ok())
            })
            .unwrap()
    };
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let before = first_row(&terminal);
    let (tx, _rx) = tokio::sync::mpsc::channel(8);
    for _ in 0..6 {
        app.handle(
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::ScrollUp,
                column: 4,
                row: app.message_area.y + 1,
                modifiers: KeyModifiers::NONE,
            }),
            &tx,
        );
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
    }
    assert_eq!(first_row(&terminal), before - 6);
    for _ in 0..6 {
        app.handle(
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::ScrollDown,
                column: 4,
                row: app.message_area.y + 1,
                modifiers: KeyModifiers::NONE,
            }),
            &tx,
        );
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
    }
    assert_eq!(first_row(&terminal), before);
    assert_eq!(app.scroll_from_bottom, 0);
}

#[test]
fn long_markdown_list_items_render_markers_on_the_first_body_row() {
    let mut app = app();
    app.state.items = vec![item(
        "assistant",
        "- abcdefghijklmnopqrstuvwxyz\n- 这是很长很长很长的中文列表项",
    )];
    let mut terminal = Terminal::new(TestBackend::new(20, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let text = screen(&terminal);
    let markers = text
        .lines()
        .filter(|line| line.trim_start().starts_with("- "))
        .collect::<Vec<_>>();
    assert_eq!(markers.len(), 2, "{text}");
    assert!(markers[0].trim_start().starts_with("- abc"));
    assert!(markers[1].trim_start().starts_with("- 这是"));
    assert!(
        text.lines()
            .any(|line| line.starts_with("    opqrstuvwxyz")),
        "{text}"
    );
}

#[test]
fn chinese_punctuation_strong_text_stays_bold_through_wrapping_and_terminal_rendering() {
    let mut app = app();
    app.state.items = vec![item(
        "assistant",
        "这张图片是**哆啦A梦（Doraemon）**的卡通形象。",
    )];
    for width in [30, 80] {
        let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
        let text = screen(&terminal);
        assert!(!text.contains("**"), "{text}");
        assert!(!text.contains('\x02'));
        let mut bold = String::new();
        for y in app.message_area.y..app.message_area.bottom() {
            for x in app.message_area.x..app.message_area.right() {
                let cell = &terminal.backend().buffer()[(x, y)];
                if cell.modifier.contains(Modifier::BOLD) && cell.symbol() != " " {
                    bold.push_str(cell.symbol());
                }
                if cell.symbol() == "的" {
                    assert!(!cell.modifier.contains(Modifier::BOLD));
                }
            }
        }
        assert_eq!(bold, "哆啦A梦（Doraemon）", "width={width}: {text}");
    }
}

#[test]
fn compaction_dividers_are_centered_with_normal_spacing_and_tool_name_colors() {
    let mut app = app();
    let mut compacting = item("notice", "Compacting context");
    compacting.status = Some("compacting".into());
    compacting.started_at = Some(100);
    let mut compacted = item("notice", "Context compacted");
    compacted.status = Some("compacted".into());
    app.state.items = vec![
        item("assistant", "Before compaction"),
        compacting,
        compacted,
        item("assistant", "After compaction"),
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
        .filter(|(_, line)| !line.trim().is_empty())
        .take(5)
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 5, "{text}");
    for pair in rows.windows(2) {
        assert_eq!(pair[1].0 - pair[0].0, 2, "{text}");
    }
    for &(y, line) in &rows[1..3] {
        let content = line.strip_prefix("  ").unwrap().strip_suffix("  ").unwrap();
        assert_eq!(content.chars().count(), 76);
        let left = content.chars().take_while(|&c| c == '―').count();
        let right = content.chars().rev().take_while(|&c| c == '―').count();
        assert!(left.abs_diff(right) <= 1, "{line}");
        for x in 2..78 {
            assert_eq!(
                terminal.backend().buffer()[(x, y as u16)].fg,
                Color::Indexed(7)
            );
        }
    }
    assert!(rows[1].1.contains("Compacting context"));
    assert!(rows[2].1.contains("⌘ Context compacted"));
    assert_eq!(
        terminal.backend().buffer()[(2, rows[4].0 as u16)].fg,
        Color::Indexed(1)
    );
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
fn newlines_grow_the_editor_immediately_without_hiding_previous_text() {
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

    for key in [
        KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT),
        KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT),
        KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL),
    ] {
        let mut app = app();
        let (commands, _) = tokio::sync::mpsc::channel(8);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        app.editor.insert_str("first line");
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
        let original_height = app.message_area.height;
        assert!(
            screen(&terminal)
                .lines()
                .nth(19)
                .unwrap()
                .contains("first line")
        );

        for count in 1..=3 {
            app.handle(Event::Key(key), &commands);
            terminal
                .draw(|frame| render::render(frame, &mut app))
                .unwrap();
            assert_eq!(app.message_area.height, original_height - count);
            assert!(
                screen(&terminal)
                    .lines()
                    .nth(usize::from(19 - count))
                    .unwrap()
                    .contains("first line")
            );
            terminal.backend_mut().assert_cursor_position((2, 19));
        }

        app.handle(
            Event::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)),
            &commands,
        );
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
        assert_eq!(app.message_area.height, original_height - 3);
        assert!(
            screen(&terminal)
                .lines()
                .nth(16)
                .unwrap()
                .contains("first line")
        );
        assert_eq!(terminal.backend().buffer()[(2, 19)].symbol(), "x");
        terminal.backend_mut().assert_cursor_position((3, 19));

        for _ in 0..4 {
            app.handle(
                Event::Key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE)),
                &commands,
            );
            terminal
                .draw(|frame| render::render(frame, &mut app))
                .unwrap();
            assert!(screen(&terminal).contains("first line"));
        }
        assert_eq!(app.message_area.height, original_height);
        assert_eq!(app.editor.lines(), &["first line"]);
        terminal.backend_mut().assert_cursor_position((12, 19));
    }
}

#[test]
fn closing_wide_parenthesis_grows_the_editor_on_soft_wrap() {
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

    let mut app = app();
    let (commands, _) = tokio::sync::mpsc::channel(8);
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    let prefix = "为配置文件增加模型默认 thinking level 的选项（~/.config/sparrow/config.json";
    app.editor.insert_str(prefix);
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let original_height = app.message_area.height;
    assert!(screen(&terminal).lines().nth(19).unwrap().contains(prefix));
    terminal.backend_mut().assert_cursor_position((77, 19));

    app.handle(
        Event::Key(KeyEvent::new(KeyCode::Char('）'), KeyModifiers::NONE)),
        &commands,
    );
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert_eq!(app.message_area.height, original_height - 1);
    assert!(screen(&terminal).lines().nth(18).unwrap().contains(prefix));
    assert_eq!(terminal.backend().buffer()[(2, 19)].symbol(), "）");
    terminal.backend_mut().assert_cursor_position((4, 19));

    terminal.backend_mut().resize(84, 24);
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert_eq!(app.message_area.height, original_height);
    assert!(
        screen(&terminal)
            .lines()
            .nth(19)
            .unwrap()
            .contains(&format!("{prefix}）"))
    );

    terminal.backend_mut().resize(80, 24);
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert_eq!(app.message_area.height, original_height - 1);
    assert!(screen(&terminal).lines().nth(18).unwrap().contains(prefix));
    terminal.backend_mut().assert_cursor_position((4, 19));

    app.handle(
        Event::Key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE)),
        &commands,
    );
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert_eq!(app.message_area.height, original_height);
    assert!(screen(&terminal).lines().nth(19).unwrap().contains(prefix));
    terminal.backend_mut().assert_cursor_position((77, 19));
}

#[test]
fn newline_after_wrapped_input_preserves_all_rows() {
    let mut app = app();
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    app.editor.insert_str("X".repeat(80));
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let original_height = app.message_area.height;

    app.editor.insert_newline();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert_eq!(app.message_area.height, original_height - 1);
    for x in 2..78 {
        assert_eq!(terminal.backend().buffer()[(x, 17)].symbol(), "X");
    }
    for x in 2..6 {
        assert_eq!(terminal.backend().buffer()[(x, 18)].symbol(), "X");
    }
    terminal.backend_mut().assert_cursor_position((2, 19));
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
            .contains("+ Thought · 0.1s")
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
    // The new session keeps the top rows for the wordmark, above the transcript.
    assert_eq!(
        app.message_area.height,
        18 - super::logo::height(true, 80, 18)
    );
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
fn collapsed_pastes_show_a_marker_on_a_single_editor_row() {
    let mut app = app();
    let pasted = (0..12)
        .map(|line| format!("line {line}"))
        .collect::<Vec<_>>()
        .join("\n");
    app.request_clipboard_paste();
    app.finish_clipboard_paste(Ok(super::paste::Paste::Text(pasted)));
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let text = screen(&terminal);
    assert!(text.contains("[paste #1 +12 lines]"));
    assert!(!text.contains("line 11"));
    // The marker keeps the editor one row high instead of growing it by the pasted lines.
    assert_eq!(
        app.message_area.height,
        18 - super::logo::height(true, 80, 18)
    );
}

#[test]
fn sessions_are_fullscreen_and_hide_editor_without_losing_the_draft() {
    let mut app = app();
    app.editor.insert_str("Private draft");
    app.screen = Screen::Sessions {
        entries: vec![],
        selected: 0,
        loading: false,
    };
    let mut terminal = Terminal::new(TestBackend::new(80, 30)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let text = screen(&terminal);
    assert!(text.contains("Sessions") && text.contains("Esc: return"));
    assert!(!text.contains("Private draft") && !text.contains("/core/project"));
    assert!(!terminal.backend().cursor_visible());
    assert_eq!(app.editor.lines().join("\n"), "Private draft");
}
#[test]
fn markdown_updates_in_place_while_thinking_stays_collapsed() {
    let mut app = app();
    app.state.items = vec![
        item("thinking", &"Thought content\n".repeat(100)),
        item("assistant", "# Header\n\n```rust\nlet value = 1;"),
    ];
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(screen(&terminal).contains("+ Thought · 0.1s"));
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
fn tool_headers_show_spinner_and_hide_unfinished_output() {
    let mut app = app();
    app.state.items = vec![serde_json::from_value(json!({ "kind":"toolCall", "text":"", "toolName":"bash", "command":"date", "output":"line\n".repeat(100), "status":"error" })).unwrap()];
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(screen(&terminal).contains("$ Bash date"));
    assert!(!screen(&terminal).contains("line"));
    assert!(!screen(&terminal).contains('×'));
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
    assert!(screen(&terminal).contains("Bash date"));
    assert!(!screen(&terminal).contains("$ Bash"));
    assert!(!screen(&terminal).contains("Running for"));
    assert!(
        ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"]
            .contains(&terminal.backend().buffer()[(2, 0)].symbol())
    );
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
