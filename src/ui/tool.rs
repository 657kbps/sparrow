use super::{markdown, theme::Theme, thinking};
use crate::protocol::{ConversationItem, ItemKind};
use ratatui::{
    style::Style,
    text::{Line, Span},
};
use unicode_width::UnicodeWidthStr;

pub(super) const BODY_INSET: u16 = thinking::BODY_INSET;

pub fn is_tool(item: &ConversationItem) -> bool {
    matches!(item.kind, ItemKind::ToolCall | ItemKind::ToolResult)
}

pub fn is_retry(item: &ConversationItem) -> bool {
    item.kind == ItemKind::Notice
        && matches!(item.status.as_deref(), Some("retrying" | "retryError"))
}

pub fn retry_heading(item: &ConversationItem, width: u16, now: u64) -> Line<'static> {
    let symbol = if item.status.as_deref() == Some("retrying") {
        thinking::spinner(now.saturating_sub(item.started_at.unwrap_or(0)))
    } else {
        "×"
    };
    ellipsize(
        Line::from(vec![
            Span::styled(format!("{symbol} "), Theme::tool_name()),
            Span::styled(markdown::sanitize(&item.text), Theme::tool_command()),
        ]),
        width,
    )
}

pub fn finished(item: &ConversationItem) -> bool {
    matches!(item.status.as_deref(), Some("success" | "error"))
        || (item.kind == ItemKind::ToolResult
            && !matches!(item.status.as_deref(), Some("pending" | "running")))
}

pub fn heading(item: &ConversationItem, expanded: bool, width: u16, now: u64) -> Line<'static> {
    let tool_name = markdown::sanitize(item.tool_name.as_deref().unwrap_or("Tool"));
    let mut chars = tool_name.chars();
    let name = if tool_name.eq_ignore_ascii_case("mcp") {
        "MCP".into()
    } else {
        chars.next().map_or_else(
            || "Tool".into(),
            |first| first.to_uppercase().chain(chars).collect::<String>(),
        )
    };
    let command = markdown::sanitize(item.command.as_deref().unwrap_or(""))
        .replace('\n', " ")
        .trim()
        .to_owned();
    let prefix = if item.status.as_deref() == Some("running") {
        format!(
            "{} ",
            thinking::spinner(now.saturating_sub(item.started_at.unwrap_or(0)))
        )
    } else if finished(item) {
        format!(
            "{} ",
            if expanded {
                "-"
            } else {
                collapsed_marker(&tool_name)
            }
        )
    } else {
        "~ ".into()
    };
    let mut spans = vec![
        Span::styled(prefix, Theme::tool_name()),
        Span::styled(name, Theme::tool_name()),
    ];
    if !command.is_empty() {
        spans.push(Span::styled(format!(" {command}"), Theme::tool_command()));
    }
    ellipsize(Line::from(spans), width)
}

fn collapsed_marker(name: &str) -> &'static str {
    match name.to_ascii_lowercase().as_str() {
        "bash" => "$",
        "write" => "!",
        "read" => "%",
        "edit" => "&",
        "mcp" => "#",
        _ => "+",
    }
}

pub(super) fn ellipsize(line: Line<'static>, width: u16) -> Line<'static> {
    if line.width() <= usize::from(width) {
        return line;
    }
    let fallback = Theme::tool_name().patch(line.style);
    let available = usize::from(width).saturating_sub(3);
    let mut used = 0;
    let mut spans = Vec::new();
    for grapheme in line.styled_graphemes(Style::default()) {
        let cells = UnicodeWidthStr::width(grapheme.symbol);
        if used + cells > available {
            break;
        }
        spans.push(Span::styled(grapheme.symbol.to_owned(), grapheme.style));
        used += cells;
    }
    // The dots continue whichever span the width cut, so a truncation never changes hue.
    spans.push(Span::styled(
        ".".repeat(usize::from(width.min(3))),
        spans.last().map_or(fallback, |span| span.style),
    ));
    Line::from(spans)
}

pub fn output(item: &ConversationItem) -> String {
    trim_blank_edges(&markdown::sanitize(item.output.as_deref().unwrap_or_else(
        || {
            if item.kind == ItemKind::ToolResult || item.tool_name.is_none() {
                &item.text
            } else {
                ""
            }
        },
    )))
}

/// The border already keeps a padding row above and below the body, so blank edge lines in
/// the output would only double that space. Interior blank lines stay untouched.
fn trim_blank_edges(text: &str) -> String {
    let lines = text.lines().collect::<Vec<_>>();
    let (Some(first), Some(last)) = (
        lines.iter().position(|line| !line.trim().is_empty()),
        lines.iter().rposition(|line| !line.trim().is_empty()),
    ) else {
        return String::new();
    };
    lines[first..=last].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn item(status: &str) -> ConversationItem {
        serde_json::from_value(json!({"kind":"toolCall", "text":"", "toolName":"bash",
            "command":"git log", "status":status, "startedAt":100}))
        .unwrap()
    }

    #[test]
    fn retry_headings_reuse_tool_styles_and_thinking_spinner_then_show_a_cross() {
        let mut notice: ConversationItem = serde_json::from_value(json!({
            "kind":"notice", "text":"Network error, retrying automatically (1/3)...",
            "status":"retrying", "startedAt":100
        }))
        .unwrap();
        assert!(is_retry(&notice));
        assert!(!is_tool(&notice));
        for index in 0..10 {
            let now = 100 + index * 80;
            let line = retry_heading(&notice, 80, now);
            assert_eq!(
                line.to_string(),
                format!("{} {}", thinking::spinner(index * 80), notice.text)
            );
            assert_eq!(line.spans[0].style, Theme::tool_name());
            assert_eq!(line.spans[1].style, Theme::tool_command());
        }
        notice.status = Some("retryError".into());
        assert_eq!(
            retry_heading(&notice, 80, 100).to_string(),
            format!("× {}", notice.text)
        );
        assert_eq!(
            retry_heading(&notice, 80, 100),
            retry_heading(&notice, 80, 900)
        );
        for width in 0..80 {
            assert!(retry_heading(&notice, width, 100).width() <= usize::from(width));
        }
    }

    #[test]
    fn titles_cover_waiting_running_success_and_failure_without_status_decoration() {
        assert_eq!(
            heading(&item("pending"), false, 80, 100).to_string(),
            "~ Bash git log"
        );
        for status in ["success", "error"] {
            assert_eq!(
                heading(&item(status), false, 80, 100).to_string(),
                "$ Bash git log"
            );
            assert_eq!(
                heading(&item(status), true, 80, 100).to_string(),
                "- Bash git log"
            );
        }
        for (index, frame) in ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"]
            .iter()
            .enumerate()
        {
            assert_eq!(
                heading(&item("running"), false, 80, 100 + index as u64 * 80).to_string(),
                format!("{frame} Bash git log")
            );
        }
    }

    #[test]
    fn titles_are_single_line_sanitized_and_unicode_safe_at_every_width() {
        let mut item = item("success");
        item.tool_name = Some("\x07bash".into());
        item.command = Some("git log\n  中文 e\u{301} 👩‍💻 👍🏽 🇨🇳\t--format='a  b'".into());
        let complete = heading(&item, false, 100, 100).to_string();
        assert_eq!(
            complete,
            "$ Bash git log   中文 e\u{301} 👩‍💻 👍🏽 🇨🇳    --format='a  b'"
        );
        for width in 0..50 {
            let line = heading(&item, false, width, 100);
            assert!(line.width() <= usize::from(width));
            if width >= 3 && line.to_string() != complete {
                assert!(line.to_string().ends_with("..."));
            }
        }
        assert_eq!(heading(&item, false, 2, 100).to_string(), "..");
        assert_eq!(heading(&item, false, 0, 100).to_string(), "");
        let line = heading(&item, false, 80, 100);
        assert_eq!(line.spans[1].style.fg, Theme::tool_name().fg);
        assert_eq!(line.spans[2].style.fg, Theme::tool_command().fg);
    }

    #[test]
    fn collapsed_markers_distinguish_tools_and_expansion_always_uses_minus() {
        for (name, label, marker) in [
            ("bash", "Bash", "$"),
            ("write", "Write", "!"),
            ("read", "Read", "%"),
            ("mcp", "MCP", "#"),
            ("edit", "Edit", "&"),
            ("custom", "Custom", "+"),
        ] {
            for status in ["success", "error"] {
                let mut item = item(status);
                item.tool_name = Some(name.into());
                assert_eq!(
                    heading(&item, false, 80, 100).to_string(),
                    format!("{marker} {label} git log")
                );
                assert_eq!(
                    heading(&item, true, 80, 100).to_string(),
                    format!("- {label} git log")
                );
                item.status = Some("pending".into());
                assert_eq!(
                    heading(&item, false, 80, 100).to_string(),
                    format!("~ {label} git log")
                );
            }
        }
    }

    #[test]
    fn titles_separate_the_marker_name_and_command_colors() {
        use ratatui::style::Color;
        for (name, command, expected) in [
            ("mcp", "search::read file", "# MCP search::read file"),
            (
                "mcp",
                "searxng:searxng_web_search",
                "# MCP searxng:searxng_web_search",
            ),
            ("bash", "cargo test", "$ Bash cargo test"),
            (
                "read",
                "~/.config/sparrow/config.json",
                "% Read ~/.config/sparrow/config.json",
            ),
            ("read", "~/.zshrc", "% Read ~/.zshrc"),
            (
                "edit",
                "config/settings.json",
                "& Edit config/settings.json",
            ),
        ] {
            let mut item = item("success");
            item.tool_name = Some(name.into());
            item.command = Some(command.into());
            let title = heading(&item, false, 80, 100);
            assert_eq!(title.to_string(), expected);
            assert_eq!(title.spans.len(), 3);
            // The marker follows the tool name; the command uses the dimmer recipe.
            for span in &title.spans[..2] {
                assert_eq!(span.style.fg, Theme::tool_name().fg, "{expected}");
            }
            assert_eq!(
                title.spans[2].style.fg,
                Theme::tool_command().fg,
                "{expected}"
            );
            assert_eq!(Theme::tool_name().fg, Some(Color::Indexed(7)));
            assert_eq!(Theme::tool_command().fg, Some(Color::Indexed(8)));
            item.command = None;
            assert!(!heading(&item, false, 80, 100).to_string().contains('>'));
        }
    }

    #[test]
    fn ellipsis_continues_the_color_of_the_span_it_truncates() {
        let mut item = item("success");
        item.tool_name = Some("bash".into());
        item.command = Some("cargo test with a very long command that does not fit".into());
        let cut_command = heading(&item, false, 20, 100);
        assert!(cut_command.to_string().ends_with("..."));
        assert_eq!(
            cut_command.spans.last().unwrap().style.fg,
            Theme::tool_command().fg
        );
        item.tool_name = Some("a_very_long_tool_name_that_does_not_fit".into());
        item.command = None;
        let cut_name = heading(&item, false, 12, 100);
        assert!(cut_name.to_string().ends_with("..."));
        assert_eq!(
            cut_name.spans.last().unwrap().style.fg,
            Theme::tool_name().fg
        );
    }

    #[test]
    fn very_narrow_ellipsis_preserves_the_enclosing_recipe() {
        let style = Style::new().fg(ratatui::style::Color::Indexed(2));
        for width in 1..=3 {
            let line = ellipsize(Line::from("⌘ Context compacted").style(style), width);
            assert_eq!(line.to_string(), ".".repeat(usize::from(width)));
            assert_eq!(line.spans.last().unwrap().style.fg, style.fg);
        }
    }

    #[test]
    fn cached_spinner_updates_match_fresh_titles_at_every_width() {
        use crate::ui::message::MessageBlock;
        let mut item = item("running");
        item.command = Some("git log 中文 e\u{301} 👩‍💻 👍🏽 🇨🇳 --format='a  b'".into());
        for width in 0..80 {
            let mut block = MessageBlock::new(&item, width, false, 100);
            let spans = block.heading.as_ref().unwrap().spans.as_ptr();
            for index in 0..10 {
                let now = 100 + index * 80;
                block.update_clock(now);
                assert_eq!(
                    block.heading.as_ref().unwrap(),
                    &heading(&item, false, width, now)
                );
                assert_eq!(block.heading.as_ref().unwrap().spans.as_ptr(), spans);
                assert_eq!(block.height(), 2);
                assert!(block.body.lines.is_empty());
            }
        }
    }

    #[test]
    fn orphan_results_keep_their_output_and_are_expandable() {
        let item: ConversationItem =
            serde_json::from_value(json!({"kind":"toolResult", "text":"ORPHAN\n\x07TAIL"}))
                .unwrap();
        assert!(finished(&item));
        assert_eq!(heading(&item, false, 80, 0).to_string(), "+ Tool");
        assert_eq!(output(&item), "ORPHAN\nTAIL");
    }

    #[test]
    fn output_drops_blank_edge_lines_but_keeps_interior_ones() {
        for (text, expected) in [
            ("\n\nFMT_OK", "FMT_OK"),
            ("FMT_OK\n", "FMT_OK"),
            ("FMT_OK\n\n\n", "FMT_OK"),
            ("\nFMT_OK\n", "FMT_OK"),
            ("  \t\nFMT_OK\n \t ", "FMT_OK"),
            ("\n\nfirst\n\nsecond\n\n", "first\n\nsecond"),
            ("only\n\nlines", "only\n\nlines"),
            ("\n\n\n", ""),
            ("", ""),
        ] {
            let mut item = item("success");
            item.output = Some(text.into());
            assert_eq!(output(&item), expected, "{text:?}");
        }
        // The fallback text of an orphan result is trimmed the same way.
        let orphan: ConversationItem =
            serde_json::from_value(json!({"kind":"toolResult", "text":"\nTAIL\n"})).unwrap();
        assert_eq!(output(&orphan), "TAIL");
    }
}
