//! Shared path resolution for the write sandbox and task-level ceilings.
//! There are no configurable tool/command rules; reads are unrestricted.
use anyhow::{Context, Result, ensure};
use std::path::{Path, PathBuf};

pub(crate) fn resolve(input: &str, cwd: &Path, home: &Path) -> PathBuf {
    let input = input.trim_start_matches('@');
    let file = if input == "~" {
        home.to_owned()
    } else if let Some(relative) = input.strip_prefix("~/").or_else(|| {
        if cfg!(windows) {
            input.strip_prefix("~\\")
        } else {
            None
        }
    }) {
        home.join(relative)
    } else {
        PathBuf::from(input)
    };
    if file.is_absolute() {
        file
    } else {
        cwd.join(file)
    }
}

/// Resolve the deepest existing ancestor, including dangling symlinks. Keep
/// parent segments intact: OS resolution follows symlinks before processing '..'.
/// Missing/.. targets fail closed on Unix. Win32 normalizes these segments
/// before filesystem lookup, so its canonical result follows native semantics.
pub(crate) fn canonical(path: &Path) -> Result<PathBuf> {
    fn walk(path: &Path, depth: usize) -> Result<PathBuf> {
        ensure!(depth < 256, "Too many symbolic links or path components");
        match std::fs::canonicalize(path) {
            Ok(path) => Ok(path),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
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
            Err(error) => Err(error.into()),
        }
    }
    walk(path, 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resolves_new_paths_and_parent_segments_using_native_semantics() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(
            canonical(&root.path().join("new/file")).unwrap(),
            root.path().canonicalize().unwrap().join("new/file")
        );
        let with_missing_parent = canonical(&root.path().join("missing/../new/file"));
        #[cfg(not(windows))]
        assert!(with_missing_parent.is_err());
        #[cfg(windows)]
        assert_eq!(
            with_missing_parent.unwrap(),
            root.path().canonicalize().unwrap().join("new/file")
        );
    }
    #[cfg(unix)]
    #[test]
    fn follows_symlinks_before_parent_segments() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir(outside.path().join("child")).unwrap();
        std::os::unix::fs::symlink(outside.path().join("child"), root.path().join("link")).unwrap();
        assert_eq!(
            canonical(&root.path().join("link/../new")).unwrap(),
            outside.path().canonicalize().unwrap().join("new")
        );
    }
}
