//! File-tool scheduling and target rechecks. Queue equivalence must not be
//! used as a permission boundary.
use std::path::Path;

pub(super) fn same_queue(left: &Path, right: &Path) -> bool {
    left.components().count() == right.components().count() && prefix(left, right)
}

pub(super) fn overlaps(left: &Path, right: &Path) -> bool {
    prefix(left, right) || prefix(right, left)
}

fn prefix(path: &Path, directory: &Path) -> bool {
    let mut path = path.components();
    directory
        .components()
        .all(|part| path.next().is_some_and(|other| component_eq(other, part)))
}

fn component_eq(left: std::path::Component<'_>, right: std::path::Component<'_>) -> bool {
    left == right
}

/// A newly created file may give canonicalize its on-disk spelling for the
/// first time. Accept that spelling change only where the actual parent is
/// case-insensitive; do not weaken symlink/permission rechecks by folding paths.
pub(super) fn same_destination(left: &Path, right: &Path) -> bool {
    left == right
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scheduling_compares_whole_components() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("folder/file");
        assert!(overlaps(&file, &root.path().join("folder")));
        assert!(overlaps(&root.path().join("folder"), &file));
        assert!(!overlaps(&file, &root.path().join("folder-other")));
        assert!(!same_queue(&file, &root.path().join("folder")));
        assert!(same_queue(&file, &file));
        assert!(same_destination(&file, &file));
    }

    #[cfg(unix)]
    #[test]
    fn unix_case_variants_remain_distinct() {
        assert!(!same_queue(Path::new("/repo/Foo"), Path::new("/repo/foo")));
        assert!(!same_destination(
            Path::new("/repo/Foo"),
            Path::new("/repo/foo")
        ));
    }
}
