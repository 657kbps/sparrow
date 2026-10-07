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

const HINT: &str =
    "Up/Down: select  PageUp/PageDown: page  Delete: delete  Enter: resume  Esc: return";

pub fn render(frame: &mut Frame, app: &mut App, area: Rect) {
    if matches!(app.screen, Screen::Mcp { .. }) {
        super::mcp::render(frame, app, area);
        return;
    }
    match &mut app.screen {
        Screen::Sessions {
            entries,
            selected,
            loading,
            scroll,
            rows,
        } => {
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
                    Line::styled("  [ Sessions ]", Theme::text()),
                    Line::from(""),
                ]))
                .style(Theme::text()),
                parts[0],
            );
            let height = usize::from(parts[1].height);
            *rows = height;
            let mut lines = Vec::new();
            if *loading {
                lines.push(Line::styled("  Loading sessions...", Theme::muted()));
            } else if entries.is_empty() {
                lines.push(Line::styled(
                    "  No saved sessions in this directory",
                    Theme::muted(),
                ));
            } else {
                // The viewport stays put while the selection moves inside it. The
                // list as a whole only shifts when the selection reaches a visible
                // edge and keeps going: up past the first row or down past the last.
                if *selected < *scroll {
                    *scroll = *selected;
                } else if height > 0 && *selected >= scroll.saturating_add(height) {
                    *scroll = *selected + 1 - height;
                }
                *scroll = (*scroll).min(entries.len().saturating_sub(height));
                let now = chrono::Local::now();
                for (index, entry) in entries.iter().enumerate().skip(*scroll).take(height) {
                    let title = markdown::sanitize(&entry.title)
                        .lines()
                        .next()
                        .unwrap_or("New session")
                        .to_owned();
                    let date = display::session_date(entry.updated_at, now);
                    // Two blank columns on each side, like the slash menu rows.
                    let row = display::list_row(&title, &date, parts[1].width.saturating_sub(4));
                    lines.push(Line::styled(
                        format!("  {row}  "),
                        if index == *selected {
                            Theme::selected()
                        } else {
                            Theme::text()
                        },
                    ));
                }
            }
            frame.render_widget(
                Paragraph::new(Text::from(lines)).style(Theme::text()),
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
        Screen::Conversation | Screen::Mcp { .. } => {}
    }
    if matches!(app.screen, Screen::Sessions { .. }) {
        // The delete confirmation overlays the list on its own layer.
        super::confirm::render(frame, app, area);
    }
}
