//! Exercise run() on an isolated controlling PTY, not crossterm's global reader
//! in the test runner. Wire this file as a #[cfg(all(test, unix))] child module.
use super::*;
use std::{
    io::{Read, Write},
    os::fd::{AsRawFd, FromRawFd},
    process::{Child, Stdio},
    time::Instant,
};

const ROLE: &str = "SPARROW_TEST_PALETTE_ROLE";
const BEFORE: &str = "typed-before-palette ";
const PASTE: &str = "pasted draft\nsecond line";
const AFTER: &str = " typed-after-palette";
const DELAY: Duration = Duration::from_millis(400);

#[tokio::test]
async fn delayed_bel_palette_replies_preserve_typed_and_pasted_draft() {
    exercise(
        concat!(
            module_path!(),
            "::delayed_bel_palette_replies_preserve_typed_and_pasted_draft"
        ),
        false,
    )
    .await;
}

#[tokio::test]
async fn delayed_split_st_palette_replies_preserve_typed_and_pasted_draft() {
    exercise(
        concat!(
            module_path!(),
            "::delayed_split_st_palette_replies_preserve_typed_and_pasted_draft"
        ),
        true,
    )
    .await;
}

async fn exercise(test: &str, st: bool) {
    // module_path! includes the crate name; libtest's --exact names do not.
    let test = test.split_once("::").expect("qualified test name").1;
    match std::env::var(ROLE).as_deref() {
        Ok("ui") => {
            while unsafe { libc::tcgetpgrp(libc::STDIN_FILENO) != libc::getpgrp() } {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(std::env::var("TERM").unwrap(), "xterm-256color");
            assert!(std::env::var_os("SSH_CONNECTION").is_some());
            assert!(std::env::var_os("COLORTERM").is_none());
            let mut app = crate::ui::render_test::app();
            let original_panel = crate::ui::theme::Theme::panel();
            let (commands, _rx) = mpsc::channel(8);
            let (_tx, mut updates) = mpsc::channel(1);
            run(&mut app, &commands, &mut updates).await.unwrap();
            let draft = app.editor.lines().join("\n");
            assert_eq!(draft, format!("{BEFORE}{PASTE}{AFTER}"));
            assert!(!draft.contains("rgb:"), "OSC reply leaked into draft");
            assert_ne!(
                crate::ui::theme::Theme::panel(),
                original_panel,
                "Late background reply did not update the theme"
            );
            return;
        }
        Ok("shell") => {
            supervise(test, st);
            return;
        }
        _ => {}
    }
    let mut command = tokio::process::Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", test, "--nocapture"])
        .env(ROLE, "shell")
        .env("TERM", "xterm-256color")
        .env("SSH_CONNECTION", "192.0.2.1 12345 192.0.2.2 22")
        .env_remove("COLORTERM")
        .env_remove("COLORFGBG")
        .env_remove("TMUX")
        .env_remove("TERM_PROGRAM")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // SAFETY: this is the only operation after fork and is async-signal-safe.
    // The supervisor acquires a fresh controlling PTY after exec.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let output = tokio::time::timeout(
        Duration::from_secs(25),
        command.spawn().unwrap().wait_with_output(),
    )
    .await
    .expect("Terminal palette PTY test hung")
    .unwrap();
    assert!(
        output.status.success() && contains(&output.stdout, b"running 1 test"),
        "Palette regression failed or subprocess selected no test ({}):\n{}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn supervise(test: &str, st: bool) {
    let (mut master, slave) = pty();
    let fd = slave.as_raw_fd();
    // SAFETY: only the isolated session leader's newly created PTY is affected.
    #[allow(clippy::useless_conversion)]
    let tiocsctty = libc::TIOCSCTTY.into();
    assert_ne!(unsafe { libc::ioctl(fd, tiocsctty, 0) }, -1);
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    use std::os::unix::process::CommandExt;
    command
        .args(["--exact", test, "--nocapture"])
        .env(ROLE, "ui")
        .stdin(slave.try_clone().unwrap())
        .stdout(slave.try_clone().unwrap())
        .stderr(Stdio::inherit())
        .process_group(0);
    let mut child = UiChild(command.spawn().unwrap());
    foreground(fd, child.0.id() as libc::pid_t);
    let mut output = Vec::new();
    let query = expected_query();
    until("startup query and keyboard modes", || {
        drain(&mut master, &mut output);
        contains(&output, &query) && contains(&output, b"\x1b[>3u")
    });
    assert!(query.len() < 1024);
    assert_eq!(color_queries(&output), query);

    // No replies yet: the normal event loop must accept genuine typing. Force
    // a complete repaint after delivery: differential frames may otherwise
    // print each typed character separated by cursor/SGR escape sequences.
    master.write_all(BEFORE.as_bytes()).unwrap();
    delay(&mut master, &mut output);
    resize(&master, 101);
    until("typed draft before replies", || {
        drain(&mut master, &mut output);
        contains(&output, BEFORE.trim_end().as_bytes())
    });
    delay(&mut master, &mut output);

    let targets = std::iter::once("10".to_owned())
        .chain(std::iter::once("11".to_owned()))
        .chain((0..16).map(|index| format!("4;{index}")));
    for (index, target) in targets.enumerate() {
        // Complete header first; hold its payload beyond the former 350 ms
        // startup deadline and crossterm's normal escape ambiguity timeout.
        master
            .write_all(format!("\x1b]{target};rgb:").as_bytes())
            .unwrap();
        delay(&mut master, &mut output);
        let rgb = if target == "11" {
            "ffff/ffff/ffff"
        } else {
            "2222/3333/4444"
        };
        master.write_all(rgb.as_bytes()).unwrap();
        if st {
            // ST is two bytes, potentially delivered in separate PTY reads.
            master.write_all(b"\x1b").unwrap();
            if index == 1 {
                delay(&mut master, &mut output);
            } else {
                std::thread::sleep(Duration::from_millis(20));
            }
            master.write_all(b"\\").unwrap();
        } else {
            // BEL arrives separately from the payload, never as a Ctrl+G key.
            if index == 1 {
                delay(&mut master, &mut output);
            }
            master.write_all(b"\x07").unwrap();
        }
        if index == 8 {
            // Genuine input between complete replies must not be swallowed by
            // a blanket startup filter. Split the bracketed paste across reads.
            master.write_all(b"\x1b[200~").unwrap();
            master.write_all(PASTE.as_bytes()).unwrap();
            std::thread::sleep(Duration::from_millis(20));
            master.write_all(b"\x1b[201~").unwrap();
        }
    }
    master.write_all(AFTER.as_bytes()).unwrap();
    delay(&mut master, &mut output);
    resize(&master, 102);
    until("typed draft after replies", || {
        drain(&mut master, &mut output);
        contains(&output, AFTER.trim_start().as_bytes())
    });
    assert_eq!(
        color_queries(&output),
        query,
        "run() must send exactly the 18 default/ANSI queries, without retries"
    );
    // Ctrl+C currently copies the draft, rather than exiting. Use the actual
    // clean-exit binding so the child can assert the preserved editor contents.
    master.write_all(b"\x04\x04").unwrap();
    until("clean UI exit", || {
        drain(&mut master, &mut output);
        child.0.try_wait().unwrap().is_some()
    });
    assert!(child.0.wait().unwrap().success());
    // Closing the controlling PTY must not kill the successful supervisor.
    unsafe {
        libc::signal(libc::SIGHUP, libc::SIG_IGN);
    }
}

/// On supervisor assertion failures, do not leave a live UI subprocess behind.
struct UiChild(Child);
impl Drop for UiChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn expected_query() -> Vec<u8> {
    let mut query = String::from("\x1b]10;?\x07\x1b]11;?\x07");
    for index in 0..16 {
        query.push_str(&format!("\x1b]4;{index};?\x07"));
    }
    query.into_bytes()
}

/// Inspect actual PTY output, excluding rendering and unrelated title OSCs.
fn color_queries(output: &[u8]) -> Vec<u8> {
    let mut queries = Vec::new();
    let mut remaining = output;
    while let Some(start) = remaining.windows(2).position(|bytes| bytes == b"\x1b]") {
        remaining = &remaining[start..];
        let terminator = remaining.iter().enumerate().find_map(|(index, byte)| {
            if *byte == b'\x07' {
                Some((index, 1))
            } else if remaining[index..].starts_with(b"\x1b\\") {
                Some((index, 2))
            } else {
                None
            }
        });
        let Some((end, terminator_len)) = terminator else {
            break;
        };
        let body = &remaining[2..end];
        if (body.starts_with(b"10;") || body.starts_with(b"11;") || body.starts_with(b"4;"))
            && body.ends_with(b";?")
        {
            queries.extend_from_slice(&remaining[..end + terminator_len]);
        }
        remaining = &remaining[end + terminator_len..];
    }
    queries
}

fn pty() -> (std::fs::File, std::fs::File) {
    let (mut master, mut slave) = (-1, -1);
    let mut size = libc::winsize {
        ws_row: 24,
        ws_col: 100,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let winp: *mut libc::winsize = &mut size;
    // SAFETY: valid output pointers and a valid winsize; no existing fds owned.
    assert_eq!(
        unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                winp,
            )
        },
        0
    );
    // SAFETY: openpty returned these fresh, uniquely owned descriptors.
    let master = unsafe { std::fs::File::from_raw_fd(master) };
    let slave = unsafe { std::fs::File::from_raw_fd(slave) };
    unsafe {
        for fd in [master.as_raw_fd(), slave.as_raw_fd()] {
            assert_ne!(libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC), -1);
        }
        assert_ne!(
            libc::fcntl(master.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK),
            -1
        );
    }
    (master, slave)
}

fn resize(master: &std::fs::File, columns: u16) {
    let size = libc::winsize {
        ws_row: 24,
        ws_col: columns,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // Resize via the master side, matching real terminal emulators; on macOS,
    // TIOCSWINSZ on the slave from an orphaned background pgrp returns EIO.
    // SAFETY: master is our live PTY controller; size is a valid winsize.
    assert_eq!(
        unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCSWINSZ, &size) },
        0
    );
}

fn foreground(fd: i32, group: libc::pid_t) {
    // Like a shell, block SIGTTOU while transferring foreground ownership.
    unsafe {
        let mut blocked = std::mem::zeroed();
        let mut previous = std::mem::zeroed();
        libc::sigemptyset(&mut blocked);
        libc::sigaddset(&mut blocked, libc::SIGTTOU);
        assert_eq!(
            libc::pthread_sigmask(libc::SIG_BLOCK, &blocked, &mut previous),
            0
        );
        let result = libc::tcsetpgrp(fd, group);
        assert_eq!(
            libc::pthread_sigmask(libc::SIG_SETMASK, &previous, std::ptr::null_mut()),
            0
        );
        assert_eq!(result, 0);
    }
}

fn until(phase: &str, mut predicate: impl FnMut() -> bool) {
    let start = Instant::now();
    while !predicate() {
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "PTY handshake timed out: {phase}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn delay(master: &mut std::fs::File, output: &mut Vec<u8>) {
    let start = Instant::now();
    while start.elapsed() < DELAY {
        drain(master, output);
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn drain(master: &mut std::fs::File, output: &mut Vec<u8>) {
    let mut bytes = [0u8; 8192];
    loop {
        match master.read(&mut bytes) {
            Ok(0) => return,
            Ok(n) => output.extend_from_slice(&bytes[..n]),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => panic!("Cannot read PTY output: {error}"),
        }
    }
}

fn contains(output: &[u8], text: &[u8]) -> bool {
    output.windows(text.len()).any(|bytes| bytes == text)
}
