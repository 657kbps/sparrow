//! File-tool scheduling and target rechecks. Queue equivalence is deliberately
//! conservative on Windows; it must not be used as a permission boundary.
use std::path::Path;

/// Case variants may address one Windows destination, including missing files.
/// Serializing distinct files in a case-sensitive directory is harmless.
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
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Globalization::{CSTR_EQUAL, CompareStringOrdinal};
        let left: Vec<_> = left.as_os_str().encode_wide().collect();
        let right: Vec<_> = right.as_os_str().encode_wide().collect();
        let (Ok(left_len), Ok(right_len)) = (i32::try_from(left.len()), i32::try_from(right.len()))
        else {
            return false;
        };
        // Ordinal casing follows Windows, without lossy UTF-16 conversion or
        // Unicode expansions such as treating a sharp s as two ASCII letters.
        unsafe {
            CompareStringOrdinal(left.as_ptr(), left_len, right.as_ptr(), right_len, 1)
                == CSTR_EQUAL
        }
    }
    #[cfg(not(windows))]
    {
        left == right
    }
}

/// A newly created file may give canonicalize its on-disk spelling for the
/// first time. Accept that spelling change only where the actual parent is
/// case-insensitive; do not weaken symlink/permission rechecks by folding paths.
pub(super) fn same_destination(left: &Path, right: &Path) -> bool {
    if left == right {
        return true;
    }
    #[cfg(windows)]
    {
        use std::path::Component;
        let mut parent = std::path::PathBuf::new();
        let mut right = right.components();
        for part in left.components() {
            let Some(other) = right.next() else {
                return false;
            };
            if part != other {
                if !component_eq(part, other) {
                    return false;
                }
                if matches!(part, Component::Normal(_)) && !case_insensitive(&parent) {
                    return false;
                }
            }
            parent.push(part.as_os_str());
        }
        right.next().is_none()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

#[cfg(windows)]
fn case_insensitive(directory: &Path) -> bool {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::{
        Storage::FileSystem::{
            FILE_CASE_SENSITIVE_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES,
            FileCaseSensitiveInfo, GetFileInformationByHandleEx,
        },
        System::SystemServices::FILE_CS_FLAG_CASE_SENSITIVE_DIR,
    };
    let Ok(file) = std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(directory)
    else {
        return false;
    };
    let mut info = FILE_CASE_SENSITIVE_INFO::default();
    // Unsupported filesystems and inaccessible parents fail closed: an exact
    // canonical target is still accepted, but a changed spelling is not.
    unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle().cast(),
            FileCaseSensitiveInfo,
            (&mut info as *mut FILE_CASE_SENSITIVE_INFO).cast(),
            std::mem::size_of_val(&info) as u32,
        ) != 0
            && info.Flags & FILE_CS_FLAG_CASE_SENSITIVE_DIR == 0
    }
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

    #[cfg(windows)]
    #[test]
    fn windows_missing_case_variants_share_queues_and_destinations() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        for (upper, lower) in [("Foo.txt", "foo.txt"), ("Ä.txt", "ä.txt")] {
            let upper = root.join(upper);
            let lower = root.join(lower);
            assert!(same_queue(&upper, &lower));
            assert!(same_destination(&upper, &lower));
            assert!(same_destination(&lower, &upper));
        }
        // A missing parent cannot prove case-insensitivity.
        assert!(!same_destination(
            &root.join("missing/Foo"),
            &root.join("missing/foo")
        ));
    }

    #[cfg(windows)]
    #[test]
    fn windows_case_sensitive_directories_are_not_aliased_by_rechecks() {
        use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
        use windows_sys::Win32::{
            Storage::FileSystem::{
                FILE_CASE_SENSITIVE_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_WRITE_ATTRIBUTES,
                FileCaseSensitiveInfo, SetFileInformationByHandle,
            },
            System::SystemServices::FILE_CS_FLAG_CASE_SENSITIVE_DIR,
        };
        let root = tempfile::tempdir().unwrap();
        let directory = std::fs::OpenOptions::new()
            .access_mode(FILE_WRITE_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(root.path())
            .unwrap();
        let info = FILE_CASE_SENSITIVE_INFO {
            Flags: FILE_CS_FLAG_CASE_SENSITIVE_DIR,
        };
        let result = unsafe {
            SetFileInformationByHandle(
                directory.as_raw_handle().cast(),
                FileCaseSensitiveInfo,
                (&info as *const FILE_CASE_SENSITIVE_INFO).cast(),
                std::mem::size_of_val(&info) as u32,
            )
        };
        if result == 0 {
            eprintln!(
                "case-sensitive directory setup unavailable: {}",
                std::io::Error::last_os_error()
            );
            return;
        }
        let upper = root.path().join("Foo");
        let lower = root.path().join("foo");
        assert!(same_queue(&upper, &lower));
        assert!(!same_destination(&upper, &lower));
        assert!(!same_destination(&lower, &upper));
    }
}
