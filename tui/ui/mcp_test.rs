use super::{Action, App, Command, Screen, Update, render};
use crate::protocol::{AgentState, McpStatus};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::{Terminal, backend::TestBackend};
use serde_json::json;
use tokio::sync::mpsc;

fn state() -> AgentState {
    serde_json::from_value(json!({
        "sessionId": "test", "revision": 1, "cwd": "/test", "busy": false,
        "items": [], "ui": {"thinkingMaxLines": 6, "toolMaxLines": 8},
        "modelName": "Test", "thinkingLevel": "off", "contextWindow": 100,
        "contextTokens": 0, "error": null,
        "mcpServers": [
            {"name": "local", "enabled": true, "status": "not-connected", "toolsKnown": false, "tools": []},
            {"name": "disabled", "enabled": false, "status": "disabled", "toolsKnown": false, "tools": []}
        ]
    })).unwrap()
}
fn key(code: KeyCode) -> Event {
    Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
}
fn open(app: &mut App, tx: &mpsc::Sender<Command>) {
    app.handle(
        Event::Key(KeyEvent::new(KeyCode::Char('`'), KeyModifiers::CONTROL)),
        tx,
    );
}
fn rendered(app: &mut App, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| render::render(frame, app)).unwrap();
    let buffer = terminal.backend().buffer();
    (0..height)
        .map(|y| {
            (0..width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn ctrl_backtick_toggles_mcp_without_shift_or_sending_commands() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = App::new(state());
    app.editor.insert_str("draft");
    open(&mut app, &tx);
    assert!(matches!(app.screen, Screen::Mcp { .. }));
    let output = rendered(&mut app, 80, 12);
    assert!(output.contains("Ctrl+`"));
    assert!(!output.contains("Ctrl+~"));
    assert!(!output.contains("Ctrl+M"));
    assert!(!output.contains("Alt+M"));
    open(&mut app, &tx);
    assert!(matches!(app.screen, Screen::Conversation));
    assert_eq!(app.editor.lines().join("\n"), "draft");
    assert!(rx.try_recv().is_err());
}

#[test]
fn plain_backtick_is_text_and_ctrl_tilde_or_ctrl_m_do_not_open_mcp() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = App::new(state());
    app.handle(key(KeyCode::Char('`')), &tx);
    app.handle(key(KeyCode::Char('~')), &tx);
    assert_eq!(app.editor.lines().join("\n"), "`~");
    for shortcut in [
        KeyEvent::new(KeyCode::Char('m'), KeyModifiers::CONTROL),
        KeyEvent::new(KeyCode::Char('~'), KeyModifiers::CONTROL),
        KeyEvent::new(
            KeyCode::Char('~'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        ),
        KeyEvent::new(
            KeyCode::Char('`'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        ),
    ] {
        app.handle(Event::Key(shortcut), &tx);
        assert!(matches!(app.screen, Screen::Conversation));
        assert!(rx.try_recv().is_err());
    }
}

#[test]
fn mcp_shortcuts_preserve_draft_and_only_dispatch_explicit_server_actions() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = App::new(state());
    app.editor.insert_str("draft");
    open(&mut app, &tx);
    assert!(matches!(app.screen, Screen::Mcp { .. }));
    assert!(rx.try_recv().is_err());
    app.handle(Event::Paste("ignored".into()), &tx);
    app.handle(key(KeyCode::Enter), &tx);
    assert!(matches!(rx.try_recv().unwrap(), Command::DiscoverMcp(name) if name == "local"));
    app.handle(key(KeyCode::Char(' ')), &tx);
    assert!(rx.try_recv().is_err());
    let mut connected = state();
    connected.mcp_servers[0].status = McpStatus::Connected;
    connected.mcp_servers[0].tools_known = true;
    connected.mcp_servers[0].tools = vec!["echo".into()];
    app.update(Update::Applied(Action::Mcp, connected.clone()));
    assert!(rendered(&mut app, 80, 12).contains("echo"));
    app.handle(key(KeyCode::Enter), &tx);
    assert!(rx.try_recv().is_err());
    assert!(!rendered(&mut app, 80, 12).contains("echo"));
    app.handle(key(KeyCode::Char(' ')), &tx);
    assert!(
        matches!(rx.try_recv().unwrap(), Command::SetMcpEnabled { server, enabled: false } if server == "local")
    );
    app.update(Update::Applied(Action::Mcp, connected));
    app.handle(key(KeyCode::Down), &tx);
    app.handle(key(KeyCode::Enter), &tx);
    assert!(rx.try_recv().is_err());
    assert!(rendered(&mut app, 80, 12).contains("Enable this server"));
    app.handle(key(KeyCode::Char(' ')), &tx);
    assert!(
        matches!(rx.try_recv().unwrap(), Command::SetMcpEnabled { server, enabled: true } if server == "disabled")
    );
    open(&mut app, &tx);
    assert!(matches!(app.screen, Screen::Conversation));
    assert_eq!(app.editor.lines().join("\n"), "draft");
    let alt_m = Event::Key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::ALT));
    app.handle(alt_m.clone(), &tx);
    assert!(matches!(app.screen, Screen::Conversation));
    assert!(rx.try_recv().is_err());
    open(&mut app, &tx);
    app.handle(alt_m, &tx);
    assert!(matches!(app.screen, Screen::Mcp { .. }));
    assert!(rx.try_recv().is_err());
    app.handle(key(KeyCode::Esc), &tx);
    assert!(matches!(app.screen, Screen::Conversation));
}

#[test]
fn mcp_view_renders_statuses_expanded_tools_scrolling_and_empty_configuration() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut snapshot = state();
    snapshot.mcp_servers.truncate(1);
    snapshot.mcp_servers[0].status = McpStatus::Connected;
    snapshot.mcp_servers[0].tools_known = true;
    snapshot.mcp_servers[0].tools = (0..30).map(|index| format!("tool_{index:02}")).collect();
    let mut app = App::new(snapshot.clone());
    open(&mut app, &tx);
    assert!(rendered(&mut app, 80, 12).contains("Connected"));
    app.handle(key(KeyCode::Enter), &tx);
    assert!(rx.try_recv().is_err());
    assert!(rendered(&mut app, 80, 12).contains("tool_00"));
    app.handle(key(KeyCode::PageDown), &tx);
    app.handle(key(KeyCode::PageDown), &tx);
    assert!(rendered(&mut app, 80, 12).contains("tool_20"));
    app.handle(
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: 2,
            row: 2,
            modifiers: KeyModifiers::NONE,
        }),
        &tx,
    );
    assert!(matches!(app.screen, Screen::Mcp { scroll: 17, .. }));
    snapshot.mcp_servers[0].status = McpStatus::Failed;
    app.update(Update::State(snapshot.clone()));
    app.handle(key(KeyCode::Home), &tx);
    let output = rendered(&mut app, 80, 12);
    assert!(output.contains("Connection failed"));
    assert!(output.contains("Collapse and expand to retry"));
    snapshot.mcp_servers.clear();
    app.update(Update::State(snapshot));
    assert!(rendered(&mut app, 80, 12).contains("No MCP servers configured"));
    app.handle(key(KeyCode::Char(' ')), &tx);
    app.handle(key(KeyCode::Enter), &tx);
    assert!(rx.try_recv().is_err());
}

#[test]
fn changing_session_closes_mcp_view_and_enter_in_conversation_still_sends_prompts() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = App::new(state());
    open(&mut app, &tx);
    let mut next = state();
    next.session_id = "next".into();
    app.update(Update::State(next));
    assert!(matches!(app.screen, Screen::Conversation));
    app.editor.insert_str("prompt");
    app.handle(key(KeyCode::Enter), &tx);
    assert!(matches!(rx.try_recv().unwrap(), Command::Prompt(text) if text == "prompt"));
}

#[test]
fn mcp_tools_wrap_long_names_and_strip_terminal_control_characters() {
    let (tx, _rx) = mpsc::channel(8);
    let mut snapshot = state();
    snapshot.mcp_servers.truncate(1);
    snapshot.mcp_servers[0].status = McpStatus::Connected;
    snapshot.mcp_servers[0].tools_known = true;
    snapshot.mcp_servers[0].tools =
        vec![format!("\x1b[31mlong_{}suffix\x1b[0m", "tool_".repeat(20))];
    let mut app = App::new(snapshot);
    open(&mut app, &tx);
    app.handle(key(KeyCode::Enter), &tx);
    let output = rendered(&mut app, 40, 12);
    assert!(output.contains("long_tool_"));
    assert!(output.contains("suffix"));
    assert!(!output.contains('\x1b'));
}

#[test]
fn failed_mcp_action_can_be_retried_without_losing_the_draft() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = App::new(state());
    app.editor.insert_str("draft");
    open(&mut app, &tx);
    app.handle(key(KeyCode::Enter), &tx);
    assert!(matches!(rx.try_recv().unwrap(), Command::DiscoverMcp(name) if name == "local"));
    app.handle(key(KeyCode::Char(' ')), &tx);
    assert!(rx.try_recv().is_err());
    app.update(Update::Error(Some(Action::Mcp), "connection failed".into()));
    assert!(matches!(app.screen, Screen::Conversation));
    assert_eq!(app.editor.lines().join("\n"), "draft");
    open(&mut app, &tx);
    app.handle(key(KeyCode::Enter), &tx);
    assert!(matches!(rx.try_recv().unwrap(), Command::DiscoverMcp(name) if name == "local"));
    assert!(matches!(app.screen, Screen::Mcp { .. }));
    assert_eq!(app.editor.lines().join("\n"), "draft");
}
