//! Exercises the real executable's CLI and startup behavior.
use serde_json::json;
use std::path::Path;
use std::process::Command;

fn command(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_sparrow"));
    command
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("SPARROW_LOG_DIR", home.join("logs"));
    command
}

#[cfg(target_os = "linux")]
fn configure(home: &Path) {
    let config = home.join(".config/sparrow");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("config.json"),
        include_bytes!("fixtures/config.json"),
    )
    .unwrap();
}

#[test]
fn help_lists_current_options_and_retired_protocol_flags_stay_removed() {
    let home = tempfile::tempdir().unwrap();
    let mut cmd = command(home.path());
    let output = cmd.arg("--help").output().unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("--resume"));
    assert!(
        !text.contains("--acp")
            && !text.contains("--rpc")
            && !text.contains("--port")
            && !text.contains("--core-dir")
    );
}

#[test]
fn mcp_logout_needs_no_model_setup_and_does_not_start_stdio_servers() {
    let home = tempfile::tempdir().unwrap();
    let directory = home.path().join(".config/sparrow");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        directory.join("mcp.json"),
        serde_json::to_vec(&json!({
            "mcpServers": {
                "remote": { "url": "https://example.invalid/mcp" },
                "local": { "command": "sparrow-this-command-must-never-start" }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let output = command(home.path())
        .current_dir(home.path())
        .args(["mcp", "logout", "remote"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("Local MCP credentials removed"));
    assert!(!directory.join("models.json").exists());
    for (server, expected) in [
        ("unknown", "Unknown MCP server"),
        ("local", "requires an HTTP server"),
    ] {
        let output = command(home.path())
            .current_dir(home.path())
            .args(["mcp", "login", server, "--no-browser"])
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(expected),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[cfg(windows)]
#[test]
fn default_logs_follow_the_explicit_windows_profile() {
    let home = tempfile::tempdir().unwrap();
    let mut cmd = command(home.path());
    let output = cmd
        .env_remove("SPARROW_LOG_DIR")
        .env_remove("XDG_STATE_HOME")
        .env("SPARROW_LOG_LEVEL", "info")
        .arg("--help")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let logs = home.path().join(".local/state/sparrow/logs");
    assert!(std::fs::read_dir(&logs).unwrap().any(|entry| {
        let entry = entry.unwrap();
        entry.file_type().unwrap().is_file() && entry.metadata().unwrap().len() > 0
    }));
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn hangup_interrupts_stalled_initialization_without_a_terminal() {
    use std::{
        os::unix::{ffi::OsStrExt, fs::OpenOptionsExt},
        process::Stdio,
        time::Duration,
    };

    let home = tempfile::tempdir().unwrap();
    configure(home.path());
    let path = home.path().join(".config/sparrow/models.json");
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    // A FIFO holds the blocking config reader in initialization indefinitely.
    assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_sparrow"))
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env("SPARROW_LOG_DIR", home.path().join("logs"))
        .current_dir(home.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let _writer = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&path)
            {
                Ok(writer) => break writer,
                Err(error) if error.raw_os_error() == Some(libc::ENXIO) => {
                    assert!(
                        child.try_wait().unwrap().is_none(),
                        "Sparrow exited before reading config"
                    );
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Err(error) => panic!("Cannot open config FIFO: {error}"),
            }
        }
    })
    .await
    .expect("Initialization did not reach the config reader");
    assert_eq!(
        unsafe { libc::kill(child.id().unwrap() as i32, libc::SIGHUP) },
        0
    );
    let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .expect("Hangup did not interrupt initialization")
        .unwrap();
    assert!(status.success(), "Sparrow exited with {status}");
}
