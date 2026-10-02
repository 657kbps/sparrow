use chrono::{DateTime, Local, TimeZone};
use std::path::Path;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub fn home_path(cwd: &str, home: Option<&Path>) -> String {
    if let Some(home) = home
        && let Ok(relative) = Path::new(cwd).strip_prefix(home)
    {
        if relative.as_os_str().is_empty() {
            return "~".into();
        }
        return format!("~/{}", relative.display());
    }
    cwd.into()
}

fn plural(number: i64, unit: &str) -> String {
    format!("{number} {unit}{} ago", if number == 1 { "" } else { "s" })
}

pub fn session_date(updated: f64, now: DateTime<Local>) -> String {
    if !updated.is_finite() {
        return "Unknown date".into();
    }
    let Some(date) = Local.timestamp_millis_opt(updated as i64).single() else {
        return "Unknown date".into();
    };
    if date.date_naive() == now.date_naive() {
        let minutes = now.signed_duration_since(date).num_minutes().max(0);
        if minutes == 0 {
            return "Just now".into();
        }
        if minutes < 60 {
            return plural(minutes, "minute");
        }
        return plural(minutes / 60, "hour");
    }
    if Some(date.date_naive()) == now.date_naive().pred_opt() {
        return "Yesterday".into();
    }
    date.format("%Y/%m/%d").to_string()
}

pub fn list_row(title: &str, date: &str, width: u16) -> String {
    let width = usize::from(width);
    let date_width = UnicodeWidthStr::width(date);
    if date_width >= width {
        return truncate(date, width);
    }
    let title = truncate(title, width.saturating_sub(date_width + 1));
    format!(
        "{title}{}{date}",
        " ".repeat(width.saturating_sub(UnicodeWidthStr::width(title.as_str()) + date_width))
    )
}

fn truncate(text: &str, width: usize) -> String {
    let mut result = String::new();
    let mut length = 0;
    for character in text.chars() {
        let next = character.width().unwrap_or(0);
        if length + next > width {
            break;
        }
        result.push(character);
        length += next;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn home_prefix_uses_path_components() {
        assert_eq!(
            home_path("/home/test/project", Some(Path::new("/home/test"))),
            "~/project"
        );
        assert_eq!(
            home_path("/home/test2", Some(Path::new("/home/test"))),
            "/home/test2"
        );
        assert_eq!(home_path("/home/test", Some(Path::new("/home/test"))), "~");
    }

    #[test]
    fn dates_and_plural_forms() {
        let now = Local
            .with_ymd_and_hms(2026, 7, 10, 12, 0, 0)
            .single()
            .unwrap();
        for (seconds, text) in [
            (10, "Just now"),
            (60, "1 minute ago"),
            (120, "2 minutes ago"),
            (3600, "1 hour ago"),
            (7200, "2 hours ago"),
            (86400, "Yesterday"),
            (172800, "2026/07/08"),
        ] {
            assert_eq!(
                session_date(
                    (now - chrono::Duration::seconds(seconds)).timestamp_millis() as f64,
                    now
                ),
                text
            );
        }
        assert!(list_row("Long title", "Yesterday", 20).ends_with("Yesterday"));
    }
}
