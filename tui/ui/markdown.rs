use super::theme::{Role, Theme};
use ratatui::{
    style::{Color, Modifier, Style},
    text::Text,
};
use std::sync::LazyLock;
use tui_markdown::{CodeTheme, Options, StyleSheet};

static CODE_THEME: LazyLock<CodeTheme> = LazyLock::new(|| {
    CodeTheme::from_textmate(include_str!("code-tokens.tmTheme"))
        .expect("embedded syntax token theme must be valid")
});

/// Translate Syntect's internal token IDs to the approved semantic recipes.
fn terminal_style(mut style: Style) -> Style {
    if let Some(Color::Rgb(_, _, token)) = style.fg {
        style.fg = Theme::syntax(token).fg;
        style = style.remove_modifier(Modifier::DIM);
    }
    if matches!(style.bg, Some(Color::Rgb(..))) {
        style.bg = Some(Color::Reset);
    }
    style
}

#[derive(Clone)]
struct TerminalStyles;

impl StyleSheet for TerminalStyles {
    fn heading(&self, _level: u8) -> Style {
        Theme::overlay(Role::MarkdownHeading).add_modifier(Modifier::BOLD)
    }

    fn heading_marker(&self, _level: u8) -> &str {
        ""
    }

    fn code(&self) -> Style {
        Theme::overlay(Role::MarkdownInlineCode)
    }

    fn code_block_fence(&self) -> &str {
        // sanitize() removes this control byte from input. It identifies generated fences
        // unambiguously, even when a code block itself contains backticks or list-like text.
        "\x01```"
    }

    fn list_marker(&self) -> Style {
        Theme::overlay(Role::MarkdownListMarker)
    }

    fn link(&self) -> Style {
        Theme::overlay(Role::MarkdownLink).add_modifier(Modifier::UNDERLINED)
    }

    fn blockquote(&self) -> Style {
        Theme::overlay(Role::MarkdownQuote).add_modifier(Modifier::ITALIC)
    }

    fn table_header(&self) -> Style {
        Theme::overlay(Role::MarkdownTableHeader).add_modifier(Modifier::BOLD)
    }

    fn table_border(&self) -> Style {
        Theme::overlay(Role::MarkdownTableBorder)
    }
}

/// Reparse only a changed message. pulldown-cmark accepts incomplete fences and emphasis.
/// Raw controls are stripped before Markdown parsing; images remain inert text (no fetch).
pub(super) fn render(source: &str, width: u16) -> Text<'static> {
    let clean = sanitize(source);
    let text = tui_markdown::from_str_with_options(
        &clean,
        &Options::new(TerminalStyles)
            .table_width(width)
            .code_theme(CODE_THEME.clone()),
    );
    let mut in_code_block = false;
    Text::from(
        text.lines
            .into_iter()
            .map(|line| {
                let code_line = in_code_block
                    || line
                        .spans
                        .iter()
                        .any(|span| span.content.starts_with('\x01'));
                let mut in_prefix = true;
                let mut owned = ratatui::text::Line::from(
                    line.spans
                        .into_iter()
                        .map(|span| {
                            let mut content = span.content.into_owned();
                            let mut style = if code_line {
                                terminal_style(span.style)
                            } else {
                                span.style
                            };
                            if content.starts_with('\x01') {
                                content.remove(0);
                                in_code_block = !in_code_block;
                            } else if !in_code_block && in_prefix && span.style == Style::default()
                            {
                                // tui-markdown only applies list_marker() to ordered lists.
                                // Unordered/task markers are separate spans, including indentation.
                                if matches!(content.trim_start(), "- " | "- [ ] " | "- [x] ") {
                                    style = style.patch(TerminalStyles.list_marker());
                                }
                            }
                            if !code_line {
                                if style.add_modifier.contains(Modifier::BOLD) {
                                    style = style.patch(Theme::overlay(Role::MarkdownStrong));
                                }
                                if style.add_modifier.contains(Modifier::ITALIC) {
                                    style = style.patch(Theme::overlay(Role::MarkdownEmphasis));
                                }
                            }
                            in_prefix &= content == ">" || content.trim().is_empty();
                            ratatui::text::Span::styled(content, style)
                        })
                        .collect::<Vec<_>>(),
                );
                owned.style = if code_line {
                    Theme::style(Role::Code).patch(terminal_style(line.style))
                } else if owned.to_string() == "---" {
                    line.style.patch(Theme::overlay(Role::MarkdownRule))
                } else {
                    line.style
                };
                owned.alignment = line.alignment;
                owned
            })
            .collect::<Vec<_>>(),
    )
}

pub(super) fn sanitize(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
        .collect::<String>()
        .replace('\t', "    ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_uses_inline_color_backtick_fences_and_terminal_palette_highlights() {
        let inline = render("Text `plain_value`", 80);
        let code = inline
            .lines
            .iter()
            .flat_map(|line| &line.spans)
            .find(|span| span.content == "plain_value")
            .unwrap();
        assert_eq!(code.style.fg, Some(Color::Indexed(2)));
        assert!(!code.style.add_modifier.contains(Modifier::DIM));
        for source in [
            "```rust\nfn main() { let value = 3; println!(\"ok\"); }\n```",
            "```json\n{\"key\": true}\n```",
            "```sh\necho \"hello\"\n```",
        ] {
            let output = render(source, 80);
            assert!(output.to_string().starts_with("```"));
            assert!(output.to_string().ends_with("```"));
            assert!(
                output
                    .lines
                    .iter()
                    .flat_map(|line| &line.spans)
                    .any(|span| matches!(
                        span.style.fg,
                        Some(Color::Indexed(2 | 3 | 8 | 11 | 12 | 13))
                    ))
            );
            for style in output.lines.iter().flat_map(|line| {
                std::iter::once(&line.style).chain(line.spans.iter().map(|span| &span.style))
            }) {
                assert!(!matches!(style.fg, Some(Color::Rgb(..))));
                assert!(!matches!(style.bg, Some(Color::Rgb(..))));
            }
        }
        assert!(
            render("```unknown-language\nplain_value\n```", 80)
                .to_string()
                .contains("plain_value")
        );
        assert!(
            render("```rust\nlet value = 3;", 80)
                .to_string()
                .contains("let value")
        );
    }

    #[test]
    fn headings_and_table_headers_use_independent_recipe_colors() {
        for level in 1..=6 {
            let source = format!("{} 标题", "#".repeat(level));
            let output = render(&source, 40);
            let heading = output
                .lines
                .iter()
                .find(|line| line.to_string() == "标题")
                .unwrap();
            assert_eq!(heading.style.fg, Some(Color::Indexed(12)));
            assert!(heading.style.add_modifier.contains(Modifier::BOLD));
        }
        let output = render("| 标题 |\n| --- |\n| 正文 |", 40);
        let header = output
            .lines
            .iter()
            .flat_map(|line| &line.spans)
            .find(|span| span.content.contains("标题"))
            .unwrap();
        assert_eq!(header.style.fg, Some(Color::Indexed(3)));
        assert!(header.style.add_modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn list_markers_are_colored_without_coloring_body_text() {
        for source in [
            "- 项目\n  - 子项",
            "* 项目",
            "+ 项目",
            "3. 项目\n4. 子项",
            "- [ ] 项目\n- [x] 子项",
            "- 项目\n\n- 子项",
            "- **项目**",
        ] {
            let output = render(source, 40);
            let markers = output
                .lines
                .iter()
                .flat_map(|line| &line.spans)
                .filter(|span| span.content.contains("- ") || span.content.ends_with(". "))
                .collect::<Vec<_>>();
            assert!(!markers.is_empty(), "{source}");
            for marker in markers {
                assert_eq!(marker.style.fg, Some(Color::Indexed(5)), "{source}");
            }
            let body = output
                .lines
                .iter()
                .flat_map(|line| &line.spans)
                .find(|span| span.content == "项目")
                .unwrap();
            assert_eq!(body.style.fg, None, "{source}");
        }
    }

    #[test]
    fn quotes_links_and_emphasis_preserve_their_styles() {
        let output = render(
            "> 引用\n> - 子项\n\n[链接](https://example.com) **粗体** *斜体*",
            80,
        );
        let quote = output
            .lines
            .iter()
            .find(|line| line.to_string().contains("引用"))
            .unwrap();
        assert_eq!(quote.style.fg, Some(Color::Indexed(7)));
        assert!(quote.style.add_modifier.contains(Modifier::ITALIC));
        let spans = output
            .lines
            .iter()
            .flat_map(|line| &line.spans)
            .collect::<Vec<_>>();
        let marker = spans.iter().find(|span| span.content == "- ").unwrap();
        assert_eq!(marker.style.fg, Some(Color::Indexed(5)));
        let link = spans.iter().find(|span| span.content == "链接").unwrap();
        assert_eq!(link.style.fg, Some(Color::Indexed(6)));
        assert!(link.style.add_modifier.contains(Modifier::UNDERLINED));
        assert!(
            spans
                .iter()
                .any(|span| span.content == "粗体"
                    && span.style.add_modifier.contains(Modifier::BOLD))
        );
        assert!(spans.iter().any(
            |span| span.content == "斜体" && span.style.add_modifier.contains(Modifier::ITALIC)
        ));
    }

    #[test]
    fn code_and_literal_text_are_not_mistaken_for_list_markers() {
        for source in [
            "```unknown\n- \n- [x] \n```",
            "~~~unknown\n```\n- \n~~~",
            "```unknown\n- ",
            "    - \n    - [x] ",
            "\\- 不是列表",
            "`- `",
        ] {
            let output = render(source, 40);
            assert!(!output.to_string().contains('\x01'));
            assert!(
                !output
                    .lines
                    .iter()
                    .flat_map(|line| &line.spans)
                    .any(|span| span.style.fg == Some(Color::Indexed(5))),
                "{source}"
            );
        }
        let output = render("```unknown\n- \n```\n\n- 列表", 40);
        let markers = output
            .lines
            .iter()
            .flat_map(|line| &line.spans)
            .filter(|span| span.content == "- ")
            .collect::<Vec<_>>();
        assert_eq!(markers.len(), 2);
        assert_ne!(markers[0].style.fg, Some(Color::Indexed(5)));
        assert_eq!(markers[1].style.fg, Some(Color::Indexed(5)));
    }

    #[test]
    fn rules_and_plain_code_blocks_use_their_own_recipe() {
        let rule = render("---", 40);
        assert_eq!(rule.lines[0].style.fg, Some(Color::Reset));
        for source in ["```unknown\nplain_value\n---\n```", "    plain_value"] {
            let output = render(source, 40);
            for line in output
                .lines
                .iter()
                .filter(|line| !line.to_string().is_empty())
            {
                assert_eq!(line.style.fg, Some(Color::Indexed(15)), "{source}");
            }
        }
    }

    #[test]
    fn streams_unclosed_markdown_and_preserves_unicode_styles() {
        for text in [
            "# Header\n\n**Bold",
            "# Header\n\n**Bold**\n\n```rust\nlet café = 1;",
            "# Header\n\n**Bold**\n\n```rust\nlet café = 1;\n```",
        ] {
            let rendered = render(text, 40);
            assert!(rendered.to_string().contains("Header"));
            assert!(rendered.lines.iter().any(|line| {
                line.style.add_modifier.contains(Modifier::BOLD)
                    || line
                        .spans
                        .iter()
                        .any(|span| span.style.add_modifier.contains(Modifier::BOLD))
            }));
            assert!(!rendered.to_string().contains('\x1b'));
        }
        assert!(render("```sh\ncafé\n", 20).to_string().contains("café"));
        assert_eq!(sanitize("ok\x1b\x07\n"), "ok\n");
    }
}
