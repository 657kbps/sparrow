//! Landlock restricts only filesystem mutation; reads, exec and networking stay
//! available. ABI 3 is required so O_TRUNC cannot bypass the write fence.
use anyhow::{Context, Result, ensure};
use std::{
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::ffi::OsStrExt,
    },
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::process::Command;

const WRITE_FILE: u64 = 1 << 1;
const REMOVE_DIR: u64 = 1 << 4;
const REMOVE_FILE: u64 = 1 << 5;
const MAKE_CHAR: u64 = 1 << 6;
const MAKE_DIR: u64 = 1 << 7;
const MAKE_REG: u64 = 1 << 8;
const MAKE_SOCK: u64 = 1 << 9;
const MAKE_FIFO: u64 = 1 << 10;
const MAKE_BLOCK: u64 = 1 << 11;
const MAKE_SYM: u64 = 1 << 12;
const REFER: u64 = 1 << 13;
const TRUNCATE: u64 = 1 << 14;
const IOCTL_DEV: u64 = 1 << 15;
const WRITES: u64 = WRITE_FILE
    | REMOVE_DIR
    | REMOVE_FILE
    | MAKE_CHAR
    | MAKE_DIR
    | MAKE_REG
    | MAKE_SOCK
    | MAKE_FIFO
    | MAKE_BLOCK
    | MAKE_SYM
    | REFER
    | TRUNCATE;
#[repr(C)]
struct RulesetAttr {
    handled_access_fs: u64,
}
#[repr(C, packed)]
struct PathBeneathAttr {
    allowed_access: u64,
    parent_fd: i32,
}

fn syscall_result(result: libc::c_long) -> std::io::Result<libc::c_long> {
    if result == -1 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(result)
    }
}
fn add_path(ruleset: &OwnedFd, path: &Path, rights: u64) -> Result<()> {
    let path_c = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    // O_PATH handles pin the exact canonical roots used when preparing this call.
    let fd =
        syscall_result(unsafe { libc::open(path_c.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) } as _)
            .with_context(|| format!("Cannot open sandbox root {}", path.display()))?;
    let fd = unsafe { OwnedFd::from_raw_fd(fd as i32) };
    let attr = PathBeneathAttr {
        allowed_access: rights,
        parent_fd: fd.as_raw_fd(),
    };
    syscall_result(unsafe {
        libc::syscall(
            libc::SYS_landlock_add_rule,
            ruleset.as_raw_fd(),
            1u32,
            &attr,
            0u32,
        )
    })
    .with_context(|| format!("Cannot allow sandbox root {}", path.display()))?;
    Ok(())
}
/// Device nodes are optional: a container without devpts loses PTYs, not the
/// entire shell sandbox, so a missing path simply grants nothing.
fn add_path_if_present(ruleset: &OwnedFd, path: &Path, rights: u64) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => add_path(ruleset, path, rights),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("Cannot inspect {}", path.display())),
    }
}
pub(super) fn configure(
    command: &mut Command,
    workspace: &Path,
    writable_roots: &[PathBuf],
) -> Result<()> {
    let abi = syscall_result(unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<()>(),
            0usize,
            1u32,
        )
    })
    .context("Landlock is not enabled by this kernel")?;
    ensure!(
        abi >= 3,
        "Landlock ABI 3 or later is required (found {abi})"
    );
    let rights = WRITES | if abi >= 5 { IOCTL_DEV } else { 0 };
    let attr = RulesetAttr {
        handled_access_fs: rights,
    };
    let fd = syscall_result(unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            &attr,
            std::mem::size_of_val(&attr),
            0u32,
        )
    })
    .context("Cannot create Landlock write ruleset")?;
    let ruleset = Arc::new(unsafe { OwnedFd::from_raw_fd(fd as i32) });
    add_path(&ruleset, workspace, rights)?;
    // Shared OS temp is writable by default for ordinary tool and service scratch files.
    add_path_if_present(&ruleset, Path::new("/tmp"), rights)?;
    for root in writable_roots {
        add_path_if_present(&ruleset, root, rights)?;
    }
    // Shells and ordinary programs commonly redirect output to the null device.
    add_path(
        &ruleset,
        Path::new("/dev/null"),
        WRITE_FILE | TRUNCATE | if abi >= 5 { IOCTL_DEV } else { 0 },
    )?;
    // Opening the clone device for writing is how every PTY is allocated:
    // `openpty`, `script`, `ssh -t`, `tmux` and PTY-driven tests. Landlock treats
    // that O_RDWR open as a file write, so the clone device and the slave subtree
    // must be writable, including the unlocking ioctls on both sides of the pair.
    let pty = WRITE_FILE | if abi >= 5 { IOCTL_DEV } else { 0 };
    add_path_if_present(&ruleset, Path::new("/dev/ptmx"), pty)?;
    add_path_if_present(&ruleset, Path::new("/dev/pts"), pty)?;
    // `/dev/tty` always names the caller's own controlling terminal, so it adds
    // no reach beyond the slave subtree above. Terminal libraries open it to
    // read the window size and to probe keyboard support; without it every size
    // query fails and a resize never reaches the application.
    add_path_if_present(&ruleset, Path::new("/dev/tty"), pty)?;
    // Only async-signal-safe syscalls here: all memory allocation, filesystem
    // discovery and policy construction happened in the parent before fork.
    unsafe {
        command.pre_exec(move || {
            syscall_result(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) as _)?;
            syscall_result(libc::syscall(
                libc::SYS_landlock_restrict_self,
                ruleset.as_raw_fd(),
                0u32,
            ))?;
            Ok(())
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn non_tmp_dir(prefix: &str) -> tempfile::TempDir {
        let target = std::env::current_dir().unwrap().join("target");
        std::fs::create_dir_all(&target).unwrap();
        tempfile::Builder::new()
            .prefix(prefix)
            .tempdir_in(target)
            .unwrap()
    }

    #[tokio::test]
    async fn shell_writes_are_kernel_confined_including_descendants_and_links() {
        let workspace = non_tmp_dir("sparrow-sandbox-workspace-");
        let outside = non_tmp_dir("sparrow-sandbox-outside-");
        std::fs::write(outside.path().join("existing"), "unchanged").unwrap();
        std::os::unix::fs::symlink(outside.path(), workspace.path().join("escape")).unwrap();
        let temp_root = tempfile::tempdir().unwrap();
        let tmp_available = temp_root.path().starts_with("/tmp");
        let tmp_file = temp_root.path().join("tmp-write");
        let mut command = Command::new("bash");
        command
            .args([
                "-c",
                r#"
set -eu
cat "$OUT/existing"
printf ok > inside
if [ -n "${TMP_TEST:-}" ]; then printf ok > "$TMP_TEST"; fi
! bash -c 'printf bad > "$OUT/new"'
! sh -c 'printf bad > escape/new'
! truncate -s 0 "$OUT/existing"
! rm "$OUT/existing"
! mv "$OUT/existing" moved
! ln "$OUT/existing" hardlink
[ "$(cat "$OUT/existing")" = unchanged ]
"#,
            ])
            .current_dir(workspace.path())
            .env("OUT", outside.path())
            .env(
                "TMP_TEST",
                if tmp_available {
                    tmp_file.to_str().unwrap()
                } else {
                    ""
                },
            );
        if let Err(error) = configure(&mut command, workspace.path(), &[]) {
            eprintln!("Landlock unavailable, fail-closed configuration verified: {error:#}");
            assert!(error.to_string().contains("Landlock"));
            return;
        }
        let output = command.output().await.unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            std::fs::read_to_string(workspace.path().join("inside")).unwrap(),
            "ok"
        );
        if tmp_available {
            assert_eq!(std::fs::read_to_string(&tmp_file).unwrap(), "ok");
        }
        assert!(!outside.path().join("new").exists());
        assert_eq!(
            std::fs::read_to_string(outside.path().join("existing")).unwrap(),
            "unchanged"
        );
    }

    #[tokio::test]
    async fn configured_writable_roots_are_writable_without_widening_other_paths() {
        let workspace = non_tmp_dir("sparrow-sandbox-workspace-");
        let extra = non_tmp_dir("sparrow-sandbox-extra-");
        let outside = non_tmp_dir("sparrow-sandbox-outside-");
        let mut command = Command::new("bash");
        command
            .args([
                "-c",
                r#"
set -eu
printf ok > "$EXTRA/allowed"
! printf bad > "$OUTSIDE/denied"
"#,
            ])
            .current_dir(workspace.path())
            .env("EXTRA", extra.path())
            .env("OUTSIDE", outside.path());
        if let Err(error) = configure(
            &mut command,
            workspace.path(),
            &[extra.path().to_path_buf()],
        ) {
            eprintln!("Landlock unavailable, fail-closed configuration verified: {error:#}");
            assert!(error.to_string().contains("Landlock"));
            return;
        }
        let output = command.output().await.unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            std::fs::read_to_string(extra.path().join("allowed")).unwrap(),
            "ok"
        );
        assert!(!outside.path().join("denied").exists());
    }

    // PTY allocation is a real capability, not an accident of the fence: PTY
    // driven tests, `script`, `ssh -t` and `tmux` all open the clone device for
    // writing, and terminal libraries query the size through `/dev/tty`.
    // Granting both must not widen the file fence around ordinary files.
    const PTY_PROBE: &str = r#"
import os, pty, fcntl, termios, struct, sys
master, slave = pty.openpty()
fcntl.ioctl(slave, termios.TIOCSCTTY, 0)
fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 101, 0, 0))
tty = os.open("/dev/tty", os.O_RDONLY)
rows, columns = struct.unpack("HHHH", fcntl.ioctl(tty, termios.TIOCGWINSZ, b"\0" * 8))[:2]
if (rows, columns) != (24, 101):
    sys.exit(f"window size {rows}x{columns}")
"#;

    fn pty_probe() -> Command {
        let mut command = Command::new("python3");
        command.args(["-c", PTY_PROBE]);
        // SAFETY: only an async-signal-safe syscall runs after fork, and a
        // controlling terminal can only be claimed by a session leader.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        command
    }

    #[tokio::test]
    async fn shell_allocates_pseudo_terminals_without_widening_the_write_fence() {
        let workspace = non_tmp_dir("sparrow-sandbox-workspace-");
        let outside = non_tmp_dir("sparrow-sandbox-outside-");
        let mut command = Command::new("bash");
        command
            .args([
                "-c",
                r#"
set -eu
# The clone device is exactly what openpty() opens for writing first.
exec 3<>/dev/ptmx
! printf bad > "$OUT/new"
[ ! -e "$OUT/new" ]
"#,
            ])
            .current_dir(workspace.path())
            .env("OUT", outside.path());
        if let Err(error) = configure(&mut command, workspace.path(), &[]) {
            eprintln!("Landlock unavailable, fail-closed configuration verified: {error:#}");
            assert!(error.to_string().contains("Landlock"));
            return;
        }
        let output = command.output().await.unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );

        // The unconfined run decides whether this host can answer the question
        // at all. Landlock domains stack, so a caller that is already restricted
        // (a test running inside another sandbox) or a host without python3
        // proves nothing about this ruleset.
        let baseline = match pty_probe().output().await {
            Ok(output) => output,
            Err(error) => {
                eprintln!("No PTY probe available ({error}); policy not asserted");
                return;
            }
        };
        if !baseline.status.success() {
            eprintln!(
                "Host PTY probe failed ({}); policy not asserted",
                String::from_utf8_lossy(&baseline.stderr).trim()
            );
            return;
        }

        let mut confined = pty_probe();
        confined.current_dir(workspace.path());
        configure(&mut confined, workspace.path(), &[]).unwrap();
        let output = confined.output().await.unwrap();
        assert!(
            output.status.success(),
            "Sandboxed PTY allocation or size query failed ({}): {}",
            String::from_utf8_lossy(&output.stdout).trim(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
}
