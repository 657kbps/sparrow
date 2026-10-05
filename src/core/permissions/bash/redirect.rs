//! Reading a redirect node: its operator, its target, and what it proves.
//!
//! Mirrors pi-permission-system's `src/access-intent/bash/redirect-analysis.ts`
//! and the parse-health questions that module asks.

use tree_sitter::Node;

use super::effects::{TokenEffect, UNPROVEN_EFFECT, redirect_destination_effect};
use crate::core::permissions::surfaces::{AttributedEffect, Effect};

/// The redirect node types a `command` or a statement can host.
pub const REDIRECT_NODE_TYPES: [&str; 3] =
    ["file_redirect", "herestring_redirect", "heredoc_redirect"];

/// Destination node types that name a file descriptor rather than a file.
const DESCRIPTOR_NODE_TYPES: [&str; 2] = ["file_descriptor", "number"];

/// Operators that close a descriptor, naming no file.
const CLOSE_OPERATORS: [&str; 2] = [">&>-", "<&-"];

/// Whether tree-sitter failed to resolve the syntax at `node`.
///
/// Error recovery may strand a discarded operator ahead of the redirect it
/// belonged to, so the immediate predecessor is consulted too. A caller asks
/// this rather than reading the parse's own health, so the widening lives in
/// one place.
pub fn parse_unresolved_at(node: Node<'_>) -> bool {
    node.has_error()
        || node
            .prev_sibling()
            .is_some_and(|sibling| sibling.has_error())
}

/// Whether tree-sitter failed to resolve the syntax anywhere within `node`.
pub fn parse_unresolved_within(node: Node<'_>) -> bool {
    node.has_error()
}

/// Whether a redirect node is one of the redirect types.
pub fn is_redirect(node: Node<'_>) -> bool {
    REDIRECT_NODE_TYPES.contains(&node.kind())
}

/// A destination that names a file descriptor rather than a file.
pub fn is_descriptor(node: Node<'_>) -> bool {
    DESCRIPTOR_NODE_TYPES.contains(&node.kind())
}

/// The index of a redirect's operator, its only unnamed child.
pub fn redirect_operator_index(redirect: Node<'_>) -> Option<usize> {
    (0..redirect.child_count())
        .find(|index| {
            redirect
                .child(*index)
                .is_some_and(|child| !child.is_named())
        })
        .map(|index| index as usize)
}

/// The redirect operator of a redirect node.
pub fn redirect_operator(redirect: Node<'_>) -> String {
    redirect_operator_index(redirect)
        .and_then(|index| redirect.child(index as u32))
        .map(|child| child.kind().to_string())
        .unwrap_or_default()
}

/// The child index of the node a redirect reads or writes, or `None` when it
/// names none (nothing follows the operator, or the operator closes a descriptor).
pub fn redirect_target_index(redirect: Node<'_>) -> Option<usize> {
    let operator = redirect_operator_index(redirect)?;
    if CLOSE_OPERATORS.contains(&redirect.child(operator as u32)?.kind()) {
        return None;
    }
    named_child_index_after(redirect, operator)
}

fn named_child_index_after(node: Node<'_>, after: usize) -> Option<usize> {
    (((after + 1) as u32)..node.child_count())
        .find(|index| node.child(*index).is_some_and(|child| child.is_named()))
        .map(|index| index as usize)
}

/// The effect `redirect` proves for `destination`, or `None` when the redirect
/// names no file and no token should be collected.
///
/// A redirect the parse could not resolve proves nothing - the fail-closed base
/// case - because the operator that survived error recovery is not evidence of
/// what the shell will do.
pub fn redirect_effect_for_destination(
    redirect: Node<'_>,
    destination: Node<'_>,
) -> Option<TokenEffect> {
    let proven =
        redirect_destination_effect(&redirect_operator(redirect), is_descriptor(destination));
    let proven = proven?;
    if parse_unresolved_at(redirect) {
        return Some(UNPROVEN_EFFECT);
    }
    Some(proven)
}

/// True unless `redirect` provably only reads - the fail-closed question the
/// wrapper floor exemption asks.
///
/// A destination this module cannot resolve counts as a write here, because the
/// caller is deciding whether to remove a guard.
pub fn redirect_may_write_file(redirect: Node<'_>) -> bool {
    if parse_unresolved_at(redirect) {
        return true;
    }
    for index in 0..redirect.child_count() {
        let Some(child) = redirect.child(index) else {
            continue;
        };
        if !child.is_named() || is_descriptor(child) {
            continue;
        }
        let effect = redirect_effect_for_destination(redirect, child);
        if effect.is_none_or(|effect| effect.effect != AttributedEffect::Proven(Effect::Read)) {
            return true;
        }
    }
    false
}
