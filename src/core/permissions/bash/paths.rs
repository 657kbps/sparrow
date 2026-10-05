//! The effective working directory projection: which filesystem paths a bash
//! program references, and in which direction.
//!
//! Mirrors pi-permission-system's `src/access-intent/bash/bash-path-resolver.ts`
//! plus the token classifiers of `src/access-intent/bash/token-classification.ts`.
//!
//! The effective directory is stateful: it starts at the working directory, each
//! current-shell
//! `cd <literal>` folds into it for following commands, and a `cd` inside a
//! subshell, pipeline, or backgrounded command does not leak out.

use std::path::{Path, PathBuf};

use tree_sitter::{Node, Tree};

use crate::core::permissions::path::{
    AccessPath, canonical, is_safe_system_path, normalize_policy_literal,
    outside_working_directory, resolve,
};

use super::effects::{TokenEffect, merge_effects};
use super::text::{
    ARG_NODE_TYPES, COMMAND_PREFIX_TYPES, SKIP_SUBTREE_TYPES, Shell, is_computed, raw, text_of,
};
use super::tokens::{
    PathToken, TokenRole, collect_path_candidate_tokens, collect_redirect_tokens,
    extract_command_name,
};

/// The working directory in force where a path candidate appears.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EffectiveBase {
    /// An offset to join with the working directory: a relative or absolute
    /// path built by folding the literal targets of current-shell `cd`s.
    Known(String),
    /// A non-literal `cd` target made the effective directory unresolvable.
    Unknown,
}

impl EffectiveBase {
    fn cwd() -> Self {
        Self::Known(String::new())
    }
}

/// A path-candidate token with the base in force where it appears.
#[derive(Clone, Debug)]
struct PathCandidate {
    token: String,
    base: EffectiveBase,
    effect: TokenEffect,
    role: TokenRole,
}

/// A path token paired with its policy lookup values and attributed effect.
#[derive(Clone, Debug)]
pub struct BashPathRuleCandidate {
    pub token: String,
    pub path: AccessPath,
    pub effect: TokenEffect,
}

/// A path resolving outside the working directory, with its attributed effect.
#[derive(Clone, Debug)]
pub struct BashExternalPath {
    pub path: AccessPath,
    pub effect: TokenEffect,
}

/// The two path slices a parsed bash program exposes.
#[derive(Clone, Debug, Default)]
pub struct ResolvedPaths {
    pub external: Vec<BashExternalPath>,
    pub rules: Vec<BashPathRuleCandidate>,
}

/// Resolve the filesystem paths a parsed bash program references.
pub struct PathResolver<'a> {
    cwd: &'a Path,
    home: &'a Path,
    shell: Shell,
    canonical_cwd: PathBuf,
}

impl<'a> PathResolver<'a> {
    pub fn new(cwd: &'a Path, home: &'a Path, shell: Shell) -> Self {
        let canonical_cwd = canonical(cwd).unwrap_or_else(|_| cwd.to_path_buf());
        Self {
            cwd,
            home,
            shell,
            canonical_cwd,
        }
    }

    /// Resolve a program's path references, walking the AST exactly once.
    pub fn resolve(
        &self,
        source: &str,
        root: Node<'_>,
        salvaged: &[(String, Tree)],
    ) -> ResolvedPaths {
        let mut candidates = Vec::new();
        self.walk(root, source, EffectiveBase::cwd(), &mut candidates);
        for (text, tree) in salvaged {
            // A recovered fragment carries no record of the `cd` in force where
            // it sat, so its candidates are collected under an unknown base.
            self.walk(
                tree.root_node(),
                text,
                EffectiveBase::Unknown,
                &mut candidates,
            );
        }
        ResolvedPaths {
            external: self.project_external_paths(&candidates),
            rules: self.project_rule_candidates(&candidates),
        }
    }

    // ── The base-threading walk ─────────────────────────────────────────────

    /// Collect a node's candidates and return the effective base in force
    /// *after* it.
    fn walk(
        &self,
        node: Node<'_>,
        source: &str,
        base: EffectiveBase,
        out: &mut Vec<PathCandidate>,
    ) -> EffectiveBase {
        match node.kind() {
            "program" | "list" | "redirected_statement" => {
                self.walk_current_shell_sequence(node, source, base, out)
            }
            "command" => {
                self.tag(
                    collect_path_candidate_tokens(node, source, &self.shell),
                    &base,
                    out,
                );
                self.fold_cd(node, source, base)
            }
            "pipeline" => self.walk_pipeline(node, source, base, out),
            "subshell" => {
                // A subshell runs in a child shell: its interior `cd`s fold
                // within it but reset on exit.
                self.walk_current_shell_sequence(node, source, base.clone(), out);
                base
            }
            "compound_statement" => {
                // A `{ … }` brace group runs in the current shell.
                self.walk_current_shell_sequence(node, source, base, out)
            }
            _ => {
                self.tag(
                    collect_path_candidate_tokens(node, source, &self.shell),
                    &base,
                    out,
                );
                base
            }
        }
    }

    /// Fold a current-shell sequence left-to-right so a `cd` updates the base
    /// for following siblings. A statement followed by `&` runs in a subshell,
    /// so its folded base is discarded.
    fn walk_current_shell_sequence(
        &self,
        sequence: Node<'_>,
        source: &str,
        base: EffectiveBase,
        out: &mut Vec<PathCandidate>,
    ) -> EffectiveBase {
        let mut current = base;
        for (index, child) in super::text::children(sequence).into_iter().enumerate() {
            if !child.is_named() || SKIP_SUBTREE_TYPES.contains(&child.kind()) {
                continue;
            }
            let after = self.walk(child, source, current.clone(), out);
            if !is_backgrounded(sequence, index) {
                current = after;
            }
        }
        current
    }

    fn walk_pipeline(
        &self,
        node: Node<'_>,
        source: &str,
        base: EffectiveBase,
        out: &mut Vec<PathCandidate>,
    ) -> EffectiveBase {
        let mut current = base;
        let mut first = true;
        for child in super::text::children(node) {
            if !child.is_named() || SKIP_SUBTREE_TYPES.contains(&child.kind()) {
                continue;
            }
            if first {
                current = self.fold_pipeline_first_stage(child, source, current, out);
                first = false;
                continue;
            }
            // A downstream stage is a subshell: collect against the folded base
            // without folding.
            self.tag(
                collect_path_candidate_tokens(child, source, &self.shell),
                &current,
                out,
            );
        }
        current
    }

    /// Collect the first pipe stage's candidates, folding its leading
    /// current-shell `cd` commands when the grammar wrapped a list around them.
    fn fold_pipeline_first_stage(
        &self,
        node: Node<'_>,
        source: &str,
        base: EffectiveBase,
        out: &mut Vec<PathCandidate>,
    ) -> EffectiveBase {
        match node.kind() {
            "list" => self.fold_list_except_terminal(node, source, base, out),
            "redirected_statement" => {
                let mut current = base;
                for child in super::text::children(node) {
                    if child.kind() == "file_redirect" {
                        self.tag(
                            collect_redirect_tokens(child, source, &self.shell),
                            &current,
                            out,
                        );
                        continue;
                    }
                    current = self.fold_pipeline_first_stage(child, source, current, out);
                }
                current
            }
            _ => {
                self.tag(
                    collect_path_candidate_tokens(node, source, &self.shell),
                    &base,
                    out,
                );
                base
            }
        }
    }

    fn fold_list_except_terminal(
        &self,
        node: Node<'_>,
        source: &str,
        base: EffectiveBase,
        out: &mut Vec<PathCandidate>,
    ) -> EffectiveBase {
        let named: Vec<Node<'_>> = super::text::children(node)
            .into_iter()
            .filter(|child| child.is_named() && !SKIP_SUBTREE_TYPES.contains(&child.kind()))
            .collect();
        let mut current = base;
        for (index, child) in named.iter().enumerate() {
            if index + 1 < named.len() {
                current = self.walk(*child, source, current, out);
            } else {
                self.tag(
                    collect_path_candidate_tokens(*child, source, &self.shell),
                    &current,
                    out,
                );
            }
        }
        current
    }

    fn tag(&self, tokens: Vec<PathToken>, base: &EffectiveBase, out: &mut Vec<PathCandidate>) {
        for token in tokens {
            out.push(PathCandidate {
                token: token.token,
                base: base.clone(),
                effect: token.effect,
                role: token.role,
            });
        }
    }

    /// The effective base after a command runs: unchanged unless it is `cd`.
    fn fold_cd(&self, command: Node<'_>, source: &str, base: EffectiveBase) -> EffectiveBase {
        if extract_command_name(command, source, &self.shell).as_deref() != Some("cd") {
            return base;
        }
        let Some(target) = cd_literal_target(command, source, &self.shell) else {
            return EffectiveBase::Unknown;
        };
        self.derive_base(base, &target)
    }

    fn derive_base(&self, base: EffectiveBase, target: &str) -> EffectiveBase {
        if target.starts_with('~') || target == "-" {
            return EffectiveBase::Unknown;
        }
        if Path::new(target).is_absolute() {
            return EffectiveBase::Known(target.to_string());
        }
        match base {
            EffectiveBase::Unknown => EffectiveBase::Unknown,
            EffectiveBase::Known(offset) => {
                let joined = if offset.is_empty() {
                    self.cwd.join(target)
                } else if Path::new(&offset).is_absolute() {
                    PathBuf::from(&offset).join(target)
                } else {
                    self.cwd.join(&offset).join(target)
                };
                EffectiveBase::Known(joined.to_string_lossy().into_owned())
            }
        }
    }

    fn resolve_base(&self, base: &EffectiveBase) -> Option<PathBuf> {
        match base {
            EffectiveBase::Known(offset) if offset.is_empty() => Some(self.cwd.to_path_buf()),
            EffectiveBase::Known(offset) => Some(resolve(offset, self.cwd, self.home)),
            EffectiveBase::Unknown => None,
        }
    }

    // ── Projection ──────────────────────────────────────────────────────────

    fn project_external_paths(&self, candidates: &[PathCandidate]) -> Vec<BashExternalPath> {
        let mut seen: Vec<String> = Vec::new();
        let mut external = Vec::new();
        for candidate in candidates {
            let admitted = if candidate.role == TokenRole::RedirectDestination {
                Some(candidate.token.as_str())
            } else {
                classify_token_as_path_candidate(&candidate.token)
            };
            let Some(token) = admitted else {
                // A bare token the strict shape gate rejects can still escape
                // the tree through a symlink, so probe it.
                if let Some(path) = self.probe_bare_token(&candidate.token, &candidate.base) {
                    self.collect_if_external(&path, candidate.effect, &mut seen, &mut external);
                }
                continue;
            };
            if matches!(candidate.base, EffectiveBase::Unknown) && is_relative_candidate(token) {
                let path = AccessPath::for_path(token, self.cwd, None, self.home);
                if !path.boundary().is_empty() && !is_safe_system_path(path.boundary()) {
                    record_external(&path, candidate.effect, &mut seen, &mut external);
                }
                continue;
            }
            let base = self.resolve_base(&candidate.base);
            let path = AccessPath::for_path(token, self.cwd, base.as_deref(), self.home);
            self.collect_if_external(&path, candidate.effect, &mut seen, &mut external);
        }
        external
    }

    fn collect_if_external(
        &self,
        path: &AccessPath,
        effect: TokenEffect,
        seen: &mut Vec<String>,
        out: &mut Vec<BashExternalPath>,
    ) {
        if path.lexical().is_empty() {
            return;
        }
        let external = if path.boundary().is_empty() {
            true
        } else {
            outside_working_directory(path.boundary(), &self.canonical_cwd)
        };
        if !external {
            return;
        }
        let _ = seen;
        record_external(path, effect, seen, out);
    }

    fn project_rule_candidates(&self, candidates: &[PathCandidate]) -> Vec<BashPathRuleCandidate> {
        let mut seen: Vec<String> = Vec::new();
        let mut result: Vec<BashPathRuleCandidate> = Vec::new();
        for candidate in candidates {
            let shaped = if candidate.role == TokenRole::RedirectDestination {
                Some(candidate.token.clone())
            } else {
                classify_token_as_rule_candidate(&candidate.token).map(str::to_string)
            };
            let probed = match shaped {
                Some(token) => Some((
                    token.clone(),
                    self.build_rule_candidate_path(&token, &candidate.base),
                )),
                None => self
                    .probe_bare_token(&candidate.token, &candidate.base)
                    .map(|path| (candidate.token.clone(), path)),
            };
            let Some((token, path)) = probed else {
                continue;
            };
            let match_values = path.values();
            if match_values.is_empty() {
                continue;
            }
            let key = match_values.join("\u{0}");
            if let Some(index) = seen.iter().position(|existing| *existing == key) {
                result[index].effect = merge_effects(result[index].effect, candidate.effect);
                continue;
            }
            seen.push(key);
            result.push(BashPathRuleCandidate {
                token,
                path,
                effect: candidate.effect,
            });
        }
        result
    }

    /// Promote a bare token the shape gates rejected, when it names an existing
    /// filesystem entry.
    fn probe_bare_token(&self, token: &str, base: &EffectiveBase) -> Option<AccessPath> {
        let bare = classify_bare_token_candidate(token)?;
        let base = self.resolve_base(base)?;
        let path = AccessPath::for_path(bare, self.cwd, Some(&base), self.home);
        if path.lexical().is_empty() || !entry_exists(path.lexical()) {
            return None;
        }
        Some(path)
    }

    fn build_rule_candidate_path(&self, candidate: &str, base: &EffectiveBase) -> AccessPath {
        if matches!(base, EffectiveBase::Unknown) && is_relative_candidate(candidate) {
            // A resolved absolute or canonical alias would resolve against the
            // wrong directory and could spuriously match a rule.
            return AccessPath::for_literal(&normalize_policy_literal(candidate, self.home));
        }
        let base = self.resolve_base(base);
        AccessPath::for_path(candidate, self.cwd, base.as_deref(), self.home)
    }
}

/// Record an external access, merging into an entry already collected for the
/// same path rather than adding a second one.
fn record_external(
    path: &AccessPath,
    effect: TokenEffect,
    seen: &mut Vec<String>,
    out: &mut Vec<BashExternalPath>,
) {
    let key = if path.boundary().is_empty() {
        path.lexical().to_string()
    } else {
        path.boundary().to_string()
    };
    if let Some(index) = seen.iter().position(|existing| *existing == key) {
        out[index].effect = merge_effects(out[index].effect, effect);
        return;
    }
    seen.push(key);
    out.push(BashExternalPath {
        path: path.clone(),
        effect,
    });
}

fn is_backgrounded(sequence: Node<'_>, index: usize) -> bool {
    let Some(next) = sequence.child(index as u32 + 1) else {
        return false;
    };
    !next.is_named() && next.kind() == "&"
}

fn is_relative_candidate(candidate: &str) -> bool {
    !Path::new(candidate).is_absolute() && !candidate.starts_with('~')
}

fn entry_exists(path: &str) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

// ── Token classification ────────────────────────────────────────────────────

/// Strict path-candidate classifier for the external-directory guard: absolute
/// paths, home-relative paths, and paths carrying a whole `..` segment.
pub fn classify_token_as_path_candidate(token: &str) -> Option<&str> {
    if reject_non_path_token(token) {
        return None;
    }
    if token.starts_with('/') || token.starts_with("~/") || has_parent_traversal(token) {
        return Some(token);
    }
    None
}

/// Broader classifier for cross-cutting `path` rules: the strict shapes plus
/// dot-files and any token carrying a path separator.
pub fn classify_token_as_rule_candidate(token: &str) -> Option<&str> {
    if reject_non_path_token(token) {
        return None;
    }
    if token.starts_with('.') || token.contains('/') || has_parent_traversal(token) {
        return Some(token);
    }
    None
}

/// Prelude-only classifier: could this token's shape name a path at all?
pub fn classify_bare_token_candidate(token: &str) -> Option<&str> {
    (!reject_non_path_token(token)).then_some(token)
}

/// A `..` standing as a whole path segment, never a `..` inside one, so a git
/// revision range (`HEAD..origin/main`) is not a traversal.
fn has_parent_traversal(token: &str) -> bool {
    let segments: Vec<&str> = token.split(['/', '\\']).collect();
    segments.contains(&"..")
}

/// Shared rejection prelude: flags, env assignments, URLs, and `@scope` tokens
/// can never be filesystem paths.
fn reject_non_path_token(token: &str) -> bool {
    if token.is_empty() || token.starts_with('-') {
        return true;
    }
    let equals = token.find('=');
    let slash = token.find('/');
    if let Some(equals) = equals
        && slash.is_none_or(|slash| equals < slash)
    {
        return true;
    }
    if is_url(token) {
        return true;
    }
    if token.starts_with('@') && !token.starts_with("@/") {
        return true;
    }
    false
}

fn is_url(token: &str) -> bool {
    let Some((scheme, _)) = token.split_once("://") else {
        return false;
    };
    !scheme.is_empty()
        && scheme
            .chars()
            .next()
            .is_some_and(|first| first.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
}

/// The literal target of a `cd` command, or `None` when the first argument is
/// not a static literal or cannot be resolved (`cd -`, `cd ~…`, bare `cd`).
fn cd_literal_target(command: Node<'_>, source: &str, shell: &Shell) -> Option<String> {
    for child in super::text::children(command) {
        if COMMAND_PREFIX_TYPES.contains(&child.kind()) || super::redirect::is_redirect(child) {
            continue;
        }
        if child.kind() == "word" && raw(child, source) == "--" {
            continue;
        }
        if !ARG_NODE_TYPES.contains(&child.kind()) {
            return None;
        }
        return literal_text_of(child, source, shell);
    }
    None
}

/// The literal string value of an argument node, or `None` when it contains an
/// expansion or is a non-resolvable `cd` destination.
fn literal_text_of(node: Node<'_>, source: &str, shell: &Shell) -> Option<String> {
    match node.kind() {
        "word" => {
            let text = raw(node, source);
            if text == "-" || text.starts_with('~') {
                return None;
            }
            Some(text.to_string())
        }
        "raw_string" => {
            let text = raw(node, source);
            Some(
                if text.len() >= 2 && text.starts_with('\'') && text.ends_with('\'') {
                    text[1..text.len() - 1].to_string()
                } else {
                    text.to_string()
                },
            )
        }
        "concatenation" => {
            let mut result = String::new();
            for child in super::text::children(node) {
                result.push_str(&literal_text_of(child, source, shell)?);
            }
            Some(result)
        }
        "string" => {
            let mut result = String::new();
            for child in super::text::children(node) {
                if child.kind() == "\"" {
                    continue;
                }
                if child.kind() != "string_content" {
                    return None;
                }
                result.push_str(raw(child, source));
            }
            Some(result)
        }
        "simple_expansion" | "expansion" => {
            if is_computed(node, source) {
                return None;
            }
            Some(text_of(node, source, shell))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::permissions::bash::test_support::{parse, shell};

    fn resolved(command: &str, cwd: &Path) -> ResolvedPaths {
        let tree = parse(command);
        let shell = shell();
        let resolver = PathResolver::new(cwd, Path::new("/home/test"), shell);
        resolver.resolve(command, tree.root_node(), &[])
    }

    #[test]
    fn literal_cd_folds_into_the_effective_directory() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("nested/deep")).unwrap();
        let paths = resolved("cd nested && cat ../secret", root.path());
        let external = paths
            .external
            .iter()
            .map(|entry| entry.path.lexical())
            .collect::<Vec<_>>();
        // `..` from `cwd/nested` is `cwd`, so nothing escapes.
        assert!(external.is_empty(), "{external:?}");
    }

    #[test]
    fn escaping_relative_paths_are_caught_after_a_folded_cd() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("nested")).unwrap();
        let paths = resolved("cd nested && cat ../../etc/passwd", root.path());
        assert!(
            paths
                .external
                .iter()
                .any(|entry| entry.path.lexical().contains("/etc/passwd")),
            "{:?}",
            paths.external
        );
    }

    #[test]
    fn chained_cds_fold_in_order() {
        // From pi-permission-system: `cd nested/deep && cd .. && cat ../../etc/passwd`
        // runs the read from `cwd/nested`, not from `cwd` and not from
        // `cwd/nested/deep`.
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("nested/deep")).unwrap();
        let paths = resolved(
            "cd nested/deep && cd .. && cat ../../etc/passwd",
            root.path(),
        );
        let parent = root.path().parent().unwrap();
        let expected = parent.join("etc/passwd");
        assert!(
            paths
                .external
                .iter()
                .any(|entry| Path::new(entry.path.lexical()) == expected),
            "{:?}",
            paths.external
        );
    }

    #[test]
    fn subshell_and_backgrounded_cds_do_not_leak() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("sub")).unwrap();
        let paths = resolved("( cd sub && cat ../x ) && cat ../y", root.path());
        let externals: Vec<&str> = paths
            .external
            .iter()
            .map(|entry| entry.path.lexical())
            .collect();
        assert!(
            externals.iter().any(|path| path.ends_with("y")),
            "{externals:?}"
        );
        assert!(
            !externals.iter().any(|path| path.ends_with("x")),
            "{externals:?}"
        );
    }

    #[test]
    fn non_literal_cd_makes_relative_candidates_conservative() {
        let root = tempfile::tempdir().unwrap();
        let paths = resolved("cd \"$DIR\" && cat ../x", root.path());
        assert!(
            paths
                .external
                .iter()
                .any(|entry| entry.path.lexical().ends_with("../x")
                    || entry.path.lexical().ends_with("/x"))
        );
    }

    #[test]
    fn safe_devices_are_never_external() {
        let root = tempfile::tempdir().unwrap();
        let paths = resolved("printf x > /dev/null", root.path());
        assert!(paths.external.is_empty());
    }

    #[test]
    fn rule_candidates_keep_the_cd_aware_alias_set() {
        let root = tempfile::tempdir().unwrap();
        let paths = resolved("cat src/main.rs", root.path());
        assert_eq!(paths.rules.len(), 1);
        assert!(
            paths.rules[0]
                .path
                .values()
                .iter()
                .any(|value| value == "src/main.rs")
        );
        assert!(
            paths.rules[0]
                .path
                .values()
                .iter()
                .any(|value| value.ends_with("src/main.rs"))
        );
    }
}
