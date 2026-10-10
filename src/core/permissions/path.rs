//! Path values and their policy representations.
//!
//! Mirrors pi-permission-system's `src/access-intent/access-path.ts` and
//! `src/access-intent/path-normalization.ts`: a path carries a lexical form (for
//! display and session patterns), the set of
//! aliases rules are matched against (lexical ∪ cwd-relative ∪ as-typed ∪
//! canonical), and a canonical boundary form used for containment decisions.

use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, ensure};

use super::rule::expand_home;

/// OS device files that are universally safe: reading returns EOF or a process
/// stream, writing discards or goes to a process stream. They never trigger the
/// external-directory boundary.
const SAFE_SYSTEM_PATHS: [&str; 4] = ["/dev/null", "/dev/stdin", "/dev/stdout", "/dev/stderr"];

pub fn is_safe_system_path(path: &str) -> bool {
    SAFE_SYSTEM_PATHS.contains(&path)
}

/// Expand a leading `~` or `~/` against home.
pub fn expand(input: &str, home: &Path) -> PathBuf {
    if input == "~" {
        home.to_owned()
    } else if let Some(relative) = input.strip_prefix("~/") {
        home.join(relative)
    } else {
        PathBuf::from(input)
    }
}

/// Resolve a tool path argument against the working directory.
pub fn resolve(input: &str, cwd: &Path, home: &Path) -> PathBuf {
    let file = expand(input.trim_start_matches('@'), home);
    // The filesystem follows symlinks before processing '..'. Keep parent
    // segments intact so permission checks and tool execution resolve the same target.
    if file.is_absolute() {
        file
    } else {
        cwd.join(file)
    }
}

/// Resolve missing ancestors and dangling links too, without letting a write escape path policy.
pub fn canonical(path: &Path) -> Result<PathBuf> {
    fn walk(path: &Path, depth: usize) -> Result<PathBuf> {
        ensure!(depth < 64, "Too many symbolic links");
        match std::fs::canonicalize(path) {
            Ok(path) => Ok(path),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if let Ok(target) = std::fs::read_link(path) {
                    let next = if target.is_absolute() {
                        target
                    } else {
                        path.parent().context("Missing link parent")?.join(target)
                    };
                    return walk(&next, depth + 1);
                }
                let parent = path.parent().context("Cannot resolve path")?;
                Ok(walk(parent, depth + 1)?.join(path.file_name().context("Missing filename")?))
            }
            Err(e) => Err(e.into()),
        }
    }
    walk(path, 0)
}

/// The lexical cleanup every policy value shares: trim, strip one pair of
/// wrapping quotes, strip an `@` prefix, and expand `~` / `$HOME`.
pub fn normalize_policy_literal(value: &str, home: &Path) -> String {
    let trimmed = value.trim();
    let unquoted = trimmed
        .strip_prefix(['\'', '"'])
        .and_then(|rest| rest.strip_suffix(['\'', '"']))
        .unwrap_or(trimmed);
    let unprefixed = unquoted.strip_prefix('@').unwrap_or(unquoted);
    expand_home(unprefixed, home)
}

/// Collapse `.` and `..` segments lexically, as the platform's path resolver does.
fn lexical_normalize(path: &Path) -> String {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            Component::RootDir => normalized.push(Path::new("/")),
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() {
                    normalized.push("..");
                }
            }
            Component::Normal(part) => normalized.push(part),
        }
    }
    if normalized.as_os_str().is_empty() {
        ".".to_string()
    } else {
        normalized.to_string_lossy().into_owned()
    }
}

/// A path's lexical, canonical, and rule-matching representations, held
/// together so a caller cannot accidentally pattern-match the canonical form
/// where the typed form is what a rule names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccessPath {
    lexical: String,
    values: Vec<String>,
    canonical: String,
}

impl AccessPath {
    /// Build the path for a token resolved against `resolve_base` (the
    /// cd-folded effective directory; defaults to the working directory).
    pub fn for_path(raw: &str, cwd: &Path, resolve_base: Option<&Path>, home: &Path) -> Self {
        let literal = normalize_policy_literal(raw, home);
        if literal.is_empty() {
            return Self {
                lexical: String::new(),
                values: Vec::new(),
                canonical: String::new(),
            };
        }
        let base = resolve_base.unwrap_or(cwd);
        let joined = if Path::new(&literal).is_absolute() {
            PathBuf::from(&literal)
        } else {
            base.join(&literal)
        };
        let lexical = lexical_normalize(&joined);
        let mut values = vec![lexical.clone()];
        if let Some(relative) = cwd_relative(&lexical, cwd) {
            values.push(relative);
        }
        if !values.contains(&literal) {
            values.push(literal);
        }
        let canonical = canonical(&joined)
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_default();
        if !canonical.is_empty() && !values.contains(&canonical) {
            values.push(canonical.clone());
        }
        Self {
            lexical,
            values,
            canonical,
        }
    }

    /// Build a literal-only path whose effective base is unknown (a relative
    /// bash token after a non-literal `cd`): no canonical alias and no absolute
    /// resolution, so no spurious rule can match.
    pub fn for_literal(literal: &str) -> Self {
        if literal.is_empty() {
            return Self {
                lexical: String::new(),
                values: Vec::new(),
                canonical: String::new(),
            };
        }
        Self {
            lexical: literal.to_string(),
            values: vec![literal.to_string()],
            canonical: String::new(),
        }
    }

    /// Lexical (as-typed, normalized but not symlink-resolved) form.
    pub fn lexical(&self) -> &str {
        &self.lexical
    }

    /// Canonical (symlink-resolved) form, or `""` when the path is literal-only.
    pub fn boundary(&self) -> &str {
        &self.canonical
    }

    /// The rule-matching values: lexical aliases ∪ canonical.
    pub fn values(&self) -> &[String] {
        &self.values
    }
}

/// The project-relative alias of an absolute lexical path, when it lies strictly
/// inside `cwd`.
fn cwd_relative(absolute: &str, cwd: &Path) -> Option<String> {
    let cwd = lexical_normalize(cwd);
    if absolute == cwd {
        return None;
    }
    let relative = Path::new(absolute).strip_prefix(&cwd).ok()?;
    let relative = relative.to_string_lossy();
    if relative.is_empty() {
        None
    } else {
        Some(relative.into_owned())
    }
}

/// Whether an already-canonical path is `directory` or nested under it,
/// compared on whole segments so `/home/user/skills-other` is not inside
/// `/home/user/skills`.
pub fn inside(canonical_path: &str, directory: &Path) -> bool {
    if canonical_path.is_empty() {
        return false;
    }
    let directory = directory.to_string_lossy();
    if canonical_path == directory {
        return true;
    }
    let prefix = if directory.ends_with('/') {
        directory.into_owned()
    } else {
        format!("{directory}/")
    };
    canonical_path.starts_with(&prefix)
}

/// Whether an already-canonical path reaches outside the canonical working
/// directory. Safe OS devices are never external.
pub fn outside_working_directory(canonical_path: &str, canonical_cwd: &Path) -> bool {
    if canonical_path.is_empty() || is_safe_system_path(canonical_path) {
        return false;
    }
    !inside(canonical_path, canonical_cwd)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home() -> PathBuf {
        PathBuf::from("/home/test")
    }

    #[test]
    fn access_path_carries_every_alias_form() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("note.txt"), "x").unwrap();
        let path = AccessPath::for_path("note.txt", root.path(), None, &home());
        assert_eq!(
            path.lexical(),
            root.path().join("note.txt").to_string_lossy()
        );
        assert!(path.values().contains(&"note.txt".to_string()));
        assert!(
            path.values()
                .iter()
                .any(|value| value.ends_with("note.txt"))
        );
        assert!(!path.boundary().is_empty());
    }

    #[test]
    fn literal_only_paths_match_nothing_absolute() {
        let path = AccessPath::for_literal("relative.txt");
        assert_eq!(path.values(), ["relative.txt"]);
        assert!(path.boundary().is_empty());
    }

    #[test]
    fn containment_is_segment_aware_and_ignores_devices() {
        let cwd = PathBuf::from("/home/test/project");
        assert!(!outside_working_directory("/home/test/project/src", &cwd));
        assert!(outside_working_directory("/home/test/project-other", &cwd));
        assert!(!outside_working_directory("/dev/null", &cwd));
    }

    #[test]
    fn inside_compares_whole_segments_and_holds_the_root() {
        let skills = Path::new("/home/test/skills");
        assert!(inside("/home/test/skills", skills));
        assert!(inside("/home/test/skills/a/SKILL.md", skills));
        assert!(!inside("/home/test/skills-other/a", skills));
        assert!(!inside("", skills));
        assert!(inside("/etc/passwd", Path::new("/")));
    }

    #[test]
    fn parent_segments_follow_symlinks_before_resolving() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir(outside.path().join("child")).unwrap();
        std::fs::write(outside.path().join("secret"), "private").unwrap();
        std::os::unix::fs::symlink(outside.path().join("child"), root.path().join("link")).unwrap();
        let path = AccessPath::for_path("link/../secret", root.path(), None, &home());
        assert_eq!(
            path.boundary(),
            std::fs::canonicalize(outside.path())
                .unwrap()
                .join("secret")
                .to_string_lossy()
        );
    }
}
