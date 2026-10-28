use super::{Action, App, Command, Update, permission::Choice, render, theme::Theme};
use crate::protocol::{AgentState, PermissionDecision};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::{Terminal, backend::TestBackend, buffer::Buffer, layout::Position};
use serde_json::json;
use tokio::sync::mpsc;

fn state(id: Option<&str>) -> AgentState {
    serde_json::from_value(json!({
        "sessionId": "test", "revision": 1, "cwd": "/test", "busy": true,
        "items": [{"kind": "user", "text": "conversation stays visible"}],
        "modelName": "ModelHidden", "thinkingLevel": "off", "contextWindow": 100,
        "contextTokens": 0, "error": null,
        "permissionRequest": id.map(|id| json!({
            "id": id, "tool": "bash", "input": "{\"command\": \"git commit -m test\"}"
        }))
    }))
    .unwrap()
}

fn key(code: KeyCode) -> Event {
    Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn draw(app: &mut App, width: u16, height: u16) -> (Buffer, Option<Position>) {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    let mut cursor = None;
    terminal
        .draw(|frame| cursor = render::render_frame(frame, app))
        .unwrap();
    (terminal.backend().buffer().clone(), cursor)
}

fn row(buffer: &Buffer, y: u16) -> String {
    let mut text = String::new();
    let mut x = buffer.area.x;
    while x < buffer.area.right() {
        let symbol = buffer[(x, y)].symbol();
        text.push_str(symbol);
        x += unicode_width::UnicodeWidthStr::width(symbol).max(1) as u16;
    }
    text
}

fn text(buffer: &Buffer) -> String {
    (buffer.area.y..buffer.area.bottom())
        .map(|y| row(buffer, y))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn arrows_and_enter_confirm_the_selected_option_without_editing_or_submitting_the_draft() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = App::new(state(Some("one")));
    app.editor.insert_str("draft");
    app.handle(Event::Paste("ignored".into()), &tx);
    app.handle(key(KeyCode::Down), &tx);
    assert_eq!(app.permission.selected, Choice::FullAccess);
    app.handle(key(KeyCode::Enter), &tx);
    assert!(
        matches!(rx.try_recv().unwrap(), Command::RespondPermission {
        id, decision: PermissionDecision::AllowSession, reason: None
    } if id == "one")
    );
    app.handle(key(KeyCode::Enter), &tx);
    assert!(rx.try_recv().is_err());
    app.update(Update::Applied(Action::Permission, state(None)));
    assert_eq!(app.editor.lines().join("\n"), "draft");
    app.update(Update::State(state(Some("two"))));
    app.handle(key(KeyCode::Enter), &tx);
    assert!(
        matches!(rx.try_recv().unwrap(), Command::RespondPermission {
        id, decision: PermissionDecision::AllowOnce, reason: None
    } if id == "two")
    );
}

#[test]
fn submitted_decisions_close_the_popup_immediately_without_losing_retry_state() {
    for choice in [Choice::Yes, Choice::FullAccess, Choice::No, Choice::Reason] {
        let (tx, mut rx) = mpsc::channel(8);
        let mut app = App::new(state(Some("one")));
        app.editor.insert_str("preserved draft");
        app.permission.selected = choice;
        app.handle(key(KeyCode::Enter), &tx);
        if choice == Choice::Reason {
            app.handle(Event::Paste("reason".into()), &tx);
            app.handle(key(KeyCode::Enter), &tx);
        }
        assert!(matches!(
            rx.try_recv().unwrap(),
            Command::RespondPermission { .. }
        ));
        assert!(app.permission.pending);
        let (buffer, _) = draw(&mut app, 100, 40);
        assert!(!text(&buffer).contains("Permission Required"));
        assert!(!text(&buffer).contains("Submitting"));
        assert!(text(&buffer).contains("preserved draft"));
        assert!(app.permission.area.is_empty());
        app.handle(key(KeyCode::Enter), &tx);
        app.handle(Event::Paste("ignored".into()), &tx);
        assert!(rx.try_recv().is_err());
        assert_eq!(app.editor.lines().join("\n"), "preserved draft");

        // A drag snapshot of the ordinary view must not hide a failed request.
        app.selection.start(Position::new(2, 0));
        app.selection.drag(Position::new(8, 0));
        app.update(Update::State(state(Some("one"))));
        let (buffer, _) = draw(&mut app, 100, 40);
        assert!(!text(&buffer).contains("Permission Required"));
        app.update(Update::Error(Some(Action::Permission), "failed".into()));
        assert!(!app.permission.pending);
        assert!(!app.selection.is_dragging());
        let (buffer, _) = draw(&mut app, 100, 40);
        assert!(text(&buffer).contains("Permission Required"));
        app.handle(key(KeyCode::Enter), &tx);
        assert!(matches!(
            rx.try_recv().unwrap(),
            Command::RespondPermission { .. }
        ));
    }
}

#[test]
fn a_closed_command_channel_keeps_the_permission_popup_open() {
    let (tx, rx) = mpsc::channel(1);
    drop(rx);
    let mut app = App::new(state(Some("one")));
    app.handle(key(KeyCode::Enter), &tx);
    assert!(!app.permission.pending);
    let (buffer, _) = draw(&mut app, 100, 40);
    assert!(text(&buffer).contains("Permission Required"));
    assert!(!text(&buffer).contains("Submitting"));
}

#[test]
fn every_letter_selects_then_requires_the_same_letter_or_enter_to_confirm() {
    for (letter, decision) in [
        ('y', PermissionDecision::AllowOnce),
        ('f', PermissionDecision::AllowSession),
        ('n', PermissionDecision::Deny),
    ] {
        for confirm in [KeyCode::Char(letter), KeyCode::Enter] {
            let (tx, mut rx) = mpsc::channel(8);
            let mut app = App::new(state(Some("one")));
            app.handle(key(KeyCode::Char(letter)), &tx);
            assert!(rx.try_recv().is_err());
            app.handle(key(confirm), &tx);
            assert!(
                matches!(rx.try_recv().unwrap(), Command::RespondPermission {
                decision: actual, reason: None, ..
            } if actual == decision)
            );
        }
    }
}

fn warning_text(buffer: &Buffer, label: &str) -> String {
    let y = (0..buffer.area.height)
        .find(|&y| row(buffer, y).contains(label))
        .unwrap();
    let mut text = String::new();
    let mut x = 0;
    while x < buffer.area.width {
        let cell = &buffer[(x, y)];
        if cell.fg == Theme::warning().fg.unwrap() {
            text.push_str(cell.symbol());
        }
        x += unicode_width::UnicodeWidthStr::width(cell.symbol()).max(1) as u16;
    }
    text
}

#[test]
fn approval_shows_the_operation_input_and_optional_justification_without_rule_fragments() {
    let mut app = App::new(state(Some("one")));
    let request = app.state.permission_request.as_mut().unwrap();
    request.agent_id = Some("worker-1".into());
    request.justification = Some("Writes outside the workspace".into());
    let (buffer, _) = draw(&mut app, 100, 40);
    let output = text(&buffer);
    assert!(output.contains("tool    : bash"));
    assert!(output.contains("subagent: worker-1"));
    assert!(output.contains("input   : {\"command\": \"git commit -m test\"}"));
    assert!(output.contains("Writes outside the workspace"));
    assert!(!output.contains("justification:"));
    let justification = output.find("Writes outside the workspace").unwrap();
    let tool = output.find("tool    : bash").unwrap();
    assert!(justification < tool);
    let y = (0..40)
        .find(|&y| row(&buffer, y).contains("Writes outside"))
        .unwrap();
    assert!(row(&buffer, y + 1).trim().is_empty());
    assert_eq!(
        warning_text(&buffer, "Writes outside the workspace"),
        "Writes outside the workspace"
    );
    for obsolete in ["rule", "surface", "command      :", "full command"] {
        assert!(!output.contains(obsolete), "unexpected {obsolete}");
    }
}

#[test]
fn approval_sanitizes_operation_input_and_justification_and_omits_absent_justification() {
    let mut app = App::new(state(Some("one")));
    let request = app.state.permission_request.as_mut().unwrap();
    request.tool = "mcp".into();
    request.input = "\u{1b}[31mremote:read\u{1b}[0m".into();
    let (buffer, _) = draw(&mut app, 100, 40);
    let output = text(&buffer);
    assert!(!output.contains('\u{1b}'));
    assert!(output.contains("input   : remote:read"));
    assert!(!output.contains("justification"));

    app.state.permission_request.as_mut().unwrap().justification =
        Some("\u{1b}[31moutside\u{1b}[0m".into());
    let (buffer, _) = draw(&mut app, 100, 40);
    let output = text(&buffer);
    assert!(!output.contains('\u{1b}'));
    assert!(output.contains("outside"));
    assert!(!output.contains("justification:"));
}

#[test]
fn selected_options_use_the_slash_menu_highlight_without_a_left_arrow() {
    let (tx, _rx) = mpsc::channel(8);
    let mut app = App::new(state(Some("one")));
    let selected = Theme::selected();
    let (bright, dark) = (selected.bg.unwrap(), selected.fg.unwrap());
    for label in [
        "(y) Yes",
        "(f) Yes, enable full access for this session",
        "(n) No",
        "(r) No, provide reason",
    ] {
        let (buffer, _) = draw(&mut app, 100, 40);
        assert!(!text(&buffer).contains('▶'));
        let mut highlighted = 0;
        for y in app.permission.area.y..app.permission.area.bottom() - 1 {
            if buffer[(0, y)].modifier == selected.add_modifier {
                highlighted += 1;
                assert!(row(&buffer, y).contains(label));
                for x in 0..100 {
                    assert_eq!((buffer[(x, y)].fg, buffer[(x, y)].bg), (dark, bright));
                }
            } else {
                for x in 0..100 {
                    assert_eq!(buffer[(x, y)].bg, Theme::panel().bg.unwrap());
                }
            }
        }
        assert_eq!(highlighted, 1);
        app.handle(key(KeyCode::Down), &tx);
    }
}

#[test]
fn selection_wraps_and_changing_options_or_requests_discards_armed_letters() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = App::new(state(Some("one")));
    app.handle(key(KeyCode::Up), &tx);
    assert_eq!(app.permission.selected, Choice::Reason);
    app.handle(key(KeyCode::Down), &tx);
    assert_eq!(app.permission.selected, Choice::Yes);
    app.handle(key(KeyCode::Char('y')), &tx);
    app.handle(key(KeyCode::Char('f')), &tx);
    assert_eq!(app.permission.armed, Some(Choice::FullAccess));
    assert!(rx.try_recv().is_err());
    app.handle(key(KeyCode::Down), &tx);
    assert_eq!(app.permission.selected, Choice::No);
    assert_eq!(app.permission.armed, None);
    app.handle(key(KeyCode::Char('n')), &tx);
    app.handle(key(KeyCode::Char('x')), &tx);
    assert_eq!(app.permission.armed, None);
    app.handle(key(KeyCode::PageDown), &tx);
    app.update(Update::State(state(Some("two"))));
    assert_eq!(app.permission.scroll, 0);
    assert_eq!(app.permission.selected, Choice::Yes);
    app.handle(key(KeyCode::Char('y')), &tx);
    assert!(rx.try_recv().is_err());
}

#[test]
fn escape_denies_immediately_and_control_shortcuts_cannot_approve_the_request() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = App::new(state(Some("one")));
    for code in ['n', '`'] {
        app.handle(
            Event::Key(KeyEvent::new(KeyCode::Char(code), KeyModifiers::CONTROL)),
            &tx,
        );
    }
    assert!(rx.try_recv().is_err());
    assert_eq!(app.permission.armed, None);
    // Ctrl+Y is the one control shortcut that acts here, and it only toggles the
    // session sandbox instead of approving the displayed operation.
    app.handle(
        Event::Key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL)),
        &tx,
    );
    assert!(matches!(rx.try_recv().unwrap(), Command::ToggleFullAccess));
    assert_eq!(app.permission.armed, None);
    app.handle(key(KeyCode::Esc), &tx);
    assert!(matches!(
        rx.try_recv().unwrap(),
        Command::RespondPermission {
            decision: PermissionDecision::Deny,
            ..
        }
    ));
    app.handle(
        Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
        &tx,
    );
    assert!(matches!(rx.try_recv().unwrap(), Command::Cancel));
    assert!(!app.handle(
        Event::Key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL)),
        &tx
    ));
    assert!(app.handle(
        Event::Key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL)),
        &tx
    ));
}

#[test]
fn reason_entry_accepts_multiline_paste_and_sends_the_reason_without_replacing_the_draft() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = App::new(state(Some("one")));
    app.editor.insert_str("draft");
    app.handle(key(KeyCode::Char('r')), &tx);
    assert!(app.permission.reason.is_none());
    app.handle(key(KeyCode::Char('r')), &tx);
    assert!(rx.try_recv().is_err());
    assert!(app.permission.reason.is_some());
    app.handle(Event::Paste(" use cargo\r\nnot shell ".into()), &tx);
    let (buffer, cursor) = draw(&mut app, 100, 32);
    assert!(text(&buffer).contains("Reason"));
    assert!(!text(&buffer).contains("sent to model"));
    assert!(cursor.is_some());
    app.handle(key(KeyCode::Enter), &tx);
    assert!(
        matches!(rx.try_recv().unwrap(), Command::RespondPermission {
        id, decision: PermissionDecision::Deny, reason: Some(reason)
    } if id == "one" && reason == "use cargo\nnot shell")
    );
    assert_eq!(app.editor.lines().join("\n"), "draft");
}

#[test]
fn empty_or_excessive_reasons_are_not_submitted_and_escape_returns_to_the_options() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = App::new(state(Some("one")));
    app.handle(key(KeyCode::Up), &tx);
    app.handle(key(KeyCode::Enter), &tx);
    app.handle(key(KeyCode::Enter), &tx);
    assert!(app.permission.reason_error);
    assert!(rx.try_recv().is_err());
    app.handle(Event::Paste("x".repeat(4001)), &tx);
    app.handle(key(KeyCode::Enter), &tx);
    assert!(app.permission.reason_error);
    assert!(rx.try_recv().is_err());
    app.handle(key(KeyCode::Esc), &tx);
    assert!(app.permission.reason.is_none());
    assert!(rx.try_recv().is_err());
    app.handle(key(KeyCode::Esc), &tx);
    assert!(matches!(
        rx.try_recv().unwrap(),
        Command::RespondPermission {
            decision: PermissionDecision::Deny,
            reason: None,
            ..
        }
    ));
}

#[test]
fn response_failure_allows_retry_and_new_requests_clear_reason_input() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = App::new(state(Some("one")));
    app.handle(key(KeyCode::Char('r')), &tx);
    app.handle(key(KeyCode::Enter), &tx);
    app.handle(Event::Paste("reason".into()), &tx);
    app.handle(key(KeyCode::Enter), &tx);
    assert!(matches!(
        rx.try_recv().unwrap(),
        Command::RespondPermission { .. }
    ));
    app.update(Update::Error(
        Some(Action::Permission),
        "connection failed".into(),
    ));
    app.handle(key(KeyCode::Enter), &tx);
    assert!(
        matches!(rx.try_recv().unwrap(), Command::RespondPermission { reason: Some(reason), .. } if reason == "reason")
    );
    app.update(Update::State(state(Some("two"))));
    assert!(app.permission.reason.is_none());
    assert!(!app.permission.pending);
}

#[test]
fn bottom_overlay_keeps_the_transcript_and_directory_but_covers_the_editor_and_status() {
    let mut app = App::new(state(Some("one")));
    app.editor.insert_str("draft must be hidden");
    let (buffer, cursor) = draw(&mut app, 100, 40);
    let output = text(&buffer);
    for value in [
        "conversation stays visible",
        "Permission Required",
        "tool    : bash",
        "input   : {\"command\": \"git commit -m test\"}",
        "(f) Yes, enable full access for this session",
        "(r) No, provide reason",
        super::display::path_text("/test").as_ref(),
    ] {
        assert!(output.contains(value), "missing {value}");
    }
    assert!(!output.contains("draft must be hidden"));
    assert!(!output.contains("ModelHidden"));
    assert!(app.permission.area.y > 0);
    assert_eq!(app.permission.area.bottom(), 39);
    assert_eq!(app.message_area.bottom() + 2, app.permission.area.y);
    assert!(output.contains("..."));
    assert!(cursor.is_none());
    let selected = Theme::selected();
    for y in app.permission.area.y..app.permission.area.bottom() - 1 {
        if buffer[(0, y)].modifier == selected.add_modifier {
            // The selected option uses the same adaptive band as slash menus.
            assert!(row(&buffer, y).contains("(y) Yes"));
            continue;
        }
        for x in 0..100 {
            assert_eq!(buffer[(x, y)].bg, Theme::panel().bg.unwrap());
        }
    }
}

#[test]
fn sequential_requests_show_only_the_current_operation_and_reset_pending_confirmation() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut initial = state(Some("external"));
    let request = initial.permission_request.as_mut().unwrap();
    request.tool = "write".into();
    request.input = "{\"path\":\"../outside.txt\"}".into();
    request.justification = Some("Write outside the workspace".into());
    let mut app = App::new(initial);
    app.editor.insert_str("preserved draft");
    let (buffer, _) = draw(&mut app, 100, 40);
    let output = text(&buffer);
    assert!(output.contains("tool    : write"));
    assert!(output.contains("Write outside the workspace"));
    assert!(!output.contains("justification:"));
    assert!(!output.contains("tool    : bash"));
    app.handle(key(KeyCode::Char('f')), &tx);
    app.handle(key(KeyCode::Enter), &tx);
    assert!(
        matches!(rx.try_recv().unwrap(), Command::RespondPermission {
        id, decision: PermissionDecision::AllowSession, ..
    } if id == "external")
    );
    assert!(app.permission.pending);

    let mut next = state(Some("bash"));
    next.permission_request.as_mut().unwrap().tool = "bash".into();
    app.update(Update::State(next));
    assert!(!app.permission.pending);
    assert_eq!(app.permission.selected, Choice::Yes);
    assert_eq!(app.permission.armed, None);
    let (buffer, _) = draw(&mut app, 100, 40);
    let output = text(&buffer);
    assert!(output.contains("tool    : bash"));
    assert!(!output.contains("outside.txt"));
    assert!(!output.contains("Write outside the workspace"));
    app.handle(key(KeyCode::Char('y')), &tx);
    assert!(rx.try_recv().is_err());
    app.handle(key(KeyCode::Enter), &tx);
    assert!(
        matches!(rx.try_recv().unwrap(), Command::RespondPermission {
        id, decision: PermissionDecision::AllowOnce, ..
    } if id == "bash")
    );
    assert_eq!(app.editor.lines().join("\n"), "preserved draft");
}

#[test]
fn small_windows_keep_a_details_row_and_page_without_skipping_hidden_lines() {
    let (tx, _rx) = mpsc::channel(8);
    let mut app = App::new(state(Some("one")));
    let (buffer, _) = draw(&mut app, 20, 12);
    assert_eq!(app.permission.details_height, 1);
    assert!(text(&buffer).contains("tool"));
    app.handle(key(KeyCode::PageDown), &tx);
    let (buffer, _) = draw(&mut app, 20, 12);
    assert_eq!(app.permission.scroll, 1);
    assert!(text(&buffer).contains("input"));
    app.handle(key(KeyCode::PageUp), &tx);
    assert_eq!(app.permission.scroll, 0);
    app.handle(key(KeyCode::Char('r')), &tx);
    let (buffer, _) = draw(&mut app, 20, 12);
    assert!(text(&buffer).contains("(r)"));
}

#[test]
fn long_content_grows_the_overlay_then_scrolls_details_without_hiding_the_options() {
    let (tx, _rx) = mpsc::channel(8);
    let mut app = App::new(state(Some("one")));
    draw(&mut app, 100, 40);
    let short = app.permission.area.height;
    app.state.permission_request.as_mut().unwrap().justification =
        Some("long command detail\n".repeat(100));
    let (buffer, _) = draw(&mut app, 100, 40);
    assert!(app.permission.area.height > short);
    assert!(app.message_area.height > 0);
    assert!(text(&buffer).contains("(r) No, provide reason"));
    let transcript_scroll = app.scroll_from_bottom;
    app.handle(
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 3,
            row: app.permission.area.y + 3,
            modifiers: KeyModifiers::NONE,
        }),
        &tx,
    );
    assert_eq!(app.permission.scroll, 1);
    assert_eq!(app.scroll_from_bottom, transcript_scroll);
    app.handle(key(KeyCode::PageDown), &tx);
    let (buffer, _) = draw(&mut app, 100, 40);
    assert_eq!(app.permission.scroll, 7);
    assert!(text(&buffer).contains("Permission Required"));
    assert!(text(&buffer).contains("(r) No, provide reason"));
}

#[test]
fn long_input_is_capped_at_three_rows_with_an_ellipsis() {
    for input in ["argument ".repeat(100), "line detail\n".repeat(100)] {
        let mut app = App::new(state(Some("one")));
        app.state.permission_request.as_mut().unwrap().input = input;
        let (buffer, _) = draw(&mut app, 100, 60);
        let start = (0..60)
            .find(|&y| row(&buffer, y).contains("input   :"))
            .unwrap();
        let mut rows = 0;
        while start + rows < 60 && !row(&buffer, start + rows).trim().is_empty() {
            rows += 1;
        }
        assert_eq!(rows, 3);
        assert!(row(&buffer, start + rows - 1).trim_end().ends_with('…'));
        assert!(text(&buffer).contains("(r) No, provide reason"));
    }
}

#[test]
fn repeated_key_events_cannot_confirm_a_choice_or_approve_a_new_request() {
    use crossterm::event::KeyEventKind;
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = App::new(state(Some("one")));
    app.handle(key(KeyCode::Char('y')), &tx);
    for code in [KeyCode::Char('y'), KeyCode::Enter] {
        app.handle(
            Event::Key(KeyEvent::new_with_kind(
                code,
                KeyModifiers::NONE,
                KeyEventKind::Repeat,
            )),
            &tx,
        );
        assert!(rx.try_recv().is_err());
    }
    app.update(Update::State(state(Some("two"))));
    app.handle(
        Event::Key(KeyEvent::new_with_kind(
            KeyCode::Enter,
            KeyModifiers::NONE,
            KeyEventKind::Repeat,
        )),
        &tx,
    );
    assert!(rx.try_recv().is_err());
    app.handle(key(KeyCode::Enter), &tx);
    assert!(matches!(rx.try_recv().unwrap(), Command::RespondPermission { id, .. } if id == "two"));
}

#[test]
fn permission_changes_clear_drag_snapshots_so_the_current_request_cannot_be_hidden() {
    let mut app = App::new(state(None));
    draw(&mut app, 100, 40);
    app.selection.start(Position::new(2, 0));
    app.selection.drag(Position::new(8, 0));
    assert!(app.selection.is_dragging());
    app.update(Update::State(state(Some("one"))));
    assert!(!app.selection.is_dragging());
    let (buffer, _) = draw(&mut app, 100, 40);
    assert!(text(&buffer).contains("Permission Required"));
}

#[test]
fn resizing_and_non_bash_requests_keep_rendering_safe_and_sanitize_terminal_controls() {
    let mut app = App::new(state(Some("one")));
    let request = app.state.permission_request.as_mut().unwrap();
    request.tool = "mcp".into();
    request.input = format!("\x1b[31m{}\x1b[0m", "long arguments ".repeat(100));
    for (width, height) in [(1, 1), (2, 2), (10, 6), (20, 12), (100, 40)] {
        let (buffer, _) = draw(&mut app, width, height);
        assert!(!text(&buffer).contains('\x1b'));
        assert!(app.permission.area.bottom() <= height);
        assert!(app.permission.area.right() <= width);
    }
    let (buffer, _) = draw(&mut app, 100, 40);
    assert!(text(&buffer).contains("input   :"));
    assert!(text(&buffer).contains("enable full access for this session"));
}
