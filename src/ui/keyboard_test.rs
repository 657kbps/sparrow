use super::{Action, App, Command, Screen, Update, render, render_test::app};
use crate::protocol::ConversationItem;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend};
use ratatui_textarea::CursorMove;
use tokio::sync::mpsc;

fn press(app: &mut App, tx: &mpsc::Sender<Command>, code: KeyCode) {
    assert!(!app.handle(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)), tx));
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
        Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT)),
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
