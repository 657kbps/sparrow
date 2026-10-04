//! Narrow CJK compatibility for strong delimiters next to punctuation.
//! Keep CommonMark parsing for code, escapes, links and all other syntax.

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use regex::Regex;
use std::{borrow::Cow, ops::Range, sync::LazyLock};

// Input controls are removed by sanitize() before this normalization. This
// generated zero-width letter-like character makes a punctuation boundary
// eligible for emphasis; markdown::render removes it from the resulting spans.
pub(super) const BOUNDARY: char = '\x02';

static CJK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[\p{Han}\p{Hiragana}\p{Katakana}\p{Hangul}]$").unwrap());
static PUNCTUATION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[\p{P}\p{S}]$").unwrap());

fn matches(regex: &Regex, character: char) -> bool {
    regex.is_match(character.encode_utf8(&mut [0; 4]))
}

pub(super) fn normalize(source: &str) -> Cow<'_, str> {
    let mut candidates = Vec::new();
    for (marker, _) in source.match_indices("**") {
        let before = source[..marker].chars().next_back();
        let after = source[marker + 2..].chars().next();
        let (Some(before), Some(after)) = (before, after) else {
            continue;
        };
        // Leave longer delimiter runs and escaped stars to the normal parser.
        if before == '*'
            || after == '*'
            || source[..marker]
                .bytes()
                .rev()
                .take_while(|byte| *byte == b'\\')
                .count()
                % 2
                == 1
        {
            continue;
        }
        let insertion = if matches(&CJK, before) && matches(&PUNCTUATION, after) {
            marker + 2
        } else if matches(&PUNCTUATION, before) && matches(&CJK, after) {
            marker
        } else {
            continue;
        };
        candidates.push((marker, insertion));
    }
    if candidates.is_empty() {
        return Cow::Borrowed(source);
    }

    let ranges = text_ranges(source);
    candidates.retain(|(marker, _)| {
        let index = ranges.partition_point(|range| range.end <= *marker);
        ranges
            .get(index)
            .is_some_and(|range| range.start <= *marker && *marker + 2 <= range.end)
    });
    if candidates.is_empty() {
        return Cow::Borrowed(source);
    }
    let mut normalized = String::with_capacity(source.len() + candidates.len());
    let mut from = 0;
    for (_, insertion) in candidates {
        normalized.push_str(&source[from..insertion]);
        normalized.push(BOUNDARY);
        from = insertion;
    }
    normalized.push_str(&source[from..]);
    Cow::Owned(normalized)
}

/// Match the extensions enabled by tui-markdown 0.3.10, which owns rendering.
pub(super) fn parser_options() -> Options {
    Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_HEADING_ATTRIBUTES
        | Options::ENABLE_YAML_STYLE_METADATA_BLOCKS
        | Options::ENABLE_SUPERSCRIPT
        | Options::ENABLE_SUBSCRIPT
        | Options::ENABLE_MATH
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_DEFINITION_LIST
        | Options::ENABLE_GFM
        | Options::ENABLE_TABLES
}

fn text_ranges(source: &str) -> Vec<Range<usize>> {
    let options = parser_options();
    let mut ranges: Vec<Range<usize>> = Vec::new();
    let mut in_code = false;
    for (event, range) in Parser::new_ext(source, options).into_offset_iter() {
        match event {
            Event::Start(Tag::CodeBlock(_)) => in_code = true,
            Event::End(TagEnd::CodeBlock) => in_code = false,
            Event::Text(_) if !in_code => {
                // Literal delimiters can arrive as several adjacent Text events.
                if let Some(last) = ranges.last_mut()
                    && last.end == range.start
                {
                    last.end = range.end;
                } else {
                    ranges.push(range);
                }
            }
            _ => {}
        }
    }
    ranges
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_normalizes_problematic_cjk_boundaries() {
        for source in [
            "是**哆啦A梦（Doraemon）**的",
            "前**（重点）**后",
            "前**“重点”**后",
        ] {
            assert!(normalize(source).contains(BOUNDARY), "{source}");
        }
        for source in [
            "**粗体**",
            "前**粗体**后",
            "a**(bold)**b",
            "前** 内容 **后",
            "普通文字",
        ] {
            assert!(matches!(normalize(source), Cow::Borrowed(_)), "{source}");
        }
    }

    #[test]
    fn never_changes_code_destinations_escapes_or_math() {
        for source in [
            "`前**（重点）**后`",
            "``前**（重点）**后``",
            "```text\n前**（重点）**后\n```",
            "~~~\n前**（重点）**后\n~~~",
            "```\n前**（重点）**后",
            "    前**（重点）**后",
            r"前\*\*（重点）\*\*后",
            "[链接](https://example.com/前**（重点）**后)",
            "$前**（重点）**后$",
            "<span title=\"前**（重点）**后\">text</span>",
            "[链接](https://example.com \"前**（重点）**后\")",
        ] {
            assert_eq!(normalize(source), source, "{source}");
        }
    }
}
