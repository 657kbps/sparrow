use super::*;
use crate::ui::{
    Update, render,
    render_test::{app, screen},
};
use crossterm::event::{Event, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{Terminal, backend::TestBackend, style::Modifier};
fn press(app: &mut App, commands: &mpsc::Sender<Command>, code: KeyCode) {
    app.handle(
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE)),
        commands,
    );
}
#[test]
fn login_uses_device_code_and_never_accepts_pasted_credentials() {
    let mut app = app();
    let (commands, mut received) = mpsc::channel(8);
    open(&mut app);
    press(&mut app, &commands, KeyCode::Enter);
    assert!(matches!(
        received.try_recv().unwrap(),
        Command::Login {
            method: LoginMethod::DeviceCode,
            ..
        }
    ));
    let id = app.login.as_ref().unwrap().id;
    app.update(Update::Login(
        id,
        LoginEvent::DeviceCode {
            url: "https://auth.openai.com/codex/device".into(),
            code: "ABCD-EFGH".into(),
        },
    ));
    app.handle(Event::Paste("private-token".into()), &commands);
    assert!(app.editor.expanded_text().is_empty());
    assert!(app.state.items.is_empty());
    press(&mut app, &commands, KeyCode::Char('c'));
    assert_eq!(app.clipboard.as_deref(), Some("ABCD-EFGH"));
    press(&mut app, &commands, KeyCode::Esc);
    assert!(matches!(
        received.try_recv().unwrap(),
        Command::CancelLogin(_)
    ));
    app.update(Update::Login(id, LoginEvent::Complete));
    assert!(app.login.is_none());
    open(&mut app);
    app.login.as_mut().unwrap().phase = Phase::Starting;
    app.update(Update::Login(id, LoginEvent::Complete));
    assert!(matches!(app.login.as_ref().unwrap().phase, Phase::Starting));
}
fn drawn(app: &mut App, width: u16, height: u16) -> Terminal<TestBackend> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| render::render(frame, app)).unwrap();
    terminal
}

#[test]
fn login_exit_needs_two_presses_and_shows_the_confirmation() {
    let mut app = app();
    open(&mut app);
    let (commands, _) = mpsc::channel(8);
    let key = Event::Key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL));
    assert!(!app.handle(key.clone(), &commands));
    let terminal = drawn(&mut app, 80, 24);
    assert!(screen(&terminal).contains("Press Ctrl+D again within 1s to exit"));
    assert!(app.handle(key, &commands));
}

#[test]
fn provider_uses_list_layout_without_extra_description() {
    let mut app = app();
    open(&mut app);
    let terminal = drawn(&mut app, 80, 24);
    let output = screen(&terminal);
    let lines: Vec<_> = output.lines().collect();
    assert_eq!(lines[0].trim(), "[ Login ]");
    assert!(lines[1].trim().is_empty());
    assert!(lines[2].starts_with("  ChatGPT - Device Code"));
    assert_eq!(lines[2].trim(), "ChatGPT - Device Code");
    assert!(lines[3..23].iter().all(|line| line.trim().is_empty()));
    assert_eq!(lines[23].trim(), "Enter: sign in  Esc: cancel");
    let buffer = terminal.backend().buffer();
    for x in 0..80 {
        assert_eq!(buffer[(x, 2)].bg, Theme::selected().bg.unwrap());
    }
    assert!(!output.contains("models.json"));
    assert!(!output.contains("subscription"));
}

#[test]
fn device_login_keeps_actions_visible_and_content_aligned() {
    let mut app = app();
    let (commands, _) = mpsc::channel(8);
    open(&mut app);
    app.login.as_mut().unwrap().phase = Phase::Starting;
    update(
        &mut app,
        LoginEvent::DeviceCode {
            url: "https://auth.openai.com/codex/device".into(),
            code: "ABCD-EFGH".into(),
        },
    );
    let terminal = drawn(&mut app, 40, 16);
    let output = screen(&terminal);
    let lines: Vec<_> = output.lines().collect();
    assert!(lines[2].starts_with("  Open URL and enter code:"));
    assert!(lines[3].starts_with("  https://auth.openai.com/codex/device"));
    assert!(lines[4].starts_with("  ABCD-EFGH"));
    let code_style = Theme::text().patch(Theme::on(Role::Accent, Role::Surface));
    let buffer = terminal.backend().buffer();
    for x in 2..11 {
        assert_eq!(buffer[(x, 4)].fg, code_style.fg.unwrap());
        assert_eq!(buffer[(x, 4)].bg, code_style.bg.unwrap());
    }
    assert!(output.contains("Waiting for authorization..."));
    assert!(!output.contains("15 minutes"));
    let hint = display::hint_lines(
        "C: copy code  Alt+U: copy URL  PageUp/PageDown: scroll  Esc: cancel",
        40,
    );
    let start = lines.len() - hint.len();
    assert!(lines[start - 1].trim().is_empty());
    for (actual, expected) in lines[start..].iter().zip(hint) {
        assert_eq!(actual.trim_end(), expected.trim_end());
    }
    app.handle(
        Event::Key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::ALT)),
        &commands,
    );
    assert_eq!(
        app.clipboard.as_deref(),
        Some("https://auth.openai.com/codex/device")
    );
}

#[test]
fn login_pages_by_viewport_and_resets_scroll_on_update() {
    let mut app = app();
    let (commands, _) = mpsc::channel(8);
    open(&mut app);
    app.login.as_mut().unwrap().phase = Phase::Starting;
    update(&mut app, LoginEvent::Error("error ".repeat(400)));
    drawn(&mut app, 40, 12);
    let rows = app.login.as_ref().unwrap().rows;
    assert_eq!(rows, 8);
    press(&mut app, &commands, KeyCode::PageDown);
    assert_eq!(app.login.as_ref().unwrap().scroll, rows);
    press(&mut app, &commands, KeyCode::PageUp);
    assert_eq!(app.login.as_ref().unwrap().scroll, 0);
    for _ in 0..20 {
        press(&mut app, &commands, KeyCode::PageDown);
    }
    let dialog = app.login.as_ref().unwrap();
    assert_eq!(dialog.scroll, dialog.max_scroll);
    press(&mut app, &commands, KeyCode::PageUp);
    let dialog = app.login.as_ref().unwrap();
    assert_eq!(dialog.scroll, dialog.max_scroll - rows);

    app.login.as_mut().unwrap().phase = Phase::Starting;
    update(&mut app, LoginEvent::Complete);
    assert_eq!(app.login.as_ref().unwrap().scroll, 0);
    assert_eq!(app.login.as_ref().unwrap().max_scroll, 0);
    press(&mut app, &commands, KeyCode::Enter);
    assert!(app.login.is_none());
}

#[test]
fn device_login_renders_at_narrow_sizes() {
    let mut app = app();
    open(&mut app);
    app.login.as_mut().unwrap().phase = Phase::Starting;
    update(
        &mut app,
        LoginEvent::DeviceCode {
            url: format!("https://auth.openai.com/{}", "a".repeat(500)),
            code: "code".into(),
        },
    );
    for (width, height) in [(1, 1), (20, 8), (80, 24)] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
    }
}

fn mouse_event(kind: MouseEventKind, column: u16, row: u16) -> Event {
    Event::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    })
}

#[test]
fn login_mouse_text_selection_copies_subset_and_highlights_with_reversed_style() {
    let mut app = app();
    let (commands, _) = mpsc::channel(8);
    open(&mut app);
    app.login.as_mut().unwrap().phase = Phase::Starting;
    update(
        &mut app,
        LoginEvent::DeviceCode {
            url: "https://auth.openai.com/codex/device".into(),
            code: "ABCD-EFGH".into(),
        },
    );
    let mut terminal = drawn(&mut app, 80, 24);
    let output = screen(&terminal);
    let lines: Vec<_> = output.lines().collect();

    let code_row = lines
        .iter()
        .position(|line| line.contains("ABCD-EFGH"))
        .unwrap() as u16;
    let code_col = lines[code_row as usize].find("ABCD-EFGH").unwrap() as u16;

    // Drag subset of code: "BCD"
    app.handle(
        mouse_event(
            MouseEventKind::Down(MouseButton::Left),
            code_col + 1,
            code_row,
        ),
        &commands,
    );
    app.handle(
        mouse_event(
            MouseEventKind::Drag(MouseButton::Left),
            code_col + 3,
            code_row,
        ),
        &commands,
    );

    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let buffer = terminal.backend().buffer();
    assert!(
        buffer[(code_col + 1, code_row)]
            .modifier
            .contains(Modifier::REVERSED)
    );
    assert!(
        buffer[(code_col + 2, code_row)]
            .modifier
            .contains(Modifier::REVERSED)
    );
    assert!(
        buffer[(code_col + 3, code_row)]
            .modifier
            .contains(Modifier::REVERSED)
    );
    assert!(
        !buffer[(code_col, code_row)]
            .modifier
            .contains(Modifier::REVERSED)
    );
    assert!(
        !buffer[(code_col + 4, code_row)]
            .modifier
            .contains(Modifier::REVERSED)
    );

    app.handle(
        mouse_event(
            MouseEventKind::Up(MouseButton::Left),
            code_col + 3,
            code_row,
        ),
        &commands,
    );
    assert_eq!(app.clipboard.as_deref(), Some("BCD"));

    // Drag subset of URL: "openai.com"
    let url_row = lines
        .iter()
        .position(|line| line.contains("https://auth.openai.com/codex/device"))
        .unwrap() as u16;
    let url_col = lines[url_row as usize].find("openai.com").unwrap() as u16;
    let url_len = "openai.com".len() as u16;

    app.handle(
        mouse_event(MouseEventKind::Down(MouseButton::Left), url_col, url_row),
        &commands,
    );
    app.handle(
        mouse_event(
            MouseEventKind::Drag(MouseButton::Left),
            url_col + url_len - 1,
            url_row,
        ),
        &commands,
    );

    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let buffer = terminal.backend().buffer();
    for col in url_col..url_col + url_len {
        assert!(buffer[(col, url_row)].modifier.contains(Modifier::REVERSED));
    }
    assert!(
        !buffer[(url_col - 1, url_row)]
            .modifier
            .contains(Modifier::REVERSED)
    );

    app.handle(
        mouse_event(
            MouseEventKind::Up(MouseButton::Left),
            url_col + url_len - 1,
            url_row,
        ),
        &commands,
    );
    assert_eq!(app.clipboard.as_deref(), Some("openai.com"));
}

#[test]
fn login_mouse_text_selection_wrapped_long_url_copied_without_newline() {
    let mut app = app();
    let (commands, _) = mpsc::channel(8);
    open(&mut app);
    app.login.as_mut().unwrap().phase = Phase::Starting;
    let url = "https://auth.openai.com/device/very/long/path/for/authentication/testing";
    update(
        &mut app,
        LoginEvent::DeviceCode {
            url: url.into(),
            code: "TEST-CODE".into(),
        },
    );

    let terminal = drawn(&mut app, 30, 24);
    let output = screen(&terminal);
    let lines: Vec<_> = output.lines().collect();

    let url_start_row = lines
        .iter()
        .position(|line| line.contains("https://"))
        .unwrap() as u16;
    let url_end_row = lines
        .iter()
        .rposition(|line| line.contains("testing"))
        .unwrap() as u16;
    assert!(
        url_end_row > url_start_row,
        "URL should wrap across multiple rows: {output}"
    );

    let start_col = lines[url_start_row as usize].find("https://").unwrap() as u16;
    let end_col =
        (lines[url_end_row as usize].rfind("testing").unwrap() + "testing".len() - 1) as u16;

    app.handle(
        mouse_event(
            MouseEventKind::Down(MouseButton::Left),
            start_col,
            url_start_row,
        ),
        &commands,
    );
    app.handle(
        mouse_event(
            MouseEventKind::Drag(MouseButton::Left),
            end_col,
            url_end_row,
        ),
        &commands,
    );
    app.handle(
        mouse_event(MouseEventKind::Up(MouseButton::Left), end_col, url_end_row),
        &commands,
    );

    assert_eq!(app.clipboard.as_deref(), Some(url));
}

#[test]
fn login_mouse_text_selection_visible_content_after_pagedown() {
    let mut app = app();
    let (commands, _) = mpsc::channel(8);
    open(&mut app);
    app.login.as_mut().unwrap().phase = Phase::Starting;
    let mut items = Vec::new();
    for i in 0..30 {
        items.push(format!("item_{i:02}"));
    }
    update(&mut app, LoginEvent::Error(items.join(" ")));

    let mut terminal = drawn(&mut app, 40, 10);
    press(&mut app, &commands, KeyCode::PageDown);
    assert!(app.login.as_ref().unwrap().scroll > 0);
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();

    let output = screen(&terminal);
    let lines: Vec<_> = output.lines().collect();
    let visible_target = lines
        .iter()
        .enumerate()
        .find_map(|(idx, line)| {
            let pos = line.find("item_")?;
            Some((idx as u16, pos as u16, &line[pos..pos + 7]))
        })
        .unwrap();

    let (target_row, target_col, target_text) = visible_target;
    app.handle(
        mouse_event(
            MouseEventKind::Down(MouseButton::Left),
            target_col,
            target_row,
        ),
        &commands,
    );
    app.handle(
        mouse_event(
            MouseEventKind::Drag(MouseButton::Left),
            target_col + target_text.len() as u16 - 1,
            target_row,
        ),
        &commands,
    );
    app.handle(
        mouse_event(
            MouseEventKind::Up(MouseButton::Left),
            target_col + target_text.len() as u16 - 1,
            target_row,
        ),
        &commands,
    );

    assert_eq!(app.clipboard.as_deref(), Some(target_text));
}

#[test]
fn login_drag_freezes_content_across_login_event_complete_until_release() {
    let mut app = app();
    let (commands, _) = mpsc::channel(8);
    open(&mut app);
    app.login.as_mut().unwrap().phase = Phase::Starting;
    update(
        &mut app,
        LoginEvent::DeviceCode {
            url: "https://auth.openai.com/codex/device".into(),
            code: "FREEZE-CODE".into(),
        },
    );
    let mut terminal = drawn(&mut app, 80, 24);
    let output = screen(&terminal);
    let lines: Vec<_> = output.lines().collect();

    let code_row = lines
        .iter()
        .position(|line| line.contains("FREEZE-CODE"))
        .unwrap() as u16;
    let code_col = lines[code_row as usize].find("FREEZE-CODE").unwrap() as u16;

    app.handle(
        mouse_event(MouseEventKind::Down(MouseButton::Left), code_col, code_row),
        &commands,
    );
    app.handle(
        mouse_event(
            MouseEventKind::Drag(MouseButton::Left),
            code_col + 5,
            code_row,
        ),
        &commands,
    );

    let id = app.login.as_ref().unwrap().id;
    app.update(Update::Login(id, LoginEvent::Complete));

    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let frozen_output = screen(&terminal);
    assert!(frozen_output.contains("FREEZE-CODE"));
    assert!(!frozen_output.contains("ChatGPT login successful"));

    app.handle(
        mouse_event(
            MouseEventKind::Up(MouseButton::Left),
            code_col + 5,
            code_row,
        ),
        &commands,
    );
    assert_eq!(app.clipboard.as_deref(), Some("FREEZE"));

    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let released_output = screen(&terminal);
    assert!(released_output.contains("ChatGPT login successful"));
    assert!(!released_output.contains("FREEZE-CODE"));
}

#[test]
fn login_modal_clicks_outside_body_do_not_trigger_underlying_targets_nor_mutate_or_copy() {
    let mut app = app();
    let (commands, _) = mpsc::channel(8);
    open(&mut app);
    app.login.as_mut().unwrap().phase = Phase::Starting;
    update(
        &mut app,
        LoginEvent::DeviceCode {
            url: "https://auth.openai.com/codex/device".into(),
            code: "ABCD-EFGH".into(),
        },
    );
    let mut terminal = drawn(&mut app, 80, 24);
    let before = screen(&terminal);
    // Covered targets must remain inert even if their old hit rectangles survive.
    app.path_area = ratatui::layout::Rect::new(0, 23, 40, 1);
    app.path_text_width = 30;
    app.queue.heading_area = ratatui::layout::Rect::new(0, 0, 20, 1);

    for (col, row) in [(0, 0), (5, 0), (0, 23), (10, 23), (0, 1), (79, 23)] {
        app.handle(
            mouse_event(MouseEventKind::Down(MouseButton::Left), col, row),
            &commands,
        );
        app.handle(
            mouse_event(MouseEventKind::Up(MouseButton::Left), col, row),
            &commands,
        );
    }

    assert_eq!(app.clipboard, None);
    assert!(!app.queue.expanded);

    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let after = screen(&terminal);
    assert_eq!(before, after);
}

#[test]
fn copied_notice_renders_during_login() {
    let mut app = app();
    open(&mut app);
    app.login.as_mut().unwrap().phase = Phase::Starting;
    update(
        &mut app,
        LoginEvent::DeviceCode {
            url: "https://auth.openai.com/codex/device".into(),
            code: "ABCD-EFGH".into(),
        },
    );

    app.copied(std::time::Instant::now());
    let terminal = drawn(&mut app, 80, 24);
    let output = screen(&terminal);
    assert!(output.contains("Copied"));
}
