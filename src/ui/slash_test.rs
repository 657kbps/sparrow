use super::{
    Action, App, Command, Screen, Update, render,
    render_test::{app, edge_symbol},
};
use crate::protocol::PromptCommand;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend};
use std::collections::HashSet;
use tokio::sync::mpsc;

fn press(app: &mut App, tx: &mpsc::Sender<Command>, code: KeyCode) {
    assert!(!app.handle(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)), tx));
}

/// Settle the double-tap window so a lone Esc press runs its deferred abort.
fn settle(app: &mut App, tx: &mpsc::Sender<Command>) {
    app.tick(std::time::Instant::now() + super::rewind::TAP_WINDOW, tx);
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
        && (popup.y..popup.bottom()).any(|y| {
            (popup.x..popup.right()).any(|x| terminal.backend().buffer()[(x, y)].symbol() != " ")
        })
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
        "/copy",
        "/reload",
        "/mcp",
        "/resume",
        "/rewind",
        "/help",
        "/full-access",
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
            "/copy",
            "/full-access",
            "/help",
            "/login",
            "/mcp",
            "/new",
            "/reload",
            "/resume",
            "/rewind"
        ]
    );
    let menu_row = text.lines().position(|line| line.contains("/new")).unwrap();
    assert_eq!(app.message_area.height, 18);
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
    press(&mut app, &tx, KeyCode::Up); // Wrap to /worktree, then walk to /reload.
    press(&mut app, &tx, KeyCode::Up); // /tasks
    press(&mut app, &tx, KeyCode::Up);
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
fn paging_moves_the_selection_and_spares_the_message_list() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.state.items = vec![long_message()];
    app.editor.insert_str("/");
    draw(&mut app);
    // Ten commands fit; the last page moves the viewport one row, preserving
    // the selection's screen row instead of jumping to the last command.
    press(&mut app, &tx, KeyCode::PageDown);
    assert_eq!(app.scroll_from_bottom, 0);
    press(&mut app, &tx, KeyCode::Tab);
    assert_eq!(app.editor.lines(), &["/full-access"]);
    assert!(rx.try_recv().is_err());
    // Without a candidate menu the keys scroll the message list again.
    press(&mut app, &tx, KeyCode::PageUp);
    assert_eq!(app.scroll_from_bottom, usize::from(super::SCROLL_LINES));
}

#[test]
fn enter_on_worktree_selection_completes_the_name_but_never_sends_it_empty() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    press(&mut app, &tx, KeyCode::Char('/'));
    press(&mut app, &tx, KeyCode::Char('w'));
    press(&mut app, &tx, KeyCode::Enter);
    // Selecting /worktree behaves like Tab: the command needs trailing input,
    // so the menu fills the name and lets the user type the arguments.
    assert_eq!(app.editor.lines(), &["/worktree"]);
    assert!(rx.try_recv().is_err());
    assert!(!menu_shown(&mut app));
    app.editor.insert_str(" fix the bug");
    press(&mut app, &tx, KeyCode::Enter);
    assert!(
        matches!(rx.try_recv().unwrap(), Command::Prompt(text) if text == "/worktree fix the bug")
    );
}

#[test]
fn typed_worktree_lines_still_submit_directly() {
    for text in ["/worktree", "/worktree fix the bug", "/worktrees"] {
        let (tx, mut rx) = mpsc::channel(8);
        let mut app = app();
        app.editor.insert_str(text);
        press(&mut app, &tx, KeyCode::Enter);
        assert!(
            matches!(rx.try_recv().unwrap(), Command::Prompt(sent) if sent == text),
            "{text:?}"
        );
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
    settle(&mut app, &tx);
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
        settle(&mut app, &tx);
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
    settle(&mut app, &tx);
    assert!(matches!(rx.try_recv().unwrap(), Command::Cancel));
    assert_eq!(app.editor.lines(), &["/unknown"]);
}

#[test]
fn full_access_command_toggles_locally_even_while_busy_without_queueing_or_reaching_the_model() {
    for busy in [false, true] {
        let (tx, mut rx) = mpsc::channel(8);
        let mut app = app();
        app.state.busy = busy;
        app.editor.insert_str("/full-access");
        press(&mut app, &tx, KeyCode::Enter);
        assert!(matches!(rx.try_recv().unwrap(), Command::ToggleFullAccess));
        assert!(app.editor.lines().join("\n").is_empty());
        assert!(app.queue.messages.is_empty());
        assert!(!app.pending_prompt);
    }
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
        scroll: 0,
        rows: 0,
    };
    assert!(!menu_shown(&mut app));
    app.screen = Screen::Conversation;
    app.state.permission_request = Some(
        serde_json::from_value(serde_json::json!({
            "id": "test", "tool": "bash", "input": "pwd"
        }))
        .unwrap(),
    );
    assert!(!menu_shown(&mut app));
}

#[test]
fn filtering_resets_selection_and_shift_enter_still_inserts_newline() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.editor.insert_str("/");
    press(&mut app, &tx, KeyCode::Up);
    press(&mut app, &tx, KeyCode::Char('n'));
    press(&mut app, &tx, KeyCode::Tab);
    assert_eq!(app.editor.lines(), &["/new"]);
    app.handle(
        Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT)),
        &tx,
    );
    assert_eq!(app.editor.lines().join("\n"), "/new\n");
    assert!(rx.try_recv().is_err());
}

#[test]
fn menu_has_no_hint_footer_and_selection_uses_adaptive_highlight() {
    let (tx, _rx) = mpsc::channel(8);
    let mut app = app();
    app.editor.insert_str("/");
    for selected in 0..super::slash::COMMANDS.len() as u16 {
        let terminal = draw(&mut app);
        let text = screen(&terminal);
        assert!(!text.contains("Tab complete"));
        assert!(!text.contains("Enter run"));
        assert!(!text.contains("Esc close"));
        let menu = app.slash.area(ratatui::layout::Rect::new(0, 0, 80, 18));
        let rows = super::slash::COMMANDS
            .len()
            .min(super::candidate_menu::MAX_ROWS) as u16;
        assert_eq!(menu.height, 1 + rows); // A half-block edge and visible commands, no footer.
        assert_eq!(menu.bottom(), app.message_area.bottom());
        assert!(text.lines().nth(17).unwrap().trim_start().starts_with('/'));
        let buffer = terminal.backend().buffer();
        for index in 0..rows {
            for x in 0..80 {
                let cell = &buffer[(x, menu.y + 1 + index)];
                if index == selected.min(rows - 1) {
                    let style = super::theme::Theme::selected();
                    assert_eq!(cell.bg, style.bg.unwrap());
                    assert_eq!(cell.fg, style.fg.unwrap());
                    assert!(cell.modifier.contains(style.add_modifier));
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
    press(&mut app, &tx, KeyCode::Backspace);
    press(&mut app, &tx, KeyCode::Char('/'));
    let terminal = draw(&mut app);
    let menu = super::slash::popup(&app);
    assert_eq!(app.message_area, viewport);
    assert_eq!(app.scroll_from_bottom, 17);
    // The popup ends at the input panel and covers the working band below the
    // viewport on its own layer instead of stacking above it.
    assert_eq!(menu.bottom(), viewport.bottom() + 2);
    for y in viewport.y..menu.y {
        for x in viewport.x..viewport.right() {
            assert_eq!(terminal.backend().buffer()[(x, y)], baseline[(x, y)]);
        }
    }
    for y in menu.y + 1..viewport.bottom() {
        // A column past every menu description still holds covered message text.
        assert!(baseline[(68, y)].symbol() == "X");
        assert_eq!(terminal.backend().buffer()[(68, y)].symbol(), " ");
    }
    // The working band sits behind the popup's last rows, hidden, not below the menu.
    for y in viewport.bottom()..menu.bottom() {
        assert_eq!(
            terminal.backend().buffer()[(2, y)].bg,
            super::theme::Theme::panel().bg.unwrap()
        );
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
fn menu_overlays_the_working_band_on_a_layer_above_it() {
    use crossterm::event::{MouseButton, MouseEventKind};
    let (tx, _rx) = mpsc::channel(8);
    let mut app = app();
    app.state.busy = true;
    app.state.items = vec![long_message()];
    app.editor.insert_str("queued message");
    press(&mut app, &tx, KeyCode::Enter);
    app.editor.insert_str("/");
    let terminal = draw(&mut app);
    let menu = super::slash::popup(&app);
    let heading = app.queue.heading_area;
    // The popup is glued to the input panel and its rows cover the working band
    // (the sweep and the queue heading) instead of stacking above it.
    assert_eq!(heading.y, app.message_area.bottom());
    assert_eq!(menu.bottom(), app.message_area.bottom() + 2);
    assert!(menu.contains((heading.x, heading.y).into()));
    assert!(!screen(&terminal).contains("message queued"));
    // Clicks on the covered band row belong to the popup layer, not the hidden heading.
    mouse(
        &mut app,
        &tx,
        MouseEventKind::Down(MouseButton::Left),
        heading.x,
        heading.y,
    );
    mouse(
        &mut app,
        &tx,
        MouseEventKind::Up(MouseButton::Left),
        heading.x,
        heading.y,
    );
    assert!(!app.queue.expanded);
    // Dismissing the menu reveals the band and restores its click target.
    press(&mut app, &tx, KeyCode::Esc);
    assert!(screen(&draw(&mut app)).contains("1 queued message"));
    mouse(
        &mut app,
        &tx,
        MouseEventKind::Up(MouseButton::Left),
        heading.x,
        heading.y,
    );
    assert!(app.queue.expanded);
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
                    assert_eq!(cell.symbol(), edge_symbol("▄"));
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
                assert!(screen(&terminal).contains("/tasks"));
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
        let name_width = app.slash.name_width(width);
        for (name, shortcut) in [("/mcp", "Ctrl+`"), ("/resume", "Ctrl+R")] {
            let shown = super::slash::fit_name(name, name_width);
            let row = text
                .lines()
                .find(|line| line.trim_start().starts_with(shown.as_str()))
                .unwrap();
            if usize::from(width.saturating_sub(4)) >= name_width + 2 + shortcut.len() {
                assert!(row.ends_with(&format!("{shortcut}  ")), "{row:?}");
            } else {
                assert!(!row.contains("Ctrl"), "{row:?}");
            }
            assert_eq!(row.chars().count(), usize::from(width));
        }
        for name in ["/new", "/compact", "/reload", "/help"] {
            let shown = super::slash::fit_name(name, name_width);
            let row = text
                .lines()
                .find(|line| line.trim_start().starts_with(shown.as_str()))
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
fn builtin_commands_execute_directly_and_ignore_trailing_input() {
    for text in ["/mcp now", " /mcp now ", "/mcp\nnow"] {
        let (tx, mut rx) = mpsc::channel(8);
        let mut app = app();
        app.editor.insert_str(text);
        press(&mut app, &tx, KeyCode::Enter);
        assert!(matches!(app.screen, Screen::Mcp { .. }), "{text:?}");
        assert!(rx.try_recv().is_err(), "{text:?}");
        assert_eq!(app.editor.lines(), &[""], "{text:?}");
    }
    for text in ["/resume later", " /resume later ", "/resume\nlater"] {
        let (tx, mut rx) = mpsc::channel(8);
        let mut app = app();
        app.editor.insert_str(text);
        press(&mut app, &tx, KeyCode::Enter);
        assert!(
            matches!(rx.try_recv().unwrap(), Command::ListSessions),
            "{text:?}"
        );
        assert!(
            matches!(app.screen, Screen::Sessions { loading: true, .. }),
            "{text:?}"
        );
        assert_eq!(app.editor.lines(), &[""], "{text:?}");
    }
    for text in ["/help me", "/help\nme"] {
        let (tx, mut rx) = mpsc::channel(8);
        let mut app = app();
        app.editor.insert_str(text);
        press(&mut app, &tx, KeyCode::Enter);
        assert!(rx.try_recv().is_err(), "{text:?}");
        assert!(
            super::help::is_help(&app.help.as_ref().unwrap().item),
            "{text:?}"
        );
        assert_eq!(app.editor.lines(), &[""], "{text:?}");
    }
    for text in ["/new session", "/new\nsession"] {
        let (tx, mut rx) = mpsc::channel(8);
        let mut app = app();
        app.editor.insert_str(text);
        press(&mut app, &tx, KeyCode::Enter);
        assert!(
            matches!(rx.try_recv().unwrap(), Command::NewSession),
            "{text:?}"
        );
        assert!(app.input_pending(), "{text:?}");
    }
    for text in ["/compact later", "/compact\nlater", "   /compact 123"] {
        let (tx, mut rx) = mpsc::channel(8);
        let mut app = app();
        app.editor.insert_str(text);
        press(&mut app, &tx, KeyCode::Enter);
        assert!(
            matches!(rx.try_recv().unwrap(), Command::Compact),
            "{text:?}"
        );
        assert!(app.pending_prompt, "{text:?}");
    }
    for text in ["/reload please", "/reload\nplease"] {
        let (tx, mut rx) = mpsc::channel(8);
        let mut app = app();
        app.editor.insert_str(text);
        press(&mut app, &tx, KeyCode::Enter);
        assert!(
            matches!(rx.try_recv().unwrap(), Command::Reload),
            "{text:?}"
        );
        assert!(app.pending_reload, "{text:?}");
    }
}

#[test]
fn lookalike_names_and_template_arguments_still_submit_the_full_text() {
    for text in [
        "/helper",
        "/compactor",
        "/compact-notes",
        "/copycat",
        "/Copy",
        "/reload_files now",
        "/newer",
    ] {
        let (tx, mut rx) = mpsc::channel(8);
        let mut app = app();
        app.editor.insert_str(text);
        press(&mut app, &tx, KeyCode::Enter);
        assert!(
            matches!(rx.try_recv().unwrap(), Command::Prompt(sent) if sent == text),
            "{text:?}"
        );
    }
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.state.prompts = vec![PromptCommand {
        name: "/review".into(),
        description: "Review staged changes".into(),
        argument_hint: Some("[focus]".into()),
    }];
    app.editor.insert_str("/review focus");
    press(&mut app, &tx, KeyCode::Enter);
    assert!(matches!(
        rx.try_recv().unwrap(),
        Command::Prompt(sent) if sent == "/review focus"
    ));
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
    let directory = super::display::path_text("/core/project");
    let first_text = screen(&draw(&mut app));
    let label = format!("{} (feature/menu)", directory.as_ref());
    assert!(first_text.contains(&label));
    let mut state = app.state.clone();
    state.cwd = "/another/project".into();
    app.update(Update::State(state));
    assert!(app.git_branch.is_none());
    let changed = super::display::path_text("/another/project");
    let text = screen(&draw(&mut app));
    assert!(text.contains(changed.as_ref()));
    assert!(!text.contains("feature/menu"));
}

#[test]
fn prompt_templates_join_the_menu_and_complete_like_builtins() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.state.prompts = vec![
        PromptCommand {
            name: "/review".into(),
            description: "Review staged changes".into(),
            argument_hint: Some("[focus]".into()),
        },
        PromptCommand {
            name: "/release".into(),
            description: "Draft release notes".into(),
            argument_hint: None,
        },
    ];
    press(&mut app, &tx, KeyCode::Char('/'));
    // The built-in list fills the ten-row popup, so filter to the templates before
    // checking their rows and relative order.
    press(&mut app, &tx, KeyCode::Char('r'));
    press(&mut app, &tx, KeyCode::Char('e'));
    let text = screen(&draw(&mut app));
    assert!(text.contains("/review"));
    assert!(text.contains("Review staged changes"));
    assert!(text.contains("[focus]"));
    assert!(text.contains("Draft release notes"));
    // Templates sort together with the built-in commands.
    assert!(text.find("/release").unwrap() < text.find("/reload").unwrap());
    assert!(text.find("/resume").unwrap() < text.find("/review").unwrap());
    press(&mut app, &tx, KeyCode::Char('v'));
    press(&mut app, &tx, KeyCode::Tab);
    assert_eq!(app.editor.lines(), &["/review"]);
    assert!(rx.try_recv().is_err());
    press(&mut app, &tx, KeyCode::Enter);
    assert!(matches!(rx.try_recv().unwrap(), Command::Prompt(text) if text == "/review"));
}

#[test]
fn skill_commands_join_the_menu_and_complete_like_builtins() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.state.skills = vec![PromptCommand {
        name: "/skill:pdf-tools".into(),
        description: "Extract PDF text".into(),
        argument_hint: None,
    }];
    press(&mut app, &tx, KeyCode::Char('/'));
    for key in "skill:pdf".chars() {
        press(&mut app, &tx, KeyCode::Char(key));
    }
    let text = screen(&draw(&mut app));
    assert!(text.contains("/skill:pdf-tools"));
    assert!(text.contains("Extract PDF text"));
    press(&mut app, &tx, KeyCode::Tab);
    assert_eq!(app.editor.lines(), &["/skill:pdf-tools"]);
    assert!(rx.try_recv().is_err());
    press(&mut app, &tx, KeyCode::Enter);
    assert!(matches!(rx.try_recv().unwrap(), Command::Prompt(text) if text == "/skill:pdf-tools"));
}

#[test]
fn copy_command_uses_clipboard_without_sending_or_changing_history() {
    for command in ["/copy", "  /copy now", "/cop"] {
        let (tx, mut rx) = mpsc::channel(8);
        let mut app = app();
        app.state.items = serde_json::from_value(serde_json::json!([
            {"kind": "user", "text": "task"},
            {"kind": "assistant", "text": "**完成**\n\n```rust\nfn main() {}\n```\n"},
            {"kind": "notice", "text": "Worked for", "status": "worked"}
        ]))
        .unwrap();
        let original = app.state.items.clone();
        app.editor.insert_str(command);
        press(&mut app, &tx, KeyCode::Enter);
        assert_eq!(app.clipboard.as_deref(), Some(original[1].text.as_str()));
        assert!(app.input_pending());
        assert!(!app.pending_prompt);
        assert!(rx.try_recv().is_err());
        assert_eq!(app.state.items, original);
        assert_eq!(
            app.editor.expanded_text(),
            if command == "/cop" { "/copy" } else { command }
        );
        app.finish_clipboard_copy(Ok(()));
        assert_eq!(app.editor.lines(), &[""]);
        assert!(!app.input_pending());
        assert_eq!(app.notice(std::time::Instant::now()), Some("Copied"));
    }
}

#[test]
fn copy_while_busy_uses_previous_completed_reply_and_preserves_failed_command() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.state.busy = true;
    app.state.items = serde_json::from_value(serde_json::json!([
        {"kind": "user", "text": "first task"},
        {"kind": "assistant", "text": "finished reply"},
        {"kind": "notice", "text": "Worked for", "status": "worked"},
        {"kind": "user", "text": "next task"},
        {"kind": "assistant", "text": "streaming reply"}
    ]))
    .unwrap();
    app.editor.insert_str("/copy");
    press(&mut app, &tx, KeyCode::Enter);
    assert_eq!(app.clipboard.take().as_deref(), Some("finished reply"));
    assert!(app.queue.messages.is_empty());
    assert!(rx.try_recv().is_err());
    app.finish_clipboard_copy(Err(std::io::Error::other("clipboard unavailable")));
    assert_eq!(app.editor.lines(), &["/copy"]);
    assert!(!app.input_pending());
    assert!(
        app.diagnostics
            .last()
            .unwrap()
            .item
            .text
            .contains("clipboard unavailable")
    );
    press(&mut app, &tx, KeyCode::Enter);
    assert_eq!(app.clipboard.as_deref(), Some("finished reply"));
    app.finish_clipboard_copy(Ok(()));
    assert_eq!(app.editor.lines(), &[""]);
}

#[test]
fn copy_without_a_completed_reply_shows_notice_instead_of_submitting() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.editor.insert_str("/copy");
    press(&mut app, &tx, KeyCode::Enter);
    assert!(app.clipboard.is_none());
    assert!(!app.input_pending());
    assert!(rx.try_recv().is_err());
    assert_eq!(
        app.notice(std::time::Instant::now()),
        Some("No completed agent output to copy")
    );
}

#[test]
fn prompt_templates_cannot_shadow_builtin_commands() {
    let builtins: HashSet<&str> = super::slash::COMMANDS
        .iter()
        .map(|entry| entry.name)
        .collect();
    let reserved: HashSet<&str> = crate::core::prompts::RESERVED_COMMANDS
        .iter()
        .copied()
        .collect();
    assert_eq!(builtins, reserved);
}

#[test]
fn descriptions_share_one_column_even_when_template_names_are_long() {
    let mut app = app();
    app.state.prompts = vec![PromptCommand {
        name: "/code-review".into(),
        description: "Review code changes".into(),
        argument_hint: Some("[focus]".into()),
    }];
    app.editor.insert_str("/");
    let text = screen(&draw(&mut app));
    let column = |name: &str, description: &str| {
        let row = text
            .lines()
            .find(|line| line.trim_start().starts_with(name))
            .unwrap();
        let start = row.find(description).unwrap();
        // The description never collides with its command name.
        assert!(start > row.find(name).unwrap() + name.len(), "{row:?}");
        start
    };
    let shared = column("/code-review", "[focus] Review code changes");
    assert_eq!(column("/compact", "Summarize earlier context"), shared);
    assert_eq!(column("/reload", "Reload configuration"), shared);
    // Argument hints lead the description in the same shared column.
    let row = text
        .lines()
        .find(|line| line.contains("/code-review"))
        .unwrap();
    assert!(
        row.trim_end().ends_with("[focus] Review code changes"),
        "{row:?}"
    );
}

#[test]
fn long_command_names_truncate_with_an_ellipsis_at_half_the_terminal() {
    let mut app = app();
    app.state.prompts = vec![PromptCommand {
        name: "/code-review".into(),
        description: "Review code changes".into(),
        argument_hint: None,
    }];
    app.editor.insert_str("/");
    super::slash::sync(&mut app);
    // The name column caps at half the terminal and never drops below five.
    assert_eq!(app.slash.name_width(20), 10);
    assert_eq!(app.slash.name_width(80), 14);
    assert_eq!(app.slash.name_width(4), 5);
    let mut terminal = Terminal::new(TestBackend::new(20, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let text = screen(&terminal);
    assert!(text.contains("/code-rev…"), "{text}");
    assert!(text.contains("/resume "), "{text}");
}

#[test]
fn hints_and_descriptions_share_the_remaining_width_and_truncate_with_dots() {
    let mut app = app();
    app.state.prompts = vec![
        PromptCommand {
            name: "/code-review".into(),
            description: "R".repeat(120),
            argument_hint: None,
        },
        PromptCommand {
            name: "/code-summary".into(),
            description: "S".repeat(120),
            argument_hint: Some("[focus]".into()),
        },
    ];
    app.editor.insert_str("/");
    let text = screen(&draw(&mut app));
    let row = |name: &str| {
        text.lines()
            .find(|line| line.trim_start().starts_with(name))
            .unwrap()
            .to_owned()
    };
    let plain = row("/code-review");
    let hinted = row("/code-summary");
    assert_eq!(plain.trim_end().chars().count(), 78, "{plain:?}");
    assert_eq!(hinted.trim_end().chars().count(), 78, "{hinted:?}");
    assert!(plain.trim_end().ends_with("..."), "{plain:?}");
    assert!(hinted.trim_end().ends_with("..."), "{hinted:?}");
    assert!(hinted.contains("[focus] SSS"), "{hinted:?}");
    // The hint consumes only its own width plus one separating space.
    assert_eq!(plain.matches('R').count() - hinted.matches('S').count(), 8);
}

#[test]
fn detail_marquee_pauses_at_both_ends_and_returns_to_the_start() {
    use super::slash::fit_detail;
    use std::time::Duration;

    let text = "abcdefghijklmnopqrst";
    let at = |millis| fit_detail(text, 10, Some(Duration::from_millis(millis)));
    assert_eq!(fit_detail(text, 10, None), "abcdefg...");
    assert_eq!(at(0), "abcdefg...");
    assert_eq!(at(999), "abcdefg...");
    assert_eq!(at(1180), "...bcde...");
    assert_eq!(at(3340), "...nopqrst");
    assert_eq!(at(4339), "...nopqrst");
    assert_eq!(at(4520), "...mnop...");
    assert_eq!(at(6680), "abcdefg...");
    assert_eq!(at(7000), "abcdefg...");
    assert_eq!(
        fit_detail("short", 10, Some(Duration::from_secs(9))),
        "short"
    );
    assert_eq!(fit_detail(text, 0, None), "");
    assert_eq!(fit_detail(text, 2, None), "..");
    assert_eq!(
        fit_detail(text, 6, Some(Duration::from_millis(1180))),
        "bcd..."
    );
}

#[test]
fn detail_viewport_preserves_unicode_graphemes_and_display_width() {
    use super::slash::fit_detail;
    use std::time::Duration;
    use unicode_width::UnicodeWidthStr;

    let text = "中e\u{301}👩‍💻文描述参数以及更多内容";
    for width in 0..=24 {
        for millis in (0..10000).step_by(180) {
            let shown = fit_detail(text, width, Some(Duration::from_millis(millis)));
            assert!(shown.width() <= width, "{width}: {shown:?}");
            if shown.contains('\u{301}') {
                assert!(shown.contains("e\u{301}"), "{shown:?}");
            }
            if shown.contains('👩') || shown.contains('💻') || shown.contains('\u{200d}') {
                assert!(shown.contains("👩‍💻"), "{shown:?}");
            }
        }
    }
    assert_eq!(fit_detail("中文描述", 5, None), "中...");
    assert_eq!(fit_detail("e\u{301}abcdef", 5, None), "e\u{301}a...");
}

fn draw_slash_at(app: &mut App, width: u16, now: std::time::Instant) -> String {
    super::slash::sync(app);
    let mut terminal = Terminal::new(TestBackend::new(width, 12)).unwrap();
    terminal
        .draw(|frame| {
            app.slash
                .draw_at(frame, ratatui::layout::Rect::new(0, 0, width, 12), now);
        })
        .unwrap();
    screen(&terminal)
}

#[test]
fn only_selected_overflow_scrolls_and_selection_query_reload_and_resize_reset_it() {
    use std::time::{Duration, Instant};

    let (tx, _rx) = mpsc::channel(8);
    let mut app = app();
    app.state.prompts = ["/aaa", "/aab"]
        .into_iter()
        .map(|name| PromptCommand {
            name: name.into(),
            description: "abcdefghijklmnopqrstuvwxyz".into(),
            argument_hint: Some("[focus]".into()),
        })
        .collect();
    app.editor.insert_str("/");
    let now = Instant::now();
    let initial = draw_slash_at(&mut app, 40, now);
    let moving = draw_slash_at(&mut app, 40, now + Duration::from_millis(1360));
    let row = |text: &str, name: &str| {
        text.lines()
            .find(|line| line.contains(name))
            .unwrap()
            .to_owned()
    };
    assert_ne!(row(&initial, "/aaa"), row(&moving, "/aaa"));
    assert_eq!(row(&initial, "/aab"), row(&moving, "/aab"));

    press(&mut app, &tx, KeyCode::Down);
    let selected = draw_slash_at(&mut app, 40, now + Duration::from_secs(2));
    assert_eq!(row(&initial, "/aaa"), row(&selected, "/aaa"));
    assert_eq!(row(&initial, "/aab"), row(&selected, "/aab"));
    let moving = draw_slash_at(&mut app, 40, now + Duration::from_millis(3360));
    assert_ne!(row(&selected, "/aab"), row(&moving, "/aab"));

    let resized = draw_slash_at(&mut app, 42, now + Duration::from_secs(4));
    assert!(row(&resized, "/aab").contains("[focus]"));
    app.state.prompts[1].description = "updated description with lots of content".into();
    let reloaded = draw_slash_at(&mut app, 42, now + Duration::from_secs(5));
    assert!(row(&reloaded, "/aaa").contains("[focus]"));

    app.editor = super::input::draft();
    app.editor.insert_str("/aab");
    let filtered = draw_slash_at(&mut app, 42, now + Duration::from_secs(6));
    assert!(row(&filtered, "/aab").contains("[focus] updated"));
    press(&mut app, &tx, KeyCode::Esc);
    assert!(!draw_slash_at(&mut app, 42, now + Duration::from_secs(7)).contains("/aab"));
}
