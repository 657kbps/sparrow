use super::{
    theme::{Role, Theme},
    thinking, tool,
};
use crate::protocol::{ConversationItem, ItemKind};
use ratatui::text::Line;

pub fn is_compaction(item: &ConversationItem) -> bool {
    item.kind == ItemKind::Notice
        && matches!(
            item.status.as_deref(),
            Some(
                "compacting"
                    | "compacted"
                    | "compactionError"
                    | "creatingWorktree"
                    | "worktreeCreated"
            )
        )
}

pub fn spinner(elapsed: u64) -> &'static str {
    const FRAMES: [&str; 8] = ["⢹", "⢺", "⢼", "⣸", "⣇", "⡧", "⡗", "⡏"];
    FRAMES[(elapsed / 80 % FRAMES.len() as u64) as usize]
}

pub fn heading(item: &ConversationItem, width: u16, now: u64) -> Line<'static> {
    let symbol = match item.status.as_deref() {
        Some("compacting") => spinner(now.saturating_sub(item.started_at.unwrap_or(now))),
        Some("creatingWorktree") => {
            thinking::spinner(now.saturating_sub(item.started_at.unwrap_or(now)))
        }
        Some("compacted" | "worktreeCreated") => "⌘",
        _ => "!",
    };
    let style = Theme::style(Role::Compaction);
    let label = format!("{symbol} {}", item.text);
    let label_width = Line::from(label.clone()).width();
    let width = usize::from(width);
    // Keep the divider on one row even when the terminal is narrower than its label.
    if label_width > width {
        return tool::ellipsize(Line::from(label).style(style), width as u16)
            .style(style)
            .centered();
    }
    let remaining = width - label_width;
    if remaining < 4 {
        return Line::from(label).style(style).centered();
    }
    // An odd leftover widens the gap after the label instead of one of the two bars,
    // so both dividers always come out the same length. The label keeps its place:
    // two blank columns before it, two or three after it.
    let trailing = 2 + (remaining - 4) % 2;
    let bar = (remaining - 2 - trailing) / 2;
    Line::from(format!(
        "{}  {label}{}{}",
        "―".repeat(bar),
        " ".repeat(trailing),
        "―".repeat(bar)
    ))
    .style(style)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn item(status: &str, text: &str) -> ConversationItem {
        serde_json::from_value(json!({
            "kind":"notice", "text":text, "status":status, "startedAt":100
        }))
        .unwrap()
    }

    #[test]
    fn centered_dividers_fill_the_width_and_use_the_compaction_recipe() {
        let completed = item("compacted", "Context compacted");
        for width in 0..100 {
            let line = heading(&completed, width, 100);
            assert!(line.width() <= usize::from(width));
            let style = Theme::style(Role::Compaction);
            assert_eq!(line.style, style);
            assert_eq!(style.fg, Theme::tool_name().fg);
            for span in &line.spans {
                if span.style.fg.is_some() {
                    assert_eq!(span.style.fg, style.fg);
                }
            }
            if width >= 23 {
                assert_eq!(line.width(), usize::from(width));
                let text = line.to_string();
                let left = text.chars().take_while(|&c| c == '―').count();
                let right = text.chars().rev().take_while(|&c| c == '―').count();
                assert_eq!(left, right, "width={width}: {text}");
                // The label keeps two blank columns before it and two or three after.
                let rest = text.trim_start_matches('―');
                assert!(rest.starts_with("  ⌘ Context compacted "), "{text}");
                let trailing = rest
                    .trim_end_matches('―')
                    .chars()
                    .rev()
                    .take_while(|&c| c == ' ')
                    .count();
                assert!((2..=3).contains(&trailing), "width={width}: {text}");
            }
        }
        assert_eq!(
            heading(&completed, 35, 100).to_string(),
            "――――――  ⌘ Context compacted  ――――――"
        );
        // An odd leftover widens the gap after the label, never one of the bars.
        assert_eq!(
            heading(&completed, 36, 100).to_string(),
            "――――――  ⌘ Context compacted   ――――――"
        );
    }

    #[test]
    fn worktree_notices_keep_their_spinner_and_share_completed_compaction_style() {
        for (worktree, compaction, label) in [
            ("creatingWorktree", "compacting", "Creating worktree"),
            (
                "worktreeCreated",
                "compacted",
                "Worktree created (modify-title-style)",
            ),
        ] {
            let notice = item(worktree, label);
            assert!(is_compaction(&notice));
            for width in [1, 10, 40, 80] {
                for now in [100, 180, 420] {
                    if worktree == "creatingWorktree" {
                        let expected = tool::ellipsize(
                            Line::from(format!("{} {label}", thinking::spinner(now - 100))),
                            width,
                        )
                        .to_string();
                        assert!(heading(&notice, width, now).to_string().contains(&expected));
                        assert_eq!(
                            heading(&notice, width, now).style,
                            Theme::style(Role::Compaction)
                        );
                    } else {
                        assert_eq!(
                            heading(&notice, width, now),
                            heading(&item(compaction, label), width, now)
                        );
                    }
                }
            }
        }
        // A failure is an error message with details, not a status divider.
        assert!(!is_compaction(&item(
            "worktreeError",
            "Worktree creation failed"
        )));
    }

    #[test]
    fn running_spinner_ticks_and_finished_divider_stays_still() {
        let running = item("compacting", "Compacting context");
        for (index, frame) in ["⢹", "⢺", "⢼", "⣸", "⣇", "⡧", "⡗", "⡏"].iter().enumerate()
        {
            assert!(
                heading(&running, 80, 100 + index as u64 * 80)
                    .to_string()
                    .contains(&format!("{frame} Compacting context"))
            );
        }
        for (status, text) in [
            ("compacted", "Context compacted"),
            ("compactionError", "Context compaction cancelled"),
        ] {
            let completed = item(status, text);
            assert_eq!(heading(&completed, 80, 100), heading(&completed, 80, 900));
        }
        assert!(!is_compaction(&item("error", "Request failed")));
    }
}
