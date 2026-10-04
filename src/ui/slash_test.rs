use super::{Action, App, Command, Screen, Update, render, render_test::app};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend};
use tokio::sync::mpsc;

fn press(app: &mut App, tx: &mpsc::Sender<Command>, code: KeyCode) {
    assert!(!app.handle(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)), tx));
}

fn screen(terminal: &Terminal<TestBackend>) -> String {
    terminal
        .backend()
        .buffer()
        .content
        .chunks(usize::from(terminal.backend().buffer().area.width))
        .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

fn draw(app: &mut App) -> Terminal<TestBackend> {
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|frame| render::render(frame, app)).unwrap();
    terminal
}

/// The menu paints its edge and entries inside its own popup. The wordmark of a fresh session
/// also draws half blocks, so only the popup rows can say whether the menu is on screen.
fn menu_shown(app: &mut App) -> bool {
    let terminal = draw(app);
    let popup = super::slash::popup(app);
    !popup.is_empty()
        && (popup.x..popup.right())
            .any(|x| terminal.backend().buffer()[(x, popup.y)].symbol() != " ")
}

#[test]
fn slash_menu_is_above_input_filters_by_prefix_and_preserves_cursor() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    press(&mut app, &tx, KeyCode::Char('/'));
    let mut terminal = draw(&mut app);
    let text = screen(&terminal);
    for name in [
        "/new",
        "/compact",
        "/reload",
        "/mcp",
        "/resume",
        "/help",
        "/worktree",
    ] {
        assert!(text.contains(name));
    }
    let menu = super::slash::popup(&app);
    let names = text
        .lines()
        .skip(usize::from(menu.y + 1))
        .take(usize::from(menu.height - 1))
        .map(|line| line.split_whitespace().next().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        [
            "/compact",
            "/help",
            "/mcp",
            "/new",
            "/reload",
            "/resume",
            "/worktree"
        ]
    );
    let menu_row = text.lines().position(|line| line.contains("/new")).unwrap();
    // The wordmark of a new session keeps its own rows above the menu and the input.
    assert_eq!(
        app.message_area.height,
        18 - super::logo::height(true, 80, 18)
    );
    assert!(menu_row >= usize::from(super::logo::HEIGHT));
    assert!(menu_row < usize::from(app.message_area.bottom()));
    assert!(menu_row > usize::from(super::slash::popup(&app).y));
    assert!(text.lines().nth(19).unwrap().trim() == "/");
    terminal.backend_mut().assert_cursor_position((3, 19));
    assert!(menu_row < 19);
    assert!(rx.try_recv().is_err());
    press(&mut app, &tx, KeyCode::Char('r'));
    let text = screen(&draw(&mut app));
    assert!(text.contains("/reload") && text.contains("/resume"));
    assert!(text.find("/reload").unwrap() < text.find("/resume").unwrap());
    assert!(!text.contains("/new") && !text.contains("/compact") && !text.contains("/mcp"));
    press(&mut app, &tx, KeyCode::Char('x'));
    assert!(!menu_shown(&mut app));
    press(&mut app, &tx, KeyCode::Backspace);
    assert!(screen(&draw(&mut app)).contains("/reload"));
}

#[test]
fn arrows_wrap_tab_completes_without_sending_and_enter_executes_selection() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.editor.insert_str("/");
    press(&mut app, &tx, KeyCode::Up); // Wrap to /worktree, then navigate to /reload.
    press(&mut app, &tx, KeyCode::Up);
    press(&mut app, &tx, KeyCode::Up);
    press(&mut app, &tx, KeyCode::Tab);
    assert_eq!(app.editor.lines(), &["/reload"]);
    assert!(rx.try_recv().is_err());
    assert!(!menu_shown(&mut app));
    press(&mut app, &tx, KeyCode::Enter);
    assert!(matches!(rx.try_recv().unwrap(), Command::Reload));
    app.update(Update::Applied(Action::Reload, app.state.clone()));
    app.editor.insert_str("/");
    press(&mut app, &tx, KeyCode::Down);
    press(&mut app, &tx, KeyCode::Up);
    press(&mut app, &tx, KeyCode::Enter);
    assert!(matches!(rx.try_recv().unwrap(), Command::Compact));
    assert_eq!(app.editor.lines(), &["/compact"]);
    assert!(app.pending_prompt);
    press(&mut app, &tx, KeyCode::Enter);
    assert!(rx.try_recv().is_err());
}

#[test]
fn prefix_selection_routes_all_supported_commands_and_clears_only_on_acknowledgement() {
    for (prefix, action) in [
        ("/n", Action::Session),
        ("/c", Action::Compact),
        ("/r", Action::Reload),
    ] {
        let (tx, mut rx) = mpsc::channel(8);
        let mut app = app();
        app.editor.insert_str(prefix);
        press(&mut app, &tx, KeyCode::Enter);
        let sent = rx.try_recv().unwrap();
        assert!(matches!(
            (action, sent),
            (Action::Session, Command::NewSession)
                | (Action::Compact, Command::Compact)
                | (Action::Reload, Command::Reload)
        ));
        assert!(app.input_pending());
        let draft = app.editor.lines().join("\n");
        app.update(Update::Error(Some(action), "rejected".into()));
        assert_eq!(app.editor.lines().join("\n"), draft);
        press(&mut app, &tx, KeyCode::Enter);
        rx.try_recv().unwrap();
        app.update(Update::Applied(action, app.state.clone()));
        assert_eq!(app.editor.lines(), &[""]);
    }
}

#[test]
fn escape_closes_menu_without_losing_input_and_editing_reopens_it() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.editor.insert_str("/");
    press(&mut app, &tx, KeyCode::Esc);
    assert_eq!(app.editor.lines(), &["/"]);
    assert!(rx.try_recv().is_err());
    assert!(!menu_shown(&mut app));
    press(&mut app, &tx, KeyCode::Char('n'));
    assert!(screen(&draw(&mut app)).contains("/new"));
    app.state.busy = true;
    press(&mut app, &tx, KeyCode::Esc);
    assert!(rx.try_recv().is_err());
    assert_eq!(app.editor.lines(), &["/n"]);
    assert!(!menu_shown(&mut app));
    press(&mut app, &tx, KeyCode::Esc);
    assert!(matches!(rx.try_recv().unwrap(), Command::Cancel));
}

#[test]
fn escape_prioritizes_the_open_menu_over_cancelling_generation() {
    for text in ["/", "/n", "/r"] {
        let (tx, mut rx) = mpsc::channel(8);
        let mut app = app();
        app.state.busy = true;
        app.editor.insert_str(text);
        assert!(menu_shown(&mut app));
        press(&mut app, &tx, KeyCode::Esc);
        assert!(rx.try_recv().is_err());
        assert!(app.state.busy);
        assert_eq!(app.editor.lines(), &[text]);
        assert!(app.diagnostics.is_empty());
        assert!(!menu_shown(&mut app));
        // Streaming updates must not reopen a dismissed menu.
        app.update(Update::State(app.state.clone()));
        assert!(!menu_shown(&mut app));
        press(&mut app, &tx, KeyCode::Esc);
        assert!(matches!(rx.try_recv().unwrap(), Command::Cancel));
    }
}

#[test]
fn escape_still_cancels_generation_when_there_are_no_command_candidates() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.state.busy = true;
    app.editor.insert_str("/unknown");
    assert!(!menu_shown(&mut app));
    press(&mut app, &tx, KeyCode::Esc);
    assert!(matches!(rx.try_recv().unwrap(), Command::Cancel));
    assert_eq!(app.editor.lines(), &["/unknown"]);
}

#[test]
fn menu_is_hidden_for_plain_text_arguments_multiline_overlays_and_pending_input() {
    for text in ["hello /", "/compact later", "/new\n", " /new", "/unknown"] {
        let mut app = app();
        app.editor.insert_str(text);
        assert!(!menu_shown(&mut app), "{text:?}");
    }
    let mut app = app();
    app.editor.insert_str("/");
    app.pending_prompt = true;
    assert!(!menu_shown(&mut app));
    app.pending_prompt = false;
    app.screen = Screen::Sessions {
        entries: vec![],
        selected: 0,
        loading: false,
    };
    assert!(!menu_shown(&mut app));
    app.screen = Screen::Conversation;
    app.state.permission_request = Some(
        serde_json::from_value(serde_json::json!({
            "id": "test", "tool": "bash", "input": "pwd", "rules": []
        }))
        .unwrap(),
    );
    assert!(!menu_shown(&mut app));
}

#[test]
fn filtering_resets_selection_and_modified_enter_still_inserts_newline() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.editor.insert_str("/");
    press(&mut app, &tx, KeyCode::Up);
    press(&mut app, &tx, KeyCode::Char('n'));
    press(&mut app, &tx, KeyCode::Tab);
    assert_eq!(app.editor.lines(), &["/new"]);
    app.handle(
        Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT)),
        &tx,
    );
    assert_eq!(app.editor.lines().join("\n"), "/new\n");
    assert!(rx.try_recv().is_err());
}

#[test]
fn menu_has_no_hint_footer_and_selection_uses_light_gray_with_dark_text() {
    let (tx, _rx) = mpsc::channel(8);
    let mut app = app();
    app.editor.insert_str("/");
    for selected in 0..7 {
        let terminal = draw(&mut app);
        let text = screen(&terminal);
        assert!(!text.contains("Tab complete"));
        assert!(!text.contains("Enter run"));
        assert!(!text.contains("Esc close"));
        let menu = app.slash.area(ratatui::layout::Rect::new(0, 0, 80, 18));
        assert_eq!(menu.height, 8); // A half-block edge and seven commands, no footer.
        assert_eq!(menu.bottom(), app.message_area.bottom());
        assert!(text.lines().nth(17).unwrap().contains("/worktree"));
        let buffer = terminal.backend().buffer();
        for index in 0..7 {
            for x in 0..80 {
                let cell = &buffer[(x, menu.y + 1 + index)];
                if index == selected {
                    assert_eq!(cell.bg, ratatui::style::Color::Rgb(224, 224, 224));
                    assert_eq!(cell.fg, ratatui::style::Color::Rgb(32, 32, 32));
                } else {
                    assert_eq!(cell.bg, super::theme::Theme::panel().bg.unwrap());
                }
            }
        }
        press(&mut app, &tx, KeyCode::Down);
    }
}

fn mouse(
    app: &mut App,
    tx: &mpsc::Sender<Command>,
    kind: crossterm::event::MouseEventKind,
    x: u16,
    y: u16,
) {
    assert!(!app.handle(
        Event::Mouse(crossterm::event::MouseEvent {
            kind,
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        }),
        tx
    ));
}

fn long_message() -> crate::protocol::ConversationItem {
    let lines = (0..80)
        .map(|index| format!("row{index:03} {}", "X".repeat(60)))
        .collect::<Vec<_>>()
        .join("\n");
    serde_json::from_value(
        serde_json::json!({"kind": "assistant", "text": format!("```\n{lines}\n```")}),
    )
    .unwrap()
}

#[test]
fn menu_floats_over_messages_without_changing_viewport_height_or_scroll_anchor() {
    let (tx, _rx) = mpsc::channel(8);
    let mut app = app();
    app.state.busy = true;
    app.state.items = vec![long_message()];
    app.editor.insert_str("/");
    press(&mut app, &tx, KeyCode::Esc);
    draw(&mut app);
    app.scroll_from_bottom = 17;
    let baseline = draw(&mut app).backend().buffer().clone();
    let viewport = app.message_area;
    assert_eq!(app.scroll_from_bottom, 17);
    press(&mut app, &tx, KeyCode::Char('r'));
    let terminal = draw(&mut app);
    let menu = super::slash::popup(&app);
    assert_eq!(app.message_area, viewport);
    assert_eq!(app.scroll_from_bottom, 17);
    assert_eq!(menu.bottom(), viewport.bottom());
    for y in viewport.y..menu.y {
        for x in viewport.x..viewport.right() {
            assert_eq!(terminal.backend().buffer()[(x, y)], baseline[(x, y)]);
        }
    }
    for y in menu.y + 1..menu.bottom() {
        assert!(baseline[(60, y)].symbol() == "X");
        assert_eq!(terminal.backend().buffer()[(60, y)].symbol(), " ");
    }
    press(&mut app, &tx, KeyCode::Esc);
    let terminal = draw(&mut app);
    assert_eq!(app.message_area, viewport);
    assert_eq!(app.scroll_from_bottom, 17);
    for y in viewport.y..viewport.bottom() {
        for x in viewport.x..viewport.right() {
            assert_eq!(terminal.backend().buffer()[(x, y)], baseline[(x, y)]);
        }
    }
}

#[test]
fn menu_blocks_mouse_actions_on_covered_messages() {
    use crossterm::event::{MouseButton, MouseEventKind};
    let (tx, _rx) = mpsc::channel(8);
    let mut app = app();
    app.state.items = vec![
        long_message(),
        serde_json::from_value(serde_json::json!({
            "kind": "thinking", "text": "Hidden thought content"
        }))
        .unwrap(),
    ];
    app.editor.insert_str("/");
    press(&mut app, &tx, KeyCode::Esc);
    let baseline = screen(&draw(&mut app));
    let thought_row = baseline
        .lines()
        .position(|line| line.contains("+ Thought"))
        .unwrap() as u16;
    press(&mut app, &tx, KeyCode::Char('r'));
    draw(&mut app);
    let menu = super::slash::popup(&app);
    assert!(menu.contains((3, thought_row).into()));
    mouse(
        &mut app,
        &tx,
        MouseEventKind::Down(MouseButton::Left),
        3,
        thought_row,
    );
    mouse(
        &mut app,
        &tx,
        MouseEventKind::Drag(MouseButton::Left),
        10,
        thought_row,
    );
    assert!(app.selection.frozen().is_none());
    mouse(
        &mut app,
        &tx,
        MouseEventKind::Up(MouseButton::Left),
        10,
        thought_row,
    );
    assert!(app.clipboard.is_none());
    let scroll = app.scroll_from_bottom;
    mouse(&mut app, &tx, MouseEventKind::ScrollUp, 3, thought_row);
    assert_eq!(app.scroll_from_bottom, scroll);
    press(&mut app, &tx, KeyCode::Esc);
    let text = screen(&draw(&mut app));
    assert!(text.contains("+ Thought"));
    assert!(!text.contains("Hidden thought content"));
}

#[test]
fn drag_selection_cannot_highlight_or_copy_the_popup_or_reveal_messages_behind_it() {
    use crossterm::event::{MouseButton, MouseEventKind};
    let (tx, _rx) = mpsc::channel(8);
    let mut app = app();
    app.state.items = vec![long_message()];
    app.editor.insert_str("/");
    let baseline = draw(&mut app).backend().buffer().clone();
    let menu = super::slash::popup(&app);
    mouse(&mut app, &tx, MouseEventKind::Down(MouseButton::Left), 2, 0);
    mouse(
        &mut app,
        &tx,
        MouseEventKind::Drag(MouseButton::Left),
        20,
        menu.bottom() - 1,
    );
    assert!(app.selection.is_dragging());
    let terminal = draw(&mut app);
    for y in menu.y..menu.bottom() {
        for x in menu.x..menu.right() {
            assert_eq!(terminal.backend().buffer()[(x, y)], baseline[(x, y)]);
        }
    }
    mouse(
        &mut app,
        &tx,
        MouseEventKind::Up(MouseButton::Left),
        20,
        menu.bottom() - 1,
    );
    let copied = app.clipboard.take().unwrap();
    assert!(copied.contains("row"));
    assert!(!copied.contains("/new") && !copied.contains("Resume a saved session"));
    assert!(!copied.contains('▄'));
}

#[test]
fn menu_top_padding_uses_lower_half_blocks_without_covering_rows_in_tiny_windows() {
    let mut app = app();
    app.editor.insert_str("/");
    super::slash::sync(&mut app);
    for width in [1, 5, 80] {
        for height in 1..=5 {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| app.slash.draw(frame, frame.area()))
                .unwrap();
            let buffer = terminal.backend().buffer();
            if height > 1 {
                for x in 0..width {
                    let cell = &buffer[(x, 0)];
                    assert_eq!(cell.symbol(), "▄");
                    assert_eq!(cell.fg, super::theme::Theme::panel().bg.unwrap());
                    assert_eq!(cell.bg, super::theme::Theme::text().bg.unwrap());
                }
                if width == 80 {
                    assert!(
                        screen(&terminal)
                            .lines()
                            .nth(1)
                            .unwrap()
                            .contains("/compact")
                    );
                }
            } else {
                assert!(!screen(&terminal).contains('▄'));
                if width == 80 {
                    assert!(
                        screen(&terminal)
                            .lines()
                            .next()
                            .unwrap()
                            .contains("/compact")
                    );
                }
            }
        }
    }
}

#[test]
fn menu_layout_handles_tiny_terminals_and_scrolls_selection_into_view() {
    let (tx, _rx) = mpsc::channel(8);
    for width in [1, 5, 20, 80] {
        for height in 1..=12 {
            let mut app = app();
            app.editor.insert_str("/");
            press(&mut app, &tx, KeyCode::Up);
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| render::render(frame, &mut app))
                .unwrap();
            if width == 80 && height == 9 {
                assert!(screen(&terminal).contains("/worktree"));
                assert!(!screen(&terminal).contains("/new"));
                assert!(screen(&terminal).contains("/resume"));
            }
        }
    }
}

#[test]
fn menu_shortcuts_are_right_aligned_and_do_not_overlap_commands_in_narrow_windows() {
    for width in [12, 18, 19, 20, 80] {
        let mut app = app();
        app.editor.insert_str("/");
        let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
        let text = screen(&terminal);
        for (name, shortcut) in [("/mcp", "Ctrl+`"), ("/resume", "Ctrl+R")] {
            let row = text
                .lines()
                .find(|line| line.trim_start().starts_with(name))
                .unwrap();
            if usize::from(width.saturating_sub(4)) >= name.len() + 2 + shortcut.len() {
                assert!(row.ends_with(&format!("{shortcut}  ")), "{row:?}");
            } else {
                assert!(!row.contains("Ctrl"), "{row:?}");
            }
            assert_eq!(row.chars().count(), usize::from(width));
        }
        for name in ["/new", "/compact", "/reload", "/help"] {
            let row = text
                .lines()
                .find(|line| line.trim_start().starts_with(name))
                .unwrap();
            assert!(!row.contains("Ctrl"));
        }
    }
}

#[test]
fn ui_commands_open_overlays_without_submitting_prompts_even_while_generating() {
    for busy in [false, true] {
        for (text, mcp) in [
            ("/mcp", true),
            (" /mcp ", true),
            ("/m", true),
            ("/resume", false),
            (" /resume ", false),
            ("/res", false),
        ] {
            let (tx, mut rx) = mpsc::channel(8);
            let mut app = app();
            app.state.busy = busy;
            let session_id = app.state.session_id.clone();
            app.scroll_from_bottom = 7;
            app.editor.insert_str(text);
            press(&mut app, &tx, KeyCode::Enter);
            if mcp {
                assert!(matches!(app.screen, Screen::Mcp { .. }));
            } else {
                assert!(matches!(rx.try_recv().unwrap(), Command::ListSessions));
                assert!(matches!(app.screen, Screen::Sessions { loading: true, .. }));
                app.update(Update::Sessions(vec![]));
                assert!(matches!(
                    app.screen,
                    Screen::Sessions { loading: false, .. }
                ));
            }
            assert!(rx.try_recv().is_err());
            assert!(!app.input_pending());
            assert_eq!(app.state.session_id, session_id);
            assert_eq!(app.scroll_from_bottom, 7);
            assert_eq!(app.editor.lines(), &[""]);
            assert!(app.diagnostics.is_empty());
            press(&mut app, &tx, KeyCode::Esc);
            assert!(matches!(app.screen, Screen::Conversation));
            assert_eq!(app.editor.lines(), &[""]);
        }
    }
}

#[test]
fn ui_commands_do_not_open_overlays_while_input_acknowledgements_are_pending() {
    for text in ["/mcp", "/resume"] {
        for pending in 0..3 {
            let (tx, mut rx) = mpsc::channel(8);
            let mut app = app();
            app.editor.insert_str(text);
            match pending {
                0 => app.pending_prompt = true,
                1 => app.pending_reload = true,
                _ => app.clipboard_paste_pending = true,
            }
            press(&mut app, &tx, KeyCode::Enter);
            assert!(matches!(app.screen, Screen::Conversation));
            assert!(rx.try_recv().is_err());
            assert_eq!(app.editor.lines(), &[text]);
        }
    }
}

#[test]
fn resume_preserves_input_if_the_command_queue_is_full_and_can_be_retried() {
    let (tx, mut rx) = mpsc::channel(1);
    tx.try_send(Command::CycleModel).unwrap();
    let mut app = app();
    app.editor.insert_str("/resume");
    press(&mut app, &tx, KeyCode::Enter);
    assert!(matches!(app.screen, Screen::Conversation));
    assert_eq!(app.editor.lines(), &["/resume"]);
    assert!(!app.input_pending());
    assert!(
        app.diagnostics
            .last()
            .unwrap()
            .item
            .text
            .contains("Cannot send command")
    );
    assert!(matches!(rx.try_recv().unwrap(), Command::CycleModel));
    press(&mut app, &tx, KeyCode::Enter);
    assert!(matches!(rx.try_recv().unwrap(), Command::ListSessions));
    assert!(matches!(app.screen, Screen::Sessions { loading: true, .. }));
    assert_eq!(app.editor.lines(), &[""]);
}

#[test]
fn acknowledgements_reset_dismissed_menu_even_before_the_next_frame() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.editor.insert_str("/new");
    press(&mut app, &tx, KeyCode::Enter);
    assert!(matches!(rx.try_recv().unwrap(), Command::NewSession));
    app.update(Update::Applied(Action::Session, app.state.clone()));
    app.handle(Event::Paste("/new".into()), &tx);
    assert!(menu_shown(&mut app));
    press(&mut app, &tx, KeyCode::Left);
    assert!(!menu_shown(&mut app));
    press(&mut app, &tx, KeyCode::Right);
    assert!(menu_shown(&mut app));
}

#[test]
fn closing_menu_allows_literal_slash_input_and_does_not_hijack_history() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.state.items = vec![
        serde_json::from_value(serde_json::json!({
            "kind": "user", "text": "previous message"
        }))
        .unwrap(),
    ];
    app.handle(Event::Paste("/".into()), &tx);
    press(&mut app, &tx, KeyCode::Down);
    assert_eq!(app.editor.lines(), &["/"]);
    press(&mut app, &tx, KeyCode::Esc);
    press(&mut app, &tx, KeyCode::Enter);
    assert!(matches!(rx.try_recv().unwrap(), Command::Prompt(text) if text == "/"));
    app.update(Update::Applied(Action::Prompt, app.state.clone()));
    press(&mut app, &tx, KeyCode::Up);
    assert_eq!(app.editor.lines(), &["previous message"]);
}

#[test]
fn directory_shows_branch_and_clears_it_when_cwd_changes() {
    let mut app = app();
    app.git_branch = Some("feature/menu".into());
    assert!(screen(&draw(&mut app)).contains("/core/project (feature/menu)"));
    let mut state = app.state.clone();
    state.cwd = "/another/project".into();
    app.update(Update::State(state));
    assert!(app.git_branch.is_none());
    let text = screen(&draw(&mut app));
    assert!(text.contains("/another/project"));
    assert!(!text.contains("feature/menu"));
}
