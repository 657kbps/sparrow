//! Run the real Bash tool under a controlling PTY, without changing the test
//! runner's session/terminal or depending on the developer having a terminal.
use super::*;
use std::os::fd::FromRawFd;

const CHILD_ENV: &str = "SPARROW_TEST_TOOL_CONTROLLING_TTY";
const TEST_NAME: &str = "core::tools::tty_tests::bash_cannot_steal_controlling_terminal";

#[tokio::test]
async fn bash_cannot_steal_controlling_terminal() {
    if std::env::var_os(CHILD_ENV).is_some() {
        exercise_tools().await;
        return;
    }

    let mut master = -1;
    let mut slave = -1;
    // SAFETY: openpty writes two valid descriptors on success. No name buffer
    // or custom terminal settings are supplied; both descriptors get RAII owners.
    assert_eq!(
        unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        },
        0,
        "Cannot allocate test PTY: {}",
        std::io::Error::last_os_error()
    );
    let master = unsafe { std::fs::File::from_raw_fd(master) };
    let slave = unsafe { std::fs::File::from_raw_fd(slave) };
    // SAFETY: both descriptors are owned above. Do not leak the master into
    // descendants; stdin is separately duplicated from the slave by Command.
    unsafe {
        use std::os::fd::AsRawFd;
        for fd in [master.as_raw_fd(), slave.as_raw_fd()] {
            assert_ne!(libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC), -1);
        }
    }
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", TEST_NAME, "--nocapture"])
        .env(CHILD_ENV, "1")
        .stdin(Stdio::from(slave))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // SAFETY: only async-signal-safe syscalls are used after fork. The child,
    // not the test runner, acquires the PTY as its controlling terminal.
    unsafe {
        command.pre_exec(|| {
            #[allow(clippy::useless_conversion)]
            let tiocsctty = libc::TIOCSCTTY.into();
            if libc::setsid() == -1 || libc::ioctl(libc::STDIN_FILENO, tiocsctty, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = command.spawn().unwrap();
    let output = tokio::time::timeout(Duration::from_secs(10), child.wait_with_output())
        .await
        .expect("PTY test hung or was suspended by terminal job control")
        .unwrap();
    // Keep the master alive until the child exits, preventing an unrelated SIGHUP.
    drop(master);
    assert!(
        output.status.success(),
        "PTY regression failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn assert_foreground() {
    // SAFETY: read-only queries on the subprocess's controlling terminal.
    unsafe {
        assert_eq!(libc::getsid(0), libc::getpid());
        assert_eq!(libc::tcgetpgrp(libc::STDIN_FILENO), libc::getpgrp());
    }
}

async fn exercise_tools() {
    assert_foreground();
    let root = tempfile::tempdir().unwrap();
    // Opening /dev/tty must fail even though Sparrow itself has a controlling
    // terminal. Interactive shells still execute with the tool's usual pipes.
    let probe = r#"
if ( : </dev/tty ) 2>/dev/null; then
    echo 'tool still has the parent controlling terminal'
    exit 1
fi
bash --noprofile --norc -i -c 'echo bash-interactive-ok' || exit
if command -v zsh >/dev/null; then
    zsh -f -i -c 'echo zsh-interactive-ok' || exit
fi
echo isolated
"#;
    for mode in ["success", "timeout", "cancel"] {
        let cancel = CancellationToken::new();
        let command = if mode == "success" {
            probe.to_owned()
        } else {
            format!("{probe}\nsleep 60")
        };
        let future = bash(
            BashArgs {
                command,
                background: false,
                timeout: Some(if mode == "timeout" { 0.3 } else { 5.0 }),
            },
            root.path(),
            &cancel,
        );
        tokio::pin!(future);
        let mut poll = tokio::time::interval(Duration::from_millis(10));
        let started = std::time::Instant::now();
        let result = loop {
            tokio::select! {
                result = &mut future => break result.unwrap(),
                _ = poll.tick() => {
                    assert_foreground();
                    if mode == "cancel" && started.elapsed() >= Duration::from_millis(300) {
                        cancel.cancel();
                    }
                }
            }
        };
        assert_foreground();
        assert!(result.text.contains("isolated"), "{}", result.text);
        assert!(
            result.text.contains("bash-interactive-ok"),
            "{}",
            result.text
        );
        assert_eq!(result.is_error, mode != "success", "{}", result.text);
        if mode == "timeout" {
            assert!(result.text.contains("Command timed out"), "{}", result.text);
        } else if mode == "cancel" {
            assert!(result.text.contains("Command cancelled"), "{}", result.text);
        }
    }
}
