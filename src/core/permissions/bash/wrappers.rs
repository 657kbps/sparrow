//! Wrapper interpretation for a bash command unit: what kind of wrapper it is,
//! what it actually runs, and whether its floor still has a reason to hold.
//!
//! `cd` is deliberately not a wrapper: it is a shell builtin whose target is
//! folded into the effective working directory by the path projection.

use crate::core::permissions::rule::Floor;

use super::effects::{is_command_query, prove_command_effect};
use super::text::{Shell, Word, raw};

/// One word of a command unit: its source text and its offset into the unit's
/// text, beside the value the program receives once the shell removes quotes.
#[derive(Clone, Debug)]
pub struct CommandWord {
    pub value: String,
    pub computed: bool,
    pub may_lead_with_dash: bool,
    pub text: String,
    pub offset: usize,
}

impl CommandWord {
    fn from_word(word: Word, text: String, offset: usize) -> Self {
        Self {
            value: word.value,
            computed: word.computed,
            may_lead_with_dash: word.may_lead_with_dash,
            text,
            offset,
        }
    }
}

/// Why a command unit's decision is floored to at least `ask`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WrapperKind {
    /// An inline-shell payload (`bash -c` / `eval`) whose inner program is not
    /// re-parsed.
    OpaquePayload,
    /// A prefix or exec wrapper (`sudo` / `env` / `xargs` / `find -exec` / ...)
    /// whose inner command is a visible argument but is not gated on its own.
    Indirection,
}

/// The synthetic rule recorded when a wrapper unit's `allow` is floored to ask.
pub fn wrapper_sentinel(kind: WrapperKind) -> &'static str {
    match kind {
        WrapperKind::OpaquePayload => "<opaque-bash-wrapper>",
        WrapperKind::Indirection => "<indirection-bash-wrapper>",
    }
}

/// Recognize the lookup-only builtin without trusting computed command names.
pub fn is_command_query_words(words: &[CommandWord]) -> bool {
    words
        .first()
        .is_some_and(|head| !head.computed && is_command_query(&head.value, &plain(&words[1..])))
}

/// Classify a command unit's words as a floored wrapper.
pub fn classify_wrapper_words(words: &[CommandWord]) -> Option<WrapperKind> {
    if is_command_query_words(words) {
        return None;
    }
    let command_name = wrapper_name(words)?;
    let args: Vec<&str> = words[1..].iter().map(|word| word.text.as_str()).collect();
    if command_name == "eval" {
        return Some(WrapperKind::OpaquePayload);
    }
    if SHELL_WRAPPER_NAMES.contains(&command_name.as_str()) && short_flag_c_index(&args) != -1 {
        return Some(WrapperKind::OpaquePayload);
    }
    if INDIRECTION_WRAPPER_NAMES.contains(&command_name.as_str()) {
        return Some(WrapperKind::Indirection);
    }
    if exec_flag_index(&command_name, &args) != -1 {
        return Some(WrapperKind::Indirection);
    }
    None
}

/// The command a wrapper unit actually runs, or `None` when it cannot be
/// established or adds nothing over the unit itself.
pub fn executed_unit_of(unit_text: &str, words: &[CommandWord]) -> Option<String> {
    let unwrapped = unwrap_indirection(words, unit_text);
    let text = match unwrapped {
        UnwrapResult::Opaque { payload } => payload,
        UnwrapResult::Peeled { text, .. } => Some(text),
    };
    nothing_new(text, unit_text)
}

/// Why a wrapper unit's floor has no reason left to hold.
pub fn floor_exemption_of(words: &[CommandWord], writes_via_redirect: bool) -> Option<Floor> {
    if classify_wrapper_words(words) != Some(WrapperKind::Indirection) {
        return None;
    }
    let UnwrapResult::Peeled {
        words: inner,
        peeled,
        ..
    } = unwrap_indirection(words, "")
    else {
        return None;
    };
    if peeled.is_empty() {
        return None;
    }
    let head = inner
        .first()
        .map(|word| word.text.clone())
        .unwrap_or_default();
    let proves_read = prove_command_effect(&head, &plain(&inner[1..])) == READ_EFFECT;
    if proves_read && !writes_via_redirect {
        return Some(Floor::CoreReader);
    }
    if only_modifies_execution(&peeled, &inner) {
        return Some(Floor::ExecutionModifier);
    }
    None
}

/// A sentinel comparison so the exemption reads the same proof the collector does.
const READ_EFFECT: super::effects::TokenEffect = super::effects::TokenEffect {
    effect: crate::core::permissions::surfaces::AttributedEffect::Proven(
        crate::core::permissions::surfaces::Effect::Read,
    ),
    source: super::effects::EffectSource::Core,
};

fn plain(words: &[CommandWord]) -> Vec<Word> {
    words
        .iter()
        .map(|word| Word {
            value: word.value.clone(),
            computed: word.computed,
            may_lead_with_dash: word.may_lead_with_dash,
        })
        .collect()
}

/// How an unwrap ended: at an inline-shell payload, or at the innermost command
/// reachable by peeling indirection layers.
enum UnwrapResult {
    Opaque {
        payload: Option<String>,
    },
    Peeled {
        text: String,
        words: Vec<CommandWord>,
        peeled: Vec<Vec<CommandWord>>,
    },
}

/// Peel indirection layers off a command unit until an ordinary command, an
/// opaque payload, or an unrecognized option shape stops the walk.
fn unwrap_indirection(words: &[CommandWord], unit_text: &str) -> UnwrapResult {
    let mut text = unit_text.to_string();
    let mut current: Vec<CommandWord> = words.to_vec();
    let mut peeled: Vec<Vec<CommandWord>> = Vec::new();

    for _ in 0..MAX_UNWRAP_DEPTH {
        let Some(kind) = classify_wrapper_words(&current) else {
            break;
        };
        if kind == WrapperKind::OpaquePayload {
            return UnwrapResult::Opaque {
                payload: opaque_payload(&current),
            };
        }
        let Some(start) = inner_command_index(&current) else {
            break;
        };
        if start >= current.len() {
            break;
        }
        let end = exec_terminator_index(&current, start);
        text = slice_words(&text, &current, start, end)
            .trim_end()
            .to_string();
        peeled.push(current[..start].to_vec());
        current = rebase(&current, start, end);
    }
    UnwrapResult::Peeled {
        text,
        words: current,
        peeled,
    }
}

/// How many wrapper layers to unwrap before giving up.
const MAX_UNWRAP_DEPTH: usize = 4;

fn nothing_new(text: Option<String>, unit_text: &str) -> Option<String> {
    let text = text?;
    if text.is_empty() || text == unit_text || text.starts_with('-') {
        return None;
    }
    Some(text)
}

/// The inline-shell payload argument, unquoted.
fn opaque_payload(words: &[CommandWord]) -> Option<String> {
    let index = direct_payload_index(words);
    (index >= 0)
        .then(|| words.get(index as usize))
        .flatten()
        .map(|word| unquote(&word.text))
}

/// Strip one matching pair of surrounding quotes.
fn unquote(text: &str) -> String {
    let mut characters = text.chars();
    if let Some(first) = characters.next()
        && (first == '\'' || first == '"')
        && text.len() >= 2
        && text.ends_with(first)
    {
        return text[first.len_utf8()..text.len() - first.len_utf8()].to_string();
    }
    text.to_string()
}

/// The payload index of a unit that is *already* the shell or `eval` running it.
fn direct_payload_index(words: &[CommandWord]) -> i32 {
    let Some(command_name) = wrapper_name(words) else {
        return -1;
    };
    let is_shell = SHELL_WRAPPER_NAMES.contains(&command_name.as_str());
    if command_name != "eval" && !is_shell {
        return -1;
    }
    let args: Vec<&str> = words[1..].iter().map(|word| word.text.as_str()).collect();
    let flag_index = short_flag_c_index(&args);
    if is_shell && flag_index == -1 {
        return -1;
    }
    flag_index + 2
}

/// Index of the word beginning the inner command, or `None` when the wrapper's
/// own options run out first.
fn inner_command_index(words: &[CommandWord]) -> Option<usize> {
    let name = wrapper_name(words)?;
    let arg_texts: Vec<&str> = words[1..].iter().map(|word| word.text.as_str()).collect();
    let exec_flag = exec_flag_index(&name, &arg_texts);
    if exec_flag != -1 {
        return Some(exec_flag as usize + 2);
    }
    let value_taking = value_taking_flags(&name);
    let mut operand_pending = LEADING_OPERAND_WRAPPERS.contains(&name.as_str());
    let mut index = 1;
    while index < words.len() {
        let word = words[index].text.as_str();
        if word == "--" {
            return Some(if operand_pending {
                index + 2
            } else {
                index + 1
            });
        }
        if is_environment_assignment(word) {
            index += 1;
            continue;
        }
        if word.starts_with('-') {
            index += if value_taking.contains(&word) { 2 } else { 1 };
            continue;
        }
        if operand_pending {
            operand_pending = false;
            index += 1;
            continue;
        }
        return Some(index);
    }
    None
}

/// Index of an exec wrapper's `;`/`+` terminator, or `words.len()`.
fn exec_terminator_index(words: &[CommandWord], start: usize) -> usize {
    (start..words.len())
        .find(|index| EXEC_TERMINATORS.contains(&words[*index].text.as_str()))
        .unwrap_or(words.len())
}

fn slice_words(unit_text: &str, words: &[CommandWord], start: usize, end: usize) -> String {
    let from = words[start].offset;
    let to = words
        .get(end)
        .map(|word| word.offset)
        .unwrap_or(unit_text.len());
    unit_text
        .get(from.min(unit_text.len())..to.min(unit_text.len()))
        .unwrap_or_default()
        .to_string()
}

fn rebase(words: &[CommandWord], start: usize, end: usize) -> Vec<CommandWord> {
    let origin = words[start].offset;
    words[start..end]
        .iter()
        .map(|word| {
            let mut word = word.clone();
            word.offset -= origin;
            word
        })
        .collect()
}

fn is_environment_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    !name.is_empty()
        && name
            .chars()
            .next()
            .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// True when every peeled layer only changes *how* the inner command runs.
fn only_modifies_execution(peeled: &[Vec<CommandWord>], inner: &[CommandWord]) -> bool {
    peeled.iter().all(|layer| admitted_modifier_layer(layer))
        && classify_wrapper_words(inner).is_none()
        && is_literal_command_name(inner.first().map(|word| word.text.as_str()).unwrap_or(""))
}

fn admitted_modifier_layer(layer: &[CommandWord]) -> bool {
    let Some(name) = wrapper_name(layer) else {
        return false;
    };
    let Some(flags) = execution_modifier_flags(&name) else {
        return false;
    };
    let writing = writing_options(&name);
    let value_taking: Vec<&str> = value_taking_flags(&name)
        .into_iter()
        .filter(|flag| !writing.contains(flag))
        .collect();
    let mut index = 1;
    while index < layer.len() {
        let word = layer[index].text.as_str();
        if is_environment_assignment(word) {
            index += 1;
            continue;
        }
        if layer[index].computed {
            return false;
        }
        if word == "--" || !word.starts_with('-') {
            index += 1;
            continue;
        }
        if flags.contains(&word) {
            index += 1;
            continue;
        }
        if value_taking.contains(&word) {
            index += 2;
            if layer.get(index - 1).is_some_and(|word| word.computed) {
                return false;
            }
            continue;
        }
        if !has_attached_value(word, &value_taking) {
            return false;
        }
        index += 1;
    }
    true
}

fn has_attached_value(word: &str, value_taking: &[&str]) -> bool {
    if word.starts_with("--") {
        return word
            .split_once('=')
            .is_some_and(|(name, _)| value_taking.contains(&name));
    }
    word.len() > 2 && value_taking.contains(&&word[..2])
}

/// The wrapper's command-name basename.
fn wrapper_name(words: &[CommandWord]) -> Option<String> {
    let first = words.first()?.text.as_str();
    let slash = first.rfind('/');
    Some(
        slash
            .map(|index| &first[index + 1..])
            .unwrap_or(first)
            .to_string(),
    )
}

/// True when an argument list has a short-flag cluster containing `c` before
/// any `--` end-of-options marker.
fn short_flag_c_index(args: &[&str]) -> i32 {
    for (index, arg) in args.iter().enumerate() {
        if *arg == "--" {
            return -1;
        }
        if arg.starts_with('-') && !arg.starts_with("--") && arg.contains('c') {
            return index as i32;
        }
    }
    -1
}

fn exec_flag_index(command_name: &str, args: &[&str]) -> i32 {
    let flags: &[&str] = match command_name {
        "find" => &["-exec", "-execdir", "-ok", "-okdir"],
        "fd" => &["-x", "--exec", "-X", "--exec-batch"],
        _ => return -1,
    };
    args.iter()
        .position(|arg| flags.contains(arg))
        .map(|index| index as i32)
        .unwrap_or(-1)
}

/// The execution-modifier wrappers and the flags (options taking no value) each admits.
fn execution_modifier_flags(name: &str) -> Option<&'static [&'static str]> {
    match name {
        "time" => Some(&["-p", "-l", "-h"]),
        "timeout" => Some(&[
            "-f",
            "--foreground",
            "-p",
            "--preserve-status",
            "-v",
            "--verbose",
        ]),
        "nice" | "stdbuf" | "setsid" => Some(&[]),
        _ => None,
    }
}

/// Each modifier's value-taking options that write a file, never admitted.
fn writing_options(name: &str) -> Vec<&'static str> {
    match name {
        "time" => vec!["-o", "--output"],
        _ => Vec::new(),
    }
}

/// Curated per-wrapper options that consume the following word.
fn value_taking_flags(name: &str) -> Vec<&'static str> {
    match name {
        "sudo" => vec!["-u", "-g", "-p", "-C", "-h", "-U", "-r", "-t"],
        "doas" => vec!["-u", "-C"],
        "env" => vec!["-u", "-C", "--unset", "--chdir"],
        "xargs" => vec!["-n", "-P", "-I", "-i", "-d", "-E", "-L", "-l", "-s", "-a"],
        "timeout" => vec!["-s", "-k", "--signal", "--kill-after"],
        "nice" => vec!["-n", "--adjustment"],
        "time" => vec!["-o", "-f", "--output", "--format"],
        "stdbuf" => vec!["-i", "-o", "-e", "--input", "--output", "--error"],
        "watch" => vec!["-n", "--interval"],
        "flock" => vec!["-w", "-E", "--timeout", "--conflict-exit-code"],
        _ => Vec::new(),
    }
}

/// A command name with no quoting, expansion, glob, or grouping character.
fn is_literal_command_name(text: &str) -> bool {
    !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "./+@%,:_-".contains(c))
        && !text.starts_with('-')
        && !RESERVED_WORDS.contains(&text)
}

const SHELL_WRAPPER_NAMES: [&str; 5] = ["bash", "sh", "dash", "zsh", "ksh"];

const INDIRECTION_WRAPPER_NAMES: [&str; 17] = [
    "sudo",
    "env",
    "xargs",
    "time",
    "nohup",
    "timeout",
    "nice",
    "parallel",
    "rust-parallel",
    "rush",
    "doas",
    "setsid",
    "stdbuf",
    "watch",
    "flock",
    "command",
    "builtin",
];

const LEADING_OPERAND_WRAPPERS: [&str; 2] = ["timeout", "flock"];

const EXEC_TERMINATORS: [&str; 2] = [";", "+"];

const RESERVED_WORDS: [&str; 22] = [
    "!", "{", "}", "[[", "]]", "case", "coproc", "do", "done", "elif", "else", "esac", "fi", "for",
    "function", "if", "in", "select", "then", "time", "until", "while",
];

/// Build the words of a `command` node, reading each argument node once.
///
/// The list starts at the command name, so `words[0]` is the wrapper's own name
/// for classification; only an env-var prefix and a hosted redirect are left out.
pub fn command_words(node: tree_sitter::Node<'_>, source: &str, shell: &Shell) -> Vec<CommandWord> {
    let mut words = Vec::new();
    for child in super::text::children(node) {
        if !child.is_named() || child.kind() == "variable_assignment" {
            continue;
        }
        if super::redirect::is_redirect(child) {
            continue;
        }
        let word = super::text::word_of(child, source, shell);
        words.push(CommandWord::from_word(
            word,
            raw(child, source).to_string(),
            child.start_byte(),
        ));
    }
    // Offsets are relative to the unit text, which begins at the first word.
    if let Some(origin) = words.first().map(|word| word.offset) {
        for word in &mut words {
            word.offset -= origin;
        }
    }
    words
}
