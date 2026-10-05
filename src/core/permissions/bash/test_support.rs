//! Test support for the bash analysis: an owned parse and the shell state.

use tree_sitter::Tree;

use super::text::Shell;

/// Parse a bash command into an owned tree. The caller keeps the tree alive
/// while it reads nodes from it.
pub fn parse(command: &str) -> Tree {
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_bash::LANGUAGE.into())
        .expect("bash grammar");
    parser.parse(command, None).expect("bash parse")
}

/// A plain POSIX shell state for tests.
pub fn shell() -> Shell {
    Shell {
        home: "/home/test".to_string(),
        pwd: "/work".to_string(),
    }
}
