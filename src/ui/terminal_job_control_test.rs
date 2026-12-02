//! A subprocess acts as a job-controlling shell on its own PTY. This keeps
//! setsid, tcsetpgrp, signals and crossterm's global reader out of the test runner.
use super::*;
use std::{
    io::{Read, Write},
    os::fd::{AsRawFd, FromRawFd},
    process::{Child, Stdio},
    time::Instant,
};

const ROLE: &str = "SPARROW_TEST_SUSPEND_ROLE";
const TEST: &str =
    "ui::terminal::job_control_tests::suspend_restores_terminal_and_foreground_resume_keeps_draft";
const DRAFT: &str = "draft-survives-suspend";

#[tokio::test]
async fn suspend_restores_terminal_and_foreground_resume_keeps_draft() {
    match std::env::var(ROLE).as_deref() {
        Ok("ui") => {
            // The supervisor hands us the foreground just after spawn.
            while unsafe { libc::tcgetpgrp(libc::STDIN_FILENO) != libc::getpgrp() } {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let mut app = crate::ui::render_test::app();
            app.editor.insert_str(DRAFT);
            let (commands, _rx) = mpsc::channel(8);
            let (_tx, mut updates) = mpsc::channel(1);
            run(&mut app, &commands, &mut updates).await.unwrap();
            assert_eq!(app.editor.lines().join("\n"), DRAFT);
            return;
        }
        Ok("shell") => {
            supervise();
            return;
        }
        _ => {}
    }
    let mut command = tokio::process::Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", TEST, "--nocapture"])
        .env(ROLE, "shell")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // SAFETY: only the async-signal-safe syscall is used after fork. The test
    // shell is a session leader, but acquires its own PTY only after exec.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let output = tokio::time::timeout(
        Duration::from_secs(15),
        command.spawn().unwrap().wait_with_output(),
    )
    .await
    .expect("Job-control test hung")
    .unwrap();
    assert!(
        output.status.success(),
        "Job-control regression failed ({}):\n{}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn only_control_z_is_a_suspend_key_and_all_key_kinds_are_consumed() {
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
    for kind in [
        KeyEventKind::Press,
        KeyEventKind::Repeat,
        KeyEventKind::Release,
    ] {
        let key = KeyEvent::new_with_kind(KeyCode::Char('z'), KeyModifiers::CONTROL, kind);
        assert!(job_control::is_suspend_key(&Event::Key(key)));
    }
    for key in [
        KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE),
        KeyEvent::new(KeyCode::Char('z'), KeyModifiers::ALT),
        KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
    ] {
        assert!(!job_control::is_suspend_key(&Event::Key(key)));
    }
    assert!(!job_control::is_suspend_key(&Event::Resize(80, 24)));
}

const EXIT_ROLE: &str = "SPARROW_TEST_EXIT_ROLE";
const EXIT_TEST: &str =
    "ui::terminal::job_control_tests::csi_u_repeat_does_not_exit_before_second_press";

#[tokio::test]
async fn csi_u_repeat_does_not_exit_before_second_press() {
    match std::env::var(EXIT_ROLE).as_deref() {
        Ok("ui") => {
            while unsafe { libc::tcgetpgrp(libc::STDIN_FILENO) != libc::getpgrp() } {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let mut app = crate::ui::render_test::app();
            let (commands, _rx) = mpsc::channel(8);
            let (_tx, mut updates) = mpsc::channel(1);
            run(&mut app, &commands, &mut updates).await.unwrap();
            return;
        }
        Ok("shell") => {
            supervise_exit_repeat();
            return;
        }
        _ => {}
    }
    let mut command = tokio::process::Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", EXIT_TEST, "--nocapture"])
        .env(EXIT_ROLE, "shell")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // SAFETY: only an async-signal-safe syscall runs in the forked child.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let output = tokio::time::timeout(
        Duration::from_secs(15),
        command.spawn().unwrap().wait_with_output(),
    )
    .await
    .expect("Exit repeat regression test hung")
    .unwrap();
    assert!(
        output.status.success(),
        "Exit repeat regression failed ({}):\n{}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn supervise_exit_repeat() {
    let (mut master, slave) = pty();
    let fd = slave.as_raw_fd();
    #[allow(clippy::useless_conversion)]
    let tiocsctty = libc::TIOCSCTTY.into();
    assert_ne!(unsafe { libc::ioctl(fd, tiocsctty, 0) }, -1);
    let original = termios(fd);
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    use std::os::unix::process::CommandExt;
    command
        .args(["--exact", EXIT_TEST, "--nocapture"])
        .env(EXIT_ROLE, "ui")
        .stdin(slave.try_clone().unwrap())
        .stdout(slave.try_clone().unwrap())
        .stderr(Stdio::inherit())
        .process_group(0);
    let mut child = command.spawn().unwrap();
    foreground(fd, child.id() as libc::pid_t);
    let mut output = Vec::new();
    until(|| {
        drain(&mut master, &mut output);
        contains(&output, "\x1b[>3u")
    });
    assert_eq!(termios(fd).c_lflag & libc::ICANON, 0);

    // Send CSI-u Ctrl+D: Press, Repeat, Release.
    // In Kitty keyboard protocol: codepoint 100 ('d'), modifier 5 (Ctrl).
    // Event types: :1 = Press, :2 = Repeat, :3 = Release.
    master.write_all(b"\x1b[100;5:1u").unwrap();
    master.write_all(b"\x1b[100;5:2u").unwrap();
    master.write_all(b"\x1b[100;5:3u").unwrap();
    std::thread::sleep(Duration::from_millis(100));
    assert!(
        child.try_wait().unwrap().is_none(),
        "Ctrl+D repeat must not trigger exit before second press"
    );

    // Second press exits normally.
    master.write_all(b"\x1b[100;5:1u").unwrap();
    until(|| child.try_wait().unwrap().is_some());
    assert!(child.wait().unwrap().success());
    drain(&mut master, &mut output);
    assert_eq!(
        output
            .windows(b"\x1b[<1u".len())
            .filter(|bytes| *bytes == b"\x1b[<1u")
            .count(),
        1,
        "Normal exit must restore the keyboard stack exactly once"
    );
    foreground(fd, unsafe { libc::getpgrp() });
    assert_termios(fd, &original);
    unsafe {
        libc::signal(libc::SIGHUP, libc::SIG_IGN);
    }
}

fn supervise() {
    let (mut master, slave) = pty();
    let fd = slave.as_raw_fd();
    // SAFETY: the isolated supervisor is a session leader with no controlling
    // terminal yet. It exclusively owns this PTY, not the developer's terminal.
    #[allow(clippy::useless_conversion)]
    let tiocsctty = libc::TIOCSCTTY.into();
    assert_ne!(unsafe { libc::ioctl(fd, tiocsctty, 0) }, -1);
    let original = termios(fd);
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    use std::os::unix::process::CommandExt;
    command
        .args(["--exact", TEST, "--nocapture"])
        .env(ROLE, "ui")
        .stdin(slave.try_clone().unwrap())
        .stdout(slave.try_clone().unwrap())
        .stderr(Stdio::inherit())
        .process_group(0);
    let mut child = command.spawn().unwrap();
    foreground(fd, child.id() as libc::pid_t);
    let mut output = Vec::new();
    until(|| {
        drain(&mut master, &mut output);
        contains(&output, DRAFT) && contains(&output, "\x1b[>3u")
    });
    assert_eq!(termios(fd).c_lflag & libc::ICANON, 0);

    for ctrl_z in [true, false, true] {
        output.clear();
        if ctrl_z {
            // Raw mode has ISIG disabled: the UI must interpret this key itself.
            master.write_all(b"\x1a").unwrap();
        } else {
            send(&child, libc::SIGTSTP);
        }
        wait_stopped(&child);
        foreground(fd, unsafe { libc::getpgrp() });
        assert_termios(fd, &original);
        drain(&mut master, &mut output);
        for sequence in [
            "\x1b[<1u",    // pop keyboard enhancement flags
            "\x1b[?2004l", // bracketed paste off
            "\x1b[?1004l", // focus reports off
            "\x1b[?1000l", // mouse capture off
            "\x1b[?1006l", // SGR mouse reports off
            "\x1b[?1049l", // alternate screen left
            "\x1b[?25h",   // cursor visible even when an overlay hid it
            "\x1b[23;0t",  // original terminal title restored
        ] {
            assert!(
                contains(&output, sequence),
                "Missing restore sequence {sequence:?}"
            );
        }

        assert_eq!(
            output
                .windows(b"\x1b[<1u".len())
                .filter(|bytes| *bytes == b"\x1b[<1u")
                .count(),
            1,
            "A suspension must pop the keyboard stack exactly once"
        );

        // `bg` sends SIGCONT without granting foreground ownership. Modes must
        // remain restored, and the input poller must not steal the shell's input.
        output.clear();
        send(&child, libc::SIGCONT);
        std::thread::sleep(Duration::from_millis(150));
        assert_termios(fd, &original);
        drain(&mut master, &mut output);
        assert!(!contains(&output, "\x1b[?1049h"));
        assert!(!contains(&output, "\x1b[>3u"));
        master.write_all(b"shell-input\n").unwrap();
        let mut ready = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        assert_eq!(unsafe { libc::poll(&mut ready, 1, 1000) }, 1);
        let mut input = [0u8; 64];
        let n = unsafe { libc::read(fd, input.as_mut_ptr().cast(), input.len()) };
        assert!(n > 0);
        assert_eq!(&input[..n as usize], b"shell-input\n");
        let mut status = 0;
        assert_eq!(
            unsafe {
                libc::waitpid(
                    child.id() as i32,
                    &mut status,
                    libc::WNOHANG | libc::WUNTRACED,
                )
            },
            0,
            "Background continuation unexpectedly exited or stopped: {status}"
        );

        // Also resize while stopped/backgrounded. A SIGWINCH must not restart
        // the old event stream; foreground resume picks up the new dimensions.
        let size = libc::winsize {
            ws_row: if ctrl_z { 24 } else { 30 },
            ws_col: if ctrl_z { 80 } else { 100 },
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        assert_eq!(
            unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCSWINSZ, &size) },
            0
        );
        // `fg` restores foreground ownership, then sends SIGCONT. The UI must
        // rebuild the screen even if its cached content has not changed.
        output.clear();
        foreground(fd, child.id() as libc::pid_t);
        send(&child, libc::SIGCONT);
        until(|| {
            drain(&mut master, &mut output);
            contains(&output, "\x1b[>3u") && contains(&output, DRAFT)
        });
        assert_eq!(termios(fd).c_lflag & libc::ICANON, 0);
        assert!(contains(&output, "\x1b[?2004h"));
        assert!(contains(&output, "\x1b[?1000h"));
        assert!(contains(&output, "\x1b[?1004h"));
    }
    master.write_all(b"\x04\x04").unwrap(); // Double Ctrl+D exits normally after resume.
    until(|| child.try_wait().unwrap().is_some());
    assert!(child.wait().unwrap().success());
    drain(&mut master, &mut output);
    assert_eq!(
        output
            .windows(b"\x1b[<1u".len())
            .filter(|bytes| *bytes == b"\x1b[<1u")
            .count(),
        1,
        "Normal exit after resume must restore the keyboard stack exactly once"
    );
    foreground(fd, unsafe { libc::getpgrp() });
    assert_termios(fd, &original);
    // Closing the master hangs up the supervisor's controlling terminal. The
    // UI has already exited; ignore that teardown-only signal in this process.
    unsafe {
        libc::signal(libc::SIGHUP, libc::SIG_IGN);
    }
}

fn pty() -> (std::fs::File, std::fs::File) {
    let (mut master, mut slave) = (-1, -1);
    let mut size = libc::winsize {
        ws_row: 24,
        ws_col: 80,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let winp: *mut libc::winsize = &mut size;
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
    let master = unsafe { std::fs::File::from_raw_fd(master) };
    let slave = unsafe { std::fs::File::from_raw_fd(slave) };
    // Only the duplicated stdin/stdout may reach the UI. In particular, keeping
    // the master out of it guarantees PTY hangup kills the UI if the supervisor fails.
    unsafe {
        assert_ne!(
            libc::fcntl(master.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC),
            -1
        );
        assert_ne!(
            libc::fcntl(slave.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC),
            -1
        );
        assert_ne!(
            libc::fcntl(master.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK),
            -1
        );
    }
    (master, slave)
}

fn foreground(fd: i32, group: libc::pid_t) {
    // A real shell blocks SIGTTOU while transferring foreground ownership.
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

fn termios(fd: i32) -> libc::termios {
    let mut mode = unsafe { std::mem::zeroed() };
    assert_eq!(unsafe { libc::tcgetattr(fd, &mut mode) }, 0);
    mode
}

fn assert_termios(fd: i32, original: &libc::termios) {
    let mode = termios(fd);
    assert_eq!(mode.c_iflag, original.c_iflag);
    assert_eq!(mode.c_oflag, original.c_oflag);
    assert_eq!(mode.c_cflag, original.c_cflag);
    assert_eq!(mode.c_lflag, original.c_lflag);
    assert_eq!(mode.c_cc, original.c_cc);
}

fn send(child: &Child, signal: i32) {
    assert_eq!(unsafe { libc::kill(child.id() as i32, signal) }, 0);
}

fn wait_stopped(child: &Child) {
    until(|| {
        let mut status = 0;
        let pid = unsafe {
            libc::waitpid(
                child.id() as i32,
                &mut status,
                libc::WUNTRACED | libc::WNOHANG,
            )
        };
        assert!(pid >= 0);
        if pid == 0 {
            return false;
        }
        assert!(
            libc::WIFSTOPPED(status),
            "UI exited instead of suspending: {status}"
        );
        assert_eq!(libc::WSTOPSIG(status), libc::SIGSTOP);
        true
    });
}

fn until(mut predicate: impl FnMut() -> bool) {
    let start = Instant::now();
    while !predicate() {
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "PTY handshake timed out"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn drain(master: &mut std::fs::File, output: &mut Vec<u8>) {
    let mut buffer = [0u8; 8192];
    loop {
        match master.read(&mut buffer) {
            Ok(0) => return,
            Ok(n) => output.extend_from_slice(&buffer[..n]),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => panic!("Cannot read PTY output: {error}"),
        }
    }
}

fn contains(output: &[u8], text: &str) -> bool {
    output
        .windows(text.len())
        .any(|window| window == text.as_bytes())
}
