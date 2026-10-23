//! Command-unit enumeration: the bash command-pattern surface's view of a
//! parsed program.
//!
//! Every `command` node is emitted whole, nested executions are emitted *in
//! addition* to their enclosing command (never-weaker), and a unit the parser
//! could not resolve is marked so its decision can be floored to `ask`.

use tree_sitter::Node;

use crate::core::permissions::rule::{BashContext, Floor};

use super::redirect::{REDIRECT_NODE_TYPES, parse_unresolved_within};
use super::text::{Shell, raw};
use super::wrappers::{
    CommandWord, WrapperKind, classify_wrapper_words, command_words, executed_unit_of,
    floor_exemption_of, is_command_query_words,
};

/// One command-pattern unit of a parsed bash program.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BashCommand {
    pub text: String,
    pub context: Option<BashContext>,
    pub wrapper_kind: Option<WrapperKind>,
    pub query_only: bool,
    pub executed_unit: Option<String>,
    pub floor_exemption: Option<Floor>,
    pub parse_unresolved: bool,
    pub salvaged: bool,
    pub spellings: Vec<String>,
}

impl BashCommand {
    fn bare(text: String, scope: &UnitScope) -> Self {
        Self {
            text,
            context: scope.context,
            wrapper_kind: None,
            query_only: false,
            executed_unit: None,
            floor_exemption: None,
            parse_unresolved: scope.parse_unresolved,
            salvaged: scope.salvaged,
            spellings: Vec::new(),
        }
    }
}

/// What the statement enclosing a command unit establishes about it.
#[derive(Clone)]
struct UnitScope {
    context: Option<BashContext>,
    /// True when the enclosing statement redirects output into a real file,
    /// which withholds the floor exemption from any wrapper unit beneath it.
    writes_via_redirect: bool,
    /// True when the enclosing statement holds a region the parser could not
    /// resolve, so nothing beneath it is evidence of what runs.
    parse_unresolved: bool,
    /// True when the walk started from a recovered region rather than the
    /// primary parse tree.
    salvaged: bool,
    shell: Shell,
}

fn top_level_scope(shell: &Shell) -> UnitScope {
    UnitScope {
        context: None,
        writes_via_redirect: false,
        parse_unresolved: false,
        salvaged: false,
        shell: shell.clone(),
    }
}

fn salvaged_scope(shell: &Shell) -> UnitScope {
    UnitScope {
        parse_unresolved: true,
        salvaged: true,
        ..top_level_scope(shell)
    }
}

/// Container node types descended into with the enclosing scope unchanged.
const COMMAND_ENUM_DESCEND: [&str; 3] = ["program", "list", "pipeline"];

/// Compound statements: emitted whole, then descended for their statements.
const COMPOUND_STATEMENT_TYPES: [&str; 8] = [
    "if_statement",
    "while_statement",
    "for_statement",
    "c_style_for_statement",
    "case_statement",
    "function_definition",
    "compound_statement",
    "negated_command",
];

/// Syntactic groupings inside a compound statement: descended, never emitted.
const STATEMENT_GROUP_TYPES: [&str; 4] = ["do_group", "case_item", "elif_clause", "else_clause"];

/// Named node types abandoned during command enumeration.
const COMMAND_ENUM_SKIP: [&str; 2] = ["comment", "heredoc_end"];

/// Every node type the enumerator recognizes as a statement.
const STATEMENT_TYPES: [&str; 18] = [
    "command",
    "redirected_statement",
    "subshell",
    "declaration_command",
    "variable_assignment",
    "test_command",
    "unset_command",
    "ERROR",
    "program",
    "list",
    "pipeline",
    "if_statement",
    "while_statement",
    "for_statement",
    "c_style_for_statement",
    "case_statement",
    "function_definition",
    "compound_statement",
];

/// Enumerate the command units of a bash program, in source order.
pub fn collect_commands(root: Node<'_>, source: &str, shell: &Shell) -> Vec<BashCommand> {
    let mut out = Vec::new();
    collect_commands_into(root, &top_level_scope(shell), source, &mut out);
    out
}

/// Enumerate the command units of a region the primary parse could not resolve
/// but which re-parses cleanly on its own.
pub fn collect_salvaged_commands(root: Node<'_>, source: &str, shell: &Shell) -> Vec<BashCommand> {
    let mut out = Vec::new();
    collect_commands_into(root, &salvaged_scope(shell), source, &mut out);
    out
}

fn collect_commands_into(
    node: Node<'_>,
    inherited: &UnitScope,
    source: &str,
    out: &mut Vec<BashCommand>,
) {
    if !node.is_named() || COMMAND_ENUM_SKIP.contains(&node.kind()) {
        return;
    }
    let scope = unresolved_scope(node, inherited);

    if node.kind() == "command" {
        out.push(make_command_unit(node, &scope, source));
        collect_hosted_commands(node, &scope, source, out);
        return;
    }
    if node.kind() == "redirected_statement" {
        let scope = redirected_scope(node, &scope);
        descend_command_children(node, &scope, source, out);
        return;
    }
    if super::nested::is_execution_host(node) {
        collect_hosted_commands(node, &scope, source, out);
        return;
    }
    if node.kind() == "subshell" {
        out.push(BashCommand::bare(raw(node, source).to_string(), &scope));
        let nested = UnitScope {
            context: Some(BashContext::Subshell),
            ..scope.clone()
        };
        descend_command_children(node, &nested, source, out);
        return;
    }
    if COMMAND_ENUM_DESCEND.contains(&node.kind()) {
        descend_command_children(node, &scope, source, out);
        return;
    }
    if COMPOUND_STATEMENT_TYPES.contains(&node.kind()) {
        out.push(BashCommand::bare(raw(node, source).to_string(), &scope));
        descend_statement_children(node, &scope, source, out);
        return;
    }
    if STATEMENT_GROUP_TYPES.contains(&node.kind()) {
        descend_statement_children(node, &scope, source, out);
        return;
    }
    if node.kind() == "ERROR" {
        // Error recovery *invents* structure, so the node types inside an ERROR
        // subtree are not evidence that anything runs.
        out.push(BashCommand::bare(raw(node, source).to_string(), &scope));
        return;
    }
    out.push(BashCommand::bare(raw(node, source).to_string(), &scope));
    collect_hosted_commands(node, &scope, source, out);
}

/// The scope a node's own subtree establishes, marking it unresolved when
/// tree-sitter could not parse a region within it.
fn unresolved_scope(node: Node<'_>, scope: &UnitScope) -> UnitScope {
    if scope.parse_unresolved || COMMAND_ENUM_DESCEND.contains(&node.kind()) {
        return scope.clone();
    }
    if parse_unresolved_within(node) {
        let mut scope = scope.clone();
        scope.parse_unresolved = true;
        return scope;
    }
    scope.clone()
}

/// The scope a node's own children run under: the enclosing one, plus a write
/// unless every redirect among its children provably only reads.
fn redirected_scope(node: Node<'_>, scope: &UnitScope) -> UnitScope {
    if scope.writes_via_redirect {
        return scope.clone();
    }
    for child in super::text::children(node) {
        if child.kind() != "file_redirect" {
            continue;
        }
        if super::redirect::redirect_may_write_file(child) {
            let mut scope = scope.clone();
            scope.writes_via_redirect = true;
            return scope;
        }
    }
    scope.clone()
}

fn make_command_unit(node: Node<'_>, scope: &UnitScope, source: &str) -> BashCommand {
    let (text, words) = read_command_unit(node, scope, source);
    let mut command = BashCommand::bare(text.clone(), scope);
    command.wrapper_kind = classify_wrapper_words(&words);
    command.query_only = is_command_query_words(&words);
    command.executed_unit = executed_unit_of(&text, &words);
    command.floor_exemption =
        floor_exemption_of(&words, redirected_scope(node, scope).writes_via_redirect);
    if let Some(spelling) = spell_home_at_start(&text, &scope.shell) {
        command.spellings = vec![spelling];
    }
    command
}

/// The unit text a bash rule is matched against: from the first word to the
/// last, leaving out an env-var prefix and any hosted redirect.
fn read_command_unit(
    node: Node<'_>,
    scope: &UnitScope,
    source: &str,
) -> (String, Vec<CommandWord>) {
    let nodes = command_word_nodes(node);
    if nodes.is_empty() {
        return (raw(node, source).to_string(), Vec::new());
    }
    let all = command_words(node, source, &scope.shell);
    let redirects = hosted_redirects(node);
    let mut text = String::new();
    let mut words = Vec::new();
    let mut previous: Option<Node<'_>> = None;
    for (index, word) in nodes.iter().enumerate() {
        if let Some(previous) = previous {
            text.push_str(&gap_between(previous, *word, &redirects, source));
        }
        if let Some(command_word) = all.get(index) {
            let mut command_word = command_word.clone();
            command_word.offset = text.len();
            words.push(command_word);
        }
        text.push_str(raw(*word, source));
        previous = Some(*word);
    }
    if words.is_empty() {
        // A pure assignment runs no command and has no words.
        let words = vec![CommandWord {
            value: text.clone(),
            computed: false,
            may_lead_with_dash: false,
            text: text.clone(),
            offset: 0,
        }];
        return (text, words);
    }
    (text, words)
}

/// The text that joins two consecutive words of a unit: the command's own
/// source between them, or one space where a hosted redirect sat there.
fn gap_between(before: Node<'_>, after: Node<'_>, redirects: &[Node<'_>], source: &str) -> String {
    if redirects.iter().any(|redirect| {
        redirect.start_byte() >= before.end_byte() && redirect.start_byte() < after.start_byte()
    }) {
        return " ".to_string();
    }
    source
        .get(before.end_byte()..after.start_byte())
        .unwrap_or_default()
        .to_string()
}

/// The nodes a command unit reports words for: every named child except an
/// env-var prefix assignment and a hosted redirect. The command name is a word
/// of the unit, so the unit text starts where the program's words start.
fn command_word_nodes(node: Node<'_>) -> Vec<Node<'_>> {
    super::text::children(node)
        .into_iter()
        .filter(|child| {
            child.kind() != "variable_assignment" && !REDIRECT_NODE_TYPES.contains(&child.kind())
        })
        .collect()
}

fn hosted_redirects(node: Node<'_>) -> Vec<Node<'_>> {
    super::text::children(node)
        .into_iter()
        .filter(|child| REDIRECT_NODE_TYPES.contains(&child.kind()))
        .collect()
}

fn descend_command_children(
    node: Node<'_>,
    scope: &UnitScope,
    source: &str,
    out: &mut Vec<BashCommand>,
) {
    for child in super::text::children(node) {
        collect_commands_into(child, scope, source, out);
    }
}

/// Descend a compound statement's children, enumerating only the ones that are
/// themselves statements.
fn descend_statement_children(
    node: Node<'_>,
    scope: &UnitScope,
    source: &str,
    out: &mut Vec<BashCommand>,
) {
    for child in super::text::children(node) {
        if STATEMENT_TYPES.contains(&child.kind()) {
            collect_commands_into(child, scope, source, out);
        } else {
            collect_hosted_commands(child, scope, source, out);
        }
    }
}

/// Enumerate the commands of every nested execution context in a subtree, each
/// tagged with the context it was found in.
fn collect_hosted_commands(
    node: Node<'_>,
    scope: &UnitScope,
    source: &str,
    out: &mut Vec<BashCommand>,
) {
    let mut contexts = Vec::new();
    super::nested::for_each_execution_in(node, &mut |context_node, context| {
        contexts.push((context_node, context));
    });
    for (context_node, context) in contexts {
        // A nested execution starts fresh: an enclosing statement's redirect is
        // that statement's, not the substitution's.
        let nested = UnitScope {
            context: Some(context),
            writes_via_redirect: false,
            parse_unresolved: false,
            salvaged: scope.salvaged,
            shell: scope.shell.clone(),
        };
        descend_command_children(context_node, &nested, source, out);
    }
}

/// A command unit's text with a leading home prefix spelled out, when the shell
/// expands it.
fn spell_home_at_start(text: &str, shell: &Shell) -> Option<String> {
    for prefix in ["~/", "$HOME/", "${HOME}/"] {
        if let Some(rest) = text.strip_prefix(prefix) {
            return Some(format!("{}/{rest}", shell.home));
        }
    }
    match text {
        "~" | "$HOME" | "${HOME}" => Some(shell.home.clone()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::permissions::bash::test_support::{parse, shell};

    fn texts(commands: &[BashCommand]) -> Vec<String> {
        commands.iter().map(|c| c.text.clone()).collect()
    }

    #[test]
    fn chains_split_into_units_and_quotes_do_not() {
        let shell = shell();
        let tree = parse("cd /p && npm i x");
        let units = collect_commands(tree.root_node(), "cd /p && npm i x", &shell);
        assert_eq!(texts(&units), vec!["cd /p", "npm i x"]);
        let tree = parse("echo 'a && b'");
        let units = collect_commands(tree.root_node(), "echo 'a && b'", &shell);
        assert_eq!(texts(&units), vec!["echo 'a && b'"]);
    }

    #[test]
    fn nested_executions_are_enumerated_in_addition_to_their_host() {
        let shell = shell();
        for (command, expected) in [
            (
                "echo $(rm -rf foo)",
                vec!["echo $(rm -rf foo)", "rm -rf foo"],
            ),
            ("( rm -rf foo )", vec!["( rm -rf foo )", "rm -rf foo"]),
            (
                "diff <(cat /etc/shadow)",
                vec!["diff <(cat /etc/shadow)", "cat /etc/shadow"],
            ),
        ] {
            let tree = parse(command);
            let units = collect_commands(tree.root_node(), command, &shell);
            assert_eq!(texts(&units), expected, "{command}");
        }
        let command = "echo $(rm -rf foo)";
        let tree = parse(command);
        let units = collect_commands(tree.root_node(), command, &shell);
        assert_eq!(units[1].context, Some(BashContext::CommandSubstitution));
    }

    #[test]
    fn redirects_and_env_prefixes_are_left_out_of_the_unit_text() {
        let shell = shell();
        let command = "AWS_PROFILE=prod aws s3 ls 2>/dev/null";
        let tree = parse(command);
        let units = collect_commands(tree.root_node(), command, &shell);
        assert_eq!(texts(&units), vec!["aws s3 ls"]);
    }

    #[test]
    fn command_lookup_modes_are_not_execution_wrappers() {
        let shell = shell();
        for command in [
            "command -v cargo",
            "command -V rm",
            "command -pv cargo",
            "command -p -v -- cargo",
            "command '-v' cargo",
            "'command' -v cargo",
            "\"command\" -v cargo",
            "com\"mand\" -v cargo",
            "command -v \"$tool\"",
        ] {
            let tree = parse(command);
            let units = collect_commands(tree.root_node(), command, &shell);
            assert!(units[0].query_only, "{command}: {units:?}");
            assert_eq!(units[0].wrapper_kind, None, "{command}");
            assert_eq!(units[0].executed_unit, None, "{command}");
            assert_eq!(units[0].floor_exemption, None, "{command}");
        }
        for command in [
            "command cargo -v",
            "command -- -v cargo",
            "command -p cargo",
            "command \"$flags\" cargo",
            "$cmd -v cargo",
            "/tmp/command -v cargo",
            "\"'command'\" -v cargo",
        ] {
            let tree = parse(command);
            let units = collect_commands(tree.root_node(), command, &shell);
            assert!(!units[0].query_only, "{command}: {units:?}");
        }
    }

    #[test]
    fn wrappers_are_tagged_and_unresolved_regions_are_marked() {
        let shell = shell();
        for (command, kind) in [
            ("bash -c 'rm -rf x'", WrapperKind::OpaquePayload),
            ("eval 'rm -rf x'", WrapperKind::OpaquePayload),
            ("sudo rm -rf x", WrapperKind::Indirection),
            ("nohup rm -rf x", WrapperKind::Indirection),
            ("xargs grep -l foo", WrapperKind::Indirection),
        ] {
            let tree = parse(command);
            let units = collect_commands(tree.root_node(), command, &shell);
            assert_eq!(units.first().unwrap().wrapper_kind, Some(kind), "{command}");
        }
        let command = "cat <> rw.txt";
        let tree = parse(command);
        let units = collect_commands(tree.root_node(), command, &shell);
        assert!(units.iter().any(|unit| unit.parse_unresolved), "{command}");
    }
}
