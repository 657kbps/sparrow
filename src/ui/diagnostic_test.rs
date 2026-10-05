use super::{
    Action, App, Command, Screen, Update, render,
    render_test::{app, screen},
    theme::Theme,
};
use crate::protocol::{ConversationItem, ItemKind};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend};
use serde_json::json;
use tokio::sync::mpsc;

fn item(kind: &str, text: &str) -> ConversationItem {
    serde_json::from_value(json!({"kind":kind,"text":text})).unwrap()
}

#[test]
fn first_successful_worktree_clears_preparation_help_and_errors() {
    let mut app = app();
    app.show_help();
    app.record_error("PREPARATION_ERROR".into());
    let mut state = app.state.clone();
    let mut created = item("notice", "Worktree created (title-style)");
    created.status = Some("worktreeCreated".into());
    state.items = vec![
        created,
        item("user", "/worktree title task"),
        item("assistant", "done"),
    ];
    app.update(Update::Applied(Action::Prompt, state));
    assert!(app.help.is_none());
    assert!(app.diagnostics.is_empty());
    let text = super::render_test::rendered_screen(&mut app);
    assert!(text.contains("/worktree title task"));
    assert!(!text.contains("PREPARATION_ERROR"));
    assert!(!text.contains("Worktree created"));
}

#[test]
fn generation_errors_are_recorded_once_per_failure_and_survive_successful_operations() {
    let mut app = app();
    let mut state = app.state.clone();
    state.items = vec![
        item("user", "question"),
        item("assistant", "partial answer"),
    ];
    state.error = Some("Model request failed".into());
    app.update(Update::State(state.clone()));
    state.revision += 1;
    app.update(Update::State(state.clone()));
    app.update(Update::Applied(Action::Selection, state.clone()));
    assert_eq!(app.diagnostics.len(), 1);
    assert_eq!(app.diagnostics[0].after, 2);
    assert_eq!(app.diagnostics[0].item.kind, ItemKind::Notice);

    state.error = None;
    app.update(Update::Applied(Action::Prompt, state.clone()));
    state.error = Some("Model request failed".into());
    app.update(Update::State(state));
    assert_eq!(app.diagnostics.len(), 2);
}

#[test]
fn generation_error_causes_are_visible_in_the_transcript() {
    let mut app = app();
    let mut state = app.state.clone();
    let error = anyhow::anyhow!("Connection reset by peer")
        .context("Failed to read model response body")
        .context("Invalid model event stream");
    state.error = Some(crate::logging::error(&error));
    app.update(Update::State(state));
    let text = super::render_test::rendered_screen(&mut app);
    assert!(text.contains("Invalid model event stream"), "{text}");
    assert!(
        text.contains("Failed to read model response body"),
        "{text}"
    );
    assert!(text.contains("Connection reset by peer"), "{text}");
}

#[test]
fn initial_errors_are_visible_and_session_changes_clear_old_diagnostics() {
    let mut state = app().state;
    state.error = Some("Initial error".into());
    let mut app = App::new(state.clone());
    assert_eq!(app.diagnostics[0].item.text, "Initial error");
    app.update(Update::Error(None, "Connection failed".into()));
    state.session_id = "new-session".into();
    state.error = None;
    app.update(Update::Applied(Action::Session, state.clone()));
    assert!(app.diagnostics.is_empty());
    app.update(Update::Error(None, "Connection failed".into()));
    assert_eq!(app.diagnostics.len(), 1);

    state.session_id = "resumed-session".into();
    state.error = Some("Resumed error".into());
    app.update(Update::State(state));
    assert_eq!(app.diagnostics.len(), 1);
    assert_eq!(app.diagnostics[0].item.text, "Resumed error");
}

#[test]
fn session_errors_return_to_the_conversation_and_preserve_the_session_and_draft() {
    let mut app = app();
    app.editor.insert_str("draft");
    app.scroll_from_bottom = 10;
    app.screen = Screen::Sessions {
        entries: vec![],
        selected: 0,
        loading: true,
        scroll: 0,
        rows: 0,
    };
    app.update(Update::Error(Some(Action::Session), "Cannot resume".into()));
    assert!(matches!(app.screen, Screen::Conversation));
    assert_eq!(app.state.session_id, "test");
    assert_eq!(app.editor.lines().join("\n"), "draft");
    assert_eq!(app.scroll_from_bottom, 0);
    assert_eq!(app.diagnostics[0].item.text, "Cannot resume");
}

#[test]
fn diagnostics_never_enter_core_items_or_submitted_prompts() {
    let mut app = app();
    app.state.items = vec![item("user", "original question")];
    let original = app.state.items.clone();
    app.record_error("PRIVATE_UI_ERROR".into());
    app.editor.insert_str("next question");
    let (tx, mut rx) = mpsc::channel(8);
    app.handle(
        Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        &tx,
    );
    assert!(matches!(rx.try_recv().unwrap(), Command::Prompt(text) if text == "next question"));
    assert_eq!(app.state.items, original);
    assert!(
        !serde_json::to_string(&app.state)
            .unwrap()
            .contains("PRIVATE_UI_ERROR")
    );
    app.update(Update::Applied(Action::Prompt, app.state.clone()));
    assert_eq!(app.diagnostics[0].item.text, "PRIVATE_UI_ERROR");
}

#[test]
fn multiline_errors_render_in_the_transcript_not_the_status_bar() {
    let mut app = app();
    app.update(Update::Error(
        Some(Action::Prompt),
        format!("ERROR_START\n{}\nERROR_END", "long explanation ".repeat(8)),
    ));
    let mut state = app.state.clone();
    state.error = Some("MODEL_ERROR".into());
    app.update(Update::State(state));
    let mut terminal = Terminal::new(TestBackend::new(40, 24)).unwrap();
    terminal
        .draw(|frame| {
            render::render_frame(frame, &mut app);
        })
        .unwrap();
    let text = screen(&terminal);
    assert!(text.contains("ERROR_START"));
    assert!(text.contains("ERROR_END"));
    assert!(text.contains("MODEL_ERROR"));
    let status = text.lines().nth(21).unwrap();
    assert!(status.contains("0.0%/272K"));
    assert!(status.contains("Core Model"));
    assert!(!status.contains("ERROR"));
    let row = text
        .lines()
        .position(|line| line.contains("MODEL_ERROR"))
        .unwrap() as u16;
    assert!(row < app.message_area.bottom());
    assert_eq!(
        terminal.backend().buffer()[(2, row)].fg,
        Theme::error().fg.unwrap()
    );
}

#[test]
fn diagnostic_messages_stay_before_later_replies_and_support_scrolling() {
    let mut app = app();
    app.state.items = vec![item("user", "BEFORE")];
    app.record_error("ERROR_BETWEEN".into());
    let mut state = app.state.clone();
    state.items.push(item("assistant", "AFTER"));
    app.update(Update::State(state));
    let mut terminal = Terminal::new(TestBackend::new(40, 24)).unwrap();
    terminal
        .draw(|frame| {
            render::render_frame(frame, &mut app);
        })
        .unwrap();
    let text = screen(&terminal);
    assert!(text.find("BEFORE").unwrap() < text.find("ERROR_BETWEEN").unwrap());
    assert!(text.find("ERROR_BETWEEN").unwrap() < text.find("AFTER").unwrap());

    app.record_error(format!(
        "LONG_START\n{}LONG_END",
        "error details\n".repeat(50)
    ));
    terminal
        .draw(|frame| {
            render::render_frame(frame, &mut app);
        })
        .unwrap();
    assert!(screen(&terminal).contains("LONG_END"));
    app.scroll_from_bottom = 40;
    terminal
        .draw(|frame| {
            render::render_frame(frame, &mut app);
        })
        .unwrap();
    assert!(screen(&terminal).contains("LONG_START"));
    assert!(!screen(&terminal).contains("LONG_END"));
}

#[test]
fn diagnostics_survive_core_item_truncation_and_empty_snapshots() {
    let mut app = app();
    app.state.items = vec![item("assistant", "partial")];
    app.record_error("FIRST_ERROR".into());
    let mut state = app.state.clone();
    state.items.clear();
    app.update(Update::State(state));
    app.record_error("SECOND_ERROR".into());
    let mut terminal = Terminal::new(TestBackend::new(40, 24)).unwrap();
    terminal
        .draw(|frame| {
            render::render_frame(frame, &mut app);
        })
        .unwrap();
    let text = screen(&terminal);
    assert_eq!(text.matches("FIRST_ERROR").count(), 1);
    assert_eq!(text.matches("SECOND_ERROR").count(), 1);
    assert!(text.find("FIRST_ERROR").unwrap() < text.find("SECOND_ERROR").unwrap());
    assert!(app.state.items.is_empty());
}

#[test]
fn local_command_failures_are_messages_and_preserve_the_draft() {
    let mut app = app();
    app.editor.insert_str("draft");
    let (tx, rx) = mpsc::channel(1);
    drop(rx);
    app.handle(
        Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        &tx,
    );
    assert_eq!(app.diagnostics.len(), 1);
    assert!(
        app.diagnostics[0]
            .item
            .text
            .starts_with("Cannot send command:")
    );
    assert_eq!(app.editor.lines().join("\n"), "draft");
    assert!(!app.pending_prompt);
}
