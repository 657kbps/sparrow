use super::{Action, App, Command, Screen, Update, help, render, render_test::app};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend, style::Modifier};
use tokio::sync::mpsc;

fn press(app: &mut App, tx: &mpsc::Sender<Command>, code: KeyCode) {
    assert!(!app.handle(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)), tx));
}

fn draw(app: &mut App, width: u16, height: u16) -> Terminal<TestBackend> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| render::render(frame, app)).unwrap();
    terminal
}

fn text(terminal: &Terminal<TestBackend>) -> String {
    let buffer = terminal.backend().buffer();
    buffer
        .content
        .chunks(usize::from(buffer.area.width))
        .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn help_is_a_local_command_available_while_generating_and_does_not_touch_core_state() {
    for busy in [false, true] {
        for command in ["/help", " /help ", "/h"] {
            let (tx, mut rx) = mpsc::channel(8);
            let mut app = app();
            app.state.busy = busy;
            let before = serde_json::to_value(&app.state).unwrap();
            app.editor.insert_str(command);
            press(&mut app, &tx, KeyCode::Enter);
            assert!(matches!(app.screen, Screen::Conversation));
            assert!(rx.try_recv().is_err());
            assert!(!app.input_pending());
            assert_eq!(app.editor.lines(), &[""]);
            assert!(app.diagnostics.is_empty());
            assert!(app.notifications.is_empty());
            assert!(help::is_help(&app.help.as_ref().unwrap().item));
            assert_eq!(serde_json::to_value(&app.state).unwrap(), before);
            assert!(!before.to_string().contains("Keyboard shortcuts"));
            assert!(App::new(app.state.clone()).help.is_none());
        }
    }
}

#[test]
fn help_has_aligned_columns_neutral_colors_and_includes_queue_shortcuts() {
    let (tx, _rx) = mpsc::channel(8);
    let mut app = app();
    app.editor.insert_str("/help");
    press(&mut app, &tx, KeyCode::Enter);
    let terminal = draw(&mut app, 80, 32);
    let screen = text(&terminal);
    let title = screen
        .lines()
        .position(|line| line.contains("Keyboard shortcuts"))
        .unwrap() as u16;
    assert!(title < app.message_area.bottom());
    for key in ["Ctrl+D", "Alt+Enter", "Ctrl+O", "Ctrl+↓", "Ctrl+↑"] {
        assert!(screen.contains(key));
    }
    assert!(screen.contains("Ctrl+A / Del"));
    assert!(!screen.contains("Ctrl+A / Ctrl+D"));
    let mut column = None;
    for description in [
        "Send message",
        "New line",
        "Paste text or image",
        "Switch model",
        "Session list",
        "MCP servers",
        "Scroll messages",
        "Press twice within 1s to exit",
    ] {
        let (y, line) = screen
            .lines()
            .enumerate()
            .find(|(_, line)| line.contains(description))
            .unwrap();
        let x = line.find(description).unwrap() as u16;
        assert_eq!(*column.get_or_insert(x), x);
        assert!(y < usize::from(app.message_area.bottom()));
        assert_eq!(
            terminal.backend().buffer()[(x, y as u16)].fg,
            super::theme::Theme::muted().fg.unwrap()
        );
    }
    assert!(
        terminal.backend().buffer()[(2, title)]
            .modifier
            .contains(Modifier::BOLD)
    );
    assert_eq!(
        terminal.backend().buffer()[(2, title)].fg,
        super::theme::Theme::text().fg.unwrap()
    );
    assert!(!screen.contains("Ctrl+H") && !screen.contains("Ctrl+N"));
    assert!(!screen.contains("/resume") && !screen.contains("/mcp"));
    for (label, description) in [("Ctrl+R", "Session list"), ("Ctrl +`", "MCP servers")] {
        let row = screen
            .lines()
            .find(|line| line.contains(description))
            .unwrap();
        assert_eq!(row.split(description).next().unwrap().trim(), label);
    }
}

#[test]
fn narrow_help_uses_stacked_rows_and_tiny_windows_render_safely() {
    let content = help::content(24);
    let keys = content
        .lines
        .iter()
        .position(|line| line.to_string() == "Ctrl+V")
        .unwrap();
    assert_eq!(content.lines[keys + 1].to_string(), "  Paste text or image");
    let wide = help::content(76);
    assert!(
        wide.lines
            .iter()
            .any(|line| line.to_string().contains("Ctrl+V")
                && line.to_string().contains("Paste text or image"))
    );
    for width in [1, 5, 20, 40, 80] {
        for height in [1, 6, 24, 60] {
            let mut app = app();
            app.show_help();
            let terminal = draw(&mut app, width, height);
            if width == 80 && height == 60 {
                assert!(text(&terminal).contains("Keyboard shortcuts"));
            }
        }
    }
}

#[test]
fn repeated_help_refreshes_one_block_and_polls_or_other_actions_do_not_remove_it() {
    let (tx, _rx) = mpsc::channel(8);
    let mut app = app();
    app.show_help();
    app.state.items.push(
        serde_json::from_value(serde_json::json!({"kind": "assistant", "text": "A later reply"}))
            .unwrap(),
    );
    app.editor.insert_str("/help");
    press(&mut app, &tx, KeyCode::Enter);
    assert_eq!(app.help.as_ref().unwrap().after, 1);
    assert_eq!(
        text(&draw(&mut app, 80, 40))
            .matches("Keyboard shortcuts")
            .count(),
        1
    );
    app.update(Update::State(app.state.clone()));
    app.update(Update::Applied(Action::Reload, app.state.clone()));
    assert!(app.help.is_some());
    app.update(Update::Error(Some(Action::Session), "Cannot resume".into()));
    assert!(app.help.is_some());
}

#[test]
fn help_disappears_on_session_changes_and_is_not_restored_when_switching_back() {
    let mut app = app();
    let original = app.state.clone();
    app.show_help();
    let mut other = original.clone();
    other.session_id = "other".into();
    app.update(Update::Applied(Action::Session, other));
    assert!(app.help.is_none());
    assert!(!text(&draw(&mut app, 80, 24)).contains("Keyboard shortcuts"));
    app.update(Update::Applied(Action::Session, original.clone()));
    assert!(app.help.is_none());
    app.show_help();
    let mut state = original;
    state.session_id = "external-switch".into();
    app.update(Update::State(state));
    assert!(app.help.is_none());
}

#[test]
fn help_survives_snapshot_truncation_and_merges_with_errors_and_later_messages() {
    let mut app = app();
    app.state.items.push(
        serde_json::from_value(serde_json::json!({"kind": "assistant", "text": "Before help"}))
            .unwrap(),
    );
    app.show_help();
    let mut state = app.state.clone();
    state.items.push(
        serde_json::from_value(serde_json::json!({"kind": "assistant", "text": "After help"}))
            .unwrap(),
    );
    app.update(Update::State(state));
    app.record_error("Later error".into());
    let screen = text(&draw(&mut app, 80, 60));
    assert!(screen.find("Before help").unwrap() < screen.find("Keyboard shortcuts").unwrap());
    assert!(screen.find("Keyboard shortcuts").unwrap() < screen.find("After help").unwrap());
    assert!(screen.find("After help").unwrap() < screen.find("Later error").unwrap());
    let mut state = app.state.clone();
    state.items.clear();
    app.update(Update::State(state));
    assert_eq!(app.help.as_ref().unwrap().after, 0);
    let screen = text(&draw(&mut app, 80, 60));
    assert!(screen.contains("Keyboard shortcuts") && screen.contains("Later error"));
}

#[test]
fn help_is_not_available_while_submitted_input_is_pending_and_never_enters_history() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = app();
    app.state.items.push(
        serde_json::from_value(serde_json::json!({"kind": "user", "text": "previous input"}))
            .unwrap(),
    );
    app.editor.insert_str("/help");
    app.pending_prompt = true;
    press(&mut app, &tx, KeyCode::Enter);
    assert!(app.help.is_none());
    assert_eq!(app.editor.lines(), &["/help"]);
    assert!(rx.try_recv().is_err());
    app.pending_prompt = false;
    press(&mut app, &tx, KeyCode::Enter);
    assert!(app.help.is_some());
    press(&mut app, &tx, KeyCode::Up);
    assert_eq!(app.editor.lines(), &["previous input"]);
    assert!(rx.try_recv().is_err());
}
