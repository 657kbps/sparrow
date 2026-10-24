use super::{
    markdown_emphasis,
    message_layout::{Join, MessageLayout},
    theme::{Role, Theme},
};
use pulldown_cmark::{CodeBlockKind, Event, Parser, Tag};
use ratatui::{
    buffer::CellWidth,
    style::{Color, Modifier, Style},
    text::{Line, Span, Text},
};
use std::{borrow::Cow, iter::Peekable, str::Chars, sync::LazyLock};
use syntect::{
    easy::HighlightLines,
    highlighting::{Theme as SyntaxTheme, ThemeSet},
    parsing::SyntaxSet,
};
use tui_markdown::{AlertKind, CodeTheme, Options, StyleSheet};
use two_face::syntax::extra_newlines;

static CODE_THEME: LazyLock<CodeTheme> = LazyLock::new(|| {
    CodeTheme::from_textmate(include_str!("code-tokens.tmTheme"))
        .expect("embedded syntax token theme must be valid")
});

// two-face packages bat's syntaxes, which cover the languages syntect's own set is missing
// (TypeScript, TOML, Dockerfile, Kotlin, Swift, Vue, ...).
static SYNTAX_SET: LazyLock<SyntaxSet> = LazyLock::new(extra_newlines);

/// Highlight shell text without Markdown fences or interpretation. Callers must
/// sanitize terminal controls before passing the source to this function.
pub(super) fn shell(source: &str) -> Vec<Line<'static>> {
    static THEME: LazyLock<SyntaxTheme> = LazyLock::new(|| {
        ThemeSet::load_from_reader(&mut std::io::Cursor::new(include_str!(
            "code-tokens.tmTheme"
        )))
        .expect("embedded syntax token theme must be valid")
    });
    let syntax = SYNTAX_SET
        .find_syntax_by_extension("sh")
        .unwrap_or_else(|| SYNTAX_SET.find_syntax_plain_text());
    let mut highlighter = HighlightLines::new(syntax, &THEME);
    let mut lines = Vec::new();
    for line in source.split_inclusive('\n') {
        let spans = match highlighter.highlight_line(line, &SYNTAX_SET) {
            Ok(tokens) => tokens
                .into_iter()
                .filter_map(|(style, token)| {
                    let token = token.trim_end_matches('\n');
                    if token.is_empty() {
                        return None;
                    }
                    let style = terminal_style(Style::default().fg(Color::Rgb(
                        style.foreground.r,
                        style.foreground.g,
                        style.foreground.b,
                    )));
                    Some(Span::styled(token.to_owned(), style))
                })
                .collect(),
            Err(_) => vec![Span::raw(line.trim_end_matches('\n').to_owned())],
        };
        lines.push(Line::from(spans));
    }
    if lines.is_empty() || source.ends_with('\n') {
        lines.push(Line::default());
    }
    lines
}

/// Translate Syntect's internal token IDs to the configured semantic recipes.
fn terminal_style(mut style: Style) -> Style {
    // Syntect backgrounds are internal placeholders, not theme colors. Clear
    // them before applying semantic colors so configured token backgrounds survive.
    if matches!(style.bg, Some(Color::Rgb(..))) {
        style.bg = None;
    }
    if let Some(Color::Rgb(_, _, token)) = style.fg {
        style = style.patch(Theme::syntax(token));
        style = style.remove_modifier(Modifier::DIM);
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

    fn heading_meta(&self) -> Style {
        Theme::overlay(Role::MarkdownHeadingMeta)
    }

    fn metadata_block(&self) -> Style {
        Theme::overlay(Role::MarkdownMetadata)
    }

    fn html(&self) -> Style {
        Theme::overlay(Role::MarkdownHtml)
    }

    fn math_inline(&self) -> Style {
        Theme::overlay(Role::MarkdownMathInline).add_modifier(Modifier::ITALIC)
    }

    fn math_display(&self) -> Style {
        Theme::overlay(Role::MarkdownMathDisplay)
    }

    fn footnote_ref(&self) -> Style {
        Theme::overlay(Role::MarkdownFootnoteRef).add_modifier(Modifier::ITALIC)
    }

    fn footnote_def(&self) -> Style {
        Theme::overlay(Role::MarkdownFootnoteDef)
    }

    fn definition_term(&self) -> Style {
        Theme::overlay(Role::MarkdownDefinitionTerm).add_modifier(Modifier::BOLD)
    }

    fn definition_description(&self) -> Style {
        Theme::overlay(Role::MarkdownDefinitionDescription)
    }

    fn alert(&self, kind: AlertKind) -> Style {
        Theme::overlay(match kind {
            AlertKind::Note => Role::MarkdownAlertNote,
            AlertKind::Tip => Role::MarkdownAlertTip,
            AlertKind::Important => Role::MarkdownAlertImportant,
            AlertKind::Warning => Role::MarkdownAlertWarning,
            AlertKind::Caution => Role::MarkdownAlertCaution,
        })
    }

    fn table_cell(&self) -> Style {
        Theme::overlay(Role::MarkdownTableCell)
    }

    fn image_alt(&self) -> Style {
        Theme::overlay(Role::MarkdownImageAlt).add_modifier(Modifier::ITALIC)
    }
}

/// A few common fence tokens still have no grammar in the bundled set: `sh`/`bash` are
/// the shell grammar's registered extensions, for example. Only the token passed to the
/// parser changes; the fence keeps showing the token the author wrote.
const LANGUAGE_ALIASES: &[(&str, &str)] = &[("shell", "sh"), ("console", "sh")];

/// Fenced blocks only need the parser when one of the alias tokens appears at all.
fn may_alias_language(source: &str) -> bool {
    LANGUAGE_ALIASES.iter().any(|(language, _)| {
        source
            .as_bytes()
            .windows(language.len())
            .any(|window| window.eq_ignore_ascii_case(language.as_bytes()))
    })
}

/// Rewrite aliased fence tokens in the source, because tui-markdown reads the token to
/// highlight from the parsed info string and owns the fence it prints. `fences` holds
/// one entry per fenced block that has an info string, in render order: the original
/// token to put back, or `None` when the token was left alone.
fn alias_languages(source: &str) -> (Cow<'_, str>, Vec<Option<String>>) {
    if !may_alias_language(source) {
        return (Cow::Borrowed(source), Vec::new());
    }
    let mut edits = Vec::new();
    let mut fences = Vec::new();
    for (event, range) in
        Parser::new_ext(source, markdown_emphasis::parser_options()).into_offset_iter()
    {
        let Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info))) = event else {
            continue;
        };
        let token = info.trim();
        if token.is_empty() {
            continue;
        }
        let alias = LANGUAGE_ALIASES
            .iter()
            .find(|(language, _)| language.eq_ignore_ascii_case(token))
            .map(|(_, alias)| *alias);
        // The event range starts at the opening fence marker, so the info string follows
        // the marker run and any spaces. Verify the offsets before rewriting.
        let opener = source[range.start..].split('\n').next().unwrap_or_default();
        let marker = opener
            .bytes()
            .take_while(|byte| matches!(byte, b'`' | b'~'))
            .count();
        let rest = &opener[marker..];
        let start = range.start + marker + (rest.len() - rest.trim_start().len());
        let Some(alias) = alias.filter(|_| rest.trim() == token) else {
            fences.push(None);
            continue;
        };
        edits.push((start..start + token.len(), alias.to_owned()));
        fences.push(Some(token.to_owned()));
    }
    if edits.is_empty() {
        return (Cow::Borrowed(source), fences);
    }
    let mut aliased = String::with_capacity(source.len() + edits.len() * 2);
    let mut from = 0;
    for (range, alias) in edits {
        aliased.push_str(&source[from..range.start]);
        aliased.push_str(&alias);
        from = range.end;
    }
    aliased.push_str(&source[from..]);
    (Cow::Owned(aliased), fences)
}

/// Reparse only a changed message. pulldown-cmark accepts incomplete fences and emphasis.
/// Raw controls are stripped before Markdown parsing; images remain inert text (no fetch).
///
/// Rows also carry how each continues the row above it: a long list item is drawn on
/// several indented rows, and the rows of one wrapped paragraph are separate rows too.
/// The clipboard needs the joins to put the logical line back instead of copying the
/// breaks the width added.
pub(super) fn render_joined(source: &str, width: u16) -> (Text<'static>, Vec<Join>) {
    render_joined_with_styles(source, width, TerminalStyles)
}

fn render_joined_with_styles(
    source: &str,
    width: u16,
    styles: impl StyleSheet,
) -> (Text<'static>, Vec<Join>) {
    let clean = sanitize(source);
    let normalized = markdown_emphasis::normalize(&clean);
    let (aliased, fences) = alias_languages(&normalized);
    let text = tui_markdown::from_str_with_options(
        &aliased,
        &Options::new(styles.clone())
            .table_width(width)
            .syntax_set(&SYNTAX_SET)
            .code_theme(CODE_THEME.clone()),
    );
    let mut in_code_block = false;
    let mut fence_index = 0;
    // The rows report their join to the row above as the `flat_map` emits them.
    let mut joins = Vec::new();
    let text = Text::from(
        text.lines
            .into_iter()
            .flat_map(|line| {
                let fence_line = line
                    .spans
                    .iter()
                    .any(|span| span.content.starts_with('\x01'));
                let code_line = in_code_block || fence_line;
                let mut in_prefix = true;
                let mut list_marker = None;
                let mut owned = ratatui::text::Line::from(
                    line.spans
                        .into_iter()
                        .enumerate()
                        .map(|(index, span)| {
                            let mut content = span.content.into_owned();
                            if content.contains(markdown_emphasis::BOUNDARY) {
                                content
                                    .retain(|character| character != markdown_emphasis::BOUNDARY);
                            }
                            let mut style = if code_line {
                                terminal_style(span.style)
                            } else {
                                span.style
                            };
                            if content.starts_with('\x01') {
                                content.remove(0);
                                in_code_block = !in_code_block;
                                if let Some(language) = content.strip_prefix("```")
                                    && !language.is_empty()
                                {
                                    if let Some(Some(token)) = fences.get(fence_index) {
                                        content = format!("```{token}");
                                    }
                                    fence_index += 1;
                                }
                            } else if !code_line && in_prefix {
                                // tui-markdown emits markers as separate spans, including indentation.
                                let unordered = span.style == Style::default()
                                    && matches!(content.trim_start(), "- " | "- [ ] " | "- [x] ");
                                let ordered = span.style == styles.list_marker()
                                    && content.trim_start().strip_suffix(". ").is_some_and(
                                        |number| {
                                            !number.is_empty()
                                                && number.bytes().all(|b| b.is_ascii_digit())
                                        },
                                    );
                                if unordered || ordered {
                                    list_marker = Some(index);
                                    style = style.patch(styles.list_marker());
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
                owned.style = if fence_line {
                    Theme::style(Role::MarkdownCodeFence)
                } else if code_line {
                    // Syntax token IDs live on spans. Line styles come from
                    // enclosing Markdown regions and may contain configured RGB.
                    Theme::style(Role::Code).patch(line.style)
                } else if owned.to_string() == "---" {
                    line.style.patch(Theme::overlay(Role::MarkdownRule))
                } else {
                    line.style
                };
                owned.alignment = line.alignment;
                if let Some(marker) = list_marker {
                    wrap_list_item(owned, marker, width)
                        .into_iter()
                        .map(|(line, join)| {
                            joins.push(join);
                            line
                        })
                        .collect::<Vec<_>>()
                } else {
                    joins.push(Join::Hard);
                    vec![owned]
                }
            })
            .collect::<Vec<_>>(),
    );
    (text, joins)
}

/// Wrap the body separately so a long first word cannot strand the list marker.
/// Continuations keep quote prefixes and align with the body, not the marker.
/// Their join comes from the body wrap, so the clipboard sees one logical line.
fn wrap_list_item(
    mut line: ratatui::text::Line<'static>,
    marker: usize,
    width: u16,
) -> Vec<(ratatui::text::Line<'static>, Join)> {
    let prefix_width: usize = line.spans[..=marker].iter().map(|span| span.width()).sum();
    if line.width() <= usize::from(width) || prefix_width >= usize::from(width) {
        return vec![(line, Join::Hard)];
    }
    let body_width = usize::from(width) - prefix_width;
    // The body wrapper silently drops graphemes wider than its width, so keep the
    // overflowing line when a body grapheme cannot fit beside the prefix.
    if line.spans[marker + 1..]
        .iter()
        .flat_map(|span| span.styled_graphemes(Style::default()))
        .any(|grapheme| usize::from(grapheme.symbol.cell_width()) > body_width)
    {
        return vec![(line, Join::Hard)];
    }
    let body = line.spans.split_off(marker + 1);
    let MessageLayout { lines, joins } = MessageLayout::new(
        Text::from(ratatui::text::Line::from(body).style(line.style)),
        body_width as u16,
    );
    lines
        .into_iter()
        .enumerate()
        .map(|(index, row)| {
            let mut prefix = line.spans.clone();
            let join = if index == 0 {
                Join::Hard
            } else {
                prefix[marker].content = " ".repeat(prefix[marker].width()).into();
                joins[index]
            };
            prefix.extend(row.spans);
            (
                ratatui::text::Line::from(prefix)
                    .style(line.style)
                    .alignment(line.alignment.unwrap_or_default()),
                join,
            )
        })
        .collect()
}

/// Drop terminal controls and complete escape sequences, keeping only the visible text.
///
/// Colored tools (`rustfmt`, `git`, `grep`, ...) keep emitting sequences such as
/// `ESC [ 3 1 m` even through a pipe, so removing just the ESC byte would leave the
/// printable tail of every sequence behind.
pub(super) fn sanitize(text: &str) -> String {
    let mut clean = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(character) = chars.next() {
        match character {
            '\n' | '\t' => clean.push(character),
            '\u{1b}' => skip_escape(&mut chars),
            // 8-bit C1 forms that some tools emit instead of ESC sequences.
            '\u{9b}' => skip_control_sequence(&mut chars),
            '\u{9d}' | '\u{90}' | '\u{98}' | '\u{9e}' | '\u{9f}' => skip_control_string(&mut chars),
            character if !character.is_control() => clean.push(character),
            _ => {}
        }
    }
    clean.replace('\t', "    ")
}

/// Consume the sequence that follows an ESC byte.
fn skip_escape(chars: &mut Peekable<Chars<'_>>) {
    match chars.peek() {
        Some('[') => {
            chars.next();
            skip_control_sequence(chars);
        }
        // OSC, plus the DCS / SOS / PM / APC strings.
        Some(']' | 'P' | 'X' | '^' | '_') => {
            chars.next();
            skip_control_string(chars);
        }
        // Intermediates (0x20–0x2F), such as the `(` of a character set selection,
        // followed by one final byte (0x30–0x7E).
        Some('\u{20}'..='\u{7e}') => {
            while let Some(&character) = chars.peek() {
                if character == '\n' {
                    return;
                }
                chars.next();
                if !('\u{20}'..='\u{2f}').contains(&character) {
                    return;
                }
            }
        }
        // ESC at the end of the text or before a control byte owns nothing more.
        _ => {}
    }
}

/// A CSI sequence ends at its final byte (0x40–0x7E); parameters and intermediates are
/// dropped. A newline means the sequence was never finished, so it is left to the caller.
fn skip_control_sequence(chars: &mut Peekable<Chars<'_>>) {
    while let Some(&character) = chars.peek() {
        if character == '\n' {
            return;
        }
        chars.next();
        if ('\u{40}'..='\u{7e}').contains(&character) {
            return;
        }
    }
}

/// A control string ends at ST; OSC also ends at BEL. An unfinished sequence stops at the
/// first newline instead of hiding the rest of the output.
fn skip_control_string(chars: &mut Peekable<Chars<'_>>) {
    while let Some(&character) = chars.peek() {
        match character {
            '\n' => return,
            '\u{7}' | '\u{9c}' => {
                chars.next();
                return;
            }
            '\u{1b}' => {
                chars.next();
                if chars.peek() == Some(&'\\') {
                    chars.next();
                    return;
                }
            }
            _ => {
                chars.next();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rendered text alone: these tests do not look at the wrap joins.
    fn render(source: &str, width: u16) -> Text<'static> {
        render_joined(source, width).0
    }

    /// A fenced block is highlighted only when at least one token style is mapped.
    fn assert_has_token_color(output: &Text<'_>, source: &str) {
        assert!(
            output
                .lines
                .iter()
                .flat_map(|line| &line.spans)
                .any(|span| matches!(
                    span.style.fg,
                    Some(Color::Indexed(2 | 3 | 6 | 8 | 11 | 12 | 13))
                )),
            "{source}"
        );
    }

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
            assert_has_token_color(&output, source);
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
    fn quoted_unhighlighted_code_preserves_rgb_region_colors() {
        #[derive(Clone)]
        struct QuoteStyles(Style);

        impl StyleSheet for QuoteStyles {
            fn blockquote(&self) -> Style {
                self.0
            }

            fn code_block_fence(&self) -> &str {
                TerminalStyles.code_block_fence()
            }
        }

        // Include an RGB color identical to an internal token ID: region styles
        // must not pass through syntax conversion even when their values collide.
        for foreground in [Color::Rgb(255, 0, 0), Color::Rgb(0, 0, 3)] {
            let quote = Style::default()
                .fg(foreground)
                .bg(Color::Rgb(17, 34, 51))
                .add_modifier(Modifier::ITALIC);
            let (output, joins) = render_joined_with_styles(
                "> ```unknown-language\n> plain_value\n> ```",
                80,
                QuoteStyles(quote),
            );
            let body = output
                .lines
                .iter()
                .find(|line| line.to_string().contains("plain_value"))
                .expect("quoted code body must render");
            assert_eq!(body.to_string(), "> plain_value");
            assert_eq!(body.style, quote);
            assert_eq!(joins.len(), output.lines.len());
        }
    }

    #[test]
    fn code_block_tokens_use_terminal_foreground_and_the_confirmed_ansi_palette() {
        let output = render(
            "```rust\n// sample comment\nstruct Widget {}\nfn build() -> Widget {\n    let answer = 42;\n    let label = \"hello\";\n    Widget {}\n}\n```",
            80,
        );
        for (token, role) in [
            ("struct", Role::Keyword),
            ("build", Role::Function),
            ("hello", Role::String),
            ("42", Role::Number),
            ("//", Role::Comment),
            ("sample comment", Role::Comment),
            ("answer", Role::Code),
        ] {
            let span = output
                .lines
                .iter()
                .flat_map(|line| &line.spans)
                .find(|span| span.content.contains(token))
                .unwrap();
            assert_eq!(span.style.fg, Theme::style(role).fg, "{token}");
            assert_eq!(span.style.bg, None, "{token}");
        }
        // Check every semantic token ID independently of language grammar scopes.
        for (token, color) in [
            (0, Color::Reset),
            (1, Color::Indexed(13)),
            (2, Color::Indexed(2)),
            (3, Color::Indexed(12)),
            (4, Color::Indexed(11)),
            (5, Color::Indexed(3)),
            (6, Color::Reset),
            (7, Color::Indexed(11)),
            (8, Color::Reset),
            (9, Color::Indexed(6)),
            (10, Color::Reset),
            (11, Color::Reset),
            (12, Color::Indexed(11)),
            (13, Color::Indexed(6)),
            (14, Color::Indexed(12)),
            (15, Color::Indexed(3)),
        ] {
            let style = terminal_style(Style::default().fg(Color::Rgb(0, 0, token)));
            assert_eq!(style.fg, Some(color), "token ID {token}");
            assert_eq!(style.bg, None, "token ID {token}");
        }
    }

    #[test]
    fn syntax_scopes_select_distinct_semantic_tokens() {
        use syntect::{highlighting::Highlighter, parsing::Scope};

        let theme = ThemeSet::load_from_reader(&mut std::io::Cursor::new(include_str!(
            "code-tokens.tmTheme"
        )))
        .unwrap();
        let highlighter = Highlighter::new(&theme);
        // Cover specificity as well as plain scopes: numeric constants, member
        // variables, operators and string escapes must beat their broader groups.
        for (scopes, token) in [
            (vec!["keyword.control.rust"], 1),
            (vec!["string.quoted.double.js"], 2),
            (vec!["entity.name.function.rust"], 3),
            (vec!["constant.numeric.integer.rust"], 4),
            (vec!["entity.name.type.rust"], 5),
            (vec!["comment.line.rust"], 6),
            (
                vec![
                    "comment.line.double-slash.rust",
                    "punctuation.definition.comment.rust",
                ],
                6,
            ),
            (vec!["constant.language.boolean.js"], 7),
            (vec!["entity.name.constant.rust"], 7),
            (vec!["variable.other.constant.js"], 7),
            (vec!["variable.other.readwrite.js"], 8),
            (vec!["variable.other.member.js"], 9),
            (vec!["support.type.property-name.json"], 9),
            (vec!["meta.mapping.key.yaml", "string.unquoted.yaml"], 9),
            (vec!["keyword.operator.arithmetic.js"], 10),
            (vec!["punctuation.separator.comma.js"], 11),
            (
                vec!["string.quoted.double.js", "constant.character.escape.js"],
                12,
            ),
            (vec!["support.function.builtin.python"], 13),
            (vec!["support.constant.js"], 13),
            (vec!["variable.language.js"], 13),
            (vec!["entity.name.tag.html"], 14),
            (vec!["entity.other.attribute-name.html"], 15),
        ] {
            let stack = scopes
                .iter()
                .map(|scope| Scope::new(scope).unwrap())
                .collect::<Vec<_>>();
            let color = highlighter.style_for_stack(&stack).foreground;
            assert_eq!((color.r, color.g, color.b), (0, 0, token), "{scopes:?}");
            let style = terminal_style(Style::default().fg(Color::Rgb(0, 0, token)));
            if matches!(token, 6 | 8 | 10 | 11) {
                assert_eq!(style.fg, Some(Color::Reset));
            } else {
                assert!(matches!(style.fg, Some(Color::Indexed(0..=15))));
            }
            assert_eq!(style.bg, None);
        }
    }

    #[test]
    fn extended_syntax_roles_render_in_common_languages() {
        for (source, token, role) in [
            (
                "```json\n{\"name\": true, \"count\": 42}\n```",
                "name",
                Role::Property,
            ),
            ("```json\n{\"enabled\": true}\n```", "true", Role::Constant),
            (
                "```rust\nconst LIMIT: usize = 42;\n```",
                "LIMIT",
                Role::Constant,
            ),
            ("```js\nlet value = 1 + 2;\n```", "+", Role::Operator),
            ("```js\nlet value = 1;\n```", "value", Role::Variable),
            (
                "```js\nconst result = obj.name;\n```",
                "name",
                Role::Property,
            ),
            ("```html\n<div>hello</div>\n```", "<", Role::Punctuation),
            ("```python\nprint(\"hello\")\n```", "print", Role::Builtin),
            (
                "```html\n<div class=\"demo\">hello</div>\n```",
                "div",
                Role::Tag,
            ),
            (
                "```html\n<div class=\"demo\">hello</div>\n```",
                "class",
                Role::Attribute,
            ),
            (
                "```js\nconst text = \"hello\\nworld\";\n```",
                "\\n",
                Role::Escape,
            ),
        ] {
            let output = render(source, 80);
            let span = output
                .lines
                .iter()
                .flat_map(|line| &line.spans)
                .find(|span| span.content.contains(token))
                .expect("highlighted token must render");
            assert_eq!(span.style.fg, Theme::style(role).fg, "{source}: {token}");
            assert_eq!(span.style.bg, None, "{source}: {token}");
        }
        // Command previews use the same semantic mapping as fenced code.
        let output = shell("echo \"hello\"");
        let command = output
            .iter()
            .flat_map(|line| &line.spans)
            .find(|span| span.content.contains("echo"))
            .expect("shell builtin must render");
        assert_eq!(command.style.fg, Theme::style(Role::Builtin).fg);
    }

    #[test]
    fn code_block_fences_use_the_dimmer_dedicated_recipe() {
        for (source, body_prefix) in [
            ("```rust\nfn main() {}\n```", "fn main"),
            ("```unknown-language\nplain_value\n```", "plain_value"),
        ] {
            let output = render(source, 80);
            let fences = output
                .lines
                .iter()
                .filter(|line| line.to_string().starts_with("```"))
                .collect::<Vec<_>>();
            assert_eq!(fences.len(), 2, "{source}");
            for fence in fences {
                assert_eq!(
                    fence.style.fg,
                    Theme::style(Role::MarkdownCodeFence).fg,
                    "{source}"
                );
            }
            let body = output
                .lines
                .iter()
                .find(|line| line.to_string().starts_with(body_prefix))
                .unwrap();
            assert_eq!(body.style.fg, Theme::style(Role::Code).fg, "{source}");
        }
    }

    #[test]
    fn aliased_fence_tokens_highlight_with_the_target_grammar_and_keep_their_display() {
        for (source, displayed) in [
            ("```shell\necho \"hello\"\n```", "```shell"),
            ("```SHELL\necho \"hello\"\n```", "```SHELL"),
            ("```  console  \necho \"hello\"\n```", "```console"),
        ] {
            let output = render(source, 80);
            let fences = output
                .lines
                .iter()
                .map(|line| line.to_string())
                .filter(|line| line.starts_with("```"))
                .collect::<Vec<_>>();
            assert_eq!(
                fences,
                [displayed.to_string(), "```".to_string()],
                "{source}"
            );
            assert_has_token_color(&output, source);
        }
        // An unclosed fence is aliased while streaming, then shown as written.
        let streaming = render("```shell\necho \"hello\"", 80);
        assert!(streaming.to_string().starts_with("```shell"));
        assert_has_token_color(&streaming, "streaming shell fence");
    }

    #[test]
    fn bundled_syntax_set_resolves_languages_syntect_does_not_ship() {
        for token in [
            "ts",
            "typescript",
            "tsx",
            "jsx",
            "mjs",
            "cjs",
            "toml",
            "dockerfile",
            "kotlin",
            "swift",
            "vue",
            "svelte",
            "zig",
        ] {
            assert!(SYNTAX_SET.find_syntax_by_token(token).is_some(), "{token}");
        }
    }

    #[test]
    fn typescript_fences_highlight_and_keep_their_display() {
        for token in ["ts", "typescript", "TS", "tsx"] {
            let source = format!("```{token}\nconst value: number = 3;\n```");
            let output = render(&source, 80);
            assert!(
                output.to_string().starts_with(&format!("```{token}")),
                "{token}"
            );
            assert_has_token_color(&output, &source);
        }
    }

    #[test]
    fn aliasing_keeps_neighbouring_fences_and_their_displayed_tokens() {
        let source = "```js\nconst first = 1;\n```\n\n```shell\necho \"second\"\n```\n\n```rust\nlet third = 3;\n```\n\n```console\necho \"fourth\"\n```";
        let output = render(source, 80);
        let fences = output
            .lines
            .iter()
            .map(|line| line.to_string())
            .filter(|line| line.starts_with("```"))
            .collect::<Vec<_>>();
        assert_eq!(
            fences,
            [
                "```js",
                "```",
                "```shell",
                "```",
                "```rust",
                "```",
                "```console",
                "```",
            ]
        );
    }

    #[test]
    fn fence_like_code_content_is_never_aliased() {
        for source in [
            "````\n```shell\necho \"hello\"\n````",
            "````md\n```console\necho \"hello\"\n````",
        ] {
            let output = render(source, 80);
            let body = source.lines().nth(1).unwrap();
            assert!(output.to_string().contains(body), "{source}");
        }
    }

    #[test]
    fn aliased_fences_inside_containers_keep_tokens_and_highlight() {
        for (source, displayed) in [
            ("> ```shell\n> echo \"hello\"\n> ```", "> ```shell"),
            ("- ```console\n  echo \"hello\"\n  ```", "```console"),
        ] {
            let output = render(source, 80);
            assert!(output.to_string().contains(displayed), "{source}");
            assert_has_token_color(&output, source);
        }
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
    fn long_list_bodies_stay_with_their_markers_and_use_hanging_indent() {
        for (source, prefix, continuation) in [
            ("- abcdefghijklmnopqrstuv", "- ", "  "),
            ("- 这是很长很长的中文列表内容", "- ", "  "),
            ("12. abcdefghijklmnopqrstuv", "12. ", "    "),
            ("- [x] abcdefghijklmnopqrstuv", "- [x] ", "      "),
            ("- [ ] abcdefghijklmnopqrstuv", "- [ ] ", "      "),
            ("- parent\n  - abcdefghijklmnopqrstuv", "    - ", "      "),
            ("> - abcdefghijklmnopqrstuv", "> - ", ">   "),
        ] {
            let output = render(source, 14);
            let first = output
                .lines
                .iter()
                .position(|line| line.to_string().starts_with(prefix))
                .unwrap_or_else(|| panic!("{source}: {output:?}"));
            let rows = &output.lines[first..];
            assert!(rows.len() > 1, "{source}");
            assert_ne!(
                rows[0].to_string().trim_end(),
                prefix.trim_end(),
                "{source}"
            );
            assert!(rows.iter().all(|line| line.width() <= 14), "{source}");
            assert!(
                rows[1..]
                    .iter()
                    .all(|line| line.to_string().starts_with(continuation)),
                "{source}: {output}"
            );
            // Cached message layout must not rewrap the prefixed rows.
            let layout = MessageLayout::new(output.clone(), 14);
            assert_eq!(
                layout
                    .lines
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>(),
                output
                    .lines
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn cjk_paragraphs_fill_rows_before_long_inline_code() {
        let source = "测试：更新了 4 处受影响的快照—`wide_table_wraps_without_losing_content`（验证折行）。insta 快照已更新。";
        let width = 40;
        let layout = MessageLayout::new(render(source, width), width);
        assert_eq!(
            layout
                .lines
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            [
                "测试：更新了 4 处受影响的快照—",
                "wide_table_wraps_without_losing_content",
                "（验证折行）。insta 快照已更新。",
            ]
        );
    }

    #[test]
    fn narrow_list_items_keep_wide_body_glyphs_instead_of_dropping_them() {
        for (source, width, body) in [
            ("- 中文", 3, "中文"),
            ("12. 中文", 5, "中文"),
            ("- [x] 中文", 7, "中文"),
            ("> - 中文", 5, "中文"),
            ("- 😀", 3, "😀"),
        ] {
            let output = render(source, width);
            assert!(
                output.to_string().contains(body),
                "width={width}: {output:?}"
            );
        }
        // Narrow bodies still wrap when every grapheme fits beside the prefix.
        let output = render("- abcdefgh", 6);
        assert!(output.lines.len() > 1, "{output:?}");
        assert!(output.lines[1].to_string().starts_with("  "), "{output:?}");
    }

    #[test]
    fn wrapped_list_body_preserves_styles_and_text() {
        let output = render("- **abcdefghijklmnopqrstuv**", 10);
        assert_eq!(
            output
                .lines
                .iter()
                .flat_map(|line| &line.spans)
                .filter(|span| span.style.add_modifier.contains(Modifier::BOLD))
                .map(|span| span.content.as_ref())
                .collect::<String>(),
            "abcdefghijklmnopqrstuv"
        );
        assert!(
            output
                .lines
                .iter()
                .flat_map(|line| &line.spans)
                .any(|span| span.content == "- " && span.style.fg == Some(Color::Indexed(5)))
        );
        for width in [1, 2, 3] {
            assert!(!render("- abcdef", width).lines.is_empty());
        }
        assert_eq!(
            render("```unknown\n- abcdefghijklmnopqrstuv\n```", 10).lines[1].to_string(),
            "- abcdefghijklmnopqrstuv"
        );
    }

    #[test]
    fn chinese_strong_text_with_parentheses_hides_markers_and_keeps_bold_style() {
        let source = concat!(
            "这张图片是**哆啦A梦（Doraemon）**的卡通形象。\n\n具体内容描述：\n\n",
            "- **角色**：哆啦A梦，一只蓝白相间的机器猫。\n",
            "- **表情**：张大嘴巴开心地笑，露出红色的口腔和橙黄色\n的舌头，眼睛弯成笑眯的样子，显得非常高兴、兴奋。\n",
            "- **特征**：头顶有红色的小圆鼻子，脸颊两侧有黑色胡须，脖子上戴着红色项圈并挂着一个黄色铃铛。\n",
            "- **动作**：双手（白色圆手）向前伸出、身体前倾，像是在奔跑或欢快地向前扑。\n",
            "- **风格**：白色背景的矢量卡通插画，线条清晰、\n色彩鲜明。\n\n",
            "整体是一只非常活泼、开心的哆啦A梦形象。"
        );
        let output = render(source, 80);
        assert!(!output.to_string().contains("**"), "{output:?}");
        assert!(!output.to_string().contains(markdown_emphasis::BOUNDARY));
        for expected in [
            "哆啦A梦（Doraemon）",
            "角色",
            "表情",
            "特征",
            "动作",
            "风格",
        ] {
            assert!(
                output
                    .lines
                    .iter()
                    .flat_map(|line| &line.spans)
                    .any(|span| span.content.contains(expected)
                        && span.style.add_modifier.contains(Modifier::BOLD)),
                "{expected}: {output:?}"
            );
        }
        assert!(
            output
                .to_string()
                .contains("这张图片是哆啦A梦（Doraemon）的卡通形象。")
        );
    }

    #[test]
    fn cjk_strong_boundaries_preserve_nested_styles_and_streaming_text() {
        for (source, expected) in [
            ("前**（重点）**后", "前（重点）后"),
            ("前**“重点”**后", "前“重点”后"),
            ("前**《重点》**后", "前《重点》后"),
            ("前**(重点)**后", "前(重点)后"),
            ("前**（甲）**和**（乙）**后", "前（甲）和（乙）后"),
        ] {
            let output = render(source, 80);
            assert_eq!(output.to_string(), expected);
            assert!(
                output
                    .lines
                    .iter()
                    .flat_map(|line| &line.spans)
                    .any(|span| span.style.add_modifier.contains(Modifier::BOLD))
            );
        }
        let output = render("前**（*重点* `code` [链接](https://example.com)）**后", 80);
        let spans = output
            .lines
            .iter()
            .flat_map(|line| &line.spans)
            .collect::<Vec<_>>();
        for (content, modifier) in [("重点", Modifier::ITALIC), ("链接", Modifier::UNDERLINED)]
        {
            assert!(spans.iter().any(|span| span.content == content
                && span.style.add_modifier.contains(Modifier::BOLD | modifier)));
        }
        assert!(
            spans
                .iter()
                .any(|span| span.content == "code" && span.style.fg == Some(Color::Indexed(2)))
        );
        assert!(!output.to_string().contains(markdown_emphasis::BOUNDARY));
        assert!(
            spans
                .iter()
                .filter(|span| span.content.contains('后'))
                .all(|span| !span.style.add_modifier.contains(Modifier::BOLD))
        );
        for source in ["前**（重点", "前**（重点）*", "前**（重点）**后"] {
            let output = render(source, 80);
            assert!(!output.to_string().contains(markdown_emphasis::BOUNDARY));
        }
    }

    #[test]
    fn cjk_strong_boundaries_work_in_lists_quotes_tables_and_link_labels() {
        for source in [
            "- 是**（重点）**的",
            "> 是**（重点）**的",
            "| 列名 |\n| --- |\n| 是**（重点）**的 |",
            "[是**（重点）**的](https://example.com)",
        ] {
            let output = render(source, 40);
            assert!(!output.to_string().contains("**"), "{source}: {output:?}");
            assert!(!output.to_string().contains(markdown_emphasis::BOUNDARY));
            assert!(
                output
                    .lines
                    .iter()
                    .flat_map(|line| &line.spans)
                    .any(|span| span.content.contains("重点")
                        && span.style.add_modifier.contains(Modifier::BOLD)),
                "{source}: {output:?}"
            );
        }
    }

    #[test]
    fn cjk_strong_compatibility_does_not_hide_literal_markers() {
        for source in [
            "`前**（重点）**后`",
            "```unknown\n前**（重点）**后\n```",
            "    前**（重点）**后",
            r"前\*\*（重点）\*\*后",
            "前** 内容 **后",
            "a**(bold)**b",
        ] {
            let output = render(source, 80);
            assert!(output.to_string().contains("**"), "{source}: {output:?}");
            assert!(!output.to_string().contains(markdown_emphasis::BOUNDARY));
            assert!(
                output
                    .lines
                    .iter()
                    .flat_map(|line| &line.spans)
                    .all(|span| !span.style.add_modifier.contains(Modifier::BOLD)),
                "{source}"
            );
        }
        let output = render("前**（重点）**后\\n下一行", 80);
        assert!(output.to_string().contains("前（重点）后\\n下一行"));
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
        assert_eq!(quote.style.fg, Some(Color::Reset));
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
            for line in output.lines.iter().filter(|line| {
                let text = line.to_string();
                !text.is_empty() && !text.starts_with("```")
            }) {
                assert_eq!(line.style.fg, Theme::style(Role::Code).fg, "{source}");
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

    #[test]
    fn sanitize_drops_whole_escape_sequences_instead_of_their_esc_prefix() {
        // rustfmt colors its diff even when stdout is a pipe.
        let colored = "Diff in file.rs:1:\n\x1b[31m-let old = 1;\x1b(B\x1b[m\n\x1b[32m+let new = 1;\x1b(B\x1b[m\n";
        assert_eq!(
            sanitize(colored),
            "Diff in file.rs:1:\n-let old = 1;\n+let new = 1;\n"
        );
        // OSC titles and clipboard payloads end at BEL or ST.
        assert_eq!(sanitize("a\x1b]0;sparrow\x07b"), "ab");
        assert_eq!(sanitize("a\x1b]52;c;cGF5bG9hZA==\x1b\\b"), "ab");
        // An unterminated sequence must not hide the remaining lines.
        assert_eq!(sanitize("a\x1b]0;broken\nnext"), "a\nnext");
        assert_eq!(sanitize("a\x1b[31\nnext"), "a\nnext");
        assert_eq!(sanitize("a\x1b(\nnext"), "a\nnext");
        // DCS / SOS / PM / APC payloads and the 8-bit C1 forms.
        assert_eq!(sanitize("a\x1bPq#0;2;0;0;0\x1b\\b"), "ab");
        assert_eq!(sanitize("a\u{90}payload\u{9c}b"), "ab");
        assert_eq!(sanitize("a\u{9b}31mred\u{9b}0m"), "ared");
        // Plain two-byte escapes and character set selections.
        assert_eq!(sanitize("a\x1b7b\x1b8c\x1b(Bd"), "abcd");
        assert_eq!(sanitize("tail\x1b"), "tail");
    }

    #[test]
    fn style_methods_overlay_theme_roles_with_expected_modifiers() {
        let styles = TerminalStyles;
        for (actual, role, modifiers) in [
            (styles.heading(2), Role::MarkdownHeading, Modifier::BOLD),
            (styles.code(), Role::MarkdownInlineCode, Modifier::empty()),
            (styles.link(), Role::MarkdownLink, Modifier::UNDERLINED),
            (styles.blockquote(), Role::MarkdownQuote, Modifier::ITALIC),
            (
                styles.list_marker(),
                Role::MarkdownListMarker,
                Modifier::empty(),
            ),
            (
                styles.table_header(),
                Role::MarkdownTableHeader,
                Modifier::BOLD,
            ),
            (
                styles.table_border(),
                Role::MarkdownTableBorder,
                Modifier::empty(),
            ),
            (
                styles.heading_meta(),
                Role::MarkdownHeadingMeta,
                Modifier::empty(),
            ),
            (
                styles.metadata_block(),
                Role::MarkdownMetadata,
                Modifier::empty(),
            ),
            (styles.html(), Role::MarkdownHtml, Modifier::empty()),
            (
                styles.math_inline(),
                Role::MarkdownMathInline,
                Modifier::ITALIC,
            ),
            (
                styles.math_display(),
                Role::MarkdownMathDisplay,
                Modifier::empty(),
            ),
            (
                styles.footnote_ref(),
                Role::MarkdownFootnoteRef,
                Modifier::ITALIC,
            ),
            (
                styles.footnote_def(),
                Role::MarkdownFootnoteDef,
                Modifier::empty(),
            ),
            (
                styles.definition_term(),
                Role::MarkdownDefinitionTerm,
                Modifier::BOLD,
            ),
            (
                styles.definition_description(),
                Role::MarkdownDefinitionDescription,
                Modifier::empty(),
            ),
            (
                styles.alert(AlertKind::Note),
                Role::MarkdownAlertNote,
                Modifier::empty(),
            ),
            (
                styles.alert(AlertKind::Tip),
                Role::MarkdownAlertTip,
                Modifier::empty(),
            ),
            (
                styles.alert(AlertKind::Important),
                Role::MarkdownAlertImportant,
                Modifier::empty(),
            ),
            (
                styles.alert(AlertKind::Warning),
                Role::MarkdownAlertWarning,
                Modifier::empty(),
            ),
            (
                styles.alert(AlertKind::Caution),
                Role::MarkdownAlertCaution,
                Modifier::empty(),
            ),
            (
                styles.table_cell(),
                Role::MarkdownTableCell,
                Modifier::empty(),
            ),
            (styles.image_alt(), Role::MarkdownImageAlt, Modifier::ITALIC),
        ] {
            assert_eq!(
                actual,
                Theme::overlay(role).add_modifier(modifiers),
                "{role:?}"
            );
        }
    }

    #[test]
    fn overlaid_styles_keep_library_modifiers_except_uncontrolled_dim() {
        use tui_markdown::DefaultStyleSheet;
        let styles = TerminalStyles;
        let defaults = DefaultStyleSheet;
        for (actual, default) in [
            (styles.heading_meta(), defaults.heading_meta()),
            (styles.metadata_block(), defaults.metadata_block()),
            (styles.html(), defaults.html()),
            (styles.math_inline(), defaults.math_inline()),
            (styles.math_display(), defaults.math_display()),
            (styles.footnote_ref(), defaults.footnote_ref()),
            (styles.footnote_def(), defaults.footnote_def()),
            (styles.definition_term(), defaults.definition_term()),
            (
                styles.definition_description(),
                defaults.definition_description(),
            ),
            (
                styles.alert(AlertKind::Note),
                defaults.alert(AlertKind::Note),
            ),
            (styles.alert(AlertKind::Tip), defaults.alert(AlertKind::Tip)),
            (
                styles.alert(AlertKind::Important),
                defaults.alert(AlertKind::Important),
            ),
            (
                styles.alert(AlertKind::Warning),
                defaults.alert(AlertKind::Warning),
            ),
            (
                styles.alert(AlertKind::Caution),
                defaults.alert(AlertKind::Caution),
            ),
            (styles.table_cell(), defaults.table_cell()),
            (styles.image_alt(), defaults.image_alt()),
        ] {
            assert_eq!(actual.add_modifier, default.add_modifier - Modifier::DIM);
            assert_eq!(actual.sub_modifier, default.sub_modifier);
        }
    }

    #[test]
    fn alerts_use_per_kind_theme_colors() {
        for (marker, label, index) in [
            ("NOTE", "Note", 6),
            ("TIP", "Tip", 2),
            ("IMPORTANT", "Important", 12),
            ("WARNING", "Warning", 3),
            ("CAUTION", "Caution", 1),
        ] {
            let output = render(&format!("> [!{marker}]\n> body"), 80);
            let heading = output
                .lines
                .iter()
                .flat_map(|line| &line.spans)
                .find(|span| span.content.contains(label))
                .expect("alert heading");
            assert_eq!(heading.style.fg, Some(Color::Indexed(index)), "{marker}");
            assert!(
                heading.style.add_modifier.contains(Modifier::BOLD),
                "{marker}"
            );
            let body = output
                .lines
                .iter()
                .find(|line| line.to_string().contains("body"))
                .expect("alert body");
            assert_eq!(body.style.fg, Some(Color::Indexed(index)), "{marker}");
        }
    }

    #[test]
    fn math_metadata_and_html_use_their_theme_styles() {
        let output = render("Formula $E=mc^2$ done.", 80);
        let inline = output
            .lines
            .iter()
            .flat_map(|line| &line.spans)
            .find(|span| span.content.contains("E=mc^2"))
            .expect("inline math");
        assert_eq!(inline.style.fg, Some(Color::Indexed(6)));
        assert!(inline.style.add_modifier.contains(Modifier::ITALIC));

        let output = render("$$\nx = y\n$$", 80);
        let display = output
            .lines
            .iter()
            .flat_map(|line| &line.spans)
            .find(|span| span.content.contains("x = y"))
            .expect("display math");
        assert_eq!(display.style.fg, Some(Color::Indexed(6)));
        assert!(!display.style.add_modifier.contains(Modifier::ITALIC));

        let output = render("---\ntitle: Demo\n---", 80);
        let metadata = output
            .lines
            .iter()
            .find(|line| line.to_string().contains("title: Demo"))
            .expect("metadata body");
        assert_eq!(metadata.style.fg, Theme::style(Role::MarkdownMetadata).fg);

        let output = render("Text <b>hi</b>", 80);
        let tag = output
            .lines
            .iter()
            .flat_map(|line| &line.spans)
            .find(|span| span.content == "<b>")
            .expect("inline html");
        assert_eq!(tag.style.add_modifier, Modifier::empty());
        assert_eq!(tag.style.fg, Some(Color::Reset));
    }

    #[test]
    fn footnotes_definitions_images_and_heading_meta_use_their_theme_styles() {
        let output = render("Text[^one]\n\n[^one]: Note body", 80);
        let spans = output
            .lines
            .iter()
            .flat_map(|line| &line.spans)
            .collect::<Vec<_>>();
        let reference = spans
            .iter()
            .find(|span| span.content == "[one]")
            .expect("footnote reference");
        assert!(reference.style.add_modifier.contains(Modifier::ITALIC));
        assert!(!reference.style.add_modifier.contains(Modifier::DIM));
        assert_eq!(reference.style.fg, Some(Color::Indexed(6)));
        let definition = spans
            .iter()
            .find(|span| span.content == "[one]: ")
            .expect("footnote definition");
        assert!(!definition.style.add_modifier.contains(Modifier::DIM));
        assert_eq!(definition.style.fg, Some(Color::Reset));

        let output = render("Term\n: Description", 80);
        let spans = output
            .lines
            .iter()
            .flat_map(|line| &line.spans)
            .collect::<Vec<_>>();
        let term = spans
            .iter()
            .find(|span| span.content == "Term")
            .expect("definition term");
        assert!(term.style.add_modifier.contains(Modifier::BOLD));
        assert_eq!(term.style.fg, Some(Color::Indexed(12)));
        let description = spans
            .iter()
            .find(|span| span.content == ": ")
            .expect("definition description");
        assert_eq!(description.style.add_modifier, Modifier::empty());
        assert_eq!(description.style.fg, None);

        let output = render("![Alt](pic.png)", 80);
        let spans = output
            .lines
            .iter()
            .flat_map(|line| &line.spans)
            .collect::<Vec<_>>();
        for content in ["[img] ", "Alt"] {
            let alt = spans
                .iter()
                .find(|span| span.content == content)
                .expect("image fallback");
            assert!(
                alt.style.add_modifier.contains(Modifier::ITALIC),
                "{content}"
            );
            assert_eq!(alt.style.fg, Some(Color::Reset), "{content}");
        }

        let output = render("# Title {#anchor}", 80);
        let meta = output
            .lines
            .iter()
            .flat_map(|line| &line.spans)
            .find(|span| span.content.contains("{#anchor}"))
            .expect("heading metadata");
        assert!(!meta.style.add_modifier.contains(Modifier::DIM));
        assert!(!meta.style.add_modifier.contains(Modifier::BOLD));
        assert_eq!(meta.style.fg, Some(Color::Reset));

        let output = render("| head |\n| --- |\n| body |", 80);
        let cell = output
            .lines
            .iter()
            .flat_map(|line| &line.spans)
            .find(|span| span.content.contains("body"))
            .expect("table body cell");
        assert_eq!(cell.style.fg, None);
        assert!(!cell.style.add_modifier.contains(Modifier::BOLD));
    }
}
