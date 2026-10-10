use super::{App, Command, Screen, display, markdown, theme::Theme, thinking};
use crate::protocol::{McpServerState, McpStatus};
use crossterm::event::KeyCode;
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    text::{Line, Text},
    widgets::Paragraph,
};
use std::collections::HashSet;
use tokio::sync::mpsc;

/// Blank columns on each side of a header row, like the session list.
const INSET: usize = 2;

const HINT: &str = "Up/Down: select  PageUp/PageDown: page  Space: enable/disable  Enter: tools  Esc / Ctrl+`: return";

pub(super) fn toggle(app: &mut App) {
    app.screen = if matches!(app.screen, Screen::Mcp { .. }) {
        Screen::Conversation
    } else {
        Screen::Mcp {
            selected: 0,
            expanded: HashSet::new(),
            scroll: 0,
            rows: 0,
            follow: true,
            reveal: true,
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
        rows,
        follow,
        reveal,
    } = &mut app.screen
    else {
        return;
    };
    let entries = ordered(&app.state.mcp_servers);
    let command = match code {
        KeyCode::Up => {
            *selected = selected.saturating_sub(1);
            *follow = true;
            *reveal = true;
            None
        }
        KeyCode::Down => {
            *selected = selected
                .saturating_add(1)
                .min(entries.len().saturating_sub(1));
            *follow = true;
            *reveal = true;
            None
        }
        KeyCode::Home => {
            *selected = 0;
            *follow = true;
            *reveal = true;
            None
        }
        KeyCode::End => {
            *selected = entries.len().saturating_sub(1);
            *follow = true;
            *reveal = true;
            None
        }
        KeyCode::PageUp | KeyCode::PageDown => {
            // The page moves the viewport itself, so the selection rides along
            // on its row instead of pulling the viewport back to it.
            page(
                &entries,
                expanded,
                *rows,
                selected,
                scroll,
                code == KeyCode::PageDown,
            );
            *follow = false;
            *reveal = false;
            None
        }
        KeyCode::Char(' ') if can_send => {
            *follow = true;
            *reveal = true;
            entries.get(*selected).map(|server| Command::SetMcpEnabled {
                server: server.name.clone(),
                enabled: !server.enabled,
            })
        }
        KeyCode::Enter if can_send => {
            if let Some(server) = entries.get(*selected) {
                if expanded.remove(&server.name) {
                    *follow = true;
                    *reveal = true;
                    None
                } else if matches!(server.status, McpStatus::Disabled | McpStatus::Connecting) {
                    // Disabled and connecting servers have nothing to show:
                    // Enter only closes a block left open, it never opens one.
                    None
                } else {
                    *follow = true;
                    *reveal = true;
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

/// List order: the healthy states first, then failures, then disabled
/// servers, each group alphabetical.
fn ordered(servers: &[McpServerState]) -> Vec<&McpServerState> {
    let mut ordered: Vec<&McpServerState> = servers.iter().collect();
    ordered.sort_by(|left, right| {
        rank(left)
            .cmp(&rank(right))
            .then_with(|| left.name.cmp(&right.name))
    });
    ordered
}

/// Sort group of a server: connecting/connected/not connected, then failures,
/// then disabled.
fn rank(server: &McpServerState) -> u8 {
    match server.status {
        McpStatus::Failed => 1,
        McpStatus::Disabled => 2,
        _ => 0,
    }
}

/// Name of the server shown at list position `index`, if any.
pub(super) fn name_at(servers: &[McpServerState], index: usize) -> Option<String> {
    ordered(servers)
        .get(index)
        .map(|server| server.name.clone())
}

/// Position of the server named `name` in the list order, if it is still there.
pub(super) fn position(servers: &[McpServerState], name: &str) -> Option<usize> {
    ordered(servers)
        .iter()
        .position(|server| server.name == name)
}

/// Content lines of the list: one block per server, a header plus the detail
/// lines shown while it is expanded.
struct Blocks {
    /// Line where each server's header sits.
    starts: Vec<usize>,
    /// Lines each server's block takes, header included.
    heights: Vec<usize>,
    /// Lines of the whole list.
    total: usize,
}

fn blocks(servers: &[&McpServerState], expanded: &HashSet<String>) -> Blocks {
    let mut starts = Vec::with_capacity(servers.len());
    let mut heights = Vec::with_capacity(servers.len());
    let mut line = 0;
    for server in servers {
        starts.push(line);
        let height = 1 + if expanded.contains(&server.name) {
            details(server).len()
        } else {
            0
        };
        heights.push(height);
        line += height;
    }
    Blocks {
        starts,
        heights,
        total: line,
    }
}

/// Detail rows under an expanded server, as `(text, muted)` pairs before the
/// viewport clips them. Disabled and connecting servers show none: a disabled
/// one has nothing to load, and a connecting one already turns its spinner.
fn details(server: &McpServerState) -> Vec<(String, bool)> {
    if matches!(server.status, McpStatus::Disabled | McpStatus::Connecting) {
        return Vec::new();
    }
    let mut rows = Vec::new();
    if server.status == McpStatus::Failed {
        rows.push((
            "Failed to connect. Collapse and expand to retry.".to_owned(),
            true,
        ));
    }
    if server.tools_known {
        if server.tools.is_empty() {
            rows.push(("No tools available".to_owned(), true));
        }
        rows.extend(
            server
                .tools
                .iter()
                .map(|name| (markdown::sanitize(name), false)),
        );
    } else if server.status != McpStatus::Failed {
        rows.push(("Tool list not loaded".to_owned(), true));
    }
    rows
}

/// Flips the viewport one screen of content lines. The selected server keeps
/// the screen row it had whenever a server sits there after the flip, taking
/// the server whose block covers the row when it lands inside expanded tools;
/// past either end of the list the nearest server takes the selection.
fn page(
    servers: &[&McpServerState],
    expanded: &HashSet<String>,
    rows: usize,
    selected: &mut usize,
    scroll: &mut usize,
    down: bool,
) {
    if servers.is_empty() {
        return;
    }
    let blocks = blocks(servers, expanded);
    let step = rows.max(1) as isize;
    let offset = blocks.starts[*selected] as isize - *scroll as isize;
    let raw = *scroll as isize + if down { step } else { -step };
    let row = raw + offset;
    *scroll = raw.clamp(0, blocks.total.saturating_sub(rows) as isize) as usize;
    let line = if (0..blocks.total as isize).contains(&row) {
        *scroll as isize + offset
    } else {
        row
    };
    *selected = entry_at(
        &blocks.starts,
        line.clamp(0, blocks.total as isize - 1) as usize,
    );
}

/// Index of the server whose block holds `line`.
fn entry_at(starts: &[usize], line: usize) -> usize {
    starts
        .partition_point(|&start| start <= line)
        .saturating_sub(1)
}

pub(super) fn render(frame: &mut Frame, app: &mut App, area: Rect) {
    let Screen::Mcp {
        selected,
        expanded,
        scroll,
        rows,
        follow,
        reveal,
    } = &mut app.screen
    else {
        return;
    };
    let servers = ordered(&app.state.mcp_servers);
    let hint = display::hint_lines(HINT, area.width);
    let parts = Layout::vertical([
        Constraint::Length(2),
        Constraint::Min(1),
        Constraint::Length(1),
        Constraint::Length(hint.len() as u16),
    ])
    .split(area);
    frame.render_widget(
        Paragraph::new(Text::from(vec![
            Line::styled("  [ MCP Servers ]", Theme::text()),
            Line::from(""),
        ]))
        .style(Theme::text()),
        parts[0],
    );
    let height = usize::from(parts[1].height);
    *rows = height;
    let blocks = blocks(&servers, expanded);
    // A move or a toggle reveals the whole block, tools included. Content that
    // arrives later (tools streaming in while a server connects) only keeps
    // the header in view: re-tailing the viewport on every update would make
    // the list jump. Paging parks the viewport until the selection moves again.
    if *follow
        && let (Some(&start), Some(&block)) =
            (blocks.starts.get(*selected), blocks.heights.get(*selected))
    {
        let end = start + block;
        if *reveal {
            if start < *scroll {
                *scroll = start;
            } else if end > scroll.saturating_add(height) {
                *scroll = if block <= height { end - height } else { start };
            }
        } else if start < *scroll {
            *scroll = start;
        } else if height > 0 && start >= scroll.saturating_add(height) {
            *scroll = start + 1 - height;
        }
    }
    *reveal = false;
    *scroll = (*scroll)
        .min(blocks.total.saturating_sub(height))
        .min(u16::MAX as usize);
    let now = display::now_ms();
    let row_width = usize::from(parts[1].width).saturating_sub(2 * INSET);
    let detail_width = row_width.saturating_sub(INSET);
    let mut lines = Vec::new();
    if servers.is_empty() {
        lines.push(Line::styled("  No MCP servers configured", Theme::muted()));
        lines.push(Line::styled(
            "  Configure ~/.config/sparrow/mcp.json or .sparrow/mcp.json",
            Theme::muted(),
        ));
    }
    for (index, server) in servers.iter().enumerate() {
        let open = expanded.contains(&server.name);
        let status = match server.status {
            McpStatus::Disabled => "Disabled",
            McpStatus::NotConnected => "Not connected",
            McpStatus::Connecting => "Connecting...",
            McpStatus::Connected => "Connected",
            McpStatus::Failed => "Connection failed",
        };
        let marker = match server.status {
            // The markers replace the expand sign, but the rows keep the
            // column so the names stay aligned.
            McpStatus::Connecting => thinking::spinner(now),
            McpStatus::Failed => "x",
            McpStatus::Disabled => "/",
            _ if open => "-",
            _ => "+",
        };
        let title = format!("{} {}", marker, markdown::sanitize(&server.name));
        // Two blank columns on each side, like the session list rows.
        let row = display::list_row(&title, status, row_width as u16);
        lines.push(Line::styled(
            format!("  {row}  "),
            if index == *selected {
                Theme::selected()
            } else {
                Theme::text()
            },
        ));
        if !open {
            continue;
        }
        for (text, muted) in details(server) {
            let text = display::ellipsis(&text, detail_width);
            lines.push(Line::styled(
                format!("    {text}  "),
                if muted { Theme::muted() } else { Theme::text() },
            ));
        }
    }
    frame.render_widget(
        Paragraph::new(Text::from(lines))
            .style(Theme::text())
            .scroll((*scroll as u16, 0)),
        parts[1],
    );
    frame.render_widget(
        Paragraph::new(
            hint.into_iter()
                .map(|line| Line::styled(line, Theme::muted()))
                .collect::<Vec<_>>(),
        )
        .style(Theme::muted()),
        parts[3],
    );
}
