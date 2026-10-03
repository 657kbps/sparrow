use std::{
    fs::{self, DirBuilder, OpenOptions},
    io::{self, Read},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};

/// The bundled core is a gzip stream; its trailer records the uncompressed size.
fn uncompressed_length(archive: &[u8]) -> Result<u64> {
    if archive.len() < 4 {
        bail!("Bundled core archive is truncated");
    }
    let trailer: [u8; 4] = archive[archive.len() - 4..]
        .try_into()
        .expect("gzip trailer is four bytes");
    Ok(u32::from_le_bytes(trailer) as u64)
}

/// Hash in fixed-size chunks instead of allocating the entire core executable.
fn core_digest(executable: &Path) -> io::Result<String> {
    let mut file = fs::File::open(executable)?;
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let length = file.read(&mut buffer)?;
        if length == 0 {
            break;
        }
        hash.update(&buffer[..length]);
    }
    Ok(format!("{:x}", hash.finalize()))
}

/// Private, content-addressed cache. Atomic publication also permits concurrent starts.
fn extract_core(directory: &Path, archive: &[u8], expected_digest: &str) -> Result<PathBuf> {
    let expected = uncompressed_length(archive)?;
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)
        .context("Cannot create bundled core cache")?;
    let executable = directory.join("sparrow-core");
    // A content-addressed directory can still contain a damaged or overwritten file.
    if fs::symlink_metadata(&executable).is_ok_and(|metadata| {
        metadata.is_file()
            && metadata.permissions().mode() & 0o777 == 0o700
            && metadata.len() == expected
    }) && core_digest(&executable).ok().as_deref() == Some(expected_digest)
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
        let mut decoder = flate2::read::GzDecoder::new(archive);
        io::copy(&mut decoder, &mut file)?;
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
    let executable = extract_core(
        &directory,
        include_bytes!(env!("SPARROW_CORE_ARCHIVE")),
        env!("SPARROW_CORE_SHA256"),
    )?;
    let mut command = tokio::process::Command::new(executable);
    // Packaged core must never load external code through Node's environment options.
    command.env_remove("NODE_OPTIONS").env_remove("NODE_PATH");
    Ok(command)
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use flate2::{Compression, write::GzEncoder};

    use super::*;
    use crate::testing::TestDirectory;

    fn gzip(bytes: &[u8]) -> Vec<u8> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(bytes).unwrap();
        encoder.finish().unwrap()
    }

    fn digest(bytes: &[u8]) -> String {
        format!("{:x}", Sha256::digest(bytes))
    }

    #[test]
    fn extracts_private_executable_and_reuses_matching_cache() {
        let home = TestDirectory::new();
        let directory = home.0.join("cache/core");
        let archive = gzip(b"core binary");
        let executable = extract_core(&directory, &archive, &digest(b"core binary")).unwrap();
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
            extract_core(&directory, &archive, &digest(b"core binary")).unwrap(),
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
        let executable = extract_core(&home.0, &gzip(b"old core"), &digest(b"old core")).unwrap();
        fs::write(&executable, b"incomplete").unwrap();
        extract_core(&home.0, &gzip(b"new core"), &digest(b"new core")).unwrap();
        assert_eq!(fs::read(executable).unwrap(), b"new core");
        assert_eq!(fs::read_dir(&home.0).unwrap().count(), 1);
    }

    #[test]
    fn repairs_same_length_corruption_without_changing_permissions() {
        let home = TestDirectory::new();
        let archive = gzip(b"core binary");
        let executable = extract_core(&home.0, &archive, &digest(b"core binary")).unwrap();
        fs::write(&executable, b"bad! binary").unwrap();
        assert_eq!(fs::metadata(&executable).unwrap().len(), 11);
        assert_eq!(
            fs::metadata(&executable).unwrap().permissions().mode() & 0o777,
            0o700
        );
        extract_core(&home.0, &archive, &digest(b"core binary")).unwrap();
        assert_eq!(fs::read(executable).unwrap(), b"core binary");
        assert_eq!(fs::read_dir(&home.0).unwrap().count(), 1);
    }

    #[test]
    fn hashes_all_chunks_including_a_partial_tail() {
        let home = TestDirectory::new();
        let file = home.0.join("core");
        let mut bytes = vec![b'x'; 2 * 64 * 1024 + 17];
        fs::write(&file, &bytes).unwrap();
        let original = digest(&bytes);
        assert_eq!(core_digest(&file).unwrap(), original);
        bytes[2 * 64 * 1024 + 16] = b'y';
        fs::write(&file, &bytes).unwrap();
        let changed = core_digest(&file).unwrap();
        assert_eq!(changed, digest(&bytes));
        assert_ne!(changed, original);
    }

    #[test]
    fn repairs_missing_execute_permissions() {
        let home = TestDirectory::new();
        let archive = gzip(b"core");
        let executable = extract_core(&home.0, &archive, &digest(b"core")).unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o600)).unwrap();
        extract_core(&home.0, &archive, &digest(b"core")).unwrap();
        assert_eq!(
            fs::metadata(executable).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }

    #[test]
    fn rejects_truncated_archives() {
        let home = TestDirectory::new();
        assert!(extract_core(&home.0, b"gz", &digest(b"core")).is_err());
    }

    #[test]
    fn concurrent_starts_publish_one_complete_executable() {
        let home = TestDirectory::new();
        let archive = gzip(b"core");
        std::thread::scope(|scope| {
            for _ in 0..4 {
                let directory = &home.0;
                let archive = &archive;
                scope.spawn(move || {
                    let executable = extract_core(directory, archive, &digest(b"core")).unwrap();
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
        assert!(extract_core(&file.join("core"), &gzip(b"core"), &digest(b"core")).is_err());
    }
}
