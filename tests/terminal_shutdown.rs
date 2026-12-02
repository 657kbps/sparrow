//! Exercise the real TUI on a private controlling terminal, with a model that
//! starts a background bash task just as an agent would start a dev server.
#![cfg(unix)]

use axum::{Json, Router, routing::post};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::{Read, Write},
    os::fd::{AsRawFd, FromRawFd},
    path::{Path, PathBuf},
    process::{Child, Command},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

struct ModelServer {
    url: String,
    stop: CancellationToken,
    thread: Option<thread::JoinHandle<()>>,
}

impl ModelServer {
    fn start() -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let stop = CancellationToken::new();
        let stopped = stop.clone();
        let thread = thread::spawn(move || {
            // The test's synchronous PTY waits must not block the HTTP server.
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let first = Arc::new(AtomicBool::new(true));
                let app = Router::new().route("/v1/chat/completions", post(move |Json(_body): Json<Value>| {
                    let first = first.clone();
                    async move {
                        let delta = if first.swap(false, Ordering::Relaxed) {
                            json!({"tool_calls":[{"index":0,"id":"dev-server","type":"function","function":{
                                "name":"bash",
                                "arguments":json!({"command":"sleep 60 & printf '%s\\n%s\\n' \"$$\" \"$!\" > child-pids; wait", "background":true}).to_string()
                            }}]})
                        } else { json!({"content":"Server started"}) };
                        let reason = if delta.get("tool_calls").is_some() { "tool_calls" } else { "stop" };
                        ([("content-type", "text/event-stream")], format!("data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                            json!({"choices":[{"index":0,"delta":delta,"finish_reason":null}]}),
                            json!({"choices":[{"index":0,"delta":{},"finish_reason":reason}]})))
                    }
                }));
                axum::serve(tokio::net::TcpListener::from_std(listener).unwrap(), app)
                    .with_graceful_shutdown(stopped.cancelled_owned()).await.unwrap();
            });
        });
        Self {
            url,
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for ModelServer {
    fn drop(&mut self) {
        self.stop.cancel();
        self.thread.take().unwrap().join().unwrap();
    }
}

struct OwnedChild(Child);
impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

// Also clean up the detached task if a test assertion fails. Declare this before
// Sparrow so the parent is stopped before reading the PID file during unwinding.
struct BackgroundGroup(Option<PathBuf>);
impl Drop for BackgroundGroup {
    fn drop(&mut self) {
        if let Some(path) = &self.0
            && let Some([pid, _]) = read_pids(path)
        {
            // This PID is an exclusively-owned session/process-group leader.
            unsafe {
                libc::kill(-(pid as i32), libc::SIGKILL);
            }
        }
    }
}

fn diagnostics(home: &Path, output: &[u8]) -> String {
    let mut diagnostics = format!("PTY output:\n{}", String::from_utf8_lossy(output));
    if let Ok(entries) = fs::read_dir(home.join("logs")) {
        for entry in entries.flatten() {
            if let Ok(log) = fs::read_to_string(entry.path()) {
                diagnostics.push_str("\nSparrow log:\n");
                diagnostics.push_str(&log);
            }
        }
    }
    diagnostics
}

fn read_pids(path: &Path) -> Option<[u32; 2]> {
    let text = fs::read_to_string(path).ok()?;
    let mut lines = text.lines();
    Some([lines.next()?.parse().ok()?, lines.next()?.parse().ok()?])
}

#[cfg(target_os = "linux")]
fn alive(pid: u32) -> bool {
    match fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => !stat
            .rsplit_once(") ")
            .is_some_and(|(_, rest)| rest.starts_with(['Z', 'X'])),
        Err(error) if matches!(error.raw_os_error(), Some(libc::ENOENT | libc::ESRCH)) => false,
        Err(error) => panic!("Cannot inspect process {pid}: {error}"),
    }
}

#[cfg(not(target_os = "linux"))]
fn alive(pid: u32) -> bool {
    let output = Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "state="])
        .output()
        .expect("Cannot inspect process with ps");
    if !output.status.success() {
        return false;
    }
    let state = String::from_utf8_lossy(&output.stdout);
    let state = state.trim();
    !state.is_empty() && !state.starts_with(['Z', 'X'])
}

fn until(mut ready: impl FnMut() -> bool, message: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ready() {
        assert!(Instant::now() < deadline, "{message}");
        thread::sleep(Duration::from_millis(10));
    }
}

fn configure(home: &Path, url: &str) {
    let config = home.join(".config/sparrow");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("config.json"),
        json!({
            "defaultModel":"test/test-model/off"
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        config.join("models.json"),
        json!({"providers":{"test":{
            "api":"openai-completions", "baseUrl":url, "apiKey":"test-key",
            "models":[{"id":"test-model","name":"Test","reasoning":false,"contextWindow":100000,"maxTokens":4096}]
        }}})
        .to_string(),
    )
    .unwrap();
}

fn pty() -> (File, File) {
    let (mut master, mut slave) = (-1, -1);
    let mut size = libc::winsize {
        ws_row: 24,
        ws_col: 80,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let winp: *mut libc::winsize = &mut size;
    // SAFETY: valid output pointers, no existing descriptors are replaced.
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
    let master = unsafe { File::from_raw_fd(master) };
    let slave = unsafe { File::from_raw_fd(slave) };
    for fd in [master.as_raw_fd(), slave.as_raw_fd()] {
        // No master copies may survive exec, or closing it would not hang up.
        assert_ne!(
            unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) },
            -1
        );
    }
    assert_ne!(
        unsafe { libc::fcntl(master.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) },
        -1
    );
    (master, slave)
}

fn drain(master: &mut File, output: &mut Vec<u8>) {
    let mut buffer = [0; 8192];
    loop {
        match master.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => output.extend_from_slice(&buffer[..n]),
            Err(error)
                if error.kind() == std::io::ErrorKind::WouldBlock
                    || error.raw_os_error() == Some(libc::EIO) =>
            {
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => panic!("Cannot read PTY: {error}"),
        }
    }
}

// openpty cannot set CLOEXEC atomically. Serialize both scenarios, including all
// child spawns, so neither can inherit the other's master and suppress SIGHUP.
static SHUTDOWN_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn test_shutdown(close_terminal: bool) {
    use std::os::unix::process::CommandExt;

    let _serial = SHUTDOWN_TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let home = tempfile::tempdir().unwrap();
    let server = ModelServer::start();
    configure(home.path(), &server.url);
    let mut unrelated = OwnedChild(Command::new("sleep").arg("60").spawn().unwrap());
    let pid_file = home.path().join("child-pids");
    let mut background = BackgroundGroup(Some(pid_file.clone()));
    let (mut master, slave) = pty();
    let mut command = Command::new(env!("CARGO_BIN_EXE_sparrow"));
    command
        .env("HOME", home.path())
        .env("SPARROW_LOG_DIR", home.path().join("logs"))
        .current_dir(home.path())
        .stdin(slave.try_clone().unwrap())
        .stdout(slave.try_clone().unwrap())
        .stderr(slave);
    // SAFETY: only async-signal-safe syscalls after fork. The child acquires its
    // own controlling terminal; neither the test runner's session nor TTY changes.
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
    let mut sparrow = OwnedChild(command.spawn().unwrap());
    drop(command);
    let mut output = Vec::new();
    until(
        || {
            drain(&mut master, &mut output);
            assert!(
                sparrow.0.try_wait().unwrap().is_none(),
                "Sparrow exited before UI startup: {}",
                String::from_utf8_lossy(&output)
            );
            output
                .windows(b"\x1b[>3u".len())
                .any(|bytes| bytes == b"\x1b[>3u")
        },
        "TUI did not initialize",
    );
    master.write_all(b"start\r").unwrap();
    let mut pids = None;
    until(
        || {
            drain(&mut master, &mut output);
            pids = read_pids(&pid_file);
            pids.is_some()
        },
        "Agent did not start background bash task",
    );
    let [bash, descendant] = pids.unwrap();
    assert!(alive(bash) && alive(descendant));
    // Verify the task really is detached, rather than killed by the PTY itself.
    assert_eq!(unsafe { libc::getsid(bash as i32) }, bash as i32);
    assert_ne!(bash, sparrow.0.id());

    let mut master = Some(master);
    if close_terminal {
        drop(master.take()); // Sends a real kernel SIGHUP, not an injected signal.
    } else {
        assert_eq!(
            unsafe { libc::kill(sparrow.0.id() as i32, libc::SIGTERM) },
            0
        );
    }
    let mut status = None;
    until(
        || {
            if let Some(master) = &mut master {
                drain(master, &mut output);
            }
            status = sparrow.0.try_wait().unwrap();
            status.is_some()
        },
        "Sparrow did not exit within its cleanup deadline",
    );
    let status = status.unwrap();
    if let Some(master) = &mut master {
        drain(master, &mut output);
    }
    let diagnostics = diagnostics(home.path(), &output);
    if close_terminal {
        // PTY I/O may report EIO before the signal future is polled. Either
        // controlled exit path must run cleanup, never die from default SIGHUP.
        assert!(
            status.code().is_some(),
            "Sparrow was killed by a signal: {status}\n{diagnostics}"
        );
    } else {
        assert!(
            status.success(),
            "Sparrow failed on SIGTERM: {status}\n{diagnostics}"
        );
        let output = String::from_utf8_lossy(&output);
        let hint = output
            .find("Resume this session with: sparrow --resume ")
            .unwrap_or_else(|| panic!("Missing exit hint on SIGTERM: {diagnostics}"));
        assert!(hint > output.rfind("\x1b[?1049l").unwrap());
    }
    assert!(
        !diagnostics.contains("Sparrow panic"),
        "Sparrow panicked during shutdown: {status}\n{diagnostics}"
    );
    until(
        || !alive(bash) && !alive(descendant),
        "Background process group survived Sparrow exit",
    );
    background.0 = None; // Never signal PIDs after they have been released.
    assert!(
        unrelated.0.try_wait().unwrap().is_none(),
        "Unrelated process was killed"
    );
}

struct SessionUi {
    child: OwnedChild,
    master: File,
    output: Vec<u8>,
}

impl SessionUi {
    fn start(home: &Path, args: &[&str]) -> Self {
        use std::os::unix::process::CommandExt;

        let (master, slave) = pty();
        let mut command = Command::new(env!("CARGO_BIN_EXE_sparrow"));
        command
            .args(args)
            .env("HOME", home)
            .env("SPARROW_LOG_DIR", home.join("logs"))
            .env("TERM", "xterm-256color")
            .env("WT_SESSION", "resume-hint-test")
            .env_remove("TMUX")
            .env_remove("TERM_PROGRAM")
            .current_dir(home)
            .stdin(slave.try_clone().unwrap())
            .stdout(slave.try_clone().unwrap())
            .stderr(slave);
        // SAFETY: only async-signal-safe syscalls; the child owns a private PTY.
        unsafe {
            command.pre_exec(|| {
                #[allow(clippy::useless_conversion)]
                let tiocsctty = libc::TIOCSCTTY.into();
                if libc::setsid() == -1 || libc::ioctl(0, tiocsctty, 0) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = OwnedChild(command.spawn().unwrap());
        drop(command);
        let mut ui = Self {
            child,
            master,
            output: Vec::new(),
        };
        ui.wait_for(b"\x1b[>3u");
        ui
    }

    fn wait_for(&mut self, needle: &[u8]) {
        until(
            || {
                drain(&mut self.master, &mut self.output);
                assert!(
                    self.child.0.try_wait().unwrap().is_none(),
                    "Sparrow exited unexpectedly: {}",
                    String::from_utf8_lossy(&self.output)
                );
                self.output
                    .windows(needle.len())
                    .any(|bytes| bytes == needle)
            },
            &format!("Missing PTY output: {}", String::from_utf8_lossy(needle)),
        );
    }

    fn wait_title(&mut self, title: &str) {
        self.wait_for(format!("\x1b]0;Sparrow - {title}\x07").as_bytes());
    }

    fn exit(mut self) -> Option<String> {
        const HINT: &str = "Resume this session with: sparrow --resume ";
        assert!(!String::from_utf8_lossy(&self.output).contains(HINT));
        self.master.write_all(b"\x04\x04").unwrap();
        let mut status = None;
        until(
            || {
                drain(&mut self.master, &mut self.output);
                status = self.child.0.try_wait().unwrap();
                status.is_some()
            },
            "Sparrow did not exit",
        );
        drain(&mut self.master, &mut self.output);
        let output = String::from_utf8_lossy(&self.output);
        assert!(status.unwrap().success(), "Sparrow failed: {output}");
        let hint = output.find(HINT)?;
        let restored = output.rfind("\x1b[?1049l").expect("Terminal not restored");
        assert!(
            hint > restored,
            "Hint was printed inside the alternate screen"
        );
        let id = output[hint + HINT.len()..].lines().next().unwrap().trim();
        uuid::Uuid::parse_str(id).expect("Hint must contain a valid session ID");
        assert_eq!(output.matches(HINT).count(), 1);
        Some(id.to_owned())
    }
}

#[test]
fn exit_hint_resumes_the_exact_session_and_skips_unused_new_sessions() {
    let _serial = SHUTDOWN_TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let home = tempfile::tempdir().unwrap();
    let server = ModelServer::start();
    configure(home.path(), &server.url);

    let ui = SessionUi::start(home.path(), &[]);
    assert_eq!(ui.exit(), None);

    let mut ui = SessionUi::start(home.path(), &[]);
    ui.master.write_all(b"first conversation\r").unwrap();
    ui.wait_title("first conversation");
    let first = ui.exit().expect("A sent message must produce a hint");

    let mut ui = SessionUi::start(home.path(), &[]);
    ui.master.write_all(b"second conversation\r").unwrap();
    ui.wait_title("second conversation");
    let second = ui.exit().unwrap();
    assert_ne!(first, second);

    // The requested ID must win over the latest pointer (the second session).
    let mut ui = SessionUi::start(home.path(), &["--resume", &first]);
    ui.wait_title("first conversation");
    assert_eq!(ui.exit().as_deref(), Some(first.as_str()));

    let mut ui = SessionUi::start(home.path(), &["--resume"]);
    ui.wait_title("first conversation");
    assert_eq!(ui.exit().as_deref(), Some(first.as_str()));

    let mut ui = SessionUi::start(home.path(), &["--resume", &first]);
    ui.wait_title("first conversation");
    ui.master.write_all(b"/new\r").unwrap();
    ui.wait_title("New session");
    assert_eq!(ui.exit(), None);
}

#[test]
fn closing_terminal_kills_agent_background_process_group() {
    test_shutdown(true);
}

#[test]
fn sigterm_kills_agent_background_process_group() {
    test_shutdown(false);
}
