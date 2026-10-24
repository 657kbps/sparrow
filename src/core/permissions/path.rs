//! Path values and their policy representations.
//!
//! A path carries a lexical form (for display and session patterns), the set
//! of aliases rules are matched against (lexical ∪ cwd-relative ∪ as-typed ∪
//! canonical), and a canonical boundary form used for containment decisions.

use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, ensure};

use super::rule::expand_home;
#[cfg(windows)]
use super::rule::strip_verbatim_prefix;

/// OS device files that are universally safe: reading returns EOF or a process
/// stream, writing discards or goes to a process stream. They never trigger the
/// external-directory boundary.
const SAFE_SYSTEM_PATHS: [&str; 4] = ["/dev/null", "/dev/stdin", "/dev/stdout", "/dev/stderr"];

pub fn is_safe_system_path(path: &str) -> bool {
    if SAFE_SYSTEM_PATHS.contains(&path) {
        return true;
    }
    #[cfg(windows)]
    {
        path.eq_ignore_ascii_case("nul")
            || path.eq_ignore_ascii_case(r"\\.\nul")
            || path.eq_ignore_ascii_case("//./nul")
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Expand a leading `~`, `~/`, or `~\` against home.
pub fn expand(input: &str, home: &Path) -> PathBuf {
    if input == "~" {
        home.to_owned()
    } else if let Some(relative) = input.strip_prefix("~/") {
        #[cfg(windows)]
        {
            let native = relative.replace('/', "\\");
            home.join(native)
        }
        #[cfg(not(windows))]
        {
            home.join(relative)
        }
    } else {
        #[cfg(windows)]
        if let Some(relative) = input.strip_prefix(r"~\") {
            let native = relative.replace('/', "\\");
            return home.join(native);
        }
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
            Component::RootDir => normalized.push(component.as_os_str()),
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
        if !canonical.is_empty() {
            if !values.contains(&canonical) {
                values.push(canonical.clone());
            }
            #[cfg(windows)]
            {
                let stripped = strip_verbatim_prefix(&canonical);
                if stripped != canonical && !values.contains(&stripped.to_string()) {
                    values.push(stripped.into_owned());
                }
            }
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

    /// Confirm the resolved target is a directory, never an unresolved literal
    /// relative to the process's own working directory.
    pub fn is_directory(&self) -> bool {
        !self.canonical.is_empty() && Path::new(&self.canonical).is_dir()
    }

    /// The rule-matching values: lexical aliases ∪ canonical.
    pub fn values(&self) -> &[String] {
        &self.values
    }
}

/// The project-relative alias of an absolute lexical path, when it lies strictly
/// inside `cwd`.
#[cfg(not(windows))]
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
#[cfg(not(windows))]
pub fn inside(canonical_path: &str, directory: &Path) -> bool {
    if canonical_path.is_empty() {
        return false;
    }
    if directory.as_os_str().is_empty() {
        return false;
    }
    let path = Path::new(canonical_path);
    if path == directory {
        return true;
    }
    path.strip_prefix(directory).is_ok()
}

#[cfg(windows)]
#[derive(Clone, Debug, PartialEq, Eq)]
enum NormalizedPrefix {
    Disk(char),
    Unc(String, String),
    DeviceNS(String),
    Verbatim(String),
}

#[cfg(windows)]
fn normalize_prefix(prefix: std::path::Prefix<'_>) -> NormalizedPrefix {
    use std::path::Prefix;
    match prefix {
        Prefix::VerbatimDisk(d) | Prefix::Disk(d) => {
            NormalizedPrefix::Disk((d as char).to_ascii_uppercase())
        }
        Prefix::VerbatimUNC(server, share) | Prefix::UNC(server, share) => NormalizedPrefix::Unc(
            server.to_string_lossy().to_ascii_uppercase(),
            share.to_string_lossy().to_ascii_uppercase(),
        ),
        Prefix::DeviceNS(dev) => {
            NormalizedPrefix::DeviceNS(dev.to_string_lossy().to_ascii_uppercase())
        }
        Prefix::Verbatim(v) => NormalizedPrefix::Verbatim(v.to_string_lossy().to_ascii_uppercase()),
    }
}

#[cfg(windows)]
fn cwd_relative(absolute: &str, cwd: &Path) -> Option<String> {
    let cwd_lexical = lexical_normalize(cwd);
    if absolute.eq_ignore_ascii_case(&cwd_lexical) {
        return None;
    }

    let abs_path = Path::new(absolute);
    let cwd_path = Path::new(&cwd_lexical);

    let mut abs_comps = abs_path
        .components()
        .filter(|c| !matches!(c, Component::CurDir));
    let mut cwd_comps = cwd_path
        .components()
        .filter(|c| !matches!(c, Component::CurDir));

    let abs_prefix = match abs_comps.next() {
        Some(Component::Prefix(p)) => Some(normalize_prefix(p.kind())),
        _ => None,
    };
    let cwd_prefix = match cwd_comps.next() {
        Some(Component::Prefix(p)) => Some(normalize_prefix(p.kind())),
        _ => None,
    };

    if abs_prefix != cwd_prefix {
        return None;
    }

    for cwd_c in cwd_comps {
        match (cwd_c, abs_comps.next()) {
            (Component::RootDir, Some(Component::RootDir)) => {}
            (Component::Normal(c), Some(Component::Normal(a))) => {
                if !c
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&a.to_string_lossy())
                {
                    return None;
                }
            }
            _ => return None,
        }
    }

    let mut remaining = PathBuf::new();
    for c in abs_comps {
        match c {
            Component::Normal(part) => remaining.push(part),
            _ => return None,
        }
    }

    if remaining.as_os_str().is_empty() {
        None
    } else {
        Some(remaining.to_string_lossy().into_owned())
    }
}

/// Whether an already-canonical path is `directory` or nested under it,
/// compared on whole segments so `/home/user/skills-other` is not inside
/// `/home/user/skills`.
#[cfg(windows)]
pub fn inside(canonical_path: &str, directory: &Path) -> bool {
    if canonical_path.is_empty() {
        return false;
    }
    if directory.as_os_str().is_empty() {
        return false;
    }
    let path = Path::new(canonical_path);

    let mut path_comps = path
        .components()
        .filter(|c| !matches!(c, Component::CurDir));
    let mut dir_comps = directory
        .components()
        .filter(|c| !matches!(c, Component::CurDir));

    let path_prefix = match path_comps.next() {
        Some(Component::Prefix(p)) => Some(normalize_prefix(p.kind())),
        _ => None,
    };
    let dir_prefix = match dir_comps.next() {
        Some(Component::Prefix(p)) => Some(normalize_prefix(p.kind())),
        _ => None,
    };

    if path_prefix != dir_prefix {
        return false;
    }

    loop {
        match (dir_comps.next(), path_comps.next()) {
            (None, _) => return true,
            (Some(_), None) => return false,
            (Some(dir_c), Some(path_c)) => match (dir_c, path_c) {
                (Component::RootDir, Component::RootDir) => {}
                (Component::Normal(d), Component::Normal(p)) => {
                    if !d
                        .to_string_lossy()
                        .eq_ignore_ascii_case(&p.to_string_lossy())
                    {
                        return false;
                    }
                }
                _ => return false,
            },
        }
    }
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
    fn directory_type_requires_a_resolved_target() {
        let root = tempfile::tempdir().unwrap();
        let resolved = AccessPath::for_path(".", root.path(), None, &home());
        assert!(resolved.is_directory());
        assert!(!AccessPath::for_literal(".").is_directory());
        assert!(!AccessPath::for_literal(&root.path().to_string_lossy()).is_directory());
        assert!(!AccessPath::for_path("missing", root.path(), None, &home()).is_directory());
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

    #[cfg(unix)]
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

    #[cfg(unix)]
    #[test]
    fn unix_paths_preserve_backslash_in_filenames() {
        let cwd = Path::new("/cwd");
        assert!(inside(r"/cwd/foo\..\outside", cwd));
        assert!(!inside(r"/cwd/foo", Path::new(r"/cwd/foo\..\outside")));
    }

    #[cfg(windows)]
    #[test]
    fn windows_path_containment_and_aliases() {
        // Verbatim disk aliases and normal disk
        assert!(inside(r"\\?\C:\foo\bar", Path::new(r"C:\foo")));
        assert!(inside(r"C:\foo\bar", Path::new(r"\\?\C:\foo")));
        assert!(inside(r"\\?\C:\foo\bar", Path::new(r"\\?\C:\foo")));
        assert!(inside(r"C:\foo\bar", Path::new(r"C:\foo")));
        assert!(inside(r"C:\foo\bar\doc.txt", Path::new(r"C:\foo")));

        // Whole segment containment & unrelated siblings
        assert!(!inside(r"C:\foo-other\bar", Path::new(r"C:\foo")));
        assert!(!inside(r"\\?\C:\foo-other", Path::new(r"C:\foo")));

        // Root containment
        assert!(inside(r"C:\foo\bar", Path::new(r"C:\")));
        assert!(inside(r"C:\", Path::new(r"C:\")));
        assert!(inside(r"\\?\C:\foo", Path::new(r"C:\")));

        // Distinct drives
        assert!(!inside(r"D:\foo\bar", Path::new(r"C:\foo")));
        assert!(!inside(r"D:\foo", Path::new(r"C:\")));

        // UNC verbatim & normal aliases
        assert!(inside(
            r"\\server\share\foo\bar",
            Path::new(r"\\server\share")
        ));
        assert!(inside(
            r"\\?\UNC\server\share\foo\bar",
            Path::new(r"\\server\share")
        ));
        assert!(inside(
            r"\\server\share\foo\bar",
            Path::new(r"\\?\UNC\server\share")
        ));
        assert!(inside(
            r"\\?\UNC\server\share\foo",
            Path::new(r"\\?\UNC\server\share")
        ));

        // Distinct UNC servers and shares
        assert!(!inside(r"\\server\other\foo", Path::new(r"\\server\share")));
        assert!(!inside(r"\\other\share\foo", Path::new(r"\\server\share")));

        // Windows casing
        assert!(inside(r"c:\foo\bar", Path::new(r"C:\FOO")));
        assert!(inside(r"C:\Foo\Bar", Path::new(r"c:\foo")));
        assert!(inside(r"\\SERVER\SHARE\foo", Path::new(r"\\server\share")));
    }

    #[cfg(windows)]
    #[test]
    fn expand_windows_tilde_and_native_separators() {
        let win_home = PathBuf::from(r"C:\Users\test");
        assert_eq!(
            expand(r"~\notes\a.md", &win_home),
            PathBuf::from(r"C:\Users\test\notes\a.md")
        );
        assert_eq!(
            expand("~/notes/a.md", &win_home),
            PathBuf::from(r"C:\Users\test\notes\a.md")
        );
        assert_eq!(expand("~", &win_home), win_home);
    }

    #[cfg(windows)]
    #[test]
    fn windows_native_temporary_paths_and_containment() {
        let root = tempfile::tempdir().unwrap();
        let sub = root.path().join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let file = sub.join("test.txt");
        std::fs::write(&file, "data").unwrap();

        let canon_file = canonical(&file).unwrap();
        let canon_str = canon_file.to_string_lossy();
        assert!(inside(&canon_str, root.path()));
        assert!(!outside_working_directory(&canon_str, root.path()));

        let outside = tempfile::tempdir().unwrap();
        let outside_canon = canonical(outside.path()).unwrap();
        assert!(outside_working_directory(
            &outside_canon.to_string_lossy(),
            root.path()
        ));

        let access = AccessPath::for_path("sub\\test.txt", root.path(), None, &home());
        assert!(!access.boundary().is_empty());
        assert!(inside(access.boundary(), root.path()));
        // Values includes both verbatim canonical and stripped drive path
        assert!(access.values().iter().any(|v| !v.starts_with(r"\\?\")));
    }
}
