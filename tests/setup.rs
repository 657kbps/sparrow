//! Integration coverage for first-run setup, including Linux PTY interaction.
use std::process::Command;

fn command(home: &std::path::Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_sparrow"));
    command
        .env("HOME", home)
        .env("SPARROW_LOG_DIR", home.join("logs"))
        .env_remove("SPARROW_API_KEY")
        .env_remove("DEEPSEEK_API_KEY")
        .env_remove("OPENAI_API_KEY")
        .current_dir(home);
    command
}

fn fresh_output(args: &[&str]) -> (tempfile::TempDir, std::process::Output) {
    let home = tempfile::tempdir().unwrap();
    let output = command(home.path())
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(!home.path().join(".config/sparrow/models.json").exists());
    assert!(!home.path().join(".config/sparrow/config.json").exists());
    (home, output)
}

#[test]
fn acp_fresh_home_fails_with_stderr_instructions() {
    let (_home, output) = fresh_output(&["--acp"]);
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("models.json"));
}

#[test]
fn nontty_fresh_normal_run_fails_with_interactive_terminal_diagnostic() {
    let (_home, output) = fresh_output(&[]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("interactive terminal"));
}

#[test]
fn help_flag_does_not_create_config() {
    let (_home, output) = fresh_output(&["--help"]);
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("Usage:"));
}

#[test]
fn version_flag_does_not_create_config() {
    let (_home, output) = fresh_output(&["--version"]);
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("sparrow"));
}

#[cfg(target_os = "linux")]
#[path = "common/setup_screen.rs"]
mod setup_screen;

#[cfg(target_os = "linux")]
mod interactive {
    use super::*;
    use axum::{Json, Router};
    use rig_core::providers::registry::{Format, ProviderId};
    use serde_json::{Value, json};
    use std::{
        fs::{self, File},
        io::{BufRead, Read, Write},
        os::{
            fd::{AsRawFd, FromRawFd},
            unix::process::CommandExt,
        },
        path::Path,
        process::{Child, ChildStdin, ExitStatus, Stdio},
        sync::mpsc::{self, Receiver},
        thread,
        time::{Duration, Instant},
    };
    use tokio_util::sync::CancellationToken;

    static PTY_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct ModelServer {
        url: String,
        stop: CancellationToken,
        thread: Option<thread::JoinHandle<()>>,
    }
    impl ModelServer {
        fn start(models: Value) -> Self {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let url = format!("http://{}/v1", listener.local_addr().unwrap());
            let stop = CancellationToken::new();
            let stopped = stop.clone();
            let thread = thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap()
                    .block_on(async {
                        let app = Router::new().route(
                            "/v1/models",
                            axum::routing::get(move || {
                                let models = models.clone();
                                async move { Json(json!({"data": models})) }
                            }),
                        );
                        axum::serve(tokio::net::TcpListener::from_std(listener).unwrap(), app)
                            .with_graceful_shutdown(stopped.cancelled_owned())
                            .await
                            .unwrap();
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
            if let Some(thread) = self.thread.take() {
                thread.join().unwrap();
            }
        }
    }

    struct OwnedChild(Child);
    impl Drop for OwnedChild {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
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
        // SAFETY: valid output pointers; no existing descriptors are replaced.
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
        // SAFETY: openpty returned two newly owned descriptors.
        let master = unsafe { File::from_raw_fd(master) };
        let slave = unsafe { File::from_raw_fd(slave) };
        for fd in [master.as_raw_fd(), slave.as_raw_fd()] {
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

    struct Wizard {
        home: tempfile::TempDir,
        child: OwnedChild,
        master: File,
        output: Vec<u8>,
    }
    impl Wizard {
        fn start() -> Self {
            let home = tempfile::tempdir().unwrap();
            let (master, slave) = pty();
            let mut command = command(home.path());
            command
                .stdin(slave.try_clone().unwrap())
                .stdout(slave.try_clone().unwrap())
                .stderr(slave);
            // SAFETY: only async-signal-safe syscalls after fork.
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
            let child = OwnedChild(command.spawn().unwrap());
            drop(command);
            let mut wizard = Self {
                home,
                child,
                master,
                output: Vec::new(),
            };
            wizard.wait_screen("1/2 · Choose a provider");
            wizard
        }
        fn drain(&mut self) {
            let mut buffer = [0; 8192];
            loop {
                match self.master.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(n) => self.output.extend_from_slice(&buffer[..n]),
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            || e.raw_os_error() == Some(libc::EIO) =>
                    {
                        break;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => panic!("Cannot read PTY: {e}"),
                }
            }
        }
        fn diagnostics(&self) -> String {
            let mut message = format!(
                "Screen:\n{}\nPTY:\n{}",
                setup_screen::text(&self.output),
                String::from_utf8_lossy(&self.output)
            );
            if let Ok(entries) = fs::read_dir(self.home.path().join("logs")) {
                for entry in entries.flatten() {
                    if let Ok(log) = fs::read_to_string(entry.path()) {
                        message.push_str(&format!("\nLog:\n{log}"));
                    }
                }
            }
            message
        }
        fn wait(&mut self, message: &str, mut predicate: impl FnMut(&Self) -> bool) {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                self.drain();
                if predicate(self) {
                    return;
                }
                assert!(
                    self.child.0.try_wait().unwrap().is_none(),
                    "Sparrow exited: {message}\n{}",
                    self.diagnostics()
                );
                assert!(
                    Instant::now() < deadline,
                    "Timed out: {message}\n{}",
                    self.diagnostics()
                );
                thread::sleep(Duration::from_millis(10));
            }
        }
        fn wait_screen(&mut self, text: &str) {
            self.wait(text, |wizard| {
                setup_screen::text(&wizard.output).contains(text)
            });
        }
        fn send(&mut self, bytes: &[u8]) {
            self.master.write_all(bytes).unwrap();
            self.master.flush().unwrap();
        }
        fn custom(&mut self, url: &str) {
            self.send(b"\r");
            self.wait_screen("1/2 · Configure your provider");
            // Name -> URL -> API type -> optional key -> automatic discovery.
            self.send(
                format!("\x1b[200~custom\x1b[201~\r\x1b[200~{url}\x1b[201~\r\r\r").as_bytes(),
            );
        }
        fn choose(&mut self, index: usize) {
            self.send(b"\x1b[H");
            for _ in 0..index {
                self.send(b"\x1b[B");
            }
            self.send(b"\r");
        }
        fn exit_status(&mut self) -> ExitStatus {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                self.drain();
                if let Some(status) = self.child.0.try_wait().unwrap() {
                    return status;
                }
                assert!(
                    Instant::now() < deadline,
                    "Sparrow did not exit\n{}",
                    self.diagnostics()
                );
                thread::sleep(Duration::from_millis(10));
            }
        }
        fn cancel(&mut self) {
            self.send(b"\x1b");
            assert!(self.exit_status().success(), "{}", self.diagnostics());
        }
        fn config_path(&self) -> std::path::PathBuf {
            self.home.path().join(".config/sparrow/config.json")
        }
        fn models_path(&self) -> std::path::PathBuf {
            self.home.path().join(".config/sparrow/models.json")
        }
        fn assert_unsaved(&self) {
            assert!(!self.config_path().exists());
            assert!(!self.models_path().exists());
            self.assert_no_session();
        }
        fn assert_no_session(&self) {
            assert!(
                !self
                    .home
                    .path()
                    .join(".local/share/sparrow/sessions")
                    .exists()
            );
        }
    }

    #[test]
    fn cancel_wizard_with_esc_creates_no_files() {
        let _serial = PTY_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut wizard = Wizard::start();
        wizard.cancel();
        wizard.assert_unsaved();
    }

    #[test]
    fn wizard_end_to_end() {
        let _serial = PTY_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let server = ModelServer::start(json!([{"id":"alpha"}, {"id":"beta"}]));
        let mut wizard = Wizard::start();
        wizard.custom(&server.url);
        wizard.wait_screen("2/2 · Enable models (2/2)");
        wizard.wait_screen("[x] alpha");
        wizard.wait_screen("[x] beta");
        wizard.send(b" \r"); // Disable alpha and save beta as default.
        wizard.wait("saved configuration", |w| {
            w.config_path().exists() && w.models_path().exists()
        });
        let config: Value =
            serde_json::from_slice(&fs::read(wizard.config_path()).unwrap()).unwrap();
        assert_eq!(config["defaultModel"], "custom/beta/off");
        assert_eq!(config["enabledModels"], json!(["custom/beta"]));
        let models: Value =
            serde_json::from_slice(&fs::read(wizard.models_path()).unwrap()).unwrap();
        assert!(models["providers"]["deepseek"].is_null());
        assert_eq!(models["providers"]["custom"]["dialect"], "openai");
        assert_eq!(
            models["providers"]["custom"]["models"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        wizard.wait("normal session UI", |w| {
            w.output
                .windows(b"\x1b[>3u".len())
                .any(|bytes| bytes == b"\x1b[>3u")
        });
        assert_eq!(
            unsafe { libc::kill(wizard.child.0.id() as i32, libc::SIGTERM) },
            0
        );
        assert!(wizard.exit_status().success(), "{}", wizard.diagnostics());
    }

    #[test]
    fn provider_picker_short_labels_navigation_and_preset_autofill() {
        let _serial = PTY_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut wizard = Wizard::start();
        let mut seen = std::collections::HashSet::new();
        let ids = ProviderId::all()
            .filter(|id| {
                matches!(id.format(), Some(Format::OpenAi | Format::Anthropic))
                    && id.vendor() != "chatgpt"
                    && seen.insert(id.vendor())
            })
            .collect::<Vec<_>>();
        let screen = setup_screen::text(&wizard.output);
        assert!(screen.contains("› custom"));
        assert!(!screen.contains("/openai") && !screen.contains("openai-completions"));
        assert!(!screen.contains("chatgpt") && !screen.contains("gemini"));
        wizard.send(b"\x1b[F");
        wizard.wait_screen(&format!("› {}", ids.last().unwrap().vendor()));
        wizard.wait("list scrolled beyond custom", |w| {
            !setup_screen::text(&w.output)
                .lines()
                .any(|line| line.trim() == "custom")
        });
        wizard.send(b"\x1b[5~"); // Page up from the end.
        wizard.wait("page up changed selection", |w| {
            !setup_screen::text(&w.output)
                .lines()
                .any(|line| line.starts_with('›') && line.contains(ids.last().unwrap().vendor()))
        });
        wizard.send(b"\x1b[H");
        wizard.wait_screen("› custom");
        wizard.send(b"\x1b[6~"); // Page down from the start.
        wizard.wait("page down changed selection", |w| {
            !setup_screen::text(&w.output).contains("› custom")
        });
        let deepseek = ids.iter().position(|id| id.vendor() == "deepseek").unwrap() + 1;
        wizard.choose(deepseek);
        for text in [
            "1/2 · Configure your provider",
            "Provider name: deepseek",
            "Base URL: https://api.deepseek.com",
            "API type: openai-completions",
            "$DEEPSEEK_API_KEY",
        ] {
            wizard.wait_screen(text);
        }
        assert!(
            !setup_screen::text(&wizard.output)
                .to_ascii_lowercase()
                .contains("dialect")
        );
        wizard.send(b"\x10"); // Ctrl+P reopens the picker without a hidden field.
        wizard.wait_screen("1/2 · Choose a provider");
        wizard.send(b"b");
        wizard.wait_screen("1/2 · Configure your provider");
        wizard.wait_screen("Provider name: deepseek");
        wizard.cancel();
        wizard.assert_unsaved();
    }

    #[test]
    fn manual_failure_esc_cancels_without_saving() {
        let _serial = PTY_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let server = ModelServer::start(json!([]));
        let mut wizard = Wizard::start();
        wizard.custom(&server.url);
        wizard.wait_screen("2/2 · Complete models manually");
        wizard.wait_screen("models.json");
        wizard.assert_unsaved();
        wizard.cancel();
        wizard.assert_unsaved();
    }

    fn rpc(
        stdin: &mut ChildStdin,
        responses: &Receiver<String>,
        id: u64,
        method: &str,
        params: Value,
    ) -> Value {
        writeln!(
            stdin,
            "{}",
            json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params})
        )
        .unwrap();
        stdin.flush().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let line = responses
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("ACP response timed out");
            let value: Value = serde_json::from_str(&line).unwrap();
            if value["id"] == id {
                assert!(value.get("error").is_none(), "{value}");
                return value["result"].clone();
            }
        }
    }

    fn assert_edited_models_start_acp(home: &Path) {
        let mut child = OwnedChild(
            command(home)
                .arg("--acp")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let mut stdin = child.0.stdin.take().unwrap();
        let stdout = child.0.stdout.take().unwrap();
        let (tx, rx) = mpsc::channel();
        let reader = thread::spawn(move || {
            for line in std::io::BufReader::new(stdout).lines() {
                if tx.send(line.unwrap()).is_err() {
                    break;
                }
            }
        });
        let initialized = rpc(
            &mut stdin,
            &rx,
            1,
            "initialize",
            json!({"protocolVersion":1, "clientCapabilities":{}, "clientInfo":{"name":"test","version":"1"}}),
        );
        assert_eq!(initialized["protocolVersion"], 1);
        let session = rpc(
            &mut stdin,
            &rx,
            2,
            "session/new",
            json!({"cwd":home, "mcpServers":[]}),
        );
        assert!(!session["sessionId"].as_str().unwrap().is_empty());
        let config: Value =
            serde_json::from_slice(&fs::read(home.join(".config/sparrow/config.json")).unwrap())
                .unwrap();
        assert_eq!(config["defaultModel"], "custom/manual-alpha/off");
        let _ = child.0.kill();
        let _ = child.0.wait();
        reader.join().unwrap();
    }

    #[test]
    fn manual_failure_save_and_restart_guard() {
        let _serial = PTY_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let server = ModelServer::start(json!([]));
        let mut wizard = Wizard::start();
        wizard.custom(&server.url);
        wizard.wait_screen("2/2 · Complete models manually");
        wizard.send(b"b");
        wizard.wait_screen("1/2 · Configure your provider");
        wizard.wait_screen(&server.url);
        wizard.send(b"\r"); // Retry from the retained key field.
        wizard.wait_screen("2/2 · Complete models manually");
        wizard.send(b"\r"); // Explicitly save provider only and exit.
        assert!(wizard.exit_status().success(), "{}", wizard.diagnostics());
        assert!(!wizard.config_path().exists());
        wizard.assert_no_session();
        let output = String::from_utf8_lossy(&wizard.output);
        assert!(output.contains("Provider settings saved"));
        assert!(output.contains("Restart Sparrow after editing"));
        let mut models: Value =
            serde_json::from_slice(&fs::read(wizard.models_path()).unwrap()).unwrap();
        assert_eq!(models["setupPendingProvider"], "custom");
        assert_eq!(models["providers"]["custom"]["baseUrl"], server.url);
        assert_eq!(models["providers"]["custom"]["models"], json!([]));
        for args in [&[][..], &["--acp"][..]] {
            let output = command(wizard.home.path())
                .args(args)
                .stdin(Stdio::null())
                .output()
                .unwrap();
            assert!(!output.status.success());
            assert!(output.stdout.is_empty());
            let error = String::from_utf8_lossy(&output.stderr);
            assert!(
                error.contains("needs model configuration") && error.contains("custom"),
                "{error}"
            );
            assert!(!error.to_lowercase().contains("codex"), "{error}");
        }
        models["providers"]["custom"]["models"] = json!([{"id":"manual-alpha","name":"Manual Alpha","reasoning":false,"contextWindow":32768,"maxTokens":4096}]);
        let bytes = serde_json::to_vec_pretty(&models).unwrap();
        fs::write(wizard.models_path(), &bytes).unwrap();
        assert_edited_models_start_acp(wizard.home.path());
        assert_eq!(fs::read(wizard.models_path()).unwrap(), bytes);
    }
}
