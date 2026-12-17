use anyhow::{Context, Result};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

/// Prefix of prompt template slash commands.
pub const COMMAND: &str = "/prompt:";

/// A Markdown prompt template surfaced as a slash command.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PromptTemplate {
    /// Command name including the leading [`COMMAND`] prefix.
    pub command: String,
    pub description: String,
    pub argument_hint: Option<String>,
    pub body: String,
}

/// Commands implemented by the application itself; templates may not shadow them.
pub(crate) const RESERVED_COMMANDS: &[&str] = &[
    "/compact",
    "/copy",
    "/full-access",
    "/help",
    "/mcp",
    "/queued",
    "/new",
    "/reload",
    "/resume",
    "/rewind",
    "/worktree",
];

/// Loads prompt templates from the user and project prompt directories.
pub async fn load(home: &Path, cwd: &Path) -> Result<Vec<PromptTemplate>> {
    let mut candidates = Vec::new();
    for directory in [
        home.join(".config/sparrow/prompts"),
        cwd.join(".sparrow/prompts"),
    ] {
        for path in markdown_files(&directory).await? {
            let Some(stem) = normalized_stem(&path) else {
                continue;
            };
            let text = tokio::fs::read_to_string(&path)
                .await
                .with_context(|| format!("Cannot read prompt template: {}", path.display()))?;
            candidates.push((stem, parse(&text)));
        }
    }
    Ok(assign_commands(candidates))
}

/// Expands a template invoked at the start of `text`; `None` when no template matches.
pub fn expand(templates: &[PromptTemplate], text: &str) -> Option<String> {
    let input = text.trim();
    let (name, rest) = input.split_once(char::is_whitespace).unwrap_or((input, ""));
    let template = templates.iter().find(|template| template.command == name)?;
    Some(substitute(&template.body, &split_arguments(rest)))
}

/// Direct `.md` children of one prompt directory, in a stable order.
async fn markdown_files(directory: &Path) -> Result<Vec<PathBuf>> {
    let mut entries = match tokio::fs::read_dir(directory).await {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => {
            return Err(e)
                .with_context(|| format!("Cannot read prompt directory: {}", directory.display()));
        }
    };
    let mut files = Vec::new();
    while let Some(entry) = entries
        .next_entry()
        .await
        .with_context(|| format!("Cannot read prompt directory: {}", directory.display()))?
    {
        let path = entry.path();
        let is_file = tokio::fs::metadata(&path)
            .await
            .is_ok_and(|meta| meta.is_file());
        if is_file
            && path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
        {
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}

/// File stem as a command name fragment; whitespace collapses to `-`.
pub(super) fn normalized_stem(path: &Path) -> Option<String> {
    let mut name = String::new();
    for word in path.file_stem()?.to_string_lossy().split_whitespace() {
        if !name.is_empty() {
            name.push('-');
        }
        name.push_str(word);
    }
    (!name.is_empty()).then_some(name)
}

/// Names every candidate under [`COMMAND`] so templates never shadow each other
/// or a built-in command. Duplicate stems all carry a numeric suffix
/// (`/prompt:name-1`, `/prompt:name-2`), while a lone stem keeps `/prompt:name`.
pub(super) fn assign_commands(candidates: Vec<(String, PromptTemplate)>) -> Vec<PromptTemplate> {
    let mut totals: HashMap<String, usize> = HashMap::new();
    for (stem, _) in &candidates {
        *totals.entry(stem.clone()).or_default() += 1;
    }
    let mut used: HashSet<String> = RESERVED_COMMANDS
        .iter()
        .map(|command| (*command).to_owned())
        .collect();
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut templates = Vec::with_capacity(candidates.len());
    for (stem, mut template) in candidates {
        let occurrence = {
            let count = seen.entry(stem.clone()).or_default();
            *count += 1;
            *count
        };
        let mut suffix = if totals[&stem] > 1 { occurrence } else { 0 };
        template.command = loop {
            let candidate = if suffix == 0 {
                format!("{COMMAND}{stem}")
            } else {
                format!("{COMMAND}{stem}-{suffix}")
            };
            if used.insert(candidate.clone()) {
                break candidate;
            }
            suffix += 1;
        };
        templates.push(template);
    }
    templates
}

/// Splits optional frontmatter from the body and derives display metadata.
pub(super) fn parse(text: &str) -> PromptTemplate {
    let text = text.replace("\r\n", "\n");
    let (frontmatter, body) = split_frontmatter(&text);
    let mut description = String::new();
    let mut argument_hint = None;
    for line in frontmatter.map(str::lines).into_iter().flatten() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = unquote(value.trim());
        match key.trim().to_ascii_lowercase().as_str() {
            "description" => description = value.to_owned(),
            "argument-hint" if !value.is_empty() => argument_hint = Some(value.to_owned()),
            _ => {}
        }
    }
    if description.is_empty() {
        description = body
            .lines()
            .find(|line| !line.trim().is_empty())
            .unwrap_or_default()
            .trim()
            .to_owned();
    }
    PromptTemplate {
        description,
        argument_hint,
        // Template files end with a newline; the expanded prompt should not.
        body: body.trim().to_owned(),
        ..PromptTemplate::default()
    }
}

/// Frontmatter is the leading `---` fence; an unterminated fence stays in the body.
pub(super) fn split_frontmatter(text: &str) -> (Option<&str>, &str) {
    let Some(after) = text.strip_prefix("---\n") else {
        return (None, text);
    };
    let mut offset = 0;
    for line in after.split_inclusive('\n') {
        if line.trim_end_matches('\n') == "---" {
            return (Some(&after[..offset]), &after[offset + line.len()..]);
        }
        offset += line.len();
    }
    (None, text)
}

/// Removes one pair of matching quotes around a frontmatter value.
pub(super) fn unquote(value: &str) -> &str {
    for quote in ['"', '\''] {
        if value.len() >= 2 && value.starts_with(quote) && value.ends_with(quote) {
            return &value[1..value.len() - 1];
        }
    }
    value
}

/// Shell-like tokenization: whitespace separates, quotes group, backslash escapes.
pub(super) fn split_arguments(input: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut has_token = false;
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                if let Some(escaped) = chars.next() {
                    has_token = true;
                    current.push(escaped);
                }
            }
            '\'' => {
                has_token = true;
                for quoted in chars.by_ref() {
                    if quoted == '\'' {
                        break;
                    }
                    current.push(quoted);
                }
            }
            '"' => {
                has_token = true;
                while let Some(quoted) = chars.next() {
                    match quoted {
                        '"' => break,
                        '\\' => {
                            if let Some(escaped) = chars.next() {
                                current.push(escaped);
                            }
                        }
                        _ => current.push(quoted),
                    }
                }
            }
            c if c.is_whitespace() => {
                if has_token {
                    args.push(std::mem::take(&mut current));
                    has_token = false;
                }
            }
            _ => {
                has_token = true;
                current.push(c);
            }
        }
    }
    if has_token {
        args.push(current);
    }
    args
}

/// Replaces `$`-placeholders in a template body with invocation arguments.
pub(super) fn substitute(body: &str, args: &[String]) -> String {
    let mut expanded = String::with_capacity(body.len());
    let mut rest = body;
    while let Some(index) = rest.find('$') {
        expanded.push_str(&rest[..index]);
        let (replacement, tail) = placeholder(&rest[index + 1..], args);
        expanded.push_str(&replacement);
        rest = tail;
    }
    expanded.push_str(rest);
    expanded
}

/// Consumes one placeholder after `$` and returns its replacement and the tail.
fn placeholder<'a>(rest: &'a str, args: &[String]) -> (String, &'a str) {
    if let Some(tail) = rest.strip_prefix('{') {
        let Some(end) = tail.find('}') else {
            return ("${".into(), tail);
        };
        let (spec, tail) = (&tail[..end], &tail[end + 1..]);
        return match expand_spec(spec, args) {
            Some(value) => (value, tail),
            None => (format!("${{{spec}}}"), tail),
        };
    }
    if let Some(tail) = rest.strip_prefix('@') {
        return (args.join(" "), tail);
    }
    if let Some(tail) = rest.strip_prefix("ARGUMENTS")
        && !tail.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
    {
        return (args.join(" "), tail);
    }
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        ("$".into(), rest)
    } else {
        (positional(args, &digits), &rest[digits.len()..])
    }
}

/// Expands one `${…}` specification; `None` keeps it literal.
fn expand_spec(spec: &str, args: &[String]) -> Option<String> {
    if let Some((head, default)) = spec.split_once(":-") {
        return match head {
            "@" => Some(if args.is_empty() {
                default.to_owned()
            } else {
                args.join(" ")
            }),
            digits if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) => {
                let value = positional(args, digits);
                Some(if value.is_empty() {
                    default.to_owned()
                } else {
                    value
                })
            }
            _ => None,
        };
    }
    if let Some(rest) = spec.strip_prefix('@') {
        if rest.is_empty() {
            return Some(args.join(" "));
        }
        let rest = rest.strip_prefix(':')?;
        let (start, count) = match rest.split_once(':') {
            Some((start, count)) => (start, Some(count)),
            None => (rest, None),
        };
        let start = start.parse::<usize>().ok()?.max(1) - 1;
        let slice = args.get(start..).unwrap_or(&[]);
        let selected: Vec<&str> = match count {
            Some(count) => slice
                .iter()
                .take(count.parse::<usize>().ok()?)
                .map(String::as_str)
                .collect(),
            None => slice.iter().map(String::as_str).collect(),
        };
        return Some(selected.join(" "));
    }
    if !spec.is_empty() && spec.bytes().all(|b| b.is_ascii_digit()) {
        return Some(positional(args, spec));
    }
    None
}

/// One positional argument, empty when it was not supplied.
fn positional(args: &[String], digits: &str) -> String {
    digits
        .parse::<usize>()
        .ok()
        .and_then(|position| position.checked_sub(1))
        .and_then(|position| args.get(position))
        .cloned()
        .unwrap_or_default()
}
