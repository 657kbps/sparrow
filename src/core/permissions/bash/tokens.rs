//! Path-token collection from a parsed bash program.
//!
//! Mirrors pi-permission-system's `src/access-intent/bash/token-collection.ts`:
//! which argument positions name filesystem paths, what direction each position
//! proves, and which leading positionals of a pattern-first command are patterns
//! rather than paths.

use tree_sitter::Node;

use super::effects::{TokenEffect, UNPROVEN_EFFECT, prove_command_effect};
use super::nested::for_each_execution_in;
use super::redirect::redirect_target_index;
use super::text::{
    ARG_NODE_TYPES, COMMAND_PREFIX_TYPES, SKIP_SUBTREE_TYPES, Shell, raw, text_of, word_of,
};

/// What a collected token is, as the collector that produced it established.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenRole {
    /// An operand of unknown path-hood: shape and the existence probe decide.
    Operand,
    /// A redirect's own target, which the syntax proves names a file.
    RedirectDestination,
}

/// A collected path-candidate token paired with the effect its position proved.
#[derive(Clone, Debug)]
pub struct PathToken {
    pub token: String,
    pub effect: TokenEffect,
    pub role: TokenRole,
}

impl PathToken {
    fn operand(token: String, effect: TokenEffect) -> Self {
        Self {
            token,
            effect,
            role: TokenRole::Operand,
        }
    }
}

/// Recursively collect the path-candidate tokens of a node's subtree.
pub fn collect_path_candidate_tokens(
    node: Node<'_>,
    source: &str,
    shell: &Shell,
) -> Vec<PathToken> {
    match node.kind() {
        "command" => collect_command_tokens(node, source, shell),
        "file_redirect" => collect_redirect_tokens(node, source, shell),
        "for_statement" => collect_statement_operand_tokens(node, "after-in", source, shell),
        "case_statement" => collect_statement_operand_tokens(node, "before-in", source, shell),
        kind if super::nested::EXECUTION_HOST_TYPES.contains(&kind) => {
            collect_hosted_execution_tokens(node, source, shell)
        }
        kind if SKIP_SUBTREE_TYPES.contains(&kind) => Vec::new(),
        _ => {
            let mut tokens = Vec::new();
            for child in super::text::children(node) {
                tokens.extend(collect_path_candidate_tokens(child, source, shell));
            }
            tokens
        }
    }
}

/// Collect a command's path tokens, choosing the walker by command name.
pub fn collect_command_tokens(node: Node<'_>, source: &str, shell: &Shell) -> Vec<PathToken> {
    let head = extract_command_word(node, source, shell).unwrap_or_default();
    let args = command_argument_words(node, source, shell);
    let effect = prove_command_effect(&head, &args);
    let command_name = basename(&head);
    match pattern_config(&command_name) {
        Some(config) => collect_pattern_command_tokens(node, &config, effect, source, shell),
        None => {
            let mut tokens = collect_generic_command_tokens(node, effect, source, shell);
            tokens.extend(collect_embedded_option_values(node, effect, source));
            tokens
        }
    }
}

/// Collect a `file_redirect` node's destination tokens.
pub fn collect_redirect_tokens(node: Node<'_>, source: &str, shell: &Shell) -> Vec<PathToken> {
    let target = redirect_target_index(node);
    let mut tokens = Vec::new();
    for (index, child) in super::text::children(node).into_iter().enumerate() {
        if ARG_NODE_TYPES.contains(&child.kind()) {
            let Some(effect) = super::redirect::redirect_effect_for_destination(node, child) else {
                continue;
            };
            let token = text_of(child, source, shell);
            let role = if Some(index) == target && proves_target(effect, child, &token, source) {
                TokenRole::RedirectDestination
            } else {
                TokenRole::Operand
            };
            tokens.push(PathToken {
                token,
                effect,
                role,
            });
        }
        tokens.extend(collect_hosted_execution_tokens(child, source, shell));
    }
    tokens
}

/// Whether a redirect's target is proven to name this literal file.
fn proves_target(effect: TokenEffect, destination: Node<'_>, token: &str, source: &str) -> bool {
    effect.source == super::effects::EffectSource::Syntax
        && !super::text::is_computed(destination, source)
        && !token.is_empty()
}

/// Collect the tokens of every command nested inside `node`'s execution contexts.
fn collect_hosted_execution_tokens(node: Node<'_>, source: &str, shell: &Shell) -> Vec<PathToken> {
    let mut contexts = Vec::new();
    for_each_execution_in(node, &mut |context_node, _| contexts.push(context_node));
    let mut tokens = Vec::new();
    for context in contexts {
        tokens.extend(collect_path_candidate_tokens(context, source, shell));
    }
    tokens
}

/// Which side of a statement's `in` keyword carries its path operands.
fn collect_statement_operand_tokens(
    node: Node<'_>,
    operand_side: &str,
    source: &str,
    shell: &Shell,
) -> Vec<PathToken> {
    let mut tokens = Vec::new();
    let mut seen_in = false;
    for child in super::text::children(node) {
        if !child.is_named() {
            if child.kind() == "in" {
                seen_in = true;
            }
            continue;
        }
        let side = if seen_in { "after-in" } else { "before-in" };
        if side != operand_side || !ARG_NODE_TYPES.contains(&child.kind()) {
            tokens.extend(collect_path_candidate_tokens(child, source, shell));
            continue;
        }
        tokens.push(PathToken::operand(
            text_of(child, source, shell),
            UNPROVEN_EFFECT,
        ));
        tokens.extend(collect_hosted_execution_tokens(child, source, shell));
    }
    tokens
}

/// Collect every argument token from a generic command node.
fn collect_generic_command_tokens(
    node: Node<'_>,
    effect: TokenEffect,
    source: &str,
    shell: &Shell,
) -> Vec<PathToken> {
    let mut tokens = Vec::new();
    let mut seen_command_name = false;
    for child in super::text::children(node) {
        if COMMAND_PREFIX_TYPES.contains(&child.kind()) {
            if child.kind() == "command_name" {
                seen_command_name = true;
            }
            tokens.extend(collect_hosted_execution_tokens(child, source, shell));
            continue;
        }
        if ARG_NODE_TYPES.contains(&child.kind()) {
            tokens.extend(collect_hosted_execution_tokens(child, source, shell));
        }
        if !seen_command_name && ARG_NODE_TYPES.contains(&child.kind()) {
            seen_command_name = true;
            continue;
        }
        if ARG_NODE_TYPES.contains(&child.kind()) {
            tokens.push(PathToken::operand(text_of(child, source, shell), effect));
            continue;
        }
        tokens.extend(collect_path_candidate_tokens(child, source, shell));
    }
    tokens
}

/// The values embedded in a **generic** command's `--opt=value` tokens.
fn collect_embedded_option_values(
    node: Node<'_>,
    effect: TokenEffect,
    source: &str,
) -> Vec<PathToken> {
    let mut values = Vec::new();
    for child in super::text::children(node) {
        if COMMAND_PREFIX_TYPES.contains(&child.kind()) || !ARG_NODE_TYPES.contains(&child.kind()) {
            continue;
        }
        if let Some(value) = embedded_option_value(raw(child, source)) {
            values.push(PathToken::operand(value, effect));
        }
    }
    values
}

/// The value embedded in a `--opt=value` token, when the option takes one.
fn embedded_option_value(text: &str) -> Option<String> {
    let (name, value) = text.split_once('=')?;
    let dashes = name.chars().take_while(|c| *c == '-').count();
    if !(1..=2).contains(&dashes) || name.len() == dashes || value.is_empty() {
        return None;
    }
    if name[dashes..].contains(char::is_whitespace) {
        return None;
    }
    Some(value.to_string())
}

/// The head word of a `command` node, exactly as written.
pub fn extract_command_word(node: Node<'_>, source: &str, shell: &Shell) -> Option<String> {
    super::text::children(node)
        .into_iter()
        .find(|child| child.kind() == "command_name")
        .map(|child| text_of(child, source, shell))
        .filter(|text| !text.is_empty())
}

/// The command name's basename.
pub fn basename(word: &str) -> String {
    word.rsplit('/').next().unwrap_or(word).to_string()
}

/// The command's basename, or `None` when the head word cannot be read.
pub fn extract_command_name(node: Node<'_>, source: &str, shell: &Shell) -> Option<String> {
    extract_command_word(node, source, shell).map(|word| basename(&word))
}

/// The command's own argument words, which the retraction guards read.
fn command_argument_words(node: Node<'_>, source: &str, shell: &Shell) -> Vec<super::text::Word> {
    super::text::children(node)
        .into_iter()
        .filter(|child| {
            !COMMAND_PREFIX_TYPES.contains(&child.kind()) && !super::redirect::is_redirect(*child)
        })
        .map(|child| word_of(child, source, shell))
        .collect()
}

// ── Pattern-first commands ───────────────────────────────────────────────────

/// What a recognized flag's argument is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PatternFlagRole {
    /// Supplies the pattern/script inline.
    Script,
    /// Supplies the pattern/script from a file.
    ScriptFile,
    /// Consumes a value that is neither pattern nor path.
    Value,
    /// Consumes the following argument only when it is empty.
    Suffix,
    /// Recognized, but its arity depends on the implementation.
    UnknownArity,
}

struct PatternCommandConfig {
    flags: Vec<(&'static str, PatternFlagRole)>,
    pattern_positionals: usize,
}

fn pattern_config(name: &str) -> Option<PatternCommandConfig> {
    let config = match name {
        "node" | "bun" => PatternCommandConfig {
            flags: vec![
                ("-e", PatternFlagRole::Script),
                ("--eval", PatternFlagRole::Script),
                ("-p", PatternFlagRole::Script),
                ("--print", PatternFlagRole::Script),
            ],
            pattern_positionals: 0,
        },
        "python" | "python3" => PatternCommandConfig {
            flags: vec![("-c", PatternFlagRole::Script)],
            pattern_positionals: 0,
        },
        "perl" => PatternCommandConfig {
            flags: vec![
                ("-e", PatternFlagRole::Script),
                ("-E", PatternFlagRole::Script),
            ],
            pattern_positionals: 0,
        },
        "ruby" => PatternCommandConfig {
            flags: vec![("-e", PatternFlagRole::Script)],
            pattern_positionals: 0,
        },
        "sed" => PatternCommandConfig {
            flags: vec![
                ("-e", PatternFlagRole::Script),
                ("--expression", PatternFlagRole::Script),
                ("-f", PatternFlagRole::ScriptFile),
                ("--file", PatternFlagRole::ScriptFile),
                ("-i", PatternFlagRole::Suffix),
            ],
            pattern_positionals: 1,
        },
        "awk" | "nawk" => PatternCommandConfig {
            flags: vec![
                ("-e", PatternFlagRole::Script),
                ("-f", PatternFlagRole::ScriptFile),
                ("-F", PatternFlagRole::Value),
                ("-v", PatternFlagRole::Value),
                ("--source", PatternFlagRole::UnknownArity),
                ("--file", PatternFlagRole::UnknownArity),
                ("--field-separator", PatternFlagRole::UnknownArity),
                ("--assign", PatternFlagRole::UnknownArity),
            ],
            pattern_positionals: 1,
        },
        "gawk" => PatternCommandConfig {
            flags: vec![
                ("-e", PatternFlagRole::Script),
                ("-f", PatternFlagRole::ScriptFile),
                ("-F", PatternFlagRole::Value),
                ("-v", PatternFlagRole::Value),
                ("--source", PatternFlagRole::Script),
                ("--file", PatternFlagRole::ScriptFile),
                ("--field-separator", PatternFlagRole::Value),
                ("--assign", PatternFlagRole::Value),
            ],
            pattern_positionals: 1,
        },
        "grep" | "egrep" | "fgrep" => PatternCommandConfig {
            flags: vec![
                ("-e", PatternFlagRole::Script),
                ("--regexp", PatternFlagRole::Script),
                ("-f", PatternFlagRole::ScriptFile),
                ("--file", PatternFlagRole::ScriptFile),
                ("-A", PatternFlagRole::Value),
                ("--after-context", PatternFlagRole::Value),
                ("-B", PatternFlagRole::Value),
                ("--before-context", PatternFlagRole::Value),
                ("-C", PatternFlagRole::Value),
                ("-m", PatternFlagRole::Value),
                ("--max-count", PatternFlagRole::Value),
            ],
            pattern_positionals: 1,
        },
        "rg" => PatternCommandConfig {
            flags: vec![
                ("-e", PatternFlagRole::Script),
                ("--regexp", PatternFlagRole::Script),
                ("-f", PatternFlagRole::ScriptFile),
                ("--file", PatternFlagRole::ScriptFile),
                ("-A", PatternFlagRole::Value),
                ("--after-context", PatternFlagRole::Value),
                ("-B", PatternFlagRole::Value),
                ("--before-context", PatternFlagRole::Value),
                ("-C", PatternFlagRole::Value),
                ("--context", PatternFlagRole::Value),
                ("-m", PatternFlagRole::Value),
                ("--max-count", PatternFlagRole::Value),
                ("-g", PatternFlagRole::Value),
                ("--glob", PatternFlagRole::Value),
                ("-t", PatternFlagRole::Value),
                ("--type", PatternFlagRole::Value),
                ("-T", PatternFlagRole::Value),
                ("--type-not", PatternFlagRole::Value),
                ("-j", PatternFlagRole::Value),
                ("--threads", PatternFlagRole::Value),
                ("-M", PatternFlagRole::Value),
                ("--max-columns", PatternFlagRole::Value),
                ("-r", PatternFlagRole::Value),
                ("--replace", PatternFlagRole::Value),
                ("-E", PatternFlagRole::Value),
                ("--encoding", PatternFlagRole::Value),
            ],
            pattern_positionals: 1,
        },
        "sd" => PatternCommandConfig {
            flags: vec![
                ("-f", PatternFlagRole::Value),
                ("--flags", PatternFlagRole::Value),
                ("-n", PatternFlagRole::Value),
                ("--max-replacements", PatternFlagRole::Value),
            ],
            pattern_positionals: 2,
        },
        _ => return None,
    };
    Some(config)
}

/// A directive telling the walker how to handle one flag word.
enum FlagDirective {
    EndOfFlags,
    RegularFlag,
    ConsumeNext(PatternFlagRole),
    InlineValue(PatternFlagRole, String),
}

fn classify_pattern_command_flag(text: &str, config: &PatternCommandConfig) -> FlagDirective {
    if text == "--" {
        return FlagDirective::EndOfFlags;
    }
    if let Some((_, role)) = config.flags.iter().find(|(flag, _)| *flag == text) {
        return FlagDirective::ConsumeNext(*role);
    }
    if let Some((name, value)) = text.split_once('=')
        && name.starts_with("--")
    {
        return match config.flags.iter().find(|(flag, _)| *flag == name) {
            Some((_, role)) => FlagDirective::InlineValue(*role, value.to_string()),
            None => FlagDirective::RegularFlag,
        };
    }
    if !text.starts_with("--") && text.len() > 2 {
        let short = &text[..2];
        if let Some((_, role)) = config.flags.iter().find(|(flag, _)| *flag == short) {
            return FlagDirective::InlineValue(*role, text[2..].to_string());
        }
    }
    FlagDirective::RegularFlag
}

fn collect_pattern_command_tokens(
    node: Node<'_>,
    config: &PatternCommandConfig,
    effect: TokenEffect,
    source: &str,
    shell: &Shell,
) -> Vec<PathToken> {
    let pattern_positionals = config.pattern_positionals;
    let mut has_explicit_script = false;
    let mut positionals_seen = 0usize;
    let mut pending: Option<PatternFlagRole> = None;
    let mut past_end_of_flags = false;
    let mut tokens = Vec::new();

    for child in super::text::children(node) {
        if COMMAND_PREFIX_TYPES.contains(&child.kind()) {
            tokens.extend(collect_hosted_execution_tokens(child, source, shell));
            continue;
        }
        let is_arg_node = ARG_NODE_TYPES.contains(&child.kind());
        let text = text_of(child, source, shell);

        if is_arg_node {
            tokens.extend(collect_hosted_execution_tokens(child, source, shell));
        }

        if let Some(consumption) = pending.take() {
            if !is_arg_node {
                tokens.extend(collect_path_candidate_tokens(child, source, shell));
                continue;
            }
            let (consumed, token) = discharge_pending(consumption, &text, effect);
            if let Some(token) = token {
                tokens.push(token);
            }
            if consumed {
                continue;
            }
        }

        if !is_arg_node {
            if !super::nested::is_execution_host(child)
                && !has_explicit_script
                && positionals_seen < pattern_positionals
            {
                positionals_seen += 1;
            }
            tokens.extend(collect_path_candidate_tokens(child, source, shell));
            continue;
        }

        if !past_end_of_flags && text.starts_with('-') && text.len() > 1 {
            match classify_pattern_command_flag(&text, config) {
                FlagDirective::EndOfFlags => past_end_of_flags = true,
                FlagDirective::ConsumeNext(role) => {
                    pending = Some(role);
                    if supplies_script(role) {
                        has_explicit_script = true;
                    }
                }
                FlagDirective::InlineValue(role, value) => {
                    if role == PatternFlagRole::ScriptFile {
                        tokens.push(PathToken::operand(value, effect));
                    }
                    if supplies_script(role) {
                        has_explicit_script = true;
                    }
                }
                FlagDirective::RegularFlag => {
                    if let Some(value) = embedded_option_value(&text) {
                        tokens.push(PathToken::operand(value, effect));
                    }
                }
            }
            continue;
        }

        if !has_explicit_script && positionals_seen < pattern_positionals {
            positionals_seen += 1;
        } else {
            tokens.push(PathToken::operand(text.clone(), effect));
        }
        if let Some(value) = embedded_option_value(&text) {
            tokens.push(PathToken::operand(value, effect));
        }
    }
    tokens
}

fn supplies_script(role: PatternFlagRole) -> bool {
    matches!(
        role,
        PatternFlagRole::Script | PatternFlagRole::ScriptFile | PatternFlagRole::UnknownArity
    )
}

fn discharge_pending(
    role: PatternFlagRole,
    text: &str,
    effect: TokenEffect,
) -> (bool, Option<PathToken>) {
    match role {
        PatternFlagRole::ScriptFile => (true, Some(PathToken::operand(text.to_string(), effect))),
        PatternFlagRole::Script | PatternFlagRole::Value => (true, None),
        PatternFlagRole::Suffix => (text.is_empty(), None),
        PatternFlagRole::UnknownArity => (false, None),
    }
}

/// Whether a collected token's proven direction is a read.
#[cfg(test)]
pub fn is_read(effect: TokenEffect) -> bool {
    effect.effect
        == crate::core::permissions::surfaces::AttributedEffect::Proven(
            crate::core::permissions::surfaces::Effect::Read,
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::permissions::bash::test_support::{parse, shell};
    use crate::core::permissions::surfaces::{AttributedEffect, Effect};

    fn tokens(command: &str) -> Vec<PathToken> {
        let tree = parse(command);
        collect_path_candidate_tokens(tree.root_node(), command, &shell())
    }

    #[test]
    fn operands_carry_the_head_words_effect() {
        let read = tokens("cat /etc/shadow");
        assert_eq!(read.len(), 1);
        assert!(is_read(read[0].effect));
        let unknown = tokens("rsync /etc/shadow /tmp/x");
        assert_eq!(unknown[0].effect.effect, AttributedEffect::Unproven);
    }

    #[test]
    fn redirect_destinations_prove_their_direction_and_skip_descriptors() {
        let write = tokens("printf x > out.txt");
        let destination = write
            .iter()
            .find(|token| token.token == "out.txt")
            .expect("destination collected");
        assert_eq!(destination.role, TokenRole::RedirectDestination);
        assert_eq!(
            destination.effect.effect,
            AttributedEffect::Proven(Effect::Write)
        );
        assert!(!write.iter().any(|token| token.token == "1"));
    }

    #[test]
    fn descriptor_duplications_name_no_file() {
        assert!(
            !tokens("printf x 2>&1")
                .iter()
                .any(|token| token.token == "1")
        );
    }

    #[test]
    fn pattern_positionals_are_not_paths() {
        let grep = tokens("grep -rn pattern src/");
        assert_eq!(grep.len(), 1);
        assert_eq!(grep[0].token, "src/");
        let sed = tokens("sed -i 's/a/b/' file.txt");
        assert_eq!(sed.len(), 1);
        assert_eq!(sed[0].token, "file.txt");
        let node = tokens("node build.js /tmp/out");
        assert_eq!(node.len(), 2);
    }

    #[test]
    fn embedded_option_values_are_split_out() {
        let tokens = tokens("tar --directory=/etc -cf out.tar .");
        assert!(tokens.iter().any(|token| token.token == "/etc"));
    }
}
