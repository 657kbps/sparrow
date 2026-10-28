use chrono::{DateTime, Local, TimeZone};
use std::{borrow::Cow, path::Path};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// Hide Windows' filesystem-only extended-length prefixes in user-facing paths.
/// Keep device namespaces intact, and never change the actual filesystem path.
pub fn path_text(path: &str) -> Cow<'_, str> {
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        if let Some(Component::Prefix(prefix)) = Path::new(path).components().next() {
            match prefix.kind() {
                Prefix::VerbatimDisk(_) => {
                    let stripped = &path[4..];
                    if stripped.contains('/') {
                        return Cow::Owned(stripped.replace('/', "\\"));
                    }
                    return Cow::Borrowed(stripped);
                }
                Prefix::VerbatimUNC(_, _) => {
                    let formatted = format!(r"\\{}", &path[8..]);
                    if formatted.contains('/') {
                        return Cow::Owned(formatted.replace('/', "\\"));
                    }
                    return Cow::Owned(formatted);
                }
                Prefix::Disk(_) | Prefix::UNC(_, _) => {
                    if path.contains('/') {
                        return Cow::Owned(path.replace('/', "\\"));
                    }
                    return Cow::Borrowed(path);
                }
                _ => return Cow::Borrowed(path),
            }
        }
        if path.contains('/') {
            return Cow::Owned(path.replace('/', "\\"));
        }
    }
    Cow::Borrowed(path)
}

/// Display path for the working directory row.
///
/// On Unix, paths within the user's home directory are shortened to `~` or `~/...`.
/// On Windows, the complete directory path is preserved with backslashes and without `~`.
pub fn home_path(cwd: &str, home: Option<&Path>) -> String {
    let cwd = path_text(cwd);
    #[cfg(not(windows))]
    if let Some(home) = home
        && let Ok(relative) = Path::new(cwd.as_ref()).strip_prefix(home)
    {
        if relative.as_os_str().is_empty() {
            return "~".into();
        }
        return format!("~/{}", relative.display());
    }
    #[cfg(windows)]
    let _ = home;
    cwd.into_owned()
}

/// Display columns of `text`, measured grapheme by grapheme.
///
/// Whole-string widths can merge script ligatures that terminals still draw in
/// separate cells, so the renderers that lay text out grapheme by grapheme must
/// measure it the same way.
pub fn text_width(text: &str) -> usize {
    text.graphemes(true).map(UnicodeWidthStr::width).sum()
}

/// Columns of `path` hidden on the right when it is scrolled as far left as it goes.
pub fn path_limit(path: &str, width: usize) -> usize {
    text_width(path).saturating_sub(width)
}

/// The part of `path` visible in `width` display columns, `scroll` columns back from its end.
///
/// The leaf of the path stays visible until the wheel scrolls away from it: `scroll` counts
/// the columns hidden on the right, so zero keeps the end and the limit keeps the start.
/// `…` replaces each edge the window cuts off, and a single column too narrow for both
/// edges shows one ellipsis.
pub fn path_window(path: &str, width: usize, scroll: usize) -> String {
    if width == 0 {
        return String::new();
    }
    // Match the per-grapheme columns below and in the renderer; whole-string widths
    // can merge script ligatures spanning multiple graphemes.
    let total = text_width(path);
    if total <= width {
        return path.to_owned();
    }
    let start = total - width - scroll.min(total - width);
    let left = start > 0;
    let right = scroll > 0;
    if left && right && width == 1 {
        return "…".into();
    }
    let mut visible = String::new();
    if left {
        visible.push('…');
    }
    let first = start + usize::from(left);
    let last = start + width - usize::from(right);
    let mut column = 0;
    for grapheme in path.graphemes(true) {
        let next = column + UnicodeWidthStr::width(grapheme);
        if column >= first && next <= last {
            visible.push_str(grapheme);
        }
        column = next;
        if column >= last {
            break;
        }
    }
    if right {
        visible.push('…');
    }
    visible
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
        // Older today falls through to the shared calendar/clock format.
    }
    calendar_date(date, now)
}

/// Completion labels always show a clock time, even for very recent work.
/// Calendar-day rules are shared with session dates and use the local timezone.
pub fn completion_date(finished: u64, now: u64) -> String {
    match (local_time(finished), local_time(now)) {
        (Some(date), Some(now)) => calendar_date(date, now),
        _ => "Unknown date".into(),
    }
}

pub fn local_time(milliseconds: u64) -> Option<DateTime<Local>> {
    Local
        .timestamp_millis_opt(i64::try_from(milliseconds).ok()?)
        .single()
}

fn calendar_date(date: DateTime<Local>, now: DateTime<Local>) -> String {
    if date.date_naive() == now.date_naive() {
        return date.format("%H:%M").to_string();
    }
    if Some(date.date_naive()) == now.date_naive().pred_opt() {
        return format!("Yesterday {}", date.format("%H:%M"));
    }
    date.format("%Y/%m/%d %H:%M").to_string()
}

pub fn list_row(title: &str, date: &str, width: u16) -> String {
    let width = usize::from(width);
    let date_width = UnicodeWidthStr::width(date);
    if date_width >= width {
        return truncate(date, width);
    }
    let title = ellipsis(title, width.saturating_sub(date_width + 1));
    format!(
        "{title}{}{date}",
        " ".repeat(width.saturating_sub(UnicodeWidthStr::width(title.as_str()) + date_width))
    )
}

/// Cuts `text` to `width` columns and marks the cut with `...`.
pub fn ellipsis(text: &str, width: usize) -> String {
    if UnicodeWidthStr::width(text) <= width {
        return text.to_owned();
    }
    let dots = width.min(3);
    format!("{}{}", truncate(text, width - dots), &"..."[..dots])
}

/// Wraps the hint bar into lines indented like the list rows, keeping each
/// `key: action` unit on one line while the lines last.
pub fn hint_lines(hint: &str, width: u16) -> Vec<String> {
    let content = usize::from(width).saturating_sub(4);
    let mut lines = Vec::new();
    let mut line = String::new();
    for unit in hint.split("  ").filter(|unit| !unit.is_empty()) {
        let wider = UnicodeWidthStr::width(line.as_str()) + 2 + UnicodeWidthStr::width(unit);
        if !line.is_empty() && wider > content {
            lines.push(format!("  {line}  "));
            line = unit.to_owned();
        } else if line.is_empty() {
            line.push_str(unit);
        } else {
            line.push_str("  ");
            line.push_str(unit);
        }
    }
    if !line.is_empty() {
        lines.push(format!("  {line}  "));
    }
    lines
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

    #[cfg(unix)]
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

    #[cfg(windows)]
    #[test]
    fn windows_home_prefix_keeps_complete_path_without_tilde() {
        let home = Path::new(r"C:\Users\test");
        assert_eq!(
            home_path(r"C:\Users\test\project", Some(home)),
            r"C:\Users\test\project"
        );
        assert_eq!(
            home_path("/home/test/project", Some(Path::new("/home/test"))),
            r"\home\test\project"
        );
        assert_eq!(
            home_path("/home/test2", Some(Path::new("/home/test"))),
            r"\home\test2"
        );
        assert_eq!(
            home_path("/home/test", Some(Path::new("/home/test"))),
            r"\home\test"
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_display_paths_hide_only_filesystem_verbatim_prefixes() {
        for (input, expected) in [
            (r"\\?\C:\Users\lwq", r"C:\Users\lwq"),
            (r"\\?\UNC\server\share\项目", r"\\server\share\项目"),
            (r"C:\Users\lwq", r"C:\Users\lwq"),
            (r"\\.\COM1", r"\\.\COM1"),
            (r"\\?\Volume{example}\", r"\\?\Volume{example}\"),
            (r"C:/Users/lwq/dev/project", r"C:\Users\lwq\dev\project"),
            (r"\\server\share/dev/project", r"\\server\share\dev\project"),
            (r"\\?\C:\Users/lwq/dev/project", r"C:\Users\lwq\dev\project"),
            (
                r"\\?\UNC\server\share/dev/project",
                r"\\server\share\dev\project",
            ),
        ] {
            assert_eq!(path_text(input), expected);
            assert_eq!(home_path(input, None), expected);
        }
        assert_eq!(
            home_path(r"\\?\C:\Users\lwq", Some(Path::new(r"C:\Users\lwq"))),
            r"C:\Users\lwq"
        );
        assert_eq!(
            home_path(
                r"C:\Users\lwq\project",
                Some(Path::new(r"\\?\C:\Users\lwq"))
            ),
            r"C:\Users\lwq\project"
        );
        assert_eq!(
            home_path(
                r"C:/Users/lwq/dev/project",
                Some(Path::new(r"C:\Users\lwq"))
            ),
            r"C:\Users\lwq\dev\project"
        );
        assert_eq!(
            home_path(
                r"\\server\share/dev/project",
                Some(Path::new(r"C:\Users\lwq"))
            ),
            r"\\server\share\dev\project"
        );
        assert_eq!(
            home_path(r"\\?\C:\Users\lwq2", Some(Path::new(r"C:\Users\lwq"))),
            r"C:\Users\lwq2"
        );
    }

    #[cfg(unix)]
    #[test]
    fn unix_display_paths_preserve_backslash_filenames() {
        assert_eq!(path_text(r"\\?\C:\Users\lwq"), r"\\?\C:\Users\lwq");
    }

    #[test]
    fn path_window_keeps_the_leaf_visible_and_marks_hidden_edges() {
        let path = "~/.local/share/sparrow/worktrees/worktree-1";
        assert_eq!(path_limit(path, 38), 5);
        assert_eq!(path_limit(path, 43), 0);
        assert_eq!(path_limit(path, 80), 0);
        // The window starts at the leaf and only the wheel moves it back to the root.
        assert_eq!(
            path_window(path, 38, 0),
            "…al/share/sparrow/worktrees/worktree-1"
        );
        assert_eq!(
            path_window(path, 38, 3),
            "…local/share/sparrow/worktrees/worktr…"
        );
        assert_eq!(
            path_window(path, 38, 5),
            "~/.local/share/sparrow/worktrees/work…"
        );
        // Over-scrolling stays at the ends instead of drifting.
        assert_eq!(
            path_window(path, 38, usize::MAX),
            "~/.local/share/sparrow/worktrees/work…"
        );
        assert_eq!(path_window(path, 100, 0), path);
        assert_eq!(path_window(path, 0, 0), "");
    }

    #[test]
    fn path_window_measures_wide_graphemes_and_tiny_windows() {
        let path = "/项目/目录/子目录";
        assert_eq!(UnicodeWidthStr::width(path), 17);
        assert_eq!(path_limit(path, 9), 8);
        assert_eq!(path_limit(path, 17), 0);
        assert_eq!(path_window(path, 17, 0), path);
        // A wide grapheme never splits, so a window may end one column early.
        assert_eq!(path_window(path, 8, 0), "…/子目录");
        assert_eq!(path_window(path, 8, 8), "…目/目…");
        // One column cannot show both edges.
        assert_eq!(path_window(path, 1, 0), "…");
        assert_eq!(path_window(path, 2, 4), "……");
    }

    #[test]
    fn path_window_measures_ligatures_per_grapheme() {
        let path = "/لا/leaf";
        // Lam and alef are separate graphemes rendered in separate cells, even though
        // unicode-width measures their ligature as one column in the complete string.
        assert_eq!(UnicodeWidthStr::width(path), 7);
        assert_eq!(text_width(path), 8);
        assert_eq!(path_limit(path, 5), 3);
        assert_eq!(path_limit(path, 7), 1);
        assert_eq!(path_limit(path, 8), 0);
        assert_eq!(path_window(path, 5, 0), "…leaf");
        assert_eq!(path_window(path, 5, 1), "…/le…");
        assert_eq!(path_window(path, 5, 3), "/لا/…");
        assert_eq!(path_window(path, 5, usize::MAX), "/لا/…");
        assert_eq!(path_window(path, 7, 0), "…ا/leaf");
        assert_eq!(path_window(path, 8, usize::MAX), path);
        assert_eq!(path_window(path, 0, 0), "");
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
            (3600, "11:00"),
            (7200, "10:00"),
            (86400, "Yesterday 12:00"),
            (172800, "2026/07/08 12:00"),
        ] {
            assert_eq!(
                session_date(
                    (now - chrono::Duration::seconds(seconds)).timestamp_millis() as f64,
                    now
                ),
                text
            );
        }
        assert!(list_row("Long title", "Yesterday 16:32", 24).ends_with("Yesterday 16:32"));
        assert!(list_row("Long title", "2026/10/01 02:08", 24).ends_with("2026/10/01 02:08"));
        let yesterday = Local
            .with_ymd_and_hms(2026, 7, 9, 16, 32, 0)
            .single()
            .unwrap();
        assert_eq!(
            session_date(yesterday.timestamp_millis() as f64, now),
            "Yesterday 16:32"
        );
        let october_now = Local
            .with_ymd_and_hms(2026, 10, 4, 12, 0, 0)
            .single()
            .unwrap();
        let older = Local
            .with_ymd_and_hms(2026, 10, 1, 2, 8, 0)
            .single()
            .unwrap();
        assert_eq!(
            session_date(older.timestamp_millis() as f64, october_now),
            "2026/10/01 02:08"
        );
        let previous_minute = Local
            .with_ymd_and_hms(2026, 10, 3, 23, 59, 0)
            .single()
            .unwrap();
        let midnight = Local
            .with_ymd_and_hms(2026, 10, 4, 0, 0, 0)
            .single()
            .unwrap();
        assert_eq!(
            session_date(previous_minute.timestamp_millis() as f64, midnight),
            "Yesterday 23:59"
        );
        assert_eq!(session_date(f64::NAN, now), "Unknown date");
        assert_eq!(session_date(f64::INFINITY, now), "Unknown date");
    }

    #[test]
    fn completion_dates_use_clock_time_and_calendar_days_not_relative_minutes() {
        let finished = Local
            .with_ymd_and_hms(2026, 10, 6, 22, 21, 0)
            .single()
            .unwrap();
        let timestamp = finished.timestamp_millis() as u64;
        for (year, month, day, hour, minute, expected) in [
            (2026, 10, 6, 22, 21, "22:21"),
            (2026, 10, 6, 22, 22, "22:21"),
            (2026, 10, 6, 23, 59, "22:21"),
            (2026, 10, 7, 0, 0, "Yesterday 22:21"),
            (2026, 10, 8, 0, 0, "2026/10/06 22:21"),
            (2027, 1, 1, 0, 0, "2026/10/06 22:21"),
        ] {
            let now = Local
                .with_ymd_and_hms(year, month, day, hour, minute, 0)
                .single()
                .unwrap();
            assert_eq!(
                completion_date(timestamp, now.timestamp_millis() as u64),
                expected
            );
            if now.date_naive() != finished.date_naive() {
                assert_eq!(
                    completion_date(timestamp, now.timestamp_millis() as u64),
                    session_date(timestamp as f64, now)
                );
            }
        }
        assert_eq!(completion_date(u64::MAX, timestamp), "Unknown date");
        assert_eq!(completion_date(timestamp, u64::MAX), "Unknown date");
        // Yesterday is a calendar-day comparison, including across a year boundary.
        let midnight = Local
            .with_ymd_and_hms(2027, 1, 1, 0, 0, 0)
            .single()
            .unwrap();
        let previous = Local
            .with_ymd_and_hms(2026, 12, 31, 23, 59, 0)
            .single()
            .unwrap();
        assert_eq!(
            completion_date(
                previous.timestamp_millis() as u64,
                midnight.timestamp_millis() as u64
            ),
            "Yesterday 23:59"
        );
    }

    #[test]
    fn list_row_marks_title_overflow_with_an_ellipsis() {
        assert_eq!(list_row("abc", "12:00", 12), "abc    12:00");
        assert_eq!(list_row("abcdef", "12:00", 12), "abcdef 12:00");
        assert_eq!(list_row("abcdefghij", "12:00", 12), "abc... 12:00");
        // Slots narrower than the ellipsis show what fits.
        assert_eq!(list_row("abcdefghij", "12:00", 8), ".. 12:00");
    }

    #[test]
    fn hint_lines_keep_shortcut_units_together() {
        let hint = "Up/Down: select  PageUp/PageDown: page  Enter: resume  Esc: return";
        assert_eq!(
            hint_lines(hint, 80),
            ["  Up/Down: select  PageUp/PageDown: page  Enter: resume  Esc: return  "]
        );
        assert_eq!(
            hint_lines(hint, 30),
            [
                "  Up/Down: select  ",
                "  PageUp/PageDown: page  ",
                "  Enter: resume  Esc: return  ",
            ]
        );
    }
}
