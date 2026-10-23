//! Reading argument nodes as the shell expands them.
//!
//! The node-type vocabulary, the string the program receives after quote removal,
//! and whether that string is knowable at all.

use tree_sitter::Node;

/// Node types whose text content is never a command argument, so no path
/// candidate is ever read from it. The subtree may still *host* an execution.
pub const SKIP_SUBTREE_TYPES: [&str; 3] = ["heredoc_body", "heredoc_end", "comment"];

/// Node types that represent argument values in the AST.
pub const ARG_NODE_TYPES: [&str; 4] = ["word", "concatenation", "string", "raw_string"];

/// The children of a `command` node that supply no operand text of their own:
/// its head word, and any env-var prefix assignment.
pub const COMMAND_PREFIX_TYPES: [&str; 2] = ["command_name", "variable_assignment"];

/// The shell state a word's expansion is resolved against.
#[derive(Clone, Debug)]
pub struct Shell {
    /// Where a bare `$HOME` points. A program that rebinds `HOME` is not
    /// modelled; such tokens cannot establish a resolved path.
    pub home: String,
    pub pwd: String,
}

/// One argument as the program receives it, and whether that is knowable.
#[derive(Clone, Debug)]
pub struct Word {
    /// The string the shell passes after quote removal.
    pub value: String,
    /// True when the value may differ from what the program receives.
    pub computed: bool,
    /// True when the program may receive this argument, or a word split from
    /// it, beginning with `-`.
    pub may_lead_with_dash: bool,
}

impl Word {
    /// The word's source text, for wrapper unwrapping and slicing.
    pub fn text(&self) -> &str {
        &self.value
    }
}

/// Read an argument node into the word the program receives.
pub fn word_of(node: Node<'_>, source: &str, shell: &Shell) -> Word {
    let value = text_of(node, source, shell);
    let computed = is_computed(node, source);
    let may_lead_with_dash = if computed {
        true
    } else {
        value.starts_with('-')
    };
    Word {
        value,
        computed,
        may_lead_with_dash,
    }
}

/// Whether an argument node's value is decided at run time.
pub fn is_computed(node: Node<'_>, source: &str) -> bool {
    if matches!(
        node.kind(),
        "command_substitution" | "process_substitution" | "arithmetic_expansion"
    ) {
        return true;
    }
    if matches!(node.kind(), "simple_expansion" | "expansion") {
        return referenced_name(node, source).is_none();
    }
    let mut cursor = node.walk();
    node.children(&mut cursor)
        .any(|child| is_computed(child, source))
}

/// Resolve the "shell value" of an argument node - the string the shell would
/// pass to the command after quote removal.
pub fn text_of(node: Node<'_>, source: &str, shell: &Shell) -> String {
    match node.kind() {
        "command_name" => node
            .named_child(0)
            .map(|child| text_of(child, source, shell))
            .unwrap_or_else(|| raw(node, source).to_string()),
        "word" | "string_content" | "number" => raw(node, source).to_string(),
        "raw_string" => {
            let text = raw(node, source);
            if text.len() >= 2 && text.starts_with('\'') && text.ends_with('\'') {
                text[1..text.len() - 1].to_string()
            } else {
                text.to_string()
            }
        }
        "string" => {
            let mut result = String::new();
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                if child.kind() == "\"" {
                    continue;
                }
                result.push_str(&text_of(child, source, shell));
            }
            result
        }
        "simple_expansion" | "expansion" => match referenced_name(node, source).as_deref() {
            Some("HOME") => shell.home.clone(),
            Some("PWD") => shell.pwd.clone(),
            _ => raw(node, source).to_string(),
        },
        "concatenation" => {
            let mut result = String::new();
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                result.push_str(&text_of(child, source, shell));
            }
            result
        }
        _ => raw(node, source).to_string(),
    }
}

/// The name a plain `$NAME` / `${NAME}` reference names, or `None` when the
/// node is not a plain reference or the name is one no proof can resolve.
///
/// Only plain `HOME` and `PWD` references are resolvable; `${NAME:-x}` and
/// every other expansion stay computed.
fn referenced_name(node: Node<'_>, source: &str) -> Option<String> {
    if node.kind() == "expansion" && node.named_child_count() != 1 {
        return None;
    }
    let mut cursor = node.walk();
    let name = node
        .children(&mut cursor)
        .find(|child| child.kind() == "variable_name")
        .or_else(|| {
            let mut cursor = node.walk();
            node.named_children(&mut cursor)
                .find(|child| child.kind() == "variable_name")
        })?
        .utf8_text(source.as_bytes())
        .ok()?
        .to_string();
    matches!(name.as_str(), "HOME" | "PWD").then_some(name)
}

/// The raw source text of a node.
pub fn raw<'a>(node: Node<'_>, source: &'a str) -> &'a str {
    node.utf8_text(source.as_bytes()).unwrap_or("")
}

/// All children of a node, in source order.
pub fn children<'tree>(node: Node<'tree>) -> Vec<Node<'tree>> {
    let mut cursor = node.walk();
    node.children(&mut cursor).collect()
}
