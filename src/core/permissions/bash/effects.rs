//! What a command word or redirect operator proves about a path's direction.
//!
//! A fixed roster of structurally read-only commands, the option guards
//! that withdraw a guarded word's claim,
//! and the redirect operator table.

use super::text::Word;
use crate::core::permissions::surfaces::{AttributedEffect, Effect};

/// What established an attribution - the blame fact a decision log records.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EffectSource {
    /// A redirect operator proved it.
    Syntax,
    /// The command word is in the pure-reader core.
    Core,
    /// A guarded word's claim was withdrawn by one of its arguments.
    Retracted,
    /// Nobody proved anything.
    Unproven,
}

/// A path token's attributed effect, paired with what established it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TokenEffect {
    pub effect: AttributedEffect,
    pub source: EffectSource,
}

/// The fail-closed base case: no proof, and nothing to blame for its absence.
pub const UNPROVEN_EFFECT: TokenEffect = TokenEffect {
    effect: AttributedEffect::Unproven,
    source: EffectSource::Unproven,
};

const CORE_READ: TokenEffect = TokenEffect {
    effect: AttributedEffect::Proven(Effect::Read),
    source: EffectSource::Core,
};

const RETRACTED: TokenEffect = TokenEffect {
    effect: AttributedEffect::Unproven,
    source: EffectSource::Retracted,
};

/// A redirect destination the operator proves the shell reads.
pub const SYNTAX_READ: TokenEffect = TokenEffect {
    effect: AttributedEffect::Proven(Effect::Read),
    source: EffectSource::Syntax,
};

/// A redirect destination the operator proves the shell writes.
pub const SYNTAX_WRITE: TokenEffect = TokenEffect {
    effect: AttributedEffect::Proven(Effect::Write),
    source: EffectSource::Syntax,
};

/// Combine two attributions of the same resolved path.
///
/// Agreement keeps the effect and prefers whichever source has something to
/// blame; disagreement falls to `unproven`, which consults both directions.
pub fn merge_effects(a: TokenEffect, b: TokenEffect) -> TokenEffect {
    if a.effect != b.effect {
        return UNPROVEN_EFFECT;
    }
    if a.source == EffectSource::Unproven {
        b
    } else {
        a
    }
}

/// The pure-reader core: command words that are read-only for any arguments, in
/// any implementation.
const PURE_READER_CORE: [&str; 24] = [
    "cat", "head", "tail", "wc", "grep", "egrep", "fgrep", "rg", "diff", "ls", "stat", "pwd",
    "basename", "dirname", "realpath", "echo", "which", "cd", "find", "fd", "sort", "sed", "awk",
    "gawk",
];

/// `command -v` / `-V` query command names; they never execute their operands.
/// Only literal, recognized option prefixes establish that mode. In particular,
/// `command -- -v tool` and `command tool -v` are execution, not lookup.
pub fn is_command_query(head_word: &str, args: &[Word]) -> bool {
    if head_word != "command" {
        return false;
    }
    let mut query = false;
    for arg in args {
        let text = arg.text();
        if arg.computed || text == "--" || text == "-" || !text.starts_with('-') {
            return query;
        }
        let Some(flags) = text.strip_prefix('-').filter(|flags| !flags.is_empty()) else {
            return false;
        };
        for flag in flags.chars() {
            match flag {
                'v' | 'V' => query = true,
                'p' => {}
                _ => return false,
            }
        }
    }
    query
}

/// The effect a command's head word proves for the path tokens it owns.
pub fn prove_command_effect(head_word: &str, args: &[Word]) -> TokenEffect {
    if is_command_query(head_word, args) {
        return CORE_READ;
    }
    if !is_bare_core_word(head_word) || !PURE_READER_CORE.contains(&head_word) {
        return UNPROVEN_EFFECT;
    }
    if withdraws_claim(head_word, args) {
        return RETRACTED;
    }
    CORE_READ
}

/// Whether the head word is a bare command name: `./grep` and `/tmp/evil/grep`
/// name programs the core's audit never saw.
fn is_bare_core_word(head_word: &str) -> bool {
    !head_word.contains('/') && !head_word.contains('\\')
}

fn withdraws_claim(head_word: &str, args: &[Word]) -> bool {
    match head_word {
        "find" => args.iter().any(|word| {
            matches!(
                word.text(),
                "-exec" | "-execdir" | "-ok" | "-okdir" | "-delete" | "-fprint" | "-fprint0"
                    | "-fprintf" | "-fls"
            ) || (word.computed && word.may_lead_with_dash)
        }),
        "fd" => args.iter().any(|word| {
            matches!(word.text(), "--exec" | "--exec-batch")
                || matches!(short_cluster(word), Some(cluster) if cluster.contains('x') || cluster.contains('X'))
        }),
        "sort" => args.iter().any(|word| {
            matches!(short_cluster(word), Some(cluster) if cluster.contains('o'))
                || matches!(long_option_name(word.text()), Some(name) if "--output".starts_with(name))
        }),
        "sed" => sed_withdraws_read_claim(args),
        "awk" | "gawk" => awk_withdraws_read_claim(args),
        _ => false,
    }
}

/// The letters of a single-dash option cluster, scanning past an attached value.
fn short_cluster(word: &Word) -> Option<&str> {
    let text = word.text();
    if !text.starts_with('-') || text.starts_with("--") || text.len() < 2 {
        return None;
    }
    Some(&text[1..])
}

/// A long option's name, taken before the first `=`.
fn long_option_name(text: &str) -> Option<&str> {
    let name = text.split('=').next()?;
    (name.starts_with("--") && name.len() > 2).then_some(name)
}

// ── sed ──────────────────────────────────────────────────────────────────────

/// Short options that take no argument and cannot write.
const SED_FLAG_LETTERS: [char; 6] = ['n', 'E', 'r', 's', 'u', 'z'];

/// Long options that take no argument and cannot write, matched exactly. An
/// abbreviation is deliberately absent, so it withdraws.
const SED_FLAG_WORDS: [&str; 9] = [
    "--quiet",
    "--silent",
    "--regexp-extended",
    "--separate",
    "--unbuffered",
    "--null-data",
    "--posix",
    "--debug",
    "--sandbox",
];

/// The commands a script may be made of without writing a file or running one.
const READ_ONLY_SED_COMMANDS: [char; 17] = [
    'p', 'P', 'd', 'D', 'n', 'N', 'g', 'G', 'h', 'H', 'x', '=', 'z', 'F', 'l', 'q', 'Q',
];

/// `sed` withdraws its read claim unless every script it is handed is provably
/// read-only: a computed word could spell `-i`, and an unrecognized command or
/// an `s///w` flag writes a file.
fn sed_withdraws_read_claim(args: &[Word]) -> bool {
    if args.iter().any(|word| word.computed) {
        return true;
    }
    let values: Vec<&str> = args.iter().map(Word::text).collect();
    let Some(scripts) = sed_scripts(&values) else {
        return true;
    };
    if scripts.is_empty() {
        return true;
    }
    scripts.iter().any(|script| !read_only_sed_script(script))
}

/// Every script a `sed` argument list carries, or `None` when the list is not
/// one the allowlist proves.
fn sed_scripts(values: &[&str]) -> Option<Vec<String>> {
    let mut scripts = Vec::new();
    let mut first_positional: Option<&str> = None;
    let mut options_ended = false;
    let mut index = 0;
    while index < values.len() {
        let value = values[index];
        if options_ended || !is_option_word(value) {
            first_positional.get_or_insert(value);
            index += 1;
            continue;
        }
        if value == "--" {
            options_ended = true;
            index += 1;
            continue;
        }
        if SED_FLAG_WORDS.contains(&value) {
            index += 1;
            continue;
        }
        let (script, consumes_next) = sed_expression(value, values.get(index + 1).copied())?;
        if let Some(script) = script {
            // An `-e` after a positional is a script to GNU and a file to BSD.
            if first_positional.is_some() {
                return None;
            }
            scripts.push(script);
        }
        index += if consumes_next { 2 } else { 1 };
    }
    if !scripts.is_empty() {
        return Some(scripts);
    }
    first_positional.map(|script| vec![script.to_string()])
}

/// What one option word contributes: a script, and whether it took the next word.
fn sed_expression(value: &str, next: Option<&str>) -> Option<(Option<String>, bool)> {
    if let Some(rest) = value.strip_prefix("--expression=") {
        return Some((Some(rest.to_string()), false));
    }
    if value == "--expression" {
        return next.map(|script| (Some(script.to_string()), true));
    }
    if value.starts_with("--") {
        return None;
    }
    let mut letters = value.chars().skip(1);
    while let Some(letter) = letters.next() {
        if letter == 'e' {
            let attached: String = letters.clone().collect();
            if !attached.is_empty() {
                return Some((Some(attached), false));
            }
            return next.map(|script| (Some(script.to_string()), true));
        }
        if !SED_FLAG_LETTERS.contains(&letter) {
            return None;
        }
    }
    Some((None, false))
}

fn is_option_word(value: &str) -> bool {
    value.starts_with('-') && value != "-"
}

/// An allowlist scan over one script: every command must be one that cannot
/// write a file or run a command, and every `s` must carry only benign flags.
fn read_only_sed_script(script: &str) -> bool {
    let characters: Vec<char> = script.chars().collect();
    let mut index = 0;
    while index < characters.len() {
        let character = characters[index];
        match character {
            ';' | '\n' | ' ' | '\t' | '{' | '}' => {
                index += 1;
            }
            // An address is skipped; anything it may carry is not a command.
            '!' | '0'..='9' | '$' | ',' | '*' | 'I' | 'M' => {
                index += 1;
            }
            '/' => {
                index += 1;
                while index < characters.len() && characters[index] != '/' {
                    index += if characters[index] == '\\' { 2 } else { 1 };
                }
                index += 1;
            }
            's' => {
                let mut fields = 0;
                let mut cursor = index + 1;
                let Some(delimiter) = characters.get(cursor).copied() else {
                    return false;
                };
                while cursor < characters.len() && fields < 3 {
                    if characters[cursor] == '\\' {
                        cursor += 2;
                        continue;
                    }
                    if characters[cursor] == delimiter {
                        fields += 1;
                    }
                    cursor += 1;
                }
                while cursor < characters.len()
                    && matches!(
                        characters[cursor],
                        'g' | 'p' | 'i' | 'I' | 'm' | 'M' | '0'..='9'
                    )
                {
                    cursor += 1;
                }
                index = cursor;
            }
            command if READ_ONLY_SED_COMMANDS.contains(&command) => {
                index += 1;
                if matches!(command, 'l' | 'q' | 'Q') {
                    while index < characters.len() && characters[index].is_ascii_digit() {
                        index += 1;
                    }
                }
            }
            _ => return false,
        }
    }
    true
}

// ── awk ──────────────────────────────────────────────────────────────────────

/// Text whose presence means the program may write a file or run a command:
/// `>` covers `print >` and `>>`, `|` a pipe to or from a command, `system`
/// the function, and `@` gawk's includes and indirect calls.
const AWK_WRITE_CAPABLE_TEXT: [&str; 4] = [">", "|", "system", "@"];

/// Whether an `awk` invocation's arguments withdraw its read claim.
fn awk_withdraws_read_claim(args: &[Word]) -> bool {
    if args.iter().any(|word| word.computed) {
        return true;
    }
    let values: Vec<&str> = args.iter().map(Word::text).collect();
    let Some(program) = awk_program(&values) else {
        return true;
    };
    AWK_WRITE_CAPABLE_TEXT
        .iter()
        .any(|text| program.contains(text))
}

/// The program text an argument list hands `awk`, or `None` when the list
/// cannot be proven to hand it only that.
fn awk_program(values: &[&str]) -> Option<String> {
    let mut program: Option<String> = None;
    let mut options_ended = false;
    let mut index = 0;
    while index < values.len() {
        let value = values[index];
        if options_ended || !is_option_word(value) {
            program.get_or_insert(value.to_string());
            index += 1;
            continue;
        }
        if value == "--" {
            options_ended = true;
            index += 1;
            continue;
        }
        if matches!(value, "-F" | "-v") {
            index += 2;
            continue;
        }
        // `-F:` / `-vn=3`: an allowed option carrying its value in the same word.
        if value.len() > 2 && matches!(&value[..2], "-F" | "-v") {
            index += 1;
            continue;
        }
        return None;
    }
    program
}

// ── Redirect operators ───────────────────────────────────────────────────────

/// The effect a redirect operator proves for its destination, or `None` when
/// the redirect names no file at all.
pub fn redirect_destination_effect(
    operator: &str,
    destination_is_descriptor: bool,
) -> Option<TokenEffect> {
    if matches!(operator, ">&" | "<&") {
        if destination_is_descriptor {
            return None;
        }
        return Some(if operator == ">&" {
            SYNTAX_WRITE
        } else {
            SYNTAX_READ
        });
    }
    if matches!(operator, ">" | ">>" | ">|" | "&>" | "&>>") {
        return Some(SYNTAX_WRITE);
    }
    if matches!(operator, "<" | "<<<") {
        return Some(SYNTAX_READ);
    }
    Some(UNPROVEN_EFFECT)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(value: &str) -> Word {
        Word {
            value: value.to_string(),
            computed: false,
            may_lead_with_dash: value.starts_with('-'),
        }
    }

    #[test]
    fn bare_core_words_prove_a_read_and_guarded_ones_retract() {
        assert_eq!(prove_command_effect("grep", &[]), CORE_READ);
        assert_eq!(prove_command_effect("./grep", &[]), UNPROVEN_EFFECT);
        assert_eq!(prove_command_effect("find", &[word("-delete")]), RETRACTED);
        assert_eq!(prove_command_effect("sort", &[word("-o")]), RETRACTED);
        assert_eq!(
            prove_command_effect("sed", &[word("-i"), word("s/a/b/")]),
            RETRACTED
        );
        assert_eq!(prove_command_effect("sed", &[word("s/a/b/")]), CORE_READ);
        assert_eq!(prove_command_effect("awk", &[word("NR>1")]), RETRACTED);
        assert_eq!(prove_command_effect("echo", &[word("hi")]), CORE_READ);
    }

    #[test]
    fn command_queries_are_read_only_but_execution_and_unknown_flags_are_not() {
        for args in [
            vec![word("-v"), word("cargo")],
            vec![word("-V"), word("rm")],
            vec![word("-p"), word("-v"), word("cargo")],
            vec![word("-pv"), word("cargo")],
            vec![word("-Vp"), word("--"), word("rm")],
            vec![word("-v")],
            vec![
                word("-v"),
                Word {
                    computed: true,
                    ..word("$tool")
                },
            ],
        ] {
            assert!(is_command_query("command", &args), "{args:?}");
            assert_eq!(
                prove_command_effect("command", &args),
                CORE_READ,
                "{args:?}"
            );
            assert!(!is_command_query("./command", &args));
            assert!(!is_command_query("/tmp/command", &args));
        }
        for args in [
            vec![],
            vec![word("cargo")],
            vec![word("cargo"), word("-v")],
            vec![word("--"), word("-v"), word("cargo")],
            vec![word("-p"), word("rm")],
            vec![word("-xv"), word("cargo")],
            vec![
                Word {
                    computed: true,
                    ..word("$flags")
                },
                word("-v"),
                word("cargo"),
            ],
        ] {
            assert!(!is_command_query("command", &args), "{args:?}");
            assert_eq!(
                prove_command_effect("command", &args),
                UNPROVEN_EFFECT,
                "{args:?}"
            );
        }
    }

    #[test]
    fn redirects_prove_write_and_read_and_skip_descriptors() {
        assert_eq!(redirect_destination_effect(">", false), Some(SYNTAX_WRITE));
        assert_eq!(redirect_destination_effect("<", false), Some(SYNTAX_READ));
        assert_eq!(redirect_destination_effect(">&", true), None);
        assert_eq!(redirect_destination_effect(">&", false), Some(SYNTAX_WRITE));
    }

    #[test]
    fn merging_disagreeing_proofs_lands_on_unproven() {
        assert_eq!(merge_effects(SYNTAX_READ, SYNTAX_WRITE), UNPROVEN_EFFECT);
        assert_eq!(merge_effects(SYNTAX_READ, CORE_READ), SYNTAX_READ);
    }
}
