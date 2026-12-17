#![cfg(any(target_os = "linux", target_os = "macos"))]

use super::*;
use crate::protocol::PermissionDecision;
use std::path::Path;

async fn fixture() -> (tempfile::TempDir, Service, Config, Arc<Manager>) {
    let root = crate::core::test_support::configured_home();
    let service = Service::new(root.path().into(), root.path().into()).unwrap();
    service
        .call("agent.initialize", json!({"resume":false}))
        .await
        .unwrap();
    let (config, manager) = {
        let data = service.shared.data.lock().await;
        let active = data.as_ref().unwrap();
        (active.config.clone(), active.mcp.clone())
    };
    (root, service, config, manager)
}

fn call(name: &str, args: Value) -> ToolCall {
    ToolCall {
        id: uuid::Uuid::new_v4().to_string(),
        name: name.into(),
        arguments: args.to_string(),
    }
}

fn ready(prepared: PreparedToolCall) -> PreparedTool {
    match prepared {
        PreparedToolCall::Ready(prepared) => prepared,
        PreparedToolCall::Rejected(output) => panic!("{}", output.text),
    }
}

fn quote(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"))
}

fn write_command(path: &Path, content: &str) -> String {
    format!("printf '{content}' > {}", quote(path))
}

async fn run(
    service: &Service,
    config: &Config,
    manager: &Arc<Manager>,
    command: String,
) -> ToolOutput {
    service
        .shared
        .processes
        .clone()
        .scope(async {
            let tool = call(tools::SHELL_TOOL, json!({"command": command}));
            let prepared = ready(
                service
                    .prepare_tool(&tool, config, manager, &CancellationToken::new())
                    .await,
            );
            service
                .run_tool(
                    &tool,
                    prepared,
                    config,
                    manager,
                    false,
                    &CancellationToken::new(),
                )
                .await
        })
        .await
}

async fn start_background(
    service: &Service,
    config: &Config,
    manager: &Arc<Manager>,
    root: &Path,
) -> u32 {
    let pidfile = root.join("background.pid");
    let output = run(
        service,
        config,
        manager,
        format!(
            "nohup sleep 30 </dev/null >/dev/null 2>&1 & printf '%s' $! > {}",
            quote(&pidfile)
        ),
    )
    .await;
    assert!(!output.is_error, "{}", output.text);
    loop {
        if let Ok(text) = tokio::fs::read_to_string(&pidfile).await
            && let Ok(pid) = text.parse::<u32>()
        {
            return pid;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}

async fn wait_terminated(pid: u32) {
    for _ in 0..200 {
        #[cfg(target_os = "linux")]
        {
            match tokio::fs::read_to_string(format!("/proc/{pid}/stat")).await {
                Err(error) if matches!(error.raw_os_error(), Some(libc::ENOENT | libc::ESRCH)) => {
                    return;
                }
                Ok(stat)
                    if stat
                        .rsplit_once(") ")
                        .is_some_and(|(_, rest)| rest.starts_with('Z')) =>
                {
                    return;
                }
                _ => {}
            }
        }
        #[cfg(target_os = "macos")]
        if unsafe { libc::kill(pid as i32, 0) } != 0 {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    unsafe { libc::kill(pid as i32, libc::SIGKILL) };
    panic!("background process {pid} survived cleanup");
}

#[tokio::test]
async fn new_session_terminates_released_background_groups() {
    let (root, service, config, manager) = fixture().await;
    let pid = start_background(&service, &config, &manager, root.path()).await;
    service
        .execute(crate::core::Operation::NewSession)
        .await
        .unwrap();
    wait_terminated(pid).await;
    service.close().await.unwrap();
}

#[tokio::test]
async fn closing_service_terminates_released_background_groups() {
    let (root, service, config, manager) = fixture().await;
    let pid = start_background(&service, &config, &manager, root.path()).await;
    service.close().await.unwrap();
    wait_terminated(pid).await;
}

#[tokio::test]
async fn workspace_shell_writes_run_without_a_prompt_and_outside_writes_are_denied() {
    let (root, service, config, manager) = fixture().await;
    let output = run(
        &service,
        &config,
        &manager,
        write_command(&root.path().join("inside.txt"), "inside"),
    )
    .await;
    assert!(!output.is_error, "{}", output.text);
    assert!(service.state().await.unwrap().permission_request.is_none());
    assert_eq!(
        std::fs::read_to_string(root.path().join("inside.txt")).unwrap(),
        "inside"
    );

    let outside = tempfile::Builder::new()
        .prefix("sparrow-sandbox-outside-")
        .tempdir_in(std::env::current_dir().unwrap().join("target"))
        .unwrap();
    let outside_file = outside.path().join("file");
    let output = run(
        &service,
        &config,
        &manager,
        write_command(&outside_file, "outside"),
    )
    .await;
    assert!(output.is_error, "{}", output.text);
    assert!(
        output.text.contains("sandbox: workspace-write"),
        "the denied shell should explain the write fence: {}",
        output.text
    );
    assert!(!outside_file.exists());
    // A confined outside write is denied by the fence, not turned into a prompt.
    assert!(service.state().await.unwrap().permission_request.is_none());
    drop(outside);
    service.close().await.unwrap();
}

#[tokio::test]
async fn configured_writable_roots_run_without_approval() {
    let root = crate::core::test_support::configured_home();
    let target = std::env::current_dir().unwrap().join("target");
    std::fs::create_dir_all(&target).unwrap();
    let extra = tempfile::Builder::new()
        .prefix("sparrow-sandbox-extra-")
        .tempdir_in(&target)
        .unwrap();
    let config_path = root.path().join(".config/sparrow/config.json");
    std::fs::write(
        &config_path,
        serde_json::to_vec(&json!({"sandbox":{"writableRoots":[extra.path()]}})).unwrap(),
    )
    .unwrap();
    let service = Service::new(root.path().into(), root.path().into()).unwrap();
    service
        .call("agent.initialize", json!({"resume":false}))
        .await
        .unwrap();
    let (config, manager) = {
        let data = service.shared.data.lock().await;
        let active = data.as_ref().unwrap();
        (active.config.clone(), active.mcp.clone())
    };
    let file = extra.path().join("file");
    let output = run(
        &service,
        &config,
        &manager,
        write_command(&file, "configured"),
    )
    .await;
    assert!(!output.is_error, "{}", output.text);
    assert!(service.state().await.unwrap().permission_request.is_none());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "configured");
    service.close().await.unwrap();
}

#[tokio::test]
async fn reload_applies_changed_writable_roots() {
    let (root, service, config, manager) = fixture().await;
    let target = std::env::current_dir().unwrap().join("target");
    std::fs::create_dir_all(&target).unwrap();
    let extra = tempfile::Builder::new()
        .prefix("sparrow-sandbox-extra-")
        .tempdir_in(&target)
        .unwrap();
    let config_path = root.path().join(".config/sparrow/config.json");
    std::fs::write(
        &config_path,
        serde_json::to_vec(&json!({"sandbox":{"writableRoots":[extra.path()]}})).unwrap(),
    )
    .unwrap();
    service.call("agent.reload", json!({})).await.unwrap();
    let file = extra.path().join("file");
    let output = run(
        &service,
        &config,
        &manager,
        write_command(&file, "reloaded"),
    )
    .await;
    assert!(!output.is_error, "{}", output.text);
    assert!(service.state().await.unwrap().permission_request.is_none());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "reloaded");

    let not_a_dir = extra.path().join("file");
    std::fs::write(
        &config_path,
        serde_json::to_vec(&json!({"sandbox":{"writableRoots":[not_a_dir]}})).unwrap(),
    )
    .unwrap();
    let error = match service.call("agent.reload", json!({})).await {
        Ok(_) => panic!("reload accepted a non-directory writable root"),
        Err(error) => error.to_string(),
    };
    assert!(
        error.contains("Sandbox writable root is not a directory"),
        "{error}"
    );
    let still = extra.path().join("still");
    let output = run(
        &service,
        &config,
        &manager,
        write_command(&still, "previous"),
    )
    .await;
    assert!(!output.is_error, "{}", output.text);
    assert_eq!(std::fs::read_to_string(&still).unwrap(), "previous");
    service.close().await.unwrap();
}

#[tokio::test]
async fn missing_configured_writable_root_allows_session_start_while_file_root_fails() {
    let root = crate::core::test_support::configured_home();
    let target = std::env::current_dir().unwrap().join("target");
    std::fs::create_dir_all(&target).unwrap();
    let missing_dir = tempfile::Builder::new()
        .prefix("sparrow-sandbox-missing-")
        .tempdir_in(&target)
        .unwrap();
    let missing = missing_dir.path().join("cache/go-build");
    let config_path = root.path().join(".config/sparrow/config.json");
    std::fs::write(
        &config_path,
        serde_json::to_vec(&json!({"sandbox":{"writableRoots":[missing]}})).unwrap(),
    )
    .unwrap();
    let service = Service::new(root.path().into(), root.path().into()).unwrap();
    service
        .call("agent.initialize", json!({"resume":false}))
        .await
        .unwrap();
    let (config, manager) = {
        let data = service.shared.data.lock().await;
        let active = data.as_ref().unwrap();
        (active.config.clone(), active.mcp.clone())
    };
    let file = missing.join("artifact");
    // The fence grants only existing roots; a missing one neither breaks
    // session start nor silently widens the shell.
    let output = run(
        &service,
        &config,
        &manager,
        format!(
            "mkdir -p {} && {}",
            quote(&missing),
            write_command(&file, "cached")
        ),
    )
    .await;
    assert!(output.is_error, "{}", output.text);
    assert!(!file.exists());
    service.close().await.unwrap();

    std::fs::create_dir_all(&missing).unwrap();
    std::fs::write(&file, "not a directory").unwrap();
    std::fs::write(
        &config_path,
        serde_json::to_vec(&json!({"sandbox":{"writableRoots":[file]}})).unwrap(),
    )
    .unwrap();
    let service = Service::new(root.path().into(), root.path().into()).unwrap();
    let error = match service
        .call("agent.initialize", json!({"resume":false}))
        .await
    {
        Ok(_) => panic!("session started with a file writable root"),
        Err(error) => error.to_string(),
    };
    assert!(
        error.contains("Sandbox writable root is not a directory"),
        "{error}"
    );
    service.close().await.unwrap();
}

#[tokio::test]
async fn denied_escalation_is_not_executed() {
    let (_root, service, config, manager) = fixture().await;
    let cancel = CancellationToken::new();
    let outside = tempfile::Builder::new()
        .prefix("sparrow-sandbox-outside-")
        .tempdir_in(std::env::current_dir().unwrap().join("target"))
        .unwrap();
    let target = outside.path().join("file");
    let tool = call(
        tools::SHELL_TOOL,
        json!({
            "command": write_command(&target, "never"),
            "sandbox_permissions": "danger-full-access",
            "justification": "test explicit request",
        }),
    );
    let prepared = ready(
        service
            .prepare_tool(&tool, &config, &manager, &cancel)
            .await,
    );
    let mut run = Box::pin(service.run_tool(&tool, prepared, &config, &manager, false, &cancel));
    assert!(futures_util::poll!(run.as_mut()).is_pending());
    let request = service.state().await.unwrap().permission_request.unwrap();
    service
        .respond(
            &request.id,
            PermissionDecision::Deny,
            Some("not needed".into()),
        )
        .await
        .unwrap();
    let output = run.await;
    assert!(output.is_error, "{}", output.text);
    assert!(!target.exists());
    service.close().await.unwrap();
}

#[tokio::test]
async fn explicit_escalation_is_stripped_and_approved_for_one_call() {
    let (root, service, config, manager) = fixture().await;
    let cancel = CancellationToken::new();
    let target = root.path().join("escalated");
    let tool = call(
        tools::SHELL_TOOL,
        json!({
            "command": write_command(&target, "approved"),
            "sandbox_permissions": "danger-full-access",
            "justification": "test explicit request"
        }),
    );
    let prepared = ready(
        service
            .prepare_tool(&tool, &config, &manager, &cancel)
            .await,
    );
    assert!(prepared.args.get("sandbox_permissions").is_none());
    assert!(prepared.args.get("justification").is_none());
    let mut run = Box::pin(service.run_tool(&tool, prepared, &config, &manager, false, &cancel));
    assert!(futures_util::poll!(run.as_mut()).is_pending());
    let request = service.state().await.unwrap().permission_request.unwrap();
    assert_eq!(
        request.justification.as_deref(),
        Some("test explicit request")
    );
    service
        .respond(&request.id, PermissionDecision::AllowOnce, None)
        .await
        .unwrap();
    let output = run.await;
    assert!(!output.is_error, "{}", output.text);
    assert_eq!(std::fs::read_to_string(target).unwrap(), "approved");
    assert!(!service.state().await.unwrap().full_access);
    service.close().await.unwrap();
}

#[tokio::test]
async fn full_access_is_session_scoped_and_confines_outside_shell_writes_by_default() {
    let (_root, service, config, manager) = fixture().await;
    let cancel = CancellationToken::new();
    let outside = tempfile::Builder::new()
        .prefix("sparrow-sandbox-outside-")
        .tempdir_in(std::env::current_dir().unwrap().join("target"))
        .unwrap();
    let target = outside.path().join("shell");
    let tool = call(
        tools::SHELL_TOOL,
        json!({"command": write_command(&target, "x")}),
    );
    let prepared = ready(
        service
            .prepare_tool(&tool, &config, &manager, &cancel)
            .await,
    );
    let output = service
        .run_tool(&tool, prepared, &config, &manager, false, &cancel)
        .await;
    assert!(output.is_error, "{}", output.text);
    assert!(
        output.text.contains("sandbox: workspace-write"),
        "the denied shell should explain the write fence: {}",
        output.text
    );
    assert!(!target.exists());

    service.toggle_full_access().await.unwrap();
    assert!(service.state().await.unwrap().full_access);
    let tool = call(
        tools::SHELL_TOOL,
        json!({"command": write_command(&target, "y")}),
    );
    let prepared = ready(
        service
            .prepare_tool(&tool, &config, &manager, &cancel)
            .await,
    );
    let output = service
        .run_tool(&tool, prepared, &config, &manager, false, &cancel)
        .await;
    assert!(!output.is_error, "{}", output.text);
    assert_eq!(std::fs::read_to_string(target).unwrap(), "y");

    service
        .execute(crate::core::Operation::NewSession)
        .await
        .unwrap();
    assert!(!service.state().await.unwrap().full_access);
    service.close().await.unwrap();
}

#[tokio::test]
async fn git_worktrees_run_git_commands_without_widening_to_main_checkout_or_hooks() {
    let home = crate::core::test_support::configured_home();
    let target = std::env::current_dir().unwrap().join("target");
    std::fs::create_dir_all(&target).unwrap();
    let area = tempfile::Builder::new()
        .prefix("sparrow-sandbox-worktree-")
        .tempdir_in(&target)
        .unwrap();
    let repo = area.path().join("repo");
    let wt = area.path().join("external-worktree");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::write(repo.join("tracked.txt"), "initial\n").unwrap();
    for args in [
        vec!["init", "-q"],
        vec!["config", "user.email", "test@example.com"],
        vec!["config", "user.name", "test"],
        vec!["add", "tracked.txt"],
        vec!["commit", "-q", "-m", "initial"],
        vec![
            "worktree",
            "add",
            "-q",
            "-b",
            "wt-branch",
            wt.to_str().unwrap(),
        ],
    ] {
        assert!(
            std::process::Command::new("git")
                .args(args)
                .current_dir(&repo)
                .status()
                .unwrap()
                .success()
        );
    }

    let service = Service::new(home.path().into(), wt.clone()).unwrap();
    service
        .call("agent.initialize", json!({"resume":false}))
        .await
        .unwrap();
    let (config, manager) = {
        let data = service.shared.data.lock().await;
        let active = data.as_ref().unwrap();
        (active.config.clone(), active.mcp.clone())
    };

    // Confined git commands in the external worktree succeed without escalation,
    // while writing to the main checkout's working tree stays blocked.
    let main_file = repo.join("tracked.txt");
    let command = format!(
        "set -eu\n\
         git status -s\n\
         printf 'worktree change\\n' >> tracked.txt\n\
         git add tracked.txt\n\
         git commit -q -m 'worktree commit'\n\
         ! sh -c {}",
        quote(Path::new(&format!(
            "printf 'escaped\\n' > '{}'",
            main_file.to_string_lossy().replace('\'', "'\\''")
        )))
    );
    let tool = call(tools::SHELL_TOOL, json!({"command":command}));
    let prepared = ready(
        service
            .prepare_tool(&tool, &config, &manager, &CancellationToken::new())
            .await,
    );
    let output = service
        .run_tool(
            &tool,
            prepared,
            &config,
            &manager,
            false,
            &CancellationToken::new(),
        )
        .await;
    assert!(!output.is_error, "{}", output.text);
    assert_eq!(std::fs::read_to_string(&main_file).unwrap(), "initial\n");
    service.close().await.unwrap();
}

#[tokio::test]
async fn file_writes_inside_workspace_run_directly_while_outside_and_git_paths_require_approval() {
    let (root, service, config, manager) = fixture().await;
    let cancel = CancellationToken::new();

    // Inside workspace: runs without prompting.
    let inside = root.path().join("hello.txt");
    let write_call = call("write", json!({"path": "hello.txt", "content": "hello\n"}));
    let prepared = ready(
        service
            .prepare_tool(&write_call, &config, &manager, &cancel)
            .await,
    );
    let output = service
        .run_tool(&write_call, prepared, &config, &manager, false, &cancel)
        .await;
    assert!(!output.is_error, "{}", output.text);
    assert_eq!(std::fs::read_to_string(&inside).unwrap(), "hello\n");

    // Inside workspace edit: runs without prompting.
    let edit_call = call(
        "edit",
        json!({
            "path": "hello.txt",
            "edits": [{"oldText": "hello", "newText": "world"}],
        }),
    );
    let prepared = ready(
        service
            .prepare_tool(&edit_call, &config, &manager, &cancel)
            .await,
    );
    let output = service
        .run_tool(&edit_call, prepared, &config, &manager, false, &cancel)
        .await;
    assert!(!output.is_error, "{}", output.text);
    assert_eq!(std::fs::read_to_string(&inside).unwrap(), "world\n");

    // Outside workspace with explicit escalation: prompts and respects Deny / AllowOnce.
    let outside = tempfile::Builder::new()
        .prefix("sparrow-file-outside-")
        .tempdir_in(std::env::current_dir().unwrap().join("target"))
        .unwrap();
    let outside_file = outside.path().join("note.txt");
    let outside_call = call(
        "write",
        json!({
            "path": outside_file,
            "content": "outside",
            "sandbox_permissions": "danger-full-access",
            "justification": "update shared config",
        }),
    );
    let prepared = ready(
        service
            .prepare_tool(&outside_call, &config, &manager, &cancel)
            .await,
    );
    assert!(prepared.args.get("sandbox_permissions").is_none());
    assert!(prepared.args.get("justification").is_none());
    let mut run =
        Box::pin(service.run_tool(&outside_call, prepared, &config, &manager, false, &cancel));
    assert!(futures_util::poll!(run.as_mut()).is_pending());
    let request = service.state().await.unwrap().permission_request.unwrap();
    assert_eq!(request.tool, "write");
    assert_eq!(
        request.justification.as_deref(),
        Some("update shared config")
    );
    service
        .respond(&request.id, PermissionDecision::Deny, None)
        .await
        .unwrap();
    let output = run.await;
    assert!(output.is_error);
    assert!(!outside_file.exists());

    // Symlink inside workspace pointing outside is treated as outside-workspace write.
    let link = root.path().join("escape-link");
    std::os::unix::fs::symlink(outside.path(), &link).unwrap();
    let escaped_target = link.join("note.txt");
    let escaped_call = call(
        "write",
        json!({"path": "escape-link/note.txt", "content": "approved"}),
    );
    let prepared = ready(
        service
            .prepare_tool(&escaped_call, &config, &manager, &cancel)
            .await,
    );
    let mut run =
        Box::pin(service.run_tool(&escaped_call, prepared, &config, &manager, false, &cancel));
    assert!(futures_util::poll!(run.as_mut()).is_pending());
    let request = service.state().await.unwrap().permission_request.unwrap();
    service
        .respond(&request.id, PermissionDecision::AllowOnce, None)
        .await
        .unwrap();
    let output = run.await;
    assert!(!output.is_error, "{}", output.text);
    assert_eq!(std::fs::read_to_string(&outside_file).unwrap(), "approved");
    assert!(escaped_target.exists());
    service.close().await.unwrap();
}
