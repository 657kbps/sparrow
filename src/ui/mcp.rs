use super::{App, Command, Screen, display, markdown, theme::Theme};
use crate::protocol::McpStatus;
use crossterm::event::KeyCode;
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    text::{Line, Text},
    widgets::{Paragraph, Wrap},
};
use std::collections::HashSet;
use tokio::sync::mpsc;

pub(super) fn toggle(app: &mut App) {
    app.screen = if matches!(app.screen, Screen::Mcp { .. }) {
        Screen::Conversation
    } else {
        Screen::Mcp {
            selected: 0,
            expanded: HashSet::new(),
            scroll: 0,
            follow_selection: true,
        }
    };
}

pub(super) fn handle(app: &mut App, code: KeyCode, commands: &mpsc::Sender<Command>) {
    if code == KeyCode::Esc {
        app.screen = Screen::Conversation;
        return;
    }
    let can_send = !app.mcp_pending && !app.input_pending();
    let Screen::Mcp {
        selected,
        expanded,
        scroll,
        follow_selection,
    } = &mut app.screen
    else {
        return;
    };
    let entries = &app.state.mcp_servers;
    let command = match code {
        KeyCode::Up => {
            *selected = selected.saturating_sub(1);
            *follow_selection = true;
            None
        }
        KeyCode::Down => {
            *selected = selected
                .saturating_add(1)
                .min(entries.len().saturating_sub(1));
            *follow_selection = true;
            None
        }
        KeyCode::Home => {
            *selected = 0;
            *scroll = 0;
            *follow_selection = true;
            None
        }
        KeyCode::End => {
            *selected = entries.len().saturating_sub(1);
            *follow_selection = true;
            None
        }
        KeyCode::PageUp => {
            *scroll = scroll.saturating_sub(usize::from(super::SCROLL_LINES));
            *follow_selection = false;
            None
        }
        KeyCode::PageDown => {
            *scroll = scroll.saturating_add(usize::from(super::SCROLL_LINES));
            *follow_selection = false;
            None
        }
        KeyCode::Char(' ') if can_send => {
            entries.get(*selected).map(|server| Command::SetMcpEnabled {
                server: server.name.clone(),
                enabled: !server.enabled,
            })
        }
        KeyCode::Enter if can_send => {
            if let Some(server) = entries.get(*selected) {
                *follow_selection = true;
                if expanded.remove(&server.name) {
                    None
                } else {
                    expanded.insert(server.name.clone());
                    if server.enabled
                        && server.status != McpStatus::Connecting
                        && (server.status != McpStatus::Connected || !server.tools_known)
                    {
                        Some(Command::DiscoverMcp(server.name.clone()))
                    } else {
                        None
                    }
                }
            } else {
                None
            }
        }
        _ => None,
    };
    if let Some(command) = command
        && app.send(commands, command)
    {
        app.mcp_pending = true;
    }
}

pub(super) fn render(frame: &mut Frame, app: &mut App, area: Rect) {
    let Screen::Mcp {
        selected,
        expanded,
        scroll,
        follow_selection,
    } = &mut app.screen
    else {
        return;
    };
    let parts = Layout::vertical([Constraint::Min(1), Constraint::Length(2)]).split(area);
    let mut lines = vec![
        Line::styled("MCP Servers (current session)", Theme::accent()),
        Line::from(""),
    ];
    let mut selected_row = 0;
    if app.state.mcp_servers.is_empty() {
        lines.push(Line::styled("No MCP servers configured", Theme::muted()));
        lines.push(Line::styled(
            "Configure ~/.config/sparrow/mcp.json",
            Theme::muted(),
        ));
    }
    for (index, server) in app.state.mcp_servers.iter().enumerate() {
        if index == *selected {
            selected_row = lines.len();
        }
        let open = expanded.contains(&server.name);
        let status = match server.status {
            McpStatus::Disabled => "Disabled",
            McpStatus::NotConnected => "Not connected",
            McpStatus::Connecting => "Connecting...",
            McpStatus::Connected => "Connected",
            McpStatus::Failed => "Connection failed",
        };
        let title = format!(
            "{} {}",
            if open { "-" } else { "+" },
            markdown::sanitize(&server.name)
        );
        lines.push(Line::styled(
            display::list_row(&title, status, area.width),
            if index == *selected {
                Theme::panel()
            } else {
                Theme::text()
            },
        ));
        if !open {
            continue;
        }
        if server.status == McpStatus::Connecting {
            lines.push(Line::styled("    Loading tools...", Theme::muted()));
        } else if server.status == McpStatus::Failed {
            lines.push(Line::styled(
                "    Failed to connect. Collapse and expand to retry.",
                Theme::muted(),
            ));
        }
        if server.tools_known {
            if server.tools.is_empty() {
                lines.push(Line::styled("    No tools available", Theme::muted()));
            }
            for name in &server.tools {
                lines.push(Line::styled(
                    format!("    {}", markdown::sanitize(name)),
                    Theme::text(),
                ));
            }
        } else if server.status != McpStatus::Connecting && server.status != McpStatus::Failed {
            lines.push(Line::styled(
                if server.enabled {
                    "    Tool list not loaded"
                } else {
                    "    Enable this server to load its tools"
                },
                Theme::muted(),
            ));
        }
    }
    let selected_row = Paragraph::new(Text::from(lines[..selected_row].to_vec()))
        .wrap(Wrap { trim: false })
        .line_count(area.width);
    let paragraph = Paragraph::new(Text::from(lines))
        .style(Theme::text())
        .wrap(Wrap { trim: false });
    let height = usize::from(parts[0].height);
    if *follow_selection {
        if selected_row < *scroll {
            *scroll = selected_row;
        } else if selected_row >= scroll.saturating_add(height) {
            *scroll = selected_row.saturating_add(1).saturating_sub(height);
        }
        *follow_selection = false;
    }
    *scroll = (*scroll)
        .min(paragraph.line_count(area.width).saturating_sub(height))
        .min(u16::MAX as usize);
    frame.render_widget(paragraph.scroll((*scroll as u16, 0)), parts[0]);
    frame.render_widget(Paragraph::new("Up/Down: select  Space: enable/disable  Enter: tools\nPageUp/PageDown: scroll  Esc / Ctrl+`: return").style(Theme::muted()), parts[1]);
}
