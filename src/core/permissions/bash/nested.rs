//! The nested execution contexts a shell program really runs.
//!
//! Mirrors pi-permission-system's `src/access-intent/bash/nested-execution.ts`.
//! One vocabulary is shared by the command surface and the path surface so the
//! two cannot disagree about what counts as a nested execution.

use tree_sitter::Node;

use crate::core::permissions::rule::BashContext;

/// Node types whose interior commands really execute when the shell runs the
/// program. Subshells are deliberately absent: a subshell is also a command
/// unit in its own right, so the enumerator emits it whole and descends it
/// separately.
pub const NESTED_EXECUTION_CONTEXTS: [(&str, BashContext); 2] = [
    ("command_substitution", BashContext::CommandSubstitution),
    ("process_substitution", BashContext::ProcessSubstitution),
];

/// Node types that are neither commands nor argument values themselves, but
/// whose subtree can host a nested execution that really runs.
pub const EXECUTION_HOST_TYPES: [&str; 4] = [
    "file_redirect",
    "heredoc_redirect",
    "herestring_redirect",
    "heredoc_body",
];

pub fn is_execution_host(node: Node<'_>) -> bool {
    EXECUTION_HOST_TYPES.contains(&node.kind())
}

fn context_of(node: Node<'_>) -> Option<BashContext> {
    NESTED_EXECUTION_CONTEXTS
        .iter()
        .find(|(kind, _)| *kind == node.kind())
        .map(|(_, context)| *context)
}

/// Visit every execution context `node` *is or contains*, in source order.
pub fn for_each_execution_in<'tree>(
    node: Node<'tree>,
    visit: &mut impl FnMut(Node<'tree>, BashContext),
) {
    if let Some(context) = context_of(node) {
        visit(node, context);
    } else {
        for_each_nested_execution(node, visit);
    }
}

/// Visit every nested execution context in `node`'s subtree, in source order.
///
/// The walk does not descend *past* a context it finds: the visitor receives
/// the context node itself and decides how to treat its interior.
pub fn for_each_nested_execution<'tree>(
    node: Node<'tree>,
    visit: &mut impl FnMut(Node<'tree>, BashContext),
) {
    for child in super::text::children(node) {
        if let Some(context) = context_of(child) {
            visit(child, context);
        } else {
            for_each_nested_execution(child, visit);
        }
    }
}
