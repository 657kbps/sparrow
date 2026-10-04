use super::{
    app::{App, Screen},
    display, markdown,
    theme::Theme,
};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    text::{Line, Text},
    widgets::Paragraph,
};

const HELP: &str = "Sparrow Help\n\nEnter sends a message.\nShift+Enter / Ctrl+J inserts a newline.\nCtrl+V pastes clipboard text or saves an image to /tmp and inserts its path.\nShift+Tab changes thinking for the next message.\nCtrl+P changes the model for the next message.\nCtrl+N / /new creates a fresh session.\n/compact manually summarizes earlier context while idle.\n/reload rereads config/models/MCP/AGENTS.md while idle, keeping this session.\nCtrl+R lists sessions in the current directory.\nCtrl+` opens MCP servers; Space toggles, Enter lists tools.\nCtrl+C copies and clears the entire editor.\nUp / Down browses sent messages at the editor boundaries; Down restores the draft.\nEsc cancels the current request.\nCtrl+D exits.\nCtrl+H opens this help. Esc returns to the conversation.\n\nPermission Required appears over the input area.\nDifferent permission categories are confirmed separately.\nUp/Down selects; Enter confirms; Esc denies.\ny: allow once; s: allow matching rules this session.\nn: deny; r: deny with a reason sent to the model.\nPress a letter once to select, then again to confirm.\nIn reason entry, Enter submits and Esc returns to the options.\nCtrl+C cancels the current request while the permission dialog is open.\n\nMouse wheel: 1 line per terminal event, without extra acceleration. PageUp / PageDown: 6 lines. Home / End jumps.\nClick Thinking / Thought to expand or collapse.\nClick expanded thought content to collapse it.\nDrag to select any visible text; release to copy to the clipboard.\nThe terminal must allow OSC 52 clipboard writes.\nThe editor draft is preserved while overlays are open.";

pub fn render(frame: &mut Frame, app: &mut App, area: Rect) {
    if matches!(app.screen, Screen::Mcp { .. }) {
        super::mcp::render(frame, app, area);
        return;
    }
    let parts = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).split(area);
    match &mut app.screen {
        Screen::Help { scroll } => {
            frame.render_widget(
                Paragraph::new(HELP)
                    .style(Theme::text())
                    .scroll((*scroll, 0)),
                parts[0],
            );
            frame.render_widget(
                Paragraph::new("Esc / Ctrl+H: return").style(Theme::muted()),
                parts[1],
            );
        }
        Screen::Sessions {
            entries,
            selected,
            loading,
        } => {
            let mut lines = vec![Line::styled("Sessions", Theme::accent()), Line::from("")];
            if *loading {
                lines.push(Line::styled("Loading sessions...", Theme::muted()));
            } else if entries.is_empty() {
                lines.push(Line::styled(
                    "No saved sessions in this directory",
                    Theme::muted(),
                ));
            } else {
                let now = chrono::Local::now();
                for (index, entry) in entries.iter().enumerate() {
                    let title = markdown::sanitize(&entry.title)
                        .lines()
                        .next()
                        .unwrap_or("New session")
                        .to_owned();
                    let date = display::session_date(entry.updated_at, now);
                    lines.push(Line::styled(
                        display::list_row(&title, &date, area.width),
                        if index == *selected {
                            Theme::panel()
                        } else {
                            Theme::text()
                        },
                    ));
                }
            }
            let offset = selected
                .saturating_add(2)
                .saturating_sub(usize::from(parts[0].height).saturating_sub(1));
            frame.render_widget(
                Paragraph::new(Text::from(lines))
                    .style(Theme::text())
                    .scroll((offset.min(u16::MAX as usize) as u16, 0)),
                parts[0],
            );
            frame.render_widget(
                Paragraph::new("Up/Down: select  Enter: resume  Esc: return").style(Theme::muted()),
                parts[1],
            );
        }
        Screen::Conversation | Screen::Mcp { .. } => {}
    }
}
