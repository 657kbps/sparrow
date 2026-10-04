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

pub fn render(frame: &mut Frame, app: &mut App, area: Rect) {
    if matches!(app.screen, Screen::Mcp { .. }) {
        super::mcp::render(frame, app, area);
        return;
    }
    let parts = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).split(area);
    match &mut app.screen {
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
