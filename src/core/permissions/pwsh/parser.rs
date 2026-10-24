//! Conservative PowerShell command inspection, not a PowerShell grammar.
//!
//! Only literal commands may inherit wildcard allows. Other syntax asks for
//! approval; the scanner additionally discovers visible commands in chains,
//! script blocks and interpolations so their deny rules still take effect.

use super::aliases::{
    deobfuscate_word, generate_deny_spellings, generate_spellings, strip_module_qualification,
};

/// PowerShell accepts these smart quotes interchangeably with ASCII delimiters.
/// Classify delimiters without rewriting quoted data or changing command text.
fn quote_kind(ch: char) -> Option<char> {
    match ch {
        '\'' | '\u{2018}'..='\u{201b}' => Some('\''),
        '"' | '\u{201c}'..='\u{201e}' => Some('"'),
        _ => None,
    }
}

#[derive(Debug)]
pub struct PwshUnit {
    pub text: String,
    pub spellings: Vec<String>,
    pub deny_spellings: Vec<String>,
    pub executed_unit: Option<String>,
}

pub struct ParseResult {
    pub units: Vec<PwshUnit>,
    pub unparseable: bool,
    pub has_opaque_syntax: bool,
}

pub fn parse_script(command: &str) -> ParseResult {
    let source = strip_leading_comments(command);
    let mut scanner = Scanner {
        chars: source.chars().collect(),
        units: Vec::new(),
        unparseable: false,
    };
    scanner.scan(&mut 0, None, 0);
    ParseResult {
        units: scanner.units,
        unparseable: scanner.unparseable,
        has_opaque_syntax: has_non_simple_syntax(source),
    }
}

/// Ignore complete leading comments, but never disguise an unclosed block.
pub fn strip_leading_comments(command: &str) -> &str {
    let mut rest = command.trim();
    loop {
        if rest.starts_with('#') {
            rest = rest
                .find(['\r', '\n', '\u{85}', '\u{2028}', '\u{2029}'])
                .map_or("", |end| rest[end..].trim());
        } else if rest.starts_with("<#") {
            let mut depth = 0;
            let bytes = rest.as_bytes();
            let mut i = 0;
            while i + 1 < bytes.len() {
                if &bytes[i..i + 2] == b"<#" {
                    depth += 1;
                    i += 2;
                } else if &bytes[i..i + 2] == b"#>" {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            if depth != 0 {
                return rest;
            }
            rest = rest[i..].trim();
        } else {
            return rest;
        }
    }
}

pub fn has_non_simple_syntax(text: &str) -> bool {
    // Deliberately conservative even inside literal arguments: a false prompt
    // is preferable to inheriting `git diff *` for a script with side effects.
    if text
        .chars()
        .any(|ch| (ch.is_control() && ch != '\t') || matches!(ch, '\u{2028}' | '\u{2029}'))
        || text.contains([
            '>', '<', '$', '(', ')', '{', '}', '`', '=', '|', '&', '#', '\n', '\r', '@', '[', ']',
        ])
    {
        return true;
    }
    // Check every statement, not only the first safe-looking prefix.
    text.split(';').any(|statement| {
        let first = statement.split_whitespace().next().unwrap_or("");
        let word = deobfuscate_word(first).to_ascii_lowercase();
        let word = strip_module_qualification(&word);
        first.starts_with('.')
            || first
                .chars()
                .next()
                .is_some_and(|ch| quote_kind(ch).is_some())
            || matches!(
                word,
                "if" | "else"
                    | "elseif"
                    | "switch"
                    | "while"
                    | "for"
                    | "foreach"
                    | "do"
                    | "until"
                    | "try"
                    | "catch"
                    | "finally"
                    | "trap"
                    | "function"
                    | "filter"
                    | "class"
                    | "using"
                    | "iex"
                    | "invoke-expression"
                    | "icm"
                    | "invoke-command"
                    | "cmd"
                    | "cmd.exe"
                    | "powershell"
                    | "powershell.exe"
                    | "pwsh"
                    | "pwsh.exe"
            )
    })
}

struct Scanner {
    chars: Vec<char>,
    units: Vec<PwshUnit>,
    unparseable: bool,
}

impl Scanner {
    fn flush(&mut self, segment: &mut String) {
        if let Some(unit) = build_unit(segment) {
            self.units.push(unit);
        }
        segment.clear();
    }

    fn scan(&mut self, cursor: &mut usize, end: Option<char>, depth: usize) {
        if depth > 16 {
            self.unparseable = true;
            *cursor = self.chars.len();
            return;
        }
        let mut segment = String::new();
        while *cursor < self.chars.len() {
            let ch = self.chars[*cursor];
            if Some(ch) == end {
                self.flush(&mut segment);
                *cursor += 1;
                return;
            }
            match ch {
                '\'' | '"' | '\u{2018}'..='\u{201e}' => {
                    let start = *cursor;
                    self.quoted(cursor, ch, depth);
                    segment.extend(&self.chars[start..*cursor]);
                }
                '`' => {
                    segment.push(ch);
                    *cursor += 1;
                    if let Some(next) = self.chars.get(*cursor) {
                        segment.push(*next);
                        *cursor += 1;
                    } else {
                        self.unparseable = true;
                    }
                }
                '(' | '{' => {
                    let start = *cursor;
                    *cursor += 1;
                    self.scan(cursor, Some(if ch == '(' { ')' } else { '}' }), depth + 1);
                    segment.extend(&self.chars[start..*cursor]);
                }
                ')' | '}' => {
                    self.unparseable = true;
                    segment.push(ch);
                    *cursor += 1;
                }
                '<' if self.chars.get(*cursor + 1) == Some(&'#') => {
                    let mut nesting = 1;
                    *cursor += 2;
                    while *cursor + 1 < self.chars.len() && nesting > 0 {
                        match (self.chars[*cursor], self.chars[*cursor + 1]) {
                            ('<', '#') => {
                                nesting += 1;
                                *cursor += 2;
                            }
                            ('#', '>') => {
                                nesting -= 1;
                                *cursor += 2;
                            }
                            _ => *cursor += 1,
                        }
                    }
                    if nesting > 0 {
                        self.unparseable = true;
                        *cursor = self.chars.len();
                    }
                    segment.push(' ');
                }
                '#' => {
                    while *cursor < self.chars.len()
                        && !matches!(
                            self.chars[*cursor],
                            '\r' | '\n' | '\u{85}' | '\u{2028}' | '\u{2029}'
                        )
                    {
                        *cursor += 1;
                    }
                }
                ';' | '|' | '\n' | '\r' | '\u{85}' | '\u{2028}' | '\u{2029}' => {
                    self.flush(&mut segment);
                    *cursor += 1;
                }
                '&' if !segment.trim().is_empty() => {
                    self.flush(&mut segment);
                    *cursor += 1;
                }
                _ => {
                    segment.push(ch);
                    *cursor += 1;
                }
            }
        }
        self.flush(&mut segment);
        if end.is_some() {
            self.unparseable = true;
        }
    }

    fn quoted(&mut self, cursor: &mut usize, quote: char, depth: usize) {
        let quote = quote_kind(quote);
        *cursor += 1;
        while *cursor < self.chars.len() {
            let ch = self.chars[*cursor];
            *cursor += 1;
            if quote_kind(ch) == quote {
                if self
                    .chars
                    .get(*cursor)
                    .is_some_and(|ch| quote_kind(*ch) == quote)
                {
                    *cursor += 1;
                    continue;
                }
                return;
            }
            if quote == Some('"') {
                if ch == '`' && *cursor < self.chars.len() {
                    *cursor += 1;
                } else if ch == '$' && self.chars.get(*cursor) == Some(&'(') {
                    *cursor += 1;
                    self.scan(cursor, Some(')'), depth + 1);
                }
            }
        }
        self.unparseable = true;
    }
}

fn build_unit(raw: &str) -> Option<PwshUnit> {
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }
    let wrapped = text.starts_with('&') || text.starts_with(". ");
    let target = if wrapped {
        text[1..].trim_start()
    } else {
        text
    };
    let (word, suffix) = first_token(target);
    // Quoted expressions are data, not commands, except after a call operator.
    let word = if wrapped {
        word.trim_matches(|ch| quote_kind(ch).is_some())
    } else {
        word
    };
    let executed_unit = wrapped.then(|| format!("{word}{suffix}"));
    Some(PwshUnit {
        text: text.into(),
        spellings: generate_spellings(word, suffix),
        deny_spellings: generate_deny_spellings(word, suffix),
        executed_unit,
    })
}

fn first_token(text: &str) -> (&str, &str) {
    let mut chars = text.char_indices();
    if let Some((_, quote)) = chars.next()
        && let Some(kind) = quote_kind(quote)
        && let Some((end, closing)) = chars.find(|(_, ch)| quote_kind(*ch) == Some(kind))
    {
        let end = end + closing.len_utf8();
        return (&text[..end], &text[end..]);
    }
    let end = text.find(char::is_whitespace).unwrap_or(text.len());
    (&text[..end], &text[end..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_commands_and_opaque_syntax() {
        for simple in [
            "git status",
            "git diff --stat",
            "Get-Command cargo",
            "Get-Content ./Cargo.toml",
        ] {
            assert!(!parse_script(simple).has_opaque_syntax, "{simple}");
        }
        for opaque in [
            "git diff > file",
            "git diff $file",
            "git diff&rm file",
            "git diff | Out-File x",
            "& git diff",
            "git diff `\n --stat",
            "iex $cmd",
            "if ($true) { git diff }",
            "git diff; pwsh -c x",
        ] {
            assert!(parse_script(opaque).has_opaque_syntax, "{opaque}");
        }
    }

    #[test]
    fn visible_commands_include_nested_executions_not_literal_strings() {
        let parsed = parse_script("git status; Write-Host \"$(rm foo)\"; & { Remove-Item bar }");
        assert!(parsed.units.iter().any(|unit| unit.text == "rm foo"));
        assert!(
            parsed
                .units
                .iter()
                .any(|unit| unit.text == "Remove-Item bar")
        );
        let literal = parse_script("Write-Output 'rm foo'; Write-Output \"Remove-Item bar\"");
        assert_eq!(literal.units.len(), 2);
        assert!(parse_script("Write-Output 'unclosed").unparseable);
    }

    #[test]
    fn smart_quotes_preserve_literal_data_and_doubled_delimiters() {
        for quotes in ["'‘’‚‛", "\"“”„"] {
            for opening in quotes.chars() {
                for closing in quotes.chars() {
                    let source =
                        format!("Write-Output {opening}Remove-Item hidden{closing}; git status");
                    let parsed = parse_script(&source);
                    assert!(!parsed.unparseable, "{source}");
                    assert_eq!(parsed.units.len(), 2, "{source}");
                    assert_eq!(parsed.units[1].text, "git status");

                    let source = format!("& {opening}Remove-Item{closing} victim");
                    let parsed = parse_script(&source);
                    assert!(!parsed.unparseable, "{source}");
                    assert!(
                        parsed.units[0].deny_spellings.iter().any(|candidate| {
                            candidate.eq_ignore_ascii_case("Remove-Item victim")
                        })
                    );
                }
                let ascii = quotes.chars().next().unwrap();
                let source = format!(
                    "Write-Output {opening}Remove-Item a;{opening}{opening}Remove-Item b{ascii}"
                );
                let parsed = parse_script(&source);
                assert!(!parsed.unparseable, "{source}");
                assert_eq!(parsed.units.len(), 1, "{source}");
                assert_eq!(parsed.units[0].text, source);
            }
        }
    }

    #[test]
    fn smart_double_quotes_expose_interpolated_commands() {
        for quote in "\"“”„".chars() {
            let source = format!("Write-Output {quote}$(Remove-Item victim)\"");
            let parsed = parse_script(&source);
            assert!(!parsed.unparseable, "{source}");
            assert!(
                parsed
                    .units
                    .iter()
                    .any(|unit| unit.text == "Remove-Item victim"),
                "{source}"
            );
        }
    }

    #[test]
    fn comments_are_stripped_only_when_complete() {
        assert_eq!(
            strip_leading_comments("# first\n <# outer <# inner #> rest #> git status"),
            "git status"
        );
        assert!(parse_script("<# unclosed").has_opaque_syntax);
    }
}
