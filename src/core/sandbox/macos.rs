//! macOS Seatbelt write fence. The sandbox applies before exec, so the shell
//! and every child inherit the same file-write restrictions. Reads, process
//! creation and networking remain available, matching the Linux backend.
use anyhow::{Context, Result};
use std::{
    ffi::{CStr, CString},
    io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};
use tokio::process::Command;

#[link(name = "System")]
unsafe extern "C" {
    fn sandbox_init(
        profile: *const libc::c_char,
        flags: u64,
        errorbuf: *mut *mut libc::c_char,
    ) -> libc::c_int;
    fn sandbox_free_error(errorbuf: *mut libc::c_char);
}

fn quote(path: &Path) -> String {
    String::from_utf8_lossy(path.as_os_str().as_bytes())
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
}

fn profile(
    workspace: &Path,
    temp: &Path,
    writable_roots: &[PathBuf],
    denied_paths: &[PathBuf],
) -> String {
    // `allow default` keeps reads, exec and networking unrestricted. The global
    // write deny is narrowed only by the explicit writable roots below. The
    // explicit allows are emitted after the deny so they override it for the
    // listed subpaths, and any protected paths (such as `.git/hooks` and
    // `.git/config`) are denied after the allows so they stay read-only.
    let mut roots = vec![workspace.to_path_buf(), temp.to_path_buf()];
    roots.extend(writable_roots.iter().cloned());
    if let Ok(canonical) = std::fs::canonicalize(temp) {
        if canonical != temp {
            roots.push(canonical);
        }
    }
    let mut rules = String::new();
    for root in roots {
        rules.push_str(&format!(" (subpath \"{}\")", quote(&root)));
    }
    let mut denied = String::new();
    for path in denied_paths {
        denied.push_str(&format!(" (subpath \"{}\")", quote(path)));
    }
    let deny_line = if denied.is_empty() {
        String::new()
    } else {
        format!("(deny file-write*{denied})\n")
    };
    format!(
        "(version 1)\n\
         (allow default)\n\
         (deny file-write*)\n\
         (allow file-write*{rules} (literal \"/dev/null\"))\n\
         {deny_line}"
    )
}

pub(super) fn configure(
    command: &mut Command,
    workspace: &Path,
    temp: &Path,
    writable_roots: &[PathBuf],
    denied_paths: &[PathBuf],
) -> Result<()> {
    let profile = CString::new(profile(workspace, temp, writable_roots, denied_paths))
        .context("Sandbox profile contains an interior NUL byte")?;
    // `sandbox_init` is a public libSystem entry point even though the
    // sandbox-exec(1) command is deprecated. It applies to this child only:
    // the closure body inherits this unsafe context and runs in the forked
    // child before exec.
    unsafe {
        command.pre_exec(move || {
            let mut error = std::ptr::null_mut();
            if sandbox_init(profile.as_ptr(), 0, &mut error) == 0 {
                return Ok(());
            }
            let message = if error.is_null() {
                "sandbox_init failed".to_owned()
            } else {
                let message = CStr::from_ptr(error).to_string_lossy().into_owned();
                sandbox_free_error(error);
                message
            };
            Err(io::Error::new(io::ErrorKind::PermissionDenied, message))
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_allows_configured_writable_roots_and_denies_protected_paths() {
        let profile = profile(
            Path::new("/work"),
            Path::new("/private/tmp/session"),
            &[PathBuf::from("/run/extra")],
            &[PathBuf::from("/work/.git/hooks")],
        );
        assert!(profile.contains("(subpath \"/work\")"));
        assert!(profile.contains("(subpath \"/private/tmp/session\")"));
        assert!(profile.contains("(subpath \"/run/extra\")"));
        assert!(profile.contains("(literal \"/dev/null\")"));
        assert!(profile.contains("(deny file-write* (subpath \"/work/.git/hooks\"))"));
    }
}
