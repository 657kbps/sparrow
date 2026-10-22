use super::{Action, App, Command, Screen, Update, render};
use crate::protocol::{AgentState, McpServerState, McpStatus};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::{Terminal, backend::TestBackend};
use serde_json::json;
use tokio::sync::mpsc;

fn state() -> AgentState {
    serde_json::from_value(json!({
        "sessionId": "test", "revision": 1, "cwd": "/test", "busy": false,
        "items": [],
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
    text(&drawn(app, width, height), width, height)
}

fn text(terminal: &Terminal<TestBackend>, width: u16, height: u16) -> String {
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

fn drawn(app: &mut App, width: u16, height: u16) -> Terminal<TestBackend> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| render::render(frame, app)).unwrap();
    terminal
}

fn servers(count: usize) -> Vec<McpServerState> {
    (0..count)
        .map(|index| McpServerState {
            // Zero padded, so alphabetical order is also numeric order.
            name: format!("server{index:02}"),
            enabled: true,
            status: McpStatus::NotConnected,
            tools_known: false,
            tools: vec![],
        })
        .collect()
}

fn server(name: &str, status: McpStatus, enabled: bool) -> McpServerState {
    McpServerState {
        name: name.into(),
        enabled,
        status,
        tools_known: false,
        tools: vec![],
    }
}

/// The server names of the rendered list rows, in display order.
fn listed(output: &str) -> Vec<String> {
    output
        .lines()
        .skip(2)
        .take_while(|line| !line.trim().is_empty())
        .map(|line| line.trim().split(' ').nth(1).unwrap().to_owned())
        .collect()
}

/// The rendered row of `name`.
fn row(output: &str, name: &str) -> String {
    output
        .lines()
        .skip(2)
        .find(|line| line.trim().split(' ').nth(1) == Some(name))
        .unwrap()
        .to_owned()
}

/// Marker column of the rendered row of `name`.
fn marker(output: &str, name: &str) -> String {
    output
        .lines()
        .skip(2)
        .find(|line| line.trim().split(' ').nth(1) == Some(name))
        .map(|line| line.trim().chars().next().unwrap().to_string())
        .unwrap()
}

/// Whether the list shows the row of server `index`, told apart from its
/// neighbours by the padding after the name in `list_row`.
fn shows(output: &str, index: usize) -> bool {
    let name = format!("server{index:02}");
    ["+", "-", "/"]
        .iter()
        .any(|marker| output.contains(&format!("{marker} {name} ")))
}

fn wheel(app: &mut App, tx: &mpsc::Sender<Command>, kind: MouseEventKind) {
    app.handle(
        Event::Mouse(MouseEvent {
            kind,
            column: 2,
            row: 2,
            modifiers: KeyModifiers::NONE,
        }),
        tx,
    );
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
    // A disabled server never expands, so it never offers its tools.
    assert!(rx.try_recv().is_err());
    assert!(!rendered(&mut app, 80, 12).contains("Enable this server"));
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
fn mcp_view_renders_statuses_expanded_tools_paging_and_empty_configuration() {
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
    // The block is taller than the viewport: the header stays at the top and
    // the first tools fill the seven list rows.
    let output = rendered(&mut app, 80, 12);
    assert!(output.contains("Connected"));
    assert!(output.contains("tool_00") && output.contains("tool_05"));
    assert!(!output.contains("tool_06"));
    // A page walks the tools while the selection stays on the server.
    app.handle(key(KeyCode::PageDown), &tx);
    let output = rendered(&mut app, 80, 12);
    assert!(output.contains("tool_06") && output.contains("tool_12"));
    assert!(!output.contains("tool_05"));
    assert!(matches!(
        app.screen,
        Screen::Mcp {
            selected: 0,
            scroll: 7,
            ..
        }
    ));
    app.handle(key(KeyCode::PageUp), &tx);
    assert!(rendered(&mut app, 80, 12).contains("tool_00"));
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
fn mcp_page_uses_the_session_list_heading_inset_highlight_and_hint() {
    let (tx, _rx) = mpsc::channel(8);
    let mut app = App::new(state());
    open(&mut app, &tx);
    let terminal = drawn(&mut app, 80, 12);
    let output = text(&terminal, 80, 12);
    assert!(output.starts_with("  [ MCP Servers ]"));
    // Two heading rows, the two server rows, one blank row, and two hint rows.
    let rows: Vec<&str> = output.lines().skip(2).take(2).collect();
    for row in rows {
        assert!(row.starts_with("  ") && row.ends_with("  "));
        assert_eq!(row.chars().count(), 80);
    }
    // The selected row keeps the picker highlight on its inset columns too.
    let style = super::theme::Theme::selected();
    let (bright, dark) = (style.bg.unwrap(), style.fg.unwrap());
    let surface = super::theme::Theme::text().bg.unwrap();
    let buffer = terminal.backend().buffer();
    for x in 0..80 {
        assert_eq!((buffer[(x, 2)].fg, buffer[(x, 2)].bg), (dark, bright));
        assert_eq!(buffer[(x, 3)].bg, surface);
    }
    // The shortcut bar wraps as whole key: action units.
    assert!(output.contains(
        "  Up/Down: select  PageUp/PageDown: page  Space: enable/disable  Enter: tools  "
    ));
    assert!(output.contains("  Esc / Ctrl+`: return  "));
}

#[test]
fn mcp_list_scrolls_only_when_the_selection_reaches_a_visible_edge() {
    let (tx, _rx) = mpsc::channel(8);
    let mut snapshot = state();
    snapshot.mcp_servers = servers(16);
    let mut app = App::new(snapshot);
    open(&mut app, &tx);
    // 80x12: two heading rows, seven list rows, one blank row, two hint rows.
    let output = rendered(&mut app, 80, 12);
    assert!(shows(&output, 0) && shows(&output, 6) && !shows(&output, 7));

    // The selection moves inside the viewport and only the eighth step
    // scrolls the list by one row.
    for _ in 0..6 {
        app.handle(key(KeyCode::Down), &tx);
    }
    let output = rendered(&mut app, 80, 12);
    assert!(shows(&output, 0) && shows(&output, 6) && !shows(&output, 7));
    app.handle(key(KeyCode::Down), &tx);
    let output = rendered(&mut app, 80, 12);
    assert!(!shows(&output, 0) && shows(&output, 1) && shows(&output, 7));

    // Coming back up moves the selection inside the viewport first.
    for _ in 0..6 {
        app.handle(key(KeyCode::Up), &tx);
    }
    let output = rendered(&mut app, 80, 12);
    assert!(shows(&output, 1) && shows(&output, 7) && !shows(&output, 0));
    assert!(matches!(
        app.screen,
        Screen::Mcp {
            selected: 1,
            scroll: 1,
            ..
        }
    ));
    app.handle(key(KeyCode::Up), &tx);
    let output = rendered(&mut app, 80, 12);
    assert!(shows(&output, 0) && !shows(&output, 7));

    // Jumping to the end pins the selection to the last visible row.
    app.handle(key(KeyCode::End), &tx);
    let output = rendered(&mut app, 80, 12);
    assert!(shows(&output, 15) && !shows(&output, 8));
    assert!(matches!(
        app.screen,
        Screen::Mcp {
            selected: 15,
            scroll: 9,
            ..
        }
    ));
}

#[test]
fn mcp_page_keeps_the_selected_row_and_takes_the_nearest_server_at_the_ends() {
    let (tx, _rx) = mpsc::channel(8);
    let mut snapshot = state();
    snapshot.mcp_servers = servers(16);
    let mut app = App::new(snapshot);
    open(&mut app, &tx);
    rendered(&mut app, 80, 12);

    // A page is the seven visible rows and the selection keeps its row.
    app.handle(key(KeyCode::PageDown), &tx);
    let output = rendered(&mut app, 80, 12);
    assert!(matches!(
        app.screen,
        Screen::Mcp {
            selected: 7,
            scroll: 7,
            ..
        }
    ));
    assert!(shows(&output, 7) && shows(&output, 13) && !shows(&output, 6));
    // The list flips only as far as it can; the row is kept.
    app.handle(key(KeyCode::PageDown), &tx);
    let output = rendered(&mut app, 80, 12);
    assert!(matches!(
        app.screen,
        Screen::Mcp {
            selected: 9,
            scroll: 9,
            ..
        }
    ));
    assert!(shows(&output, 9) && shows(&output, 15));
    // No server sits on the row past the end: the nearest one takes it.
    app.handle(key(KeyCode::PageDown), &tx);
    let output = rendered(&mut app, 80, 12);
    assert!(matches!(
        app.screen,
        Screen::Mcp {
            selected: 15,
            scroll: 9,
            ..
        }
    ));
    assert!(shows(&output, 15));
    app.handle(key(KeyCode::PageDown), &tx);
    assert!(matches!(
        app.screen,
        Screen::Mcp {
            selected: 15,
            scroll: 9,
            ..
        }
    ));

    // Paging back up keeps the row again.
    app.handle(key(KeyCode::PageUp), &tx);
    let output = rendered(&mut app, 80, 12);
    assert!(matches!(
        app.screen,
        Screen::Mcp {
            selected: 8,
            scroll: 2,
            ..
        }
    ));
    assert!(shows(&output, 2) && shows(&output, 8));
    app.handle(key(KeyCode::PageUp), &tx);
    assert!(matches!(
        app.screen,
        Screen::Mcp {
            selected: 6,
            scroll: 0,
            ..
        }
    ));
    // Past the top the nearest server is the first one.
    app.handle(key(KeyCode::PageUp), &tx);
    assert!(matches!(
        app.screen,
        Screen::Mcp {
            selected: 0,
            scroll: 0,
            ..
        }
    ));
    app.handle(key(KeyCode::PageUp), &tx);
    assert!(matches!(
        app.screen,
        Screen::Mcp {
            selected: 0,
            scroll: 0,
            ..
        }
    ));
}

#[test]
fn expanding_a_server_reveals_its_tools_without_losing_the_header() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut snapshot = state();
    snapshot.mcp_servers = servers(8);
    for server in &mut snapshot.mcp_servers {
        server.status = McpStatus::Connected;
    }
    snapshot.mcp_servers[7].tools_known = true;
    snapshot.mcp_servers[7].tools = vec!["echo".into(), "read".into()];
    let mut app = App::new(snapshot);
    open(&mut app, &tx);
    app.handle(key(KeyCode::End), &tx);
    let output = rendered(&mut app, 80, 12);
    assert!(shows(&output, 7) && !shows(&output, 0) && !output.contains("echo"));
    // Expanding the last row scrolls the whole block, tools included, into view.
    app.handle(key(KeyCode::Enter), &tx);
    assert!(rx.try_recv().is_err());
    let output = rendered(&mut app, 80, 12);
    assert!(shows(&output, 7) && shows(&output, 3) && !shows(&output, 2));
    assert!(output.contains("    echo") && output.contains("    read"));
    // Collapsing drops the tools without shifting the view again.
    app.handle(key(KeyCode::Enter), &tx);
    let output = rendered(&mut app, 80, 12);
    assert!(shows(&output, 7) && !output.contains("echo"));
}

#[test]
fn mcp_list_groups_healthy_first_then_failures_then_disabled_alphabetically() {
    let (tx, _rx) = mpsc::channel(8);
    let mut snapshot = state();
    snapshot.mcp_servers = vec![
        server("zeta", McpStatus::NotConnected, true),
        server("delta", McpStatus::Failed, true),
        server("omega", McpStatus::Disabled, false),
        server("beta", McpStatus::Connecting, true),
        server("gamma", McpStatus::Disabled, false),
        server("alpha", McpStatus::Connected, true),
    ];
    let mut app = App::new(snapshot);
    open(&mut app, &tx);
    let output = rendered(&mut app, 80, 12);
    // Connecting, connected and not connected share the first group.
    assert_eq!(
        listed(&output),
        ["alpha", "beta", "zeta", "delta", "gamma", "omega"]
    );
    // Connected and not connected rows stay expandable, failures and disabled
    // rows carry their own marker in the same column.
    assert_eq!(marker(&output, "alpha"), "+");
    assert_eq!(marker(&output, "zeta"), "+");
    assert_eq!(marker(&output, "delta"), "x");
    assert_eq!(marker(&output, "gamma"), "/");
    assert_eq!(marker(&output, "omega"), "/");
    // Connecting rows turn a spinner frame, like the thinking heading.
    let frames: Vec<String> = (0..10)
        .map(|index| super::thinking::spinner(index * 80).to_owned())
        .collect();
    let first = marker(&output, "beta");
    assert!(frames.contains(&first));
    // The frame comes from the clock, so the row keeps turning.
    let mut turned = false;
    for _ in 0..20 {
        std::thread::sleep(std::time::Duration::from_millis(10));
        if marker(&rendered(&mut app, 80, 12), "beta") != first {
            turned = true;
            break;
        }
    }
    assert!(turned);
}

#[test]
fn mcp_list_keeps_the_selected_server_when_a_status_change_moves_it() {
    let (tx, _rx) = mpsc::channel(8);
    let mut snapshot = state();
    snapshot.mcp_servers = vec![
        server("zeta", McpStatus::Connected, true),
        server("beta", McpStatus::Failed, true),
    ];
    let mut app = App::new(snapshot.clone());
    open(&mut app, &tx);
    app.handle(key(KeyCode::Down), &tx);
    assert!(matches!(app.screen, Screen::Mcp { selected: 1, .. }));
    // beta connects and moves above zeta; the cursor follows the server.
    snapshot.mcp_servers[1].status = McpStatus::Connected;
    app.update(Update::State(snapshot));
    assert!(matches!(app.screen, Screen::Mcp { selected: 0, .. }));
    let terminal = drawn(&mut app, 80, 12);
    let output = text(&terminal, 80, 12);
    assert_eq!(listed(&output), ["beta", "zeta"]);
    let style = super::theme::Theme::selected();
    let (bright, dark) = (style.bg.unwrap(), style.fg.unwrap());
    let buffer = terminal.backend().buffer();
    assert_eq!((buffer[(2, 2)].fg, buffer[(2, 2)].bg), (dark, bright));
}

#[test]
fn disabled_servers_never_expand_and_show_no_detail_rows() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut app = App::new(state());
    open(&mut app, &tx);
    app.handle(key(KeyCode::Down), &tx);
    assert!(matches!(app.screen, Screen::Mcp { selected: 1, .. }));
    // The second server is disabled: Enter neither opens it nor asks for its
    // tools, and it has no hint row to show either.
    app.handle(key(KeyCode::Enter), &tx);
    assert!(rx.try_recv().is_err());
    let output = rendered(&mut app, 80, 12);
    assert!(output.contains("/ disabled "));
    assert!(!output.contains("Enable this server") && !output.contains("Tool list not loaded"));
    // A block left open by a reload is empty too, and still closes.
    if let Screen::Mcp { expanded, .. } = &mut app.screen {
        expanded.insert("disabled".into());
    }
    let output = rendered(&mut app, 80, 12);
    assert!(!output.contains("Enable this server") && !output.contains("Tool list not loaded"));
    app.handle(key(KeyCode::Enter), &tx);
    match &app.screen {
        Screen::Mcp { expanded, .. } => assert!(!expanded.contains("disabled")),
        _ => panic!("expected the mcp screen"),
    }
}

#[test]
fn disabling_an_expanded_server_collapses_its_block() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut snapshot = state();
    snapshot.mcp_servers.truncate(1);
    snapshot.mcp_servers[0].status = McpStatus::Connected;
    snapshot.mcp_servers[0].tools_known = true;
    snapshot.mcp_servers[0].tools = vec!["echo".into()];
    let mut app = App::new(snapshot.clone());
    open(&mut app, &tx);
    app.handle(key(KeyCode::Enter), &tx);
    assert!(rx.try_recv().is_err());
    assert!(rendered(&mut app, 80, 12).contains("    echo"));
    // Disabling the server drops the open block: a disabled row shows nothing
    // and cannot be reopened.
    snapshot.mcp_servers[0].enabled = false;
    snapshot.mcp_servers[0].status = McpStatus::Disabled;
    app.update(Update::State(snapshot));
    let output = rendered(&mut app, 80, 12);
    assert!(!output.contains("echo"));
    assert!(output.contains("/ local "));
    match &app.screen {
        Screen::Mcp { expanded, .. } => assert!(!expanded.contains("local")),
        _ => panic!("expected the mcp screen"),
    }
}

#[test]
fn mcp_cursor_stays_on_the_open_server_while_it_connects() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut snapshot = state();
    // The config order differs from the list order, which sorts by name.
    snapshot.mcp_servers = vec![
        server("zeta", McpStatus::NotConnected, true),
        server("alpha", McpStatus::NotConnected, true),
    ];
    let mut app = App::new(snapshot.clone());
    open(&mut app, &tx);
    let terminal = drawn(&mut app, 80, 12);
    let output = text(&terminal, 80, 12);
    assert_eq!(listed(&output), ["alpha", "zeta"]);
    assert!(matches!(app.screen, Screen::Mcp { selected: 0, .. }));
    // Enter opens alpha and asks for its tools.
    app.handle(key(KeyCode::Enter), &tx);
    assert!(matches!(rx.try_recv().unwrap(), Command::DiscoverMcp(name) if name == "alpha"));
    // The status flips must not move the cursor off alpha.
    snapshot.mcp_servers[1].status = McpStatus::Connecting;
    app.update(Update::State(snapshot.clone()));
    assert!(matches!(app.screen, Screen::Mcp { selected: 0, .. }));
    let terminal = drawn(&mut app, 80, 12);
    let output = text(&terminal, 80, 12);
    assert!(row(&output, "alpha").contains("Connecting..."));
    let style = super::theme::Theme::selected();
    let (bright, dark) = (style.bg.unwrap(), style.fg.unwrap());
    let buffer = terminal.backend().buffer();
    assert_eq!((buffer[(2, 2)].fg, buffer[(2, 2)].bg), (dark, bright));
    snapshot.mcp_servers[1].status = McpStatus::Connected;
    snapshot.mcp_servers[1].tools_known = true;
    snapshot.mcp_servers[1].tools = vec!["echo".into()];
    app.update(Update::State(snapshot));
    assert!(matches!(app.screen, Screen::Mcp { selected: 0, .. }));
    let output = rendered(&mut app, 80, 12);
    assert!(row(&output, "alpha").contains("Connected"));
    assert!(output.contains("    echo"));
}

#[test]
fn arriving_tools_do_not_shift_the_list_after_an_expand() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut snapshot = state();
    snapshot.mcp_servers = servers(8);
    let mut app = App::new(snapshot.clone());
    open(&mut app, &tx);
    app.handle(key(KeyCode::End), &tx);
    rendered(&mut app, 80, 12);
    assert!(matches!(
        app.screen,
        Screen::Mcp {
            selected: 7,
            scroll: 1,
            ..
        }
    ));
    // Enter expands the row and asks for the tools; the reveal settles the
    // viewport in the same draw.
    app.handle(key(KeyCode::Enter), &tx);
    assert!(matches!(rx.try_recv().unwrap(), Command::DiscoverMcp(name) if name == "server07"));
    let output = rendered(&mut app, 80, 12);
    assert!(output.contains("Tool list not loaded"));
    assert!(matches!(app.screen, Screen::Mcp { scroll: 2, .. }));
    // The status flip drops the hint row, so the viewport settles one row
    // back to keep the list bottom-aligned, and the tools arriving leave it
    // there: only the block below the header grows.
    snapshot.mcp_servers[7].status = McpStatus::Connecting;
    app.update(Update::State(snapshot.clone()));
    let output = rendered(&mut app, 80, 12);
    assert!(!output.contains("Loading tools") && !output.contains("Tool list not loaded"));
    assert!(matches!(app.screen, Screen::Mcp { scroll: 1, .. }));
    snapshot.mcp_servers[7].status = McpStatus::Connected;
    snapshot.mcp_servers[7].tools_known = true;
    snapshot.mcp_servers[7].tools = (0..3).map(|index| format!("tool{index}")).collect();
    app.update(Update::State(snapshot));
    let output = rendered(&mut app, 80, 12);
    // The tools grow below the header without moving the viewport again.
    assert!(matches!(app.screen, Screen::Mcp { scroll: 1, .. }));
    assert!(row(&output, "server07").contains("Connected"));
}

#[test]
fn connecting_servers_do_not_expand_or_show_loading_rows() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut snapshot = state();
    snapshot.mcp_servers = vec![server("alpha", McpStatus::Connecting, true)];
    let mut app = App::new(snapshot);
    open(&mut app, &tx);
    let output = rendered(&mut app, 80, 12);
    assert!(row(&output, "alpha").contains("Connecting..."));
    // Enter neither opens the block nor asks the core to discover tools.
    app.handle(key(KeyCode::Enter), &tx);
    assert!(rx.try_recv().is_err());
    match &app.screen {
        Screen::Mcp { expanded, .. } => assert!(!expanded.contains("alpha")),
        _ => panic!("expected the mcp screen"),
    }
    let output = rendered(&mut app, 80, 12);
    assert!(!output.contains("Loading tools"));
    // A block left open by an earlier expand still closes with Enter.
    if let Screen::Mcp { expanded, .. } = &mut app.screen {
        expanded.insert("alpha".into());
    }
    assert!(rendered(&mut app, 80, 12).contains("alpha"));
    app.handle(key(KeyCode::Enter), &tx);
    match &app.screen {
        Screen::Mcp { expanded, .. } => assert!(!expanded.contains("alpha")),
        _ => panic!("expected the mcp screen"),
    }
}

#[test]
fn mcp_mouse_wheel_moves_the_selection_like_the_session_list() {
    let (tx, _rx) = mpsc::channel(8);
    let mut app = App::new(state());
    open(&mut app, &tx);
    wheel(&mut app, &tx, MouseEventKind::ScrollDown);
    assert!(matches!(app.screen, Screen::Mcp { selected: 1, .. }));
    wheel(&mut app, &tx, MouseEventKind::ScrollDown);
    assert!(matches!(app.screen, Screen::Mcp { selected: 1, .. }));
    wheel(&mut app, &tx, MouseEventKind::ScrollUp);
    assert!(matches!(app.screen, Screen::Mcp { selected: 0, .. }));
    wheel(&mut app, &tx, MouseEventKind::ScrollUp);
    assert!(matches!(app.screen, Screen::Mcp { selected: 0, .. }));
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
fn mcp_tools_are_clipped_with_an_ellipsis_and_strip_terminal_control_characters() {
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
    // 40 columns: the row inset, the four-column indent and the right inset
    // leave 34 columns of the tool name before the cut is marked.
    assert!(output.contains("long_tool_"));
    assert!(output.contains("..."));
    assert!(!output.contains("suffix"));
    assert!(!output.contains('\x1b'));
    let row = output.lines().nth(3).unwrap();
    assert_eq!(row.chars().count(), 40);
    assert!(row.starts_with("    ") && row.ends_with("  "));
}

#[test]
fn mcp_rows_mark_name_overflow_with_an_ellipsis_like_the_session_list() {
    let (tx, _rx) = mpsc::channel(8);
    let mut snapshot = state();
    snapshot.mcp_servers[0].name = "s".repeat(120);
    let mut app = App::new(snapshot);
    open(&mut app, &tx);
    let output = rendered(&mut app, 80, 12);
    let row = output.lines().nth(2).unwrap();
    // Two blank columns, the marker, and the 57 name columns left of the
    // "..." cut, with the status still right-aligned before the right inset.
    assert!(row.starts_with(&format!("  + {}...", "s".repeat(57))));
    assert!(row.ends_with("Not connected  "));
    assert_eq!(row.chars().count(), 80);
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

#[test]
fn mcp_follows_the_selection_across_resizes_until_a_page_parks_the_view() {
    let (tx, _rx) = mpsc::channel(8);
    let mut snapshot = state();
    snapshot.mcp_servers = servers(16);
    let mut app = App::new(snapshot);
    open(&mut app, &tx);
    app.handle(key(KeyCode::End), &tx);
    // 80x12 fits seven rows, so the end anchors the last server to the bottom.
    let output = rendered(&mut app, 80, 12);
    assert!(shows(&output, 15) && !shows(&output, 8));
    assert!(matches!(
        app.screen,
        Screen::Mcp {
            selected: 15,
            scroll: 9,
            ..
        }
    ));
    // A shorter window keeps the selection visible without a keypress.
    // 80x8: two heading rows, three list rows, one blank row, two hint rows.
    let output = rendered(&mut app, 80, 8);
    assert!(shows(&output, 15) && !shows(&output, 12));
    assert!(matches!(
        app.screen,
        Screen::Mcp {
            selected: 15,
            scroll: 13,
            ..
        }
    ));
    // A page parks the viewport, so the next draw keeps the paged rows.
    app.handle(key(KeyCode::PageUp), &tx);
    let output = rendered(&mut app, 80, 8);
    assert!(matches!(
        app.screen,
        Screen::Mcp {
            selected: 12,
            scroll: 10,
            ..
        }
    ));
    assert!(shows(&output, 10) && shows(&output, 12) && !shows(&output, 13));
}
