//! Check the real event loop's output on a PTY, including slash-command input.
use super::*;
use std::{
    io::{Read, Write},
    os::fd::{AsRawFd, FromRawFd},
    process::Stdio,
};

const ROLE: &str = "SPARROW_TEST_TITLE_UI";
const TEST: &str = "ui::terminal::title_tests::resumed_title_changes_after_new_and_first_message";
const OLD: &str = "恢复的旧会话";
const PROMPT: &str = "new session first message";

#[tokio::test]
async fn resumed_title_changes_after_new_and_first_message() {
    if std::env::var_os(ROLE).is_some() {
        let (_home, service, server) = fixture().await;
        let state = service.state().await.unwrap();
        assert_eq!(state.session_title, OLD);
        let old_id = state.session_id.clone();
        let mut app = App::new(state);
        let (commands, requests) = mpsc::channel(8);
        let (updates, mut receiver) = mpsc::channel(1);
        let worker = tokio::spawn(crate::runtime::run_worker(service, requests, updates));
        run(&mut app, &commands, &mut receiver).await.unwrap();
        assert_ne!(app.state.session_id, old_id);
        assert_eq!(app.state.session_title, PROMPT);
        drop(receiver);
        drop(commands);
        worker.await.unwrap();
        server.abort();
        return;
    }

    let (mut master, slave) = pty();
    let mut command = tokio::process::Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", TEST, "--nocapture"])
        .env(ROLE, "1")
        .env("TERM", "xterm-256color")
        .env("WT_SESSION", "title-test")
        .env_remove("TMUX")
        .env_remove("TERM_PROGRAM")
        .stdin(slave.try_clone().unwrap())
        .stdout(slave)
        .stderr(Stdio::inherit())
        .kill_on_drop(true);
    // SAFETY: only async-signal-safe syscalls after fork. The child owns a
    // fresh controlling PTY and never touches the developer's terminal.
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
    let child = command.spawn().unwrap();
    let mut output = Vec::new();
    wait_for(&mut master, &mut output, &title(OLD)).await;
    wait_for(&mut master, &mut output, b"\x1b[>3u").await;
    master.write_all(b"/new\r").unwrap();
    wait_for(&mut master, &mut output, &title("New session")).await;
    master.write_all(format!("{PROMPT}\r").as_bytes()).unwrap();
    wait_for(&mut master, &mut output, &title(PROMPT)).await;

    // A newly focused tab must reassert the current title without waiting for
    // the periodic refresh. No user message or core state change is involved.
    output.clear();
    master.write_all(b"\x1b[O\x1b[I").unwrap();
    tokio::time::timeout(
        Duration::from_secs(1),
        wait_for(&mut master, &mut output, &title(PROMPT)),
    )
    .await
    .expect("Focus gain did not immediately resynchronize the title");
    // Even a host that never reports focus changes gets a periodic refresh.
    output.clear();
    wait_for(&mut master, &mut output, &title(PROMPT)).await;
    master.write_all(b"\x04\x04").unwrap();
    let result = tokio::time::timeout(Duration::from_secs(5), child.wait_with_output())
        .await
        .expect("Title test UI did not exit")
        .unwrap();
    assert!(
        result.status.success(),
        "Title test UI failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
}

async fn fixture() -> (
    tempfile::TempDir,
    crate::core::Service,
    tokio::task::JoinHandle<()>,
) {
    use crate::core::{
        Operation, Service,
        session::{Message, Session, Store},
    };
    use serde_json::json;

    let home = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let router = axum::Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(|| async {
            (
                [("content-type", "text/event-stream")],
                "data: {\"choices\":[{\"delta\":{\"content\":\"done\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
            )
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let directory = home.path().join(".config/sparrow");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        directory.join("config.json"),
        serde_json::to_vec(&json!({
            "defaultModel":"mock/test/off",
            "auxiliaryModel":null, "compaction":{"enabled":false}
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        directory.join("models.json"),
        serde_json::to_vec(&json!({"providers":{
            "mock":{"api":"openai-completions", "baseUrl":url, "apiKey":"test-key",
                "models":[{"id":"test", "name":"Test", "reasoning":false, "contextWindow":100000, "maxTokens":4096}]}
        }}))
        .unwrap(),
    )
    .unwrap();
    let mut session: Session = serde_json::from_value(json!({
        "id":uuid::Uuid::new_v4().to_string(), "cwd":home.path(),
        "provider":"mock", "model":"test", "thinkingLevel":"off", "messages":[], "title":OLD
    }))
    .unwrap();
    session.messages.push(Message::user(OLD.into()));
    Store::new(home.path(), home.path())
        .save(&session)
        .await
        .unwrap();
    let service = Service::new(home.path().into(), home.path().into()).unwrap();
    service
        .execute(Operation::Initialize { resume: true })
        .await
        .unwrap();
    (home, service, server)
}

fn title(text: &str) -> Vec<u8> {
    format!("\x1b]0;Sparrow - {text}\x07").into_bytes()
}

async fn wait_for(master: &mut std::fs::File, output: &mut Vec<u8>, needle: &[u8]) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !output.windows(needle.len()).any(|bytes| bytes == needle) {
            let mut bytes = [0; 8192];
            match master.read(&mut bytes) {
                Ok(n) if n > 0 => output.extend_from_slice(&bytes[..n]),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                result => panic!("Unexpected PTY read: {result:?}"),
            }
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "Missing terminal sequence {:?} in {:?}",
            String::from_utf8_lossy(needle),
            String::from_utf8_lossy(output)
        )
    });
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
    // SAFETY: valid output pointers; openpty returns fresh owned descriptors.
    unsafe {
        assert_eq!(
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                winp
            ),
            0
        );
        let master = std::fs::File::from_raw_fd(master);
        let slave = std::fs::File::from_raw_fd(slave);
        for fd in [master.as_raw_fd(), slave.as_raw_fd()] {
            assert_ne!(libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC), -1);
        }
        assert_ne!(
            libc::fcntl(master.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK),
            -1
        );
        (master, slave)
    }
}
