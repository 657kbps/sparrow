use super::{Action, App, Command, Screen, Update, render, render_test::app};
use crate::protocol::ConversationItem;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend};
use ratatui_textarea::CursorMove;
use tokio::sync::mpsc;

fn press(app: &mut App, tx: &mpsc::Sender<Command>, code: KeyCode) {
    assert!(!app.handle(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)), tx));
}

/// Settle the double-tap window so a lone Esc press runs its deferred abort.
fn settle(app: &mut App, tx: &mpsc::Sender<Command>) {
    app.tick(std::time::Instant::now() + super::rewind::TAP_WINDOW, tx);
}

fn copy(app: &mut App, tx: &mpsc::Sender<Command>) {
    assert!(!app.handle(
        Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
        tx,
    ));
}

fn item(kind: &str, text: &str) -> ConversationItem {
    serde_json::from_value(serde_json::json!({"kind":kind,"text":text})).unwrap()
}

#[test]
fn ctrl_v_requests_clipboard_paste_for_normal_and_queued_drafts() {
    let (tx, mut rx) = mpsc::channel(8);
    for queued in [false, true] {
        let mut app = app();
        app.editor.insert_str("draft");
        if queued {
            app.enqueue_input();
            app.queue.expanded = true;
            app.edit_queued();
        }
        app.handle(
            Event::Key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL)),
            &tx,
        );
        assert!(app.clipboard_paste_pending);
        assert_eq!(app.editor.expanded_text(), "draft");
        app.finish_clipboard_paste(Ok(super::paste::Paste::Text(" image.png".into())));
        assert_eq!(app.editor.expanded_text(), "draft image.png");
        assert!(rx.try_recv().is_err(), "Paste must not submit");
    }
    let mut app = app();
    app.queue.expanded = true;
    app.handle(
        Event::Key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL)),
        &tx,
    );
    assert!(!app.clipboard_paste_pending);

    let mut permission = super::render_test::app();
    permission.editor.insert_str("draft");
    permission.state.permission_request = Some(
        serde_json::from_value(serde_json::json!({"id":"one","tool":"bash","input":"pwd"}))
            .unwrap(),
    );
    permission.handle(
        Event::Key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL)),
        &tx,
    );
    assert!(!permission.clipboard_paste_pending);
    permission.handle(
        Event::Key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE)),
        &tx,
    );
    permission.handle(
        Event::Key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE)),
        &tx,
    );
    permission.handle(
        Event::Key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL)),
        &tx,
    );
    assert!(permission.clipboard_paste_pending);
    permission.finish_clipboard_paste(Ok(super::paste::Paste::Text(
        " use cargo\r\nnot shell ".into(),
    )));
    assert_eq!(permission.editor.expanded_text(), "draft");
    permission.handle(
        Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        &tx,
    );
    assert!(matches!(
        rx.try_recv().unwrap(),
        Command::RespondPermission { reason: Some(reason), .. } if reason == "use cargo\nnot shell"
    ));
}

#[test]
fn empty_bracketed_paste_triggers_clipboard_image_read() {
    let (tx, mut rx) = mpsc::channel(8);
    // 1. Normal conversation editor
    let mut app = app();
    app.editor.insert_str("look at ");
    app.handle(Event::Paste("".into()), &tx);
    assert!(app.clipboard_paste_pending);
    app.finish_clipboard_paste(Ok(super::paste::Paste::Text(
        "C:/temp/screenshot.png".into(),
    )));
    assert_eq!(app.editor.expanded_text(), "look at C:/temp/screenshot.png");
    assert!(rx.try_recv().is_err(), "Paste must not submit");

    // 2. Non-empty text paste inserts directly without clipboard read
    app.handle(Event::Paste(" extra text".into()), &tx);
    assert!(!app.clipboard_paste_pending);
    assert_eq!(
        app.editor.expanded_text(),
        "look at C:/temp/screenshot.png extra text"
    );

    // 3. Queued message editor
    let mut queued_app = super::render_test::app();
    queued_app.editor.insert_str("queued draft");
    queued_app.enqueue_input();
    queued_app.queue.expanded = true;
    queued_app.edit_queued();
    queued_app.handle(Event::Paste("".into()), &tx);
    assert!(queued_app.clipboard_paste_pending);
    queued_app.finish_clipboard_paste(Ok(super::paste::Paste::Text(" image.png".into())));
    assert_eq!(queued_app.editor.expanded_text(), "queued draft image.png");

    // 4. Permission reason editor
    let mut permission_app = super::render_test::app();
    permission_app.state.permission_request = Some(
        serde_json::from_value(serde_json::json!({"id":"two","tool":"write","input":"target"}))
            .unwrap(),
    );
    permission_app.handle(
        Event::Key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE)),
        &tx,
    );
    permission_app.handle(
        Event::Key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE)),
        &tx,
    );
    permission_app.handle(Event::Paste("".into()), &tx);
    assert!(permission_app.clipboard_paste_pending);
    permission_app.finish_clipboard_paste(Ok(super::paste::Paste::Text("see reason.png".into())));
    permission_app.handle(
        Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        &tx,
    );
    assert!(matches!(
        rx.try_recv().unwrap(),
        Command::RespondPermission { reason: Some(reason), .. } if reason == "see reason.png"
    ));
}

#[test]
fn ctrl_y_toggles_full_access_idle_busy_and_in_a_permission_popup_but_ignores_repeats() {
    use crossterm::event::KeyEventKind;
    for (busy, permission) in [(false, false), (true, false), (true, true)] {
        let (tx, mut rx) = mpsc::channel(8);
        let mut app = app();
        app.state.busy = busy;
        if permission {
            app.state.permission_request = Some(
                serde_json::from_value(serde_json::json!({
                    "id": "pending", "tool": "bash", "input": "pwd"
                }))
                .unwrap(),
            );
        }
        let press = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL);
        assert!(!app.handle(Event::Key(press), &tx));
        assert!(matches!(rx.try_recv().unwrap(), Command::ToggleFullAccess));
        assert_eq!(app.state.permission_request.is_some(), permission);
        // Holding the shortcut and the release that follows must not send another
        // command or leak into the permission reason editor.
        for kind in [KeyEventKind::Repeat, KeyEventKind::Release] {
            assert!(!app.handle(Event::Key(KeyEvent { kind, ..press }), &tx,));
            assert!(rx.try_recv().is_err());
        }
        assert!(!app.handle(Event::Key(press), &tx));
        assert!(matches!(rx.try_recv().unwrap(), Command::ToggleFullAccess));
    }
}

#[test]
fn exit_requires_two_distinct_presses_and_timeout_rearms_it() {
    use crossterm::event::KeyEventKind;
    use std::time::{Duration, Instant};
    let mut app = app();
    let (tx, _) = mpsc::channel(8);
    let key = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL);
    assert!(!app.handle(Event::Key(key), &tx));
    let deadline = app.exit_until.unwrap();
    assert!(!app.handle(
        Event::Key(KeyEvent {
            kind: KeyEventKind::Repeat,
            ..key
        }),
        &tx
    ));
    assert!(!app.handle(
        Event::Key(KeyEvent {
            kind: KeyEventKind::Release,
            ..key
        }),
        &tx
    ));
    assert_eq!(app.exit_until, Some(deadline));
    assert!(app.handle(Event::Key(key), &tx));

    let now = Instant::now();
    assert!(!app.request_exit(now));
    assert!(!app.request_exit(now + Duration::from_secs(1)));
    assert_eq!(app.exit_until, Some(now + Duration::from_secs(2)));
    assert!(app.request_exit(now + Duration::from_millis(1999)));
    assert!(!app.request_exit(now + Duration::from_secs(3)));
    app.tick(now + Duration::from_secs(4), &tx);
    assert!(app.exit_until.is_none());
}

#[test]
fn exit_hold_with_repeats_does_not_trigger_exit_until_second_press() {
    use crossterm::event::KeyEventKind;
    let mut app = app();
    let (tx, _) = mpsc::channel(8);
    let press = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL);
    let repeat = KeyEvent {
        kind: KeyEventKind::Repeat,
        ..press
    };
    let release = KeyEvent {
        kind: KeyEventKind::Release,
        ..press
    };

    // First press arms the exit confirmation.
    assert!(!app.handle(Event::Key(press), &tx));
    assert!(app.exit_until.is_some());
    let deadline = app.exit_until;

    // Autorepeat / long hold emits Repeat and Release events, which must not exit.
    for _ in 0..5 {
        assert!(!app.handle(Event::Key(repeat), &tx));
    }
    assert!(!app.handle(Event::Key(release), &tx));
    assert_eq!(app.exit_until, deadline);

    // A distinct second Press triggers exit.
    assert!(app.handle(Event::Key(press), &tx));
}

#[test]
fn first_exit_press_does_not_delete_text_in_a_queued_draft() {
    let mut app = app();
    let (tx, _) = mpsc::channel(8);
    app.editor.insert_str("queued draft");
    app.enqueue_input();
    app.queue.expanded = true;
    app.edit_queued();
    assert!(app.queue.editing.is_some());
    app.editor.move_cursor(CursorMove::Head);
    let key = Event::Key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL));
    assert!(!app.handle(key, &tx));
    assert_eq!(app.editor.expanded_text(), "queued draft");
}

#[test]
fn session_and_queue_screens_require_double_ctrl_d_too() {
    let (tx, _) = mpsc::channel(8);
    for queue in [false, true] {
        let mut app = app();
        if queue {
            app.queue.expanded = true;
        } else {
            app.screen = Screen::Sessions {
                entries: vec![],
                selected: 0,
                loading: false,
                scroll: 0,
                rows: 0,
            };
        }
        let key = Event::Key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL));
        assert!(!app.handle(key.clone(), &tx));
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
        assert!(super::render_test::screen(&terminal).contains("Press Ctrl+D again to exit"));
        assert!(app.handle(key, &tx));
    }
}

fn history_app() -> App {
    let mut app = app();
    app.state.items = vec![
        item("user", " first "),
        item("assistant", "not user input"),
        item("user", "你好\nsecond\n"),
        item("notice", "not user input either"),
        item("user", "latest"),
        item("user", "latest"),
    ];
    app
}

fn text(app: &App) -> String {
    app.editor.lines().join("\n")
}

#[test]
fn ctrl_c_copies_the_entire_draft_and_clears_only_on_success_without_cancelling() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.state.busy = true;
    app.editor.insert_str("  你好\nworld\n");
    app.editor.select_all();
    copy(&mut app, &tx);
    assert_eq!(app.clipboard.take().as_deref(), Some("  你好\nworld\n"));
    // Do not lose the draft if writing the clipboard request fails.
    assert_eq!(text(&app), "  你好\nworld\n");
    press(&mut app, &tx, KeyCode::Char('x'));
    assert_eq!(text(&app), "  你好\nworld\n");
    app.finish_clipboard_copy(Err(std::io::Error::other("clipboard failed")));
    assert_eq!(text(&app), "  你好\nworld\n");
    assert!(!app.input_pending());
    copy(&mut app, &tx);
    app.clipboard.take();
    app.finish_clipboard_copy(Ok(()));
    assert_eq!(text(&app), "");
    assert_eq!(app.editor.cursor(), (0, 0));
    assert!(app.state.busy);
    assert!(rx.try_recv().is_err());
    copy(&mut app, &tx);
    assert!(app.clipboard.is_none());
    press(&mut app, &tx, KeyCode::Esc);
    settle(&mut app, &tx);
    assert!(matches!(rx.try_recv().unwrap(), Command::Cancel));
}

#[test]
fn ctrl_c_and_history_do_not_modify_overlays_or_pending_input() {
    let (tx, _rx) = mpsc::channel(8);
    let mut app = history_app();
    app.editor.insert_str("draft");
    app.editor.move_cursor(CursorMove::Head);
    app.screen = Screen::Sessions {
        entries: vec![],
        selected: 0,
        loading: false,
        scroll: 0,
        rows: 0,
    };
    copy(&mut app, &tx);
    press(&mut app, &tx, KeyCode::Up);
    assert!(matches!(app.screen, Screen::Sessions { .. }));
    assert_eq!(text(&app), "draft");
    assert!(app.clipboard.is_none());
    app.screen = Screen::Conversation;
    app.pending_prompt = true;
    copy(&mut app, &tx);
    press(&mut app, &tx, KeyCode::Up);
    assert_eq!(text(&app), "draft");
    assert!(app.clipboard.is_none());
    app.pending_prompt = false;
    app.request_clipboard_paste();
    copy(&mut app, &tx);
    press(&mut app, &tx, KeyCode::Up);
    assert_eq!(text(&app), "draft");
    assert!(app.clipboard.is_none());
}

#[test]
fn up_recalls_each_user_message_including_duplicates_and_stops_at_the_oldest() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = history_app();
    // Browsing is also available while generation is running.
    app.state.busy = true;
    for expected in ["latest", "latest", "你好\nsecond\n", " first ", " first "] {
        press(&mut app, &tx, KeyCode::Up);
        assert_eq!(text(&app), expected);
        assert_eq!(app.editor.cursor(), (0, 0));
    }
    assert!(rx.try_recv().is_err());
}

#[test]
fn down_at_an_empty_input_no_longer_opens_the_background_picker() {
    let (tx, _rx) = mpsc::channel(8);
    let mut app = app();
    app.state.busy = true;
    app.state.background_tasks = vec![
        serde_json::from_value(serde_json::json!({
            "id": "agent",
            "kind": "agent",
            "status": "running",
            "description": "General: task",
            "output": ""
        }))
        .unwrap(),
    ];
    press(&mut app, &tx, KeyCode::Down);
    assert!(!app.queue.expanded);
    // Ctrl+O stays the only shortcut that opens it.
    assert!(!app.handle(
        Event::Key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL)),
        &tx,
    ));
    assert!(app.queue.expanded);
}

#[test]
fn down_browses_forward_and_restores_the_original_draft_cursor_and_undo() {
    let (tx, _rx) = mpsc::channel(8);
    let mut app = history_app();
    app.editor.insert_str("original draft");
    app.editor.move_cursor(CursorMove::Head);
    press(&mut app, &tx, KeyCode::Up);
    press(&mut app, &tx, KeyCode::Up);
    press(&mut app, &tx, KeyCode::Down);
    assert_eq!(text(&app), "latest");
    assert_eq!(app.editor.cursor(), (0, 6));
    press(&mut app, &tx, KeyCode::Down);
    assert_eq!(text(&app), "original draft");
    assert_eq!(app.editor.cursor(), (0, 0));
    assert!(!app.input_history.browsing());
    assert!(app.editor.undo());
    assert_eq!(text(&app), "");
}

#[test]
fn arrows_move_within_multiline_input_before_browsing_history() {
    let (tx, _rx) = mpsc::channel(8);
    let mut app = history_app();
    app.editor.insert_str("draft\nline");
    press(&mut app, &tx, KeyCode::Up);
    assert_eq!(text(&app), "draft\nline");
    assert_eq!(app.editor.cursor().0, 0);
    press(&mut app, &tx, KeyCode::Up);
    assert_eq!(app.editor.cursor(), (0, 0));
    assert!(!app.input_history.browsing());
    press(&mut app, &tx, KeyCode::Up);
    assert_eq!(text(&app), "latest");
    press(&mut app, &tx, KeyCode::Up);
    press(&mut app, &tx, KeyCode::Up);
    assert_eq!(text(&app), "你好\nsecond\n");
    press(&mut app, &tx, KeyCode::Down);
    assert_eq!(app.editor.cursor().0, 1);
    press(&mut app, &tx, KeyCode::Down);
    assert_eq!(app.editor.cursor().0, 2);
    assert_eq!(text(&app), "你好\nsecond\n");
    press(&mut app, &tx, KeyCode::Down);
    assert_eq!(text(&app), "latest");
}

#[test]
fn wrapped_unicode_input_uses_visual_rows_for_up_and_down() {
    let (tx, _rx) = mpsc::channel(8);
    let mut app = history_app();
    app.editor
        .insert_str("这是自动折行的中文草稿这是自动折行的中文草稿");
    let draft = text(&app);
    let mut terminal = Terminal::new(TestBackend::new(20, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(app.editor.screen_cursor().row > 0);
    press(&mut app, &tx, KeyCode::Up);
    assert_eq!(text(&app), draft);
    assert!(!app.input_history.browsing());
    app.editor.move_cursor(CursorMove::Jump(0, 0));
    press(&mut app, &tx, KeyCode::Up);
    assert_eq!(text(&app), "latest");
    press(&mut app, &tx, KeyCode::Down);
    assert_eq!(text(&app), draft);
}

#[test]
fn recalled_long_messages_collapse_and_the_browsing_draft_keeps_its_paste() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    let long = (0..12)
        .map(|line| format!("line {line}"))
        .collect::<Vec<_>>()
        .join("\n");
    app.state.items = vec![item("user", &long)];
    app.handle(Event::Paste(long.clone()), &tx);
    assert_eq!(text(&app), "[paste #1 +12 lines]");
    app.editor.move_cursor(CursorMove::Jump(0, 0));
    press(&mut app, &tx, KeyCode::Up);
    assert_eq!(text(&app), "[paste #2 +12 lines]");
    // The saved draft still expands to the paste it was created from.
    press(&mut app, &tx, KeyCode::Down);
    assert_eq!(text(&app), "[paste #1 +12 lines]");
    press(&mut app, &tx, KeyCode::Enter);
    assert!(matches!(rx.try_recv().unwrap(), Command::Prompt(prompt) if prompt == long));
}

#[test]
fn edits_pastes_and_copying_exit_history_browsing() {
    let (tx, _rx) = mpsc::channel(8);
    for event in [
        Event::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)),
        Event::Paste("x".into()),
        Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT)),
    ] {
        let mut app = history_app();
        press(&mut app, &tx, KeyCode::Up);
        app.handle(event, &tx);
        assert!(!app.input_history.browsing());
        let edited = text(&app);
        app.editor.move_cursor(CursorMove::Jump(0, 0));
        press(&mut app, &tx, KeyCode::Up);
        press(&mut app, &tx, KeyCode::Down);
        assert_eq!(text(&app), edited);
    }
    let mut app = history_app();
    press(&mut app, &tx, KeyCode::Up);
    app.request_clipboard_paste();
    app.finish_clipboard_paste(Ok(super::paste::Paste::Text("paste".into())));
    assert!(!app.input_history.browsing());
    app.editor.move_cursor(CursorMove::Jump(0, 0));
    press(&mut app, &tx, KeyCode::Up);
    copy(&mut app, &tx);
    app.clipboard.take();
    app.finish_clipboard_copy(Ok(()));
    press(&mut app, &tx, KeyCode::Down);
    assert_eq!(text(&app), "");
}

#[test]
fn only_acknowledged_messages_are_recalled_and_session_changes_reset_browsing() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.editor.insert_str("failed");
    press(&mut app, &tx, KeyCode::Enter);
    assert!(matches!(rx.try_recv().unwrap(), Command::Prompt(_)));
    app.update(Update::Error(Some(Action::Prompt), "failed to send".into()));
    app.editor = super::input::draft();
    press(&mut app, &tx, KeyCode::Up);
    assert_eq!(text(&app), "");
    app.editor.insert_str("sent");
    press(&mut app, &tx, KeyCode::Enter);
    rx.try_recv().unwrap();
    let mut state = app.state.clone();
    state.items.push(item("user", "sent"));
    app.update(Update::Applied(Action::Prompt, state));
    press(&mut app, &tx, KeyCode::Up);
    assert_eq!(text(&app), "sent");
    let mut state = app.state.clone();
    state.session_id = "resumed".into();
    state.items = vec![item("user", "restored message")];
    app.update(Update::Applied(Action::Session, state));
    assert!(!app.input_history.browsing());
    press(&mut app, &tx, KeyCode::Up);
    assert_eq!(text(&app), "restored message");
    let mut state = app.state.clone();
    state.session_id = "new".into();
    state.items.clear();
    app.update(Update::Applied(Action::Session, state));
    press(&mut app, &tx, KeyCode::Up);
    assert_eq!(text(&app), "");
}

fn press_alt(app: &mut App, tx: &mpsc::Sender<Command>, code: KeyCode) {
    assert!(!app.handle(Event::Key(KeyEvent::new(code, KeyModifiers::ALT)), tx));
}

/// Build an alternating conversation where tool blocks sit between messages, then
/// render once so the transcript cache knows the message layout.
fn jump_app(
    width: u16,
    height: u16,
) -> (
    App,
    Terminal<TestBackend>,
    mpsc::Sender<Command>,
    mpsc::Receiver<Command>,
) {
    let (tx, rx) = mpsc::channel(8);
    let mut app = app();
    app.state.items = vec![
        item("user", "first user\nline\nline\nline"),
        item("assistant", "first reply\n\nline\n\nline\n\nline\n\nline"),
        serde_json::from_value(
            serde_json::json!({"kind":"toolCall", "text":"", "toolName":"bash",
            "output":"output\n".repeat(8), "status":"success"}),
        )
        .unwrap(),
        item("assistant", "second reply\n\nline\n\nline\n\nline\n\nline"),
        item("user", "second user\nline\nline\nline"),
        item("assistant", "third reply\n\nline\n\nline\n\nline\n\nline"),
    ];
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    (app, terminal, tx, rx)
}

#[test]
fn alt_down_jumps_to_bottom_and_alt_up_walks_back_over_turn_boundaries() {
    let (mut app, mut terminal, tx, _rx) = jump_app(80, 12);
    // Start scrolled up somewhere in the middle.
    app.scroll_from_bottom = 20;
    press_alt(&mut app, &tx, KeyCode::Down);
    assert_eq!(app.scroll_from_bottom, 0);

    // Walk upward. Each Alt+Up moves to the previous user message or turn-final
    // agent message and stops changing once the first message is reached.
    let mut scrolls = vec![app.scroll_from_bottom];
    for _ in 0..10 {
        press_alt(&mut app, &tx, KeyCode::Up);
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
        scrolls.push(app.scroll_from_bottom);
    }
    // Scrolling up never moves toward the bottom after the first jump.
    assert!(scrolls[1] > 0, "{scrolls:?}");
    for pair in scrolls.windows(2) {
        assert!(pair[1] >= pair[0], "{scrolls:?}");
    }
    // The two intermediate agent replies are not landing points: the walk stops
    // at one boundary per turn plus the earliest user message.
    let landed: std::collections::BTreeSet<usize> = scrolls
        .iter()
        .copied()
        .filter(|scroll| *scroll > 0)
        .collect();
    assert_eq!(landed.len(), 3, "{scrolls:?}");
    // It settles (stays put) once it reaches the earliest message.
    assert_eq!(
        scrolls[scrolls.len() - 1],
        scrolls[scrolls.len() - 2],
        "{scrolls:?}"
    );
    // The walk stops at the top of the transcript (clamped), never past the start.
    assert!(app.scroll_from_bottom > 0, "{scrolls:?}");

    // Alt+Down returns to the bottom from anywhere.
    press_alt(&mut app, &tx, KeyCode::Down);
    assert_eq!(app.scroll_from_bottom, 0);
}

#[test]
fn escape_aborts_only_running_generation_and_the_band_clears_on_the_next_turn() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    // Idle: Esc is not an abort and must not reserve the band.
    press(&mut app, &tx, KeyCode::Esc);
    settle(&mut app, &tx);
    assert!(rx.try_recv().is_err());
    assert!(!app.working_visible());
    assert!(!app.working.is_aborted());
    // Running: the abort is reported by the working band.
    app.state.busy = true;
    app.working.begin(1_000);
    press(&mut app, &tx, KeyCode::Esc);
    settle(&mut app, &tx);
    assert!(matches!(rx.try_recv().unwrap(), Command::Cancel));
    assert!(app.working.is_aborted());
    assert!(app.working_visible());
    let mut terminal = Terminal::new(TestBackend::new(40, 8)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let text = super::render_test::screen(&terminal);
    assert!(text.contains("x Aborted"));
    // The cancelled turn ends; the message stays until the next submission.
    let mut idle = app.state.clone();
    idle.busy = false;
    app.update(Update::State(idle));
    assert!(app.working.is_aborted());
    app.editor.insert_str("next");
    press(&mut app, &tx, KeyCode::Enter);
    assert!(matches!(rx.try_recv().unwrap(), Command::Prompt(text) if text == "next"));
    // Submitting restarts the animation immediately; the band never shows stale text.
    assert!(!app.working.is_aborted());
    assert!(app.input_pending());
    assert!(
        !app.working
            .line(super::display::now_ms())
            .to_string()
            .contains("Aborted")
    );
    // The next busy poll anchors the frames, and the sweep starts on the spinner.
    let mut running = app.state.clone();
    running.busy = true;
    app.update(Update::State(running));
    assert!(!app.working.is_aborted());
    let line = app.working.line(super::display::now_ms());
    assert_eq!(line.spans[0].style, super::theme::Theme::text());
}

#[test]
fn session_paging_flips_the_view_and_keeps_the_selection_on_its_row() {
    use crate::protocol::SessionSummary;
    let (tx, _rx) = mpsc::channel(8);
    let mut app = app();
    app.screen = Screen::Sessions {
        entries: (0..30)
            .map(|index| SessionSummary {
                id: format!("id{index:02}"),
                title: format!("session {index:02}"),
                updated_at: index as f64,
            })
            .collect(),
        selected: 0,
        loading: false,
        scroll: 0,
        rows: 10,
    };
    press(&mut app, &tx, KeyCode::PageDown);
    press(&mut app, &tx, KeyCode::PageDown);
    press(&mut app, &tx, KeyCode::PageDown);
    press(&mut app, &tx, KeyCode::PageUp);
    let Screen::Sessions {
        selected, scroll, ..
    } = &app.screen
    else {
        panic!("session list closed");
    };
    // The last page parks the selection on the final entry; paging back keeps
    // it on its screen row, so it lands on the tenth entry of the middle page.
    assert_eq!((*selected, *scroll), (19, 10));
}

#[test]
fn steering_clears_the_abort_warning_without_showing_it_for_the_new_turn() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.state.busy = true;
    app.working.begin(1_000);
    press(&mut app, &tx, KeyCode::Esc);
    settle(&mut app, &tx);
    assert!(matches!(rx.try_recv().unwrap(), Command::Cancel));
    assert!(app.working.is_aborted());
    // A steer takes over immediately, so the warning must not survive into it.
    app.editor.insert_str("steer instead");
    press_alt(&mut app, &tx, KeyCode::Enter);
    assert!(matches!(rx.try_recv().unwrap(), Command::Steer(text) if text == "steer instead"));
    assert!(!app.working.is_aborted());
    assert!(app.input_pending());
    let mut terminal = Terminal::new(TestBackend::new(40, 8)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let text = super::render_test::screen(&terminal);
    assert!(!text.contains("Aborted"), "{text}");
    assert!(text.contains("..."), "{text}");
}
