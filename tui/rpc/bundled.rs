use std::{
    fs::{self, DirBuilder, OpenOptions},
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};

/// Private, content-addressed cache. Atomic publication also permits concurrent starts.
fn extract_core(directory: &Path, bytes: &[u8]) -> Result<PathBuf> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)
        .context("Cannot create bundled core cache")?;
    let executable = directory.join("sparrow-core");
    if fs::symlink_metadata(&executable)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o777 == 0o700)
        && fs::read(&executable).ok().as_deref() == Some(bytes)
    {
        return Ok(executable);
    }
    let staged = directory.join(format!(".core-{}", uuid::Uuid::new_v4()));
    let result: Result<PathBuf> = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o700)
            .open(&staged)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&staged, &executable)?;
        Ok(executable)
    })();
    if result.is_err() && staged.exists() {
        // Preserve partial files rather than deleting them on a failed extraction.
        if let Some(home) = dirs::home_dir() {
            let trash = home.join(".local/share/Trash/files");
            if fs::create_dir_all(&trash).is_ok() {
                let _ = fs::rename(
                    &staged,
                    trash.join(format!("sparrow-core-{}", uuid::Uuid::new_v4())),
                );
            }
        }
    }
    result.context("Cannot extract bundled core")
}

#[cfg(feature = "bundled-core")]
pub(super) fn command() -> Result<tokio::process::Command> {
    let cache = dirs::cache_dir().context("Cannot find user cache directory")?;
    let directory = cache.join("sparrow/core").join(concat!(
        env!("CARGO_PKG_VERSION"),
        "-",
        env!("SPARROW_CORE_SHA256")
    ));
    let executable = extract_core(&directory, include_bytes!(env!("SPARROW_CORE_BINARY")))?;
    let mut command = tokio::process::Command::new(executable);
    // Packaged core must never load external code through Node's environment options.
    command.env_remove("NODE_OPTIONS").env_remove("NODE_PATH");
    Ok(command)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestDirectory;

    #[test]
    fn extracts_private_executable_and_reuses_matching_cache() {
        let home = TestDirectory::new();
        let directory = home.0.join("cache/core");
        let executable = extract_core(&directory, b"core binary").unwrap();
        let modified = fs::metadata(&executable).unwrap().modified().unwrap();
        assert_eq!(fs::read(&executable).unwrap(), b"core binary");
        assert_eq!(
            fs::metadata(&directory).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&executable).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            extract_core(&directory, b"core binary").unwrap(),
            executable
        );
        assert_eq!(
            fs::metadata(&executable).unwrap().modified().unwrap(),
            modified
        );
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 1);
    }

    #[test]
    fn repairs_incomplete_or_outdated_cache() {
        let home = TestDirectory::new();
        let executable = extract_core(&home.0, b"old core").unwrap();
        fs::write(&executable, b"incomplete").unwrap();
        extract_core(&home.0, b"new core").unwrap();
        assert_eq!(fs::read(executable).unwrap(), b"new core");
        assert_eq!(fs::read_dir(&home.0).unwrap().count(), 1);
    }

    #[test]
    fn repairs_missing_execute_permissions() {
        let home = TestDirectory::new();
        let executable = extract_core(&home.0, b"core").unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o600)).unwrap();
        extract_core(&home.0, b"core").unwrap();
        assert_eq!(
            fs::metadata(executable).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }

    #[test]
    fn concurrent_starts_publish_one_complete_executable() {
        let home = TestDirectory::new();
        std::thread::scope(|scope| {
            for _ in 0..4 {
                let directory = &home.0;
                scope.spawn(move || {
                    let executable = extract_core(directory, b"core").unwrap();
                    assert_eq!(fs::read(executable).unwrap(), b"core");
                });
            }
        });
        assert_eq!(fs::read_dir(&home.0).unwrap().count(), 1);
    }

    #[test]
    fn reports_unwritable_cache_path() {
        let home = TestDirectory::new();
        let file = home.0.join("not-a-directory");
        fs::write(&file, b"file").unwrap();
        assert!(extract_core(&file.join("core"), b"core").is_err());
    }
}
