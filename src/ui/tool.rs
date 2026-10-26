use super::{
    markdown,
    message_layout::MessageLayout,
    theme::{Role, Theme},
    thinking,
};
use crate::core::skills::loaded_skill;
use crate::protocol::{ConversationItem, FilePreview, ItemKind};
use ratatui::{
    style::Style,
    text::{Line, Span, Text},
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

pub fn heading(item: &ConversationItem, expanded: bool, width: u16, _now: u64) -> Line<'static> {
    let tool_name = markdown::sanitize(item.tool_name.as_deref().unwrap_or("Tool"));
    let command = markdown::sanitize(item.command.as_deref().unwrap_or(""))
        .replace('\n', " ")
        .trim()
        .to_owned();
    // A read that loads a skill's instructions is titled by the skill, so it
    // stands out from a file the task itself asked for.
    let skill = if tool_name.eq_ignore_ascii_case("read") {
        loaded_skill(&command).map(str::to_owned)
    } else {
        None
    };
    let mut chars = tool_name.chars();
    let name = if skill.is_some() {
        "Skill".into()
    } else if tool_name.eq_ignore_ascii_case("bash") || tool_name.eq_ignore_ascii_case("pwsh") {
        "Shell".into()
    } else if tool_name.eq_ignore_ascii_case("mcp") {
        "MCP".into()
    } else if tool_name.eq_ignore_ascii_case("web_search") {
        "WebSearch".into()
    } else if tool_name.eq_ignore_ascii_case("web_fetch") {
        "WebFetch".into()
    } else if let Some(family) = control_family(&tool_name) {
        family.into()
    } else {
        chars.next().map_or_else(
            || "Tool".into(),
            |first| first.to_uppercase().chain(chars).collect::<String>(),
        )
    };
    let prefix = if finished(item) {
        format!(
            "{} ",
            if expanded {
                "-"
            } else if skill.is_some() {
                SKILL_MARKER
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
    let detail = skill.map(|skill| format!("[{skill}]")).unwrap_or(command);
    if !detail.is_empty() {
        spans.push(Span::styled(format!(" {detail}"), Theme::tool_command()));
    }
    ellipsize(Line::from(spans), width)
}

/// Marker of a collapsed read that loaded a skill's instructions.
const SKILL_MARKER: &str = "^";

/// Family shown instead of a control tool's own name, which would otherwise put
/// an underscore in the heading. The action and target follow in the title.
fn control_family(tool_name: &str) -> Option<&'static str> {
    let any = |names: &[&str]| {
        names
            .iter()
            .any(|name| tool_name.eq_ignore_ascii_case(name))
    };
    if any(&[
        "spawn_agent",
        "prompt_agent",
        "wait_agent",
        "view_agent",
        "close_agent",
    ]) {
        Some("Subagent")
    } else if any(&["agent_collab"]) {
        Some("Collaboration")
    } else if any(&["wait_background", "view_background", "stop_background"]) {
        Some("Background")
    } else {
        None
    }
}

fn collapsed_marker(name: &str) -> &'static str {
    match name.to_ascii_lowercase().as_str() {
        "bash" | "pwsh" => "$",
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
    if let Some(preview) = &item.file_preview {
        return match preview {
            FilePreview::Content { text, .. } => {
                let mut visible = markdown::sanitize(text);
                // Read pagination is a tool notice, not another line of the file.
                if item.tool_name.as_deref() == Some("read")
                    && let Some(output) = item.output.as_deref()
                {
                    if let Some(notice) = output.strip_prefix(text)
                        && notice.trim_start().starts_with("[Output truncated.")
                    {
                        visible.push_str(&markdown::sanitize(notice));
                    } else if output != text && output.ends_with("\n[Output truncated]") {
                        // The generic result bound may replace read's pagination footer.
                        visible.push_str("\n[Output truncated]");
                    }
                }
                visible
            }
            FilePreview::Diff { text } if text.is_empty() => "(no changes)".into(),
            FilePreview::Diff { text } => markdown::sanitize(text),
        };
    }
    let trimmed = trim_blank_edges(&markdown::sanitize(item.output.as_deref().unwrap_or_else(
        || {
            if item.kind == ItemKind::ToolResult || item.tool_name.is_none() {
                &item.text
            } else {
                ""
            }
        },
    )));
    if trimmed.is_empty() {
        "(no output)".into()
    } else {
        trimmed
    }
}

/// Number columns are separate from the body: wrapping and copying only see file text.
pub(super) struct FileLayout {
    pub body: MessageLayout,
    pub gutter: Vec<Line<'static>>,
}

pub(super) fn body_inset(item: &ConversationItem) -> u16 {
    match gutter_width(item) {
        Some(width) => 2 + width,
        None => BODY_INSET,
    }
}

fn gutter_width(item: &ConversationItem) -> Option<u16> {
    let preview = item.file_preview.as_ref()?;
    let width = match preview {
        FilePreview::Content { text, start_line } => {
            let last = start_line.saturating_add(text.lines().count().max(1) - 1);
            last.to_string().len() + 2
        }
        FilePreview::Diff { text } => {
            let rows = diff_rows(text);
            let last = rows
                .iter()
                .flat_map(|row| [row.old, row.new])
                .flatten()
                .max()
                .unwrap_or(1);
            last.to_string().len() * 2 + 3
        }
    };
    Some(width as u16)
}

pub(super) fn file_layout(item: &ConversationItem, width: u16) -> Option<FileLayout> {
    let preview = item.file_preview.as_ref()?;
    let text = output(item);
    let gutter_width = usize::from(gutter_width(item)?);
    let mut body = MessageLayout::default();
    let mut gutter = Vec::new();
    let rows = match preview {
        FilePreview::Content {
            text: source,
            start_line,
        } => {
            let source_lines = source.lines().count().max(1);
            let mut rows = text
                .lines()
                .enumerate()
                .map(|(index, text)| PreviewRow {
                    text,
                    old: None,
                    new: (index < source_lines).then(|| start_line.saturating_add(index)),
                    style: Theme::tool(),
                })
                .collect::<Vec<_>>();
            // An empty file is still one (empty) logical line, not a status message.
            if rows.is_empty() {
                rows.push(PreviewRow {
                    text: "",
                    old: None,
                    new: Some(*start_line),
                    style: Theme::tool(),
                });
            }
            rows
        }
        FilePreview::Diff { .. } => diff_rows(&text),
    };
    for row in rows {
        let label = match preview {
            FilePreview::Content { .. } => {
                let digits = gutter_width - 2;
                let number = row.new.map(|n| n.to_string()).unwrap_or_default();
                format!("{number:>digits$}  ")
            }
            FilePreview::Diff { .. } => {
                let digits = (gutter_width - 3) / 2;
                let old = row.old.map(|n| n.to_string()).unwrap_or_default();
                let new = row.new.map(|n| n.to_string()).unwrap_or_default();
                format!("{old:>digits$} {new:>digits$}  ")
            }
        };
        let wrapped = MessageLayout::new(
            Text::from(Line::styled(row.text.to_owned(), row.style)),
            width,
        );
        for (index, (line, join)) in wrapped.lines.into_iter().zip(wrapped.joins).enumerate() {
            body.lines.push(line);
            body.joins.push(join);
            gutter.push(Line::styled(
                if index == 0 {
                    label.clone()
                } else {
                    " ".repeat(gutter_width)
                },
                Theme::tool_command(),
            ));
        }
    }
    Some(FileLayout { body, gutter })
}

/// Copy the file text shown by a diff, not its hidden change markers.
pub(super) fn diff_source(text: &str) -> String {
    diff_rows(text)
        .into_iter()
        .map(|row| row.text)
        .collect::<Vec<_>>()
        .join("\n")
}

struct PreviewRow<'a> {
    text: &'a str,
    old: Option<usize>,
    new: Option<usize>,
    style: Style,
}

/// Unified diff headers establish real file positions. Metadata and the
/// no-final-newline marker never consume a line number.
fn diff_rows(text: &str) -> Vec<PreviewRow<'_>> {
    let mut old = 0usize;
    let mut new = 0usize;
    let mut in_hunk = false;
    text.lines()
        .map(|text| {
            let mut row = PreviewRow {
                text,
                old: None,
                new: None,
                style: Theme::tool_command(),
            };
            if let Some(header) = text.strip_prefix("@@ ") {
                let mut ranges = header.split_whitespace();
                let position =
                    |range: &str| range.get(1..)?.split(',').next()?.parse::<usize>().ok();
                if let (Some(from), Some(to)) = (
                    ranges.next().and_then(position),
                    ranges.next().and_then(position),
                ) {
                    old = from;
                    new = to;
                    in_hunk = true;
                }
            } else if in_hunk {
                match text.as_bytes().first() {
                    Some(b'-') => {
                        row.old = Some(old);
                        old = old.saturating_add(1);
                        row.text = &text[1..];
                        row.style = Theme::overlay(Role::DiffRemoved);
                    }
                    Some(b'+') => {
                        row.new = Some(new);
                        new = new.saturating_add(1);
                        row.text = &text[1..];
                        row.style = Theme::overlay(Role::DiffAdded);
                    }
                    Some(b' ') => {
                        row.old = Some(old);
                        row.new = Some(new);
                        old = old.saturating_add(1);
                        new = new.saturating_add(1);
                        row.text = &text[1..];
                        row.style = Theme::tool();
                    }
                    _ => {}
                }
            }
            row
        })
        .collect()
}

/// The border already keeps a padding row above and below the body, so blank edge lines in
/// the output would only double that space. Interior blank lines stay untouched.
pub(super) fn trim_blank_edges(text: &str) -> String {
    let lines = text.lines().collect::<Vec<_>>();
    let (Some(first), Some(last)) = (
        lines.iter().position(|line| !line.trim().is_empty()),
        lines.iter().rposition(|line| !line.trim().is_empty()),
    ) else {
        return String::new();
    };
    lines[first..=last]
        .iter()
        .map(|line| line.trim_end())
        .collect::<Vec<_>>()
        .join("\n")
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
            "~ Shell git log"
        );
        for status in ["success", "error"] {
            assert_eq!(
                heading(&item(status), false, 80, 100).to_string(),
                "$ Shell git log"
            );
            assert_eq!(
                heading(&item(status), true, 80, 100).to_string(),
                "- Shell git log"
            );
        }
        for name in ["bash", "pwsh", "write", "read", "edit", "mcp"] {
            for status in ["pending", "running"] {
                let mut tool = item(status);
                tool.tool_name = Some(name.into());
                let title = heading(&tool, false, 80, 100);
                assert!(title.to_string().starts_with("~ "));
                for now in [180, 420, 1000] {
                    assert_eq!(heading(&tool, false, 80, now), title);
                }
            }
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
            "$ Shell git log   中文 e\u{301} 👩‍💻 👍🏽 🇨🇳    --format='a  b'"
        );
        item.tool_name = Some("\x07pwsh".into());
        assert_eq!(
            heading(&item, false, 100, 100).to_string(),
            "$ Shell git log   中文 e\u{301} 👩‍💻 👍🏽 🇨🇳    --format='a  b'"
        );
        item.tool_name = Some("\x07bash".into());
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
    fn web_tool_titles_use_readable_labels_in_every_state() {
        for (name, label, command) in [
            ("web_search", "WebSearch", "Rust async"),
            ("web_fetch", "WebFetch", "https://example.com"),
        ] {
            for kind in [ItemKind::ToolCall, ItemKind::ToolResult] {
                for status in ["pending", "running", "success", "error"] {
                    let mut tool = item(status);
                    tool.kind = kind;
                    tool.tool_name = Some(name.into());
                    tool.command = Some(command.into());
                    let marker = if finished(&tool) { "+" } else { "~" };
                    assert_eq!(
                        heading(&tool, false, 100, 100).to_string(),
                        format!("{marker} {label} {command}")
                    );
                    let marker = if finished(&tool) { "-" } else { "~" };
                    assert_eq!(
                        heading(&tool, true, 100, 100).to_string(),
                        format!("{marker} {label} {command}")
                    );
                    for width in 0..40 {
                        assert!(heading(&tool, false, width, 100).width() <= usize::from(width));
                    }
                    assert_eq!(tool.tool_name.as_deref(), Some(name));
                }
            }
        }
    }

    #[test]
    fn control_tools_are_titled_by_family_action_and_target_without_underscores() {
        for (name, args, label) in [
            ("spawn_agent", json!({"message":"Do the thing"}), "Subagent"),
            (
                "prompt_agent",
                json!({"id":"a","message":"Do the thing"}),
                "Subagent",
            ),
            ("wait_agent", json!({"ids":["a","b"]}), "Subagent"),
            ("view_agent", json!({"id":"a"}), "Subagent"),
            ("close_agent", json!({"id":"a"}), "Subagent"),
            ("close_agent", json!({"ids":["a","b"]}), "Subagent"),
            ("wait_background", json!({"id":"a"}), "Background"),
            ("view_background", json!({}), "Background"),
            ("stop_background", json!({"id":"a"}), "Background"),
        ] {
            let mut item = item("success");
            item.tool_name = Some(name.into());
            item.command = Some(crate::core::session::tool_command(name, &args));
            let collapsed = heading(&item, false, 80, 100).to_string();
            assert!(collapsed.starts_with(&format!("+ {label} ")), "{collapsed}");
            assert!(!collapsed.contains('_'), "{collapsed}");
            assert_eq!(
                heading(&item, true, 80, 100).to_string(),
                format!("- {}", &collapsed[2..])
            );
        }
        // A spawn without a profile names the default one before the prompt.
        let mut item = item("success");
        item.tool_name = Some("spawn_agent".into());
        item.command = Some(crate::core::session::tool_command(
            "spawn_agent",
            &json!({"message":"Fix the failing test in src/core/service.rs."}),
        ));
        assert_eq!(
            heading(&item, false, 80, 100).to_string(),
            "+ Subagent spawn::general >> Fix the failing test in src/core/service.rs."
        );
    }

    #[test]
    fn batch_close_heading_brackets_multiple_subagent_ids() {
        let mut item = item("success");
        item.tool_name = Some("close_agent".into());
        item.command = Some(crate::core::session::tool_command(
            "close_agent",
            &json!({"ids":["agent-a","agent-b"]}),
        ));
        assert_eq!(
            heading(&item, false, 80, 100).to_string(),
            "+ Subagent close::[agent-a, agent-b]"
        );
        assert_eq!(
            heading(&item, true, 80, 100).to_string(),
            "- Subagent close::[agent-a, agent-b]"
        );
        for width in 0..40 {
            assert!(heading(&item, false, width, 100).width() <= usize::from(width));
        }
    }

    #[test]
    fn collapsed_markers_distinguish_tools_and_expansion_always_uses_minus() {
        for (name, label, marker) in [
            ("bash", "Shell", "$"),
            ("pwsh", "Shell", "$"),
            ("write", "Write", "!"),
            ("read", "Read", "%"),
            ("mcp", "MCP", "#"),
            ("edit", "Edit", "&"),
            ("custom", "Custom", "+"),
            ("web_search", "WebSearch", "+"),
            ("web_fetch", "WebFetch", "+"),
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
    fn skill_reads_are_titled_by_the_skill_they_load() {
        let mut item = item("success");
        item.tool_name = Some("read".into());
        item.command = Some("/home/u/.agents/skills/pdf-tools/SKILL.md".into());
        let title = heading(&item, false, 80, 100);
        assert_eq!(title.to_string(), "^ Skill [pdf-tools]");
        assert_eq!(title.spans[1].style, Theme::tool_name());
        assert_eq!(title.spans[2].style, Theme::tool_command());
        assert_eq!(
            heading(&item, true, 80, 100).to_string(),
            "- Skill [pdf-tools]"
        );
        item.status = Some("pending".into());
        assert_eq!(
            heading(&item, false, 80, 100).to_string(),
            "~ Skill [pdf-tools]"
        );

        // An ordinary read keeps its marker and shows the file it read.
        item.status = Some("success".into());
        item.command = Some(".sparrow/skills/pdf-tools/references/formats.md".into());
        assert_eq!(
            heading(&item, false, 80, 100).to_string(),
            "% Read .sparrow/skills/pdf-tools/references/formats.md"
        );
        // Only the read tool loads skill instructions.
        item.tool_name = Some("bash".into());
        item.command = Some(".sparrow/skills/pdf-tools/SKILL.md".into());
        assert_eq!(
            heading(&item, false, 80, 100).to_string(),
            "$ Shell .sparrow/skills/pdf-tools/SKILL.md"
        );
        item.tool_name = Some("pwsh".into());
        assert_eq!(
            heading(&item, false, 80, 100).to_string(),
            "$ Shell .sparrow/skills/pdf-tools/SKILL.md"
        );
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
            ("bash", "cargo test", "$ Shell cargo test"),
            ("pwsh", "cargo test", "$ Shell cargo test"),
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
            assert_eq!(Theme::tool_name().fg, Some(Color::Reset));
            // Without a terminal palette, secondary text keeps the default
            // foreground rather than deriving a gray from dark-mode guesses.
            assert_eq!(Theme::tool_command().fg, Some(Color::Reset));
            item.command = None;
            assert!(!heading(&item, false, 80, 100).to_string().contains('>'));
        }
    }

    #[test]
    fn file_tool_details_keep_ranges_and_write_paths_on_one_line() {
        for (name, command, expected) in [
            (
                "read",
                "src/core/session.rs:L10-20",
                "% Read src/core/session.rs:L10-20",
            ),
            (
                "edit",
                "src/core/session.rs:L10-20,L30-30",
                "& Edit src/core/session.rs:L10-20,L30-30",
            ),
            ("write", "docs/test.md", "! Write docs/test.md"),
        ] {
            let mut item = item("success");
            item.tool_name = Some(name.into());
            item.command = Some(command.into());
            assert_eq!(heading(&item, false, 100, 0).to_string(), expected);
            assert_eq!(
                heading(&item, true, 100, 0).to_string(),
                format!("-{}", &expected[1..])
            );
            for width in 0..60 {
                let title = heading(&item, false, width, 0);
                assert!(title.width() <= usize::from(width));
                assert!(!title.to_string().contains('\n'));
            }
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
    fn cached_static_tool_titles_match_fresh_titles_at_every_width() {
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
    fn shell_headings_handle_case_insensitivity_and_sanitization() {
        for name in [
            "bash",
            "BASH",
            "Bash",
            "\x07bash",
            "pwsh",
            "PWSH",
            "PwSh",
            "\x1b[31mpwsh\x1b[0m\x07",
        ] {
            let mut tool = item("success");
            tool.tool_name = Some(name.into());
            tool.command = Some("echo hi".into());
            assert_eq!(
                heading(&tool, false, 80, 100).to_string(),
                "$ Shell echo hi"
            );
            assert_eq!(heading(&tool, true, 80, 100).to_string(), "- Shell echo hi");
            tool.status = Some("running".into());
            assert_eq!(
                heading(&tool, false, 80, 100).to_string(),
                "~ Shell echo hi"
            );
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
    fn output_drops_blank_edge_lines_keeps_interior_ones_and_marks_empty_output() {
        for (text, expected) in [
            ("\n\nFMT_OK", "FMT_OK"),
            ("FMT_OK\n", "FMT_OK"),
            ("FMT_OK\n\n\n", "FMT_OK"),
            ("\nFMT_OK\n", "FMT_OK"),
            ("  \t\nFMT_OK\n \t ", "FMT_OK"),
            ("FMT_OK   \t\n\n", "FMT_OK"),
            ("  indented\nline  \n", "  indented\nline"),
            ("\n\nfirst\n\nsecond\n\n", "first\n\nsecond"),
            ("only\n\nlines", "only\n\nlines"),
            ("\n\n\n", "(no output)"),
            ("  \t \n ", "(no output)"),
            ("", "(no output)"),
        ] {
            let mut item = item("success");
            item.output = Some(text.into());
            assert_eq!(output(&item), expected, "{text:?}");
        }
        let mut missing = item("success");
        missing.output = None;
        assert_eq!(output(&missing), "(no output)");
        // The fallback text of an orphan result is trimmed the same way.
        let orphan: ConversationItem =
            serde_json::from_value(json!({"kind":"toolResult", "text":"\nTAIL\n"})).unwrap();
        assert_eq!(output(&orphan), "TAIL");
    }
}
