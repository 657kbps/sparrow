use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use tokio::sync::mpsc;

use super::{Action, App, Command, Screen, Update};
use crate::protocol::{AgentState, UiOptions};

fn state() -> AgentState {
    AgentState {
        session_id: "test".into(),
        cwd: "/project".into(),
        ui: UiOptions {
            thinking_max_lines: 6,
            tool_max_lines: 8,
        },
        revision: 0,
        busy: false,
        items: vec![],
        model_name: "Model".into(),
        thinking_level: "off".into(),
        context_window: 272_000,
        context_tokens: 0,
        error: None,
        permission_request: None,
        mcp_servers: vec![],
    }
}
#[test]
fn new_shortcuts_route_to_core_and_overlays_keep_the_draft() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = App::new(state());
    app.editor.insert_str("draft");
    app.state.busy = true;
    app.handle(key(KeyCode::Char('p'), KeyModifiers::CONTROL), &tx);
    assert!(matches!(rx.try_recv().unwrap(), Command::CycleModel));
    app.handle(key(KeyCode::BackTab, KeyModifiers::SHIFT), &tx);
    assert!(matches!(rx.try_recv().unwrap(), Command::CycleThinking));
    app.handle(key(KeyCode::Char('h'), KeyModifiers::CONTROL), &tx);
    assert!(matches!(app.screen, Screen::Help { .. }));
    app.handle(key(KeyCode::Esc, KeyModifiers::NONE), &tx);
    assert_eq!(app.editor.lines().join("\n"), "draft");
    app.handle(key(KeyCode::Char('n'), KeyModifiers::CONTROL), &tx);
    assert!(rx.try_recv().is_err());
    app.state.busy = false;
    app.handle(key(KeyCode::Char('n'), KeyModifiers::CONTROL), &tx);
    assert!(matches!(rx.try_recv().unwrap(), Command::NewSession));
    assert_eq!(app.editor.lines().join("\n"), "draft");
    app.update(Update::Error(Some(Action::Session), "cannot create".into()));
    assert_eq!(app.editor.lines().join("\n"), "draft");
    app.update(Update::Applied(Action::Session, state()));
    assert_eq!(app.editor.lines().join("\n"), "");
}
#[test]
fn session_picker_selects_resumes_and_does_not_resume_while_busy() {
    use crate::protocol::SessionSummary;
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = App::new(state());
    app.handle(key(KeyCode::Char('r'), KeyModifiers::CONTROL), &tx);
    assert!(matches!(rx.try_recv().unwrap(), Command::ListSessions));
    let entries = vec![
        SessionSummary {
            id: "test".into(),
            title: "First".into(),
            updated_at: 1.0,
        },
        SessionSummary {
            id: "second".into(),
            title: "Second".into(),
            updated_at: 2.0,
        },
    ];
    app.update(Update::Sessions(entries.clone()));
    app.handle(key(KeyCode::Down, KeyModifiers::NONE), &tx);
    app.state.busy = true;
    app.handle(key(KeyCode::Enter, KeyModifiers::NONE), &tx);
    assert!(rx.try_recv().is_err());
    assert!(matches!(app.screen, Screen::Conversation));
    app.state.busy = false;
    app.handle(key(KeyCode::Char('r'), KeyModifiers::CONTROL), &tx);
    assert!(matches!(rx.try_recv().unwrap(), Command::ListSessions));
    app.update(Update::Sessions(entries));
    app.handle(key(KeyCode::Down, KeyModifiers::NONE), &tx);
    app.handle(key(KeyCode::Enter, KeyModifiers::NONE), &tx);
    assert!(matches!(rx.try_recv().unwrap(), Command::ResumeSession(id) if id == "second"));
    app.update(Update::Applied(Action::Session, state()));
    assert!(matches!(app.screen, Screen::Conversation));
}
#[test]
fn mouse_wheel_scrolls_only_the_message_viewport_and_can_return_to_tail() {
    use crossterm::event::{MouseEvent, MouseEventKind};
    use ratatui::layout::Rect;
    let (tx, _) = mpsc::channel(8);
    let mut app = App::new(state());
    app.message_area = Rect::new(1, 1, 78, 17);
    let wheel = |kind, row| {
        Event::Mouse(MouseEvent {
            kind,
            column: 4,
            row,
            modifiers: KeyModifiers::NONE,
        })
    };
    app.handle(wheel(MouseEventKind::ScrollUp, 4), &tx);
    assert_eq!(app.scroll_from_bottom, 3);
    app.handle(wheel(MouseEventKind::ScrollUp, 20), &tx);
    assert_eq!(app.scroll_from_bottom, 3);
    app.handle(wheel(MouseEventKind::ScrollDown, 4), &tx);
    assert_eq!(app.scroll_from_bottom, 0);
}
#[test]
fn removed_slash_commands_are_sent_as_normal_text() {
    for text in ["/help", "/quit"] {
        let (tx, mut rx) = mpsc::channel(8);
        let mut app = App::new(state());
        app.editor.insert_str(text);
        assert!(!app.handle(key(KeyCode::Enter, KeyModifiers::NONE), &tx));
        assert!(matches!(rx.try_recv().unwrap(), Command::Prompt(value) if value == text));
    }
}

fn key(code: KeyCode, modifiers: KeyModifiers) -> Event {
    Event::Key(KeyEvent::new(code, modifiers))
}

#[test]
fn submits_once_preserves_failed_drafts_and_clears_acknowledged_input() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = App::new(state());
    app.handle(Event::Paste("hello\nworld".into()), &tx);
    app.handle(key(KeyCode::Enter, KeyModifiers::NONE), &tx);
    assert!(app.busy());
    assert!(matches!(rx.try_recv().unwrap(), Command::Prompt(text) if text == "hello\nworld"));
    app.handle(key(KeyCode::Enter, KeyModifiers::NONE), &tx);
    assert!(rx.try_recv().is_err());
    app.update(Update::Error(
        Some(Action::Prompt),
        "network unavailable".into(),
    ));
    assert_eq!(app.editor.lines().join("\n"), "hello\nworld");
    app.handle(key(KeyCode::Enter, KeyModifiers::NONE), &tx);
    app.update(Update::State(state()));
    assert!(app.pending_prompt);
    assert_eq!(app.editor.lines().join("\n"), "hello\nworld");
    app.update(Update::Applied(Action::Prompt, state()));
    assert_eq!(app.editor.lines().join("\n"), "");
}
#[test]
fn session_replacement_blocks_edits_until_acknowledged_and_preserves_failed_drafts() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = App::new(state());
    app.editor.insert_str("original draft");
    app.handle(key(KeyCode::Char('n'), KeyModifiers::CONTROL), &tx);
    assert!(matches!(rx.try_recv().unwrap(), Command::NewSession));
    for event in [
        Event::Paste("new text".into()),
        key(KeyCode::Char('x'), KeyModifiers::NONE),
        key(KeyCode::Enter, KeyModifiers::ALT),
        key(KeyCode::Char('j'), KeyModifiers::CONTROL),
    ] {
        app.handle(event, &tx);
    }
    assert_eq!(app.editor.lines().join("\n"), "original draft");
    app.update(Update::Error(
        Some(Action::Session),
        "cannot replace".into(),
    ));
    app.handle(Event::Paste(" kept".into()), &tx);
    assert_eq!(app.editor.lines().join("\n"), "original draft kept");
}

#[test]
fn connection_recovery_keeps_diagnostics_and_drafts_without_duplicating_errors() {
    let mut app = App::new(state());
    app.editor.insert_str("draft");
    app.update(Update::Error(None, "connection unavailable".into()));
    app.update(Update::Error(None, "connection unavailable".into()));
    assert_eq!(app.diagnostics.len(), 1);
    assert_eq!(app.diagnostics[0].item.text, "connection unavailable");
    app.update(Update::State(state()));
    assert_eq!(app.diagnostics.len(), 1);
    app.update(Update::Error(None, "connection unavailable".into()));
    assert_eq!(app.diagnostics.len(), 2);
    app.update(Update::Error(
        Some(Action::Prompt),
        "submission failed".into(),
    ));
    app.update(Update::State(state()));
    assert_eq!(app.diagnostics.len(), 3);
    assert_eq!(app.diagnostics[2].item.text, "submission failed");
    assert_eq!(app.editor.lines().join("\n"), "draft");
}

#[test]
fn handles_newlines_scroll_cancel_and_exit() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = App::new(state());
    app.handle(key(KeyCode::Char('j'), KeyModifiers::CONTROL), &tx);
    assert_eq!(app.editor.lines().len(), 2);
    app.handle(key(KeyCode::PageUp, KeyModifiers::NONE), &tx);
    assert_eq!(app.scroll_from_bottom, 10);
    app.handle(key(KeyCode::End, KeyModifiers::CONTROL), &tx);
    assert_eq!(app.scroll_from_bottom, 0);
    app.state.busy = true;
    assert!(!app.handle(key(KeyCode::Char('c'), KeyModifiers::CONTROL), &tx));
    assert!(matches!(rx.try_recv().unwrap(), Command::Cancel));
    app.state.busy = false;
    assert!(!app.handle(key(KeyCode::Char('c'), KeyModifiers::CONTROL), &tx));
    assert!(app.handle(key(KeyCode::Char('d'), KeyModifiers::CONTROL), &tx));
}
