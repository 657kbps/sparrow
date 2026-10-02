use super::theme::Theme;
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
        Theme::text().add_modifier(Modifier::BOLD)
    }

    fn heading_marker(&self, _level: u8) -> &str {
        ""
    }

    fn code(&self) -> Style {
        Theme::syntax(0).remove_modifier(Modifier::DIM | Modifier::ITALIC)
    }

    fn code_block_fence(&self) -> &str {
        "```"
    }

    fn link(&self) -> Style {
        Theme::accent().add_modifier(Modifier::UNDERLINED)
    }

    fn blockquote(&self) -> Style {
        Theme::muted()
    }

    fn table_header(&self) -> Style {
        Theme::text().add_modifier(Modifier::BOLD)
    }

    fn table_border(&self) -> Style {
        Theme::muted()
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
    Text::from(
        text.lines
            .into_iter()
            .map(|line| {
                let mut owned = ratatui::text::Line::from(
                    line.spans
                        .into_iter()
                        .map(|span| {
                            ratatui::text::Span::styled(
                                span.content.into_owned(),
                                terminal_style(span.style),
                            )
                        })
                        .collect::<Vec<_>>(),
                );
                owned.style = terminal_style(line.style);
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
    fn code_uses_text_color_backtick_fences_and_terminal_palette_highlights() {
        let inline = render("Text `plain_value`", 80);
        let code = inline
            .lines
            .iter()
            .flat_map(|line| &line.spans)
            .find(|span| span.content == "plain_value")
            .unwrap();
        assert_eq!(code.style.fg, Some(Color::Indexed(15)));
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
