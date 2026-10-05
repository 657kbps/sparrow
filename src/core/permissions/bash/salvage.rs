//! Partial-parse recovery: re-parse the innermost regions the primary parse
//! could not resolve, so a command the grammar dropped is still gated.
//!
//! Mirrors pi-permission-system's `src/access-intent/bash/unresolved-salvage.ts`.
//! Salvaging is purely additive: a caller enumerates the recovered roots *in
//! addition to* the primary one, so the result can only ever be more
//! restrictive.

use tree_sitter::{Node, Tree};

use super::redirect::parse_unresolved_within;

/// Re-parse every region the primary parse could not resolve but which parses
/// cleanly on its own, and return the recovered trees.
pub fn salvaged_roots(root: Node<'_>, source: &str) -> Vec<(String, Tree)> {
    let mut parser = tree_sitter::Parser::new();
    if parser
        .set_language(&tree_sitter_bash::LANGUAGE.into())
        .is_err()
    {
        return Vec::new();
    }
    let mut trees = Vec::new();
    for region in unresolved_regions_within(root, source) {
        let Some(tree) = parser.parse(&region, None) else {
            continue;
        };
        // Error recovery *invents* structure inside an unresolved region, and
        // invented structure does not re-parse. Without this check a region
        // like `<>` salvages a command unit whose text is `">"`.
        if parse_unresolved_within(tree.root_node()) {
            continue;
        }
        trees.push((region.clone(), tree));
    }
    trees
}

/// The innermost nodes beneath `root` whose subtree the parser could not
/// resolve, in source order, as source text.
fn unresolved_regions_within(root: Node<'_>, source: &str) -> Vec<String> {
    let mut found = Vec::new();
    collect_innermost_unresolved(root, root, source, &mut found);
    found
}

fn collect_innermost_unresolved(
    node: Node<'_>,
    root: Node<'_>,
    source: &str,
    found: &mut Vec<String>,
) {
    if !parse_unresolved_within(node) {
        return;
    }
    let before = found.len();
    for child in super::text::children(node) {
        if child.kind() != "ERROR" {
            collect_innermost_unresolved(child, root, source, found);
        }
    }
    let found_deeper = found.len() > before;
    if !found_deeper && node != root && node.kind() != "ERROR" {
        found.push(super::text::raw(node, source).to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::permissions::bash::test_support::parse;

    #[test]
    fn recovered_regions_never_carry_an_error() {
        for command in [
            "git commit -F - <<'MSG' 2>&1 | rm -rf /tmp/x",
            "cat <> rw.txt",
            "echo hi > out.txt <> rw.txt; rm -rf /tmp/y",
        ] {
            let tree = parse(command);
            for (_, salvaged) in salvaged_roots(tree.root_node(), command) {
                assert!(!salvaged.root_node().has_error(), "{command}");
            }
        }
    }

    #[test]
    fn clean_commands_need_no_recovery() {
        let command = "echo ok && rm -rf /tmp/x";
        let tree = parse(command);
        assert!(salvaged_roots(tree.root_node(), command).is_empty());
    }

    #[test]
    fn invented_structure_is_not_salvaged() {
        let command = "cat <> rw.txt";
        let tree = parse(command);
        for (_, salvaged) in salvaged_roots(tree.root_node(), command) {
            assert!(!salvaged.root_node().has_error());
        }
    }
}
