//! A narrow allow-path grammar, separate from the scanner that discovers denies.
//! Every accepted pipeline stage is a literal command. Only trailing redirects
//! to the exact, unquoted automatic variable `$null` may be removed for matching.
use super::aliases::strip_module_qualification;

#[cfg(test)]
#[path = "literal_test.rs"]
mod tests;

pub(super) struct LiteralCommand<'a> {
    pub text: &'a str,
    pub command: &'a str,
}

pub(super) fn parse(source: &str) -> Option<Vec<LiteralCommand<'_>>> {
    let mut cursor = 0;
    let mut commands = Vec::new();
    let mut after_pipe = false;
    while cursor < source.len() {
        skip_space(source, &mut cursor);
        if cursor == source.len() {
            break;
        }
        if source[cursor..].starts_with(';') && !after_pipe {
            cursor += 1;
            continue;
        }
        let start = cursor;
        let mut words = 0;
        let mut redirect_start = None;
        while cursor < source.len() && !source[cursor..].starts_with([';', '|']) {
            if null_redirect_start(&source[cursor..]) {
                if words == 0 {
                    return None;
                }
                redirect_start.get_or_insert(cursor);
                null_redirect(source, &mut cursor)?;
            } else {
                // Keep normalization unambiguous: redirects must form a suffix,
                // never splice tokens together or hide an argument after a sink.
                if redirect_start.is_some() {
                    return None;
                }
                let word_start = cursor;
                word(source, &mut cursor, words == 0)?;
                if words == 0 && dynamic_command(&source[word_start..cursor]) {
                    return None;
                }
                words += 1;
            }
            skip_space(source, &mut cursor);
        }
        if words == 0 {
            return None;
        }
        commands.push(LiteralCommand {
            text: source[start..cursor].trim_end(),
            command: source[start..redirect_start.unwrap_or(cursor)].trim_end(),
        });
        after_pipe = source[cursor..].starts_with('|');
        if cursor < source.len() {
            cursor += 1;
        }
    }
    if after_pipe { None } else { Some(commands) }
}

fn skip_space(source: &str, cursor: &mut usize) {
    while matches!(source.as_bytes().get(*cursor), Some(b' ' | b'\t')) {
        *cursor += 1;
    }
}

fn null_redirect_start(source: &str) -> bool {
    source.starts_with('>')
        || (matches!(source.as_bytes().first(), Some(b'1'..=b'6' | b'*'))
            && source.as_bytes().get(1) == Some(&b'>'))
}

fn null_redirect(source: &str, cursor: &mut usize) -> Option<()> {
    if source.as_bytes()[*cursor] != b'>' {
        *cursor += 1;
    }
    *cursor += 1;
    skip_space(source, cursor);
    let target = source.get(*cursor..*cursor + 5)?;
    if !target.eq_ignore_ascii_case("$null") {
        return None;
    }
    *cursor += 5;
    // `$nullx`, `$null.foo`, quoted filenames and expressions are not sinks.
    if source
        .as_bytes()
        .get(*cursor)
        .is_some_and(|ch| !matches!(ch, b' ' | b'\t' | b';' | b'|'))
    {
        return None;
    }
    Some(())
}

fn word(source: &str, cursor: &mut usize, command: bool) -> Option<()> {
    let start = *cursor;
    let mut quote = None;
    while let Some(ch) = source[*cursor..].chars().next() {
        // Keep executable-name lookup provable without reproducing .NET's
        // Unicode case folding or accepting invisible command-name characters.
        // Unicode arguments remain supported; qualified Unicode commands ask.
        if command && !ch.is_ascii() {
            return None;
        }
        let delimiter = super::parser::quote_kind(ch);
        if let Some(kind) = quote {
            if delimiter == Some(kind) {
                *cursor += ch.len_utf8();
                if let Some(next) = source[*cursor..].chars().next()
                    && super::parser::quote_kind(next) == Some(kind)
                {
                    *cursor += next.len_utf8();
                    continue;
                }
                quote = None;
                continue;
            }
        } else if matches!(ch, ' ' | '\t' | ';' | '|') {
            break;
        } else if let Some(kind) = delimiter {
            // Quoted/partly quoted command names can disguise a denied cmdlet.
            if command {
                return None;
            }
            quote = Some(kind);
            *cursor += ch.len_utf8();
            continue;
        }
        // Do not broaden dynamic syntax, even inside literal arguments. Keep
        // control/newline and nonstandard whitespace handling fail-closed too.
        if ch.is_control()
            || (ch.is_whitespace() && ch != ' ')
            || matches!(
                ch,
                '$' | '`' | '(' | ')' | '{' | '}' | '@' | '[' | ']' | '=' | '#'
            )
            || (quote.is_none() && matches!(ch, '>' | '<' | '&'))
        {
            return None;
        }
        *cursor += ch.len_utf8();
    }
    if *cursor == start || quote.is_some() || &source[start..*cursor] == "--%" {
        return None;
    }
    Some(())
}

fn dynamic_command(word: &str) -> bool {
    let lower = word.to_ascii_lowercase();
    let name = strip_module_qualification(&lower);
    word.starts_with('.')
        || matches!(
            name,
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
                | "return"
                | "exit"
                | "throw"
                | "break"
                | "continue"
                | "param"
                | "begin"
                | "process"
                | "end"
                | "clean"
                | "dynamicparam"
                | "data"
                | "in"
                | "parallel"
                | "sequence"
                | "workflow"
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
}
