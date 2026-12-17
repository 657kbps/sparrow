use anyhow::{Context, Result};
use std::{fs, io::Write, path::Path};

pub(super) fn run(images: bool, logs: bool) -> Result<()> {
    anyhow::ensure!(images || logs, "Specify --images or --logs");
    let home = crate::paths::home()?;
    let mut stdout = std::io::stdout().lock();
    if images {
        let directory = crate::core::images::asset_directory(&home);
        let count = clear(&directory, None)?;
        writeln!(stdout, "Removed {count} images")?;
    }
    if logs {
        let directory = crate::logging::directory()?;
        let active = crate::logging::file_path();
        let count = clear(&directory, active.as_deref())?;
        writeln!(stdout, "Removed {count} logs")?;
    }
    Ok(())
}

fn clear(directory: &Path, keep: Option<&Path>) -> Result<usize> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(error) => {
            return Err(error).with_context(|| format!("Cannot read {}", directory.display()));
        }
    };
    let mut removed = 0;
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if keep.is_some_and(|keep| keep == path) {
            continue;
        }
        let result = if entry.file_type()?.is_dir() {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        };
        match result {
            Ok(()) => removed += 1,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("Cannot remove {}", path.display()));
            }
        }
    }
    Ok(removed)
}
