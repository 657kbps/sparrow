//! Canonical path comparison used by the sandbox containment check. Keep the
//! comparison exact: never case-fold a permission boundary.
use std::path::Path;

/// A newly created path may give canonicalize its on-disk spelling for the
/// first time. Accept that spelling change only where the actual parent is
/// case-insensitive; do not weaken symlink/permission checks by folding paths.
pub(super) fn same_destination(left: &Path, right: &Path) -> bool {
    left == right
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_paths_match() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("folder/file");
        assert!(same_destination(&file, &file));
    }

    #[cfg(unix)]
    #[test]
    fn unix_case_variants_remain_distinct() {
        assert!(!same_destination(
            Path::new("/repo/Foo"),
            Path::new("/repo/foo")
        ));
    }
}
