#![cfg(any(target_os = "linux", target_os = "macos"))]

use super::*;
use crate::protocol::PermissionDecision;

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

#[tokio::test]
async fn workspace_writes_run_without_a_prompt_and_outside_writes_require_approval() {
    let (root, service, config, manager) = fixture().await;
    let cancel = CancellationToken::new();
    let tool = call("write", json!({"path":"nested/file", "content":"inside"}));
    let prepared = ready(
        service
            .prepare_tool(&tool, &config, &manager, &cancel)
            .await,
    );
    assert!(service.state().await.unwrap().permission_request.is_none());
    let output = service
        .run_tool(&tool, prepared, &config, &manager, &cancel, false)
        .await;
    assert!(!output.is_error, "{}", output.text);
    assert_eq!(
        std::fs::read_to_string(root.path().join("nested/file")).unwrap(),
        "inside"
    );

    let outside = tempfile::Builder::new()
        .prefix("sparrow-sandbox-outside-")
        .tempdir_in(std::env::current_dir().unwrap().join("target"))
        .unwrap();
    let outside_file = outside.path().join("file");
    let tool = call("write", json!({"path":outside_file, "content":"outside"}));
    let prepared = ready(
        service
            .prepare_tool(&tool, &config, &manager, &cancel)
            .await,
    );
    let mut run = Box::pin(service.run_tool(&tool, prepared, &config, &manager, &cancel, false));
    assert!(futures_util::poll!(run.as_mut()).is_pending());
    let request = service.state().await.unwrap().permission_request.unwrap();
    assert_eq!(request.tool, "write");
    assert!(request.justification.is_none());
    service
        .respond(&request.id, PermissionDecision::AllowOnce, None)
        .await
        .unwrap();
    let output = run.await;
    assert!(!output.is_error, "{}", output.text);
    assert_eq!(std::fs::read_to_string(&outside_file).unwrap(), "outside");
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
    let cancel = CancellationToken::new();
    let file = extra.path().join("file");
    let tool = call("write", json!({"path":file, "content":"configured"}));
    let prepared = ready(
        service
            .prepare_tool(&tool, &config, &manager, &cancel)
            .await,
    );
    assert!(service.state().await.unwrap().permission_request.is_none());
    let output = service
        .run_tool(&tool, prepared, &config, &manager, &cancel, false)
        .await;
    assert!(!output.is_error, "{}", output.text);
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
    let cancel = CancellationToken::new();
    let file = extra.path().join("file");
    let tool = call("write", json!({"path":file, "content":"reloaded"}));
    let prepared = ready(
        service
            .prepare_tool(&tool, &config, &manager, &cancel)
            .await,
    );
    assert!(service.state().await.unwrap().permission_request.is_none());
    let output = service
        .run_tool(&tool, prepared, &config, &manager, &cancel, false)
        .await;
    assert!(!output.is_error, "{}", output.text);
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
    let tool = call("write", json!({"path":still, "content":"previous"}));
    let prepared = ready(
        service
            .prepare_tool(&tool, &config, &manager, &cancel)
            .await,
    );
    assert!(service.state().await.unwrap().permission_request.is_none());
    let output = service
        .run_tool(&tool, prepared, &config, &manager, &cancel, false)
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
    let cancel = CancellationToken::new();
    let file = missing.join("artifact");
    let tool = call("write", json!({"path":file, "content":"cached"}));
    let prepared = ready(
        service
            .prepare_tool(&tool, &config, &manager, &cancel)
            .await,
    );
    assert!(service.state().await.unwrap().permission_request.is_none());
    let output = service
        .run_tool(&tool, prepared, &config, &manager, &cancel, false)
        .await;
    assert!(!output.is_error, "{}", output.text);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "cached");
    service.close().await.unwrap();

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
async fn denied_outside_write_is_not_executed() {
    let (_root, service, config, manager) = fixture().await;
    let cancel = CancellationToken::new();
    let outside = tempfile::Builder::new()
        .prefix("sparrow-sandbox-outside-")
        .tempdir_in(std::env::current_dir().unwrap().join("target"))
        .unwrap();
    let target = outside.path().join("file");
    let tool = call("write", json!({"path":target, "content":"never"}));
    let prepared = ready(
        service
            .prepare_tool(&tool, &config, &manager, &cancel)
            .await,
    );
    let mut run = Box::pin(service.run_tool(&tool, prepared, &config, &manager, &cancel, false));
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
    let tool = call(
        "write",
        json!({
            "path": root.path().join("escalated"),
            "content": "approved",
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
    let mut run = Box::pin(service.run_tool(&tool, prepared, &config, &manager, &cancel, false));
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
    assert_eq!(
        std::fs::read_to_string(root.path().join("escalated")).unwrap(),
        "approved"
    );
    assert!(!service.state().await.unwrap().full_access);
    service.close().await.unwrap();
}

#[tokio::test]
async fn full_access_is_session_scoped_and_confines_outside_shell_writes_by_default() {
    let (_root, service, config, manager) = fixture().await;
    let cancel = CancellationToken::new();
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("shell");
    let command = format!(
        "printf x > '{}'",
        target.to_string_lossy().replace('\'', "'\\''")
    );
    let tool = call(tools::SHELL_TOOL, json!({"command":command}));
    let prepared = ready(
        service
            .prepare_tool(&tool, &config, &manager, &cancel)
            .await,
    );
    let output = service
        .run_tool(&tool, prepared, &config, &manager, &cancel, false)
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
        json!({"command":format!("printf y > '{}'", target.to_string_lossy().replace('\'', "'\\''"))}),
    );
    let prepared = ready(
        service
            .prepare_tool(&tool, &config, &manager, &cancel)
            .await,
    );
    let output = service
        .run_tool(&tool, prepared, &config, &manager, &cancel, false)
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
async fn background_shells_keep_the_write_fence() {
    let (_root, service, config, manager) = fixture().await;
    let outside = tempfile::Builder::new()
        .prefix("sparrow-sandbox-background-")
        .tempdir_in(std::env::current_dir().unwrap().join("target"))
        .unwrap();
    let target = outside.path().join("forbidden");
    let command = format!(
        "printf forbidden > '{}'",
        target.to_string_lossy().replace('\'', "'\\''")
    );
    let tool = call(
        tools::SHELL_TOOL,
        json!({"command":command,"background":true}),
    );
    let prepared = ready(
        service
            .prepare_tool(&tool, &config, &manager, &CancellationToken::new())
            .await,
    );
    let cancel = CancellationToken::new();
    let launch = service
        .run_tool(&tool, prepared, &config, &manager, &cancel, false)
        .await;
    assert!(!launch.is_error, "{}", launch.text);
    let id = serde_json::from_str::<Value>(&launch.text).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let result = service
        .background_tool(
            "wait_background",
            json!({"id":id,"timeout_ms":5000}),
            &cancel,
        )
        .await
        .unwrap();
    let snapshot: Value = serde_json::from_str(&result.text).unwrap();
    assert_eq!(snapshot["backgrounds"][0]["status"], "failed", "{snapshot}");
    assert!(!target.exists());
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
    let cancel = CancellationToken::new();

    // Confined git commands in the external worktree succeed without escalation,
    // while writing to the main checkout's working tree stays blocked.
    let main_file = repo.join("tracked.txt");
    let command = format!(
        "set -eu\n\
         git status -s\n\
         printf 'worktree change\\n' >> tracked.txt\n\
         git add tracked.txt\n\
         git commit -q -m 'worktree commit'\n\
         ! sh -c \"printf 'escaped\\n' > '{}'\"\n",
        main_file.to_string_lossy().replace('\'', "'\\''")
    );
    let tool = call(tools::SHELL_TOOL, json!({"command":command}));
    let prepared = ready(
        service
            .prepare_tool(&tool, &config, &manager, &cancel)
            .await,
    );
    let output = service
        .run_tool(&tool, prepared, &config, &manager, &cancel, false)
        .await;
    assert!(!output.is_error, "{}", output.text);
    assert_eq!(std::fs::read_to_string(&main_file).unwrap(), "initial\n");

    // In-process writes to .git/hooks or .git/config require approval even when
    // the repository metadata root is otherwise writable.
    let hook = repo.join(".git/hooks/pre-commit");
    let tool = call("write", json!({"path":hook, "content":"#!/bin/sh\n"}));
    let prepared = ready(
        service
            .prepare_tool(&tool, &config, &manager, &cancel)
            .await,
    );
    let mut run = Box::pin(service.run_tool(&tool, prepared, &config, &manager, &cancel, false));
    assert!(futures_util::poll!(run.as_mut()).is_pending());
    let request = service.state().await.unwrap().permission_request.unwrap();
    service
        .respond(&request.id, PermissionDecision::Deny, None)
        .await
        .unwrap();
    let denied = run.await;
    assert!(denied.is_error, "{}", denied.text);
    assert!(!hook.exists());
    service.close().await.unwrap();
}
