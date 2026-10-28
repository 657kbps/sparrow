use super::*;
use crate::protocol::PermissionDecision;

async fn service() -> (tempfile::TempDir, Service, Config, Arc<Manager>) {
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
async fn reads_and_workspace_writes_do_not_prompt_and_outside_writes_do() {
    let (_root, service, config, manager) = service().await;
    let cancel = CancellationToken::new();
    for tool in [
        call("read", json!({"path":std::env::current_exe().unwrap()})),
        call("write", json!({"path":"nested/file", "content":"ok"})),
    ] {
        let prepared = ready(
            service
                .prepare_tool(&tool, &config, &manager, &cancel)
                .await,
        );
        assert!(!prepared.elevated);
        assert!(service.state().await.unwrap().permission_request.is_none());
    }
    // Only prepare: a denied or approved request must not touch this host path.
    let outside = dirs::home_dir()
        .unwrap()
        .join(format!("sparrow-sandbox-test-{}", uuid::Uuid::new_v4()));
    let tool = call("write", json!({"path":outside, "content":"never executed"}));
    let mut pending = Box::pin(service.prepare_tool(&tool, &config, &manager, &cancel));
    assert!(futures_util::poll!(pending.as_mut()).is_pending());
    let request = service.state().await.unwrap().permission_request.unwrap();
    assert_eq!(request.tool, "write");
    assert!(request.justification.is_none());
    service
        .respond(
            &request.id,
            PermissionDecision::Deny,
            Some("not needed".into()),
        )
        .await
        .unwrap();
    assert!(matches!(pending.await, PreparedToolCall::Rejected(_)));
    assert!(!outside.exists());
    service.close().await.unwrap();
}
#[tokio::test]
async fn approval_is_exact_and_once_and_changed_targets_are_rejected() {
    let (root, service, config, manager) = service().await;
    let cancel = CancellationToken::new();
    let tool = call(
        "write",
        json!({"path":"allowed", "content":"approved", "sandbox_permissions":"danger-full-access", "justification":"test explicit request"}),
    );
    let mut pending = Box::pin(service.prepare_tool(&tool, &config, &manager, &cancel));
    assert!(futures_util::poll!(pending.as_mut()).is_pending());
    let request = service.state().await.unwrap().permission_request.unwrap();
    service
        .respond(&request.id, PermissionDecision::AllowOnce, None)
        .await
        .unwrap();
    let prepared = ready(pending.await);
    assert!(prepared.elevated);
    assert!(prepared.args.get("sandbox_permissions").is_none());
    assert!(!service.state().await.unwrap().full_access);
    let output = service
        .run_tool(&tool, prepared, &config, &manager, &cancel, false)
        .await;
    assert!(!output.is_error, "{}", output.text);
    assert_eq!(
        std::fs::read_to_string(root.path().join("allowed")).unwrap(),
        "approved"
    );
    let mut again = Box::pin(service.prepare_tool(&tool, &config, &manager, &cancel));
    assert!(futures_util::poll!(again.as_mut()).is_pending());
    cancel.cancel();
    assert!(matches!(again.await, PreparedToolCall::Rejected(_)));
    service.close().await.unwrap();
}
#[cfg(unix)]
#[tokio::test]
async fn symlink_retarget_after_preparation_never_uses_the_old_approval() {
    let (root, service, config, manager) = service().await;
    let outside = tempfile::tempdir().unwrap();
    let cancel = CancellationToken::new();
    std::fs::write(root.path().join("first"), "before").unwrap();
    std::fs::write(outside.path().join("second"), "untouched").unwrap();
    std::os::unix::fs::symlink(root.path().join("first"), root.path().join("link")).unwrap();
    let tool = call("write", json!({"path":"link", "content":"bad"}));
    let prepared = ready(
        service
            .prepare_tool(&tool, &config, &manager, &cancel)
            .await,
    );
    std::fs::remove_file(root.path().join("link")).unwrap();
    std::os::unix::fs::symlink(outside.path().join("second"), root.path().join("link")).unwrap();
    let output = service
        .run_tool(&tool, prepared, &config, &manager, &cancel, false)
        .await;
    assert!(output.is_error);
    assert!(output.text.contains("target"));
    assert_eq!(
        std::fs::read_to_string(outside.path().join("second")).unwrap(),
        "untouched"
    );
    service.close().await.unwrap();
}
#[tokio::test]
async fn toggles_do_not_rewrite_saved_model_context_and_revocation_rechecks_calls() {
    let (_root, service, config, manager) = service().await;
    let before =
        serde_json::to_value(&service.shared.data.lock().await.as_ref().unwrap().session).unwrap();
    service.toggle_full_access().await.unwrap();
    assert!(service.state().await.unwrap().full_access);
    let outside = dirs::home_dir().unwrap().join("sparrow-should-not-write");
    let tool = call("write", json!({"path":outside,"content":"bad"}));
    let cancel = CancellationToken::new();
    let prepared = ready(
        service
            .prepare_tool(&tool, &config, &manager, &cancel)
            .await,
    );
    service.toggle_full_access().await.unwrap();
    let output = service
        .run_tool(&tool, prepared, &config, &manager, &cancel, false)
        .await;
    assert!(output.is_error);
    assert!(output.text.contains("FS_SANDBOX_DENIED"));
    let after =
        serde_json::to_value(&service.shared.data.lock().await.as_ref().unwrap().session).unwrap();
    assert_eq!(before, after);
    service.close().await.unwrap();
}
#[cfg(unix)]
#[tokio::test]
async fn one_call_grant_does_not_follow_a_retarget_during_transient_full_access() {
    let (root, service, config, manager) = service().await;
    let outside = dirs::home_dir()
        .unwrap()
        .join(format!("sparrow-not-written-{}", uuid::Uuid::new_v4()));
    std::os::unix::fs::symlink(root.path().join("first"), root.path().join("link")).unwrap();
    let tool = call(
        "write",
        json!({"path":"link","content":"bad","sandbox_permissions":"danger-full-access","justification":"approve first target"}),
    );
    let cancel = CancellationToken::new();
    let mut preparation = Box::pin(service.prepare_tool(&tool, &config, &manager, &cancel));
    assert!(futures_util::poll!(preparation.as_mut()).is_pending());
    service.toggle_full_access().await.unwrap();
    std::fs::remove_file(root.path().join("link")).unwrap();
    std::os::unix::fs::symlink(&outside, root.path().join("link")).unwrap();
    let prepared = ready(preparation.await);
    assert_eq!(prepared.permission.target.as_ref(), Some(&outside));
    assert!(
        !prepared.elevated,
        "An approval of the first target must not approve the retarget"
    );
    service.toggle_full_access().await.unwrap();
    let output = service
        .run_tool(&tool, prepared, &config, &manager, &cancel, false)
        .await;
    assert!(output.is_error);
    assert!(output.text.contains("FS_SANDBOX_DENIED"));
    assert!(!outside.exists());
    service.close().await.unwrap();
}

#[tokio::test]
async fn queued_full_access_bypass_does_not_mint_a_permanent_once_grant() {
    let (_root, service, config, manager) = service().await;
    let gate = service.shared.permission_gate.lock().await;
    let outside = dirs::home_dir()
        .unwrap()
        .join(format!("sparrow-not-written-{}", uuid::Uuid::new_v4()));
    let tool = call(
        "write",
        json!({"path":outside,"content":"bad","sandbox_permissions":"danger-full-access","justification":"queued request"}),
    );
    let cancel = CancellationToken::new();
    let mut preparation = Box::pin(service.prepare_tool(&tool, &config, &manager, &cancel));
    assert!(futures_util::poll!(preparation.as_mut()).is_pending());
    service.toggle_full_access().await.unwrap();
    drop(gate);
    let prepared = ready(preparation.await);
    assert!(!prepared.elevated);
    service.toggle_full_access().await.unwrap();
    let output = service
        .run_tool(&tool, prepared, &config, &manager, &cancel, false)
        .await;
    assert!(output.is_error);
    assert!(output.text.contains("FS_SANDBOX_DENIED"));
    assert!(!outside.exists());
    service.close().await.unwrap();
}

#[cfg(any(target_os = "linux", windows))]
#[tokio::test]
async fn foreground_and_background_shells_confine_writes_and_full_access_bypasses() {
    let (root, service, config, manager) = service().await;
    let outside = tempfile::tempdir().unwrap();
    let cancel = CancellationToken::new();
    let readable = outside.path().join("readable");
    std::fs::write(&readable, "outside-read-allowed").unwrap();
    let command = if cfg!(windows) {
        format!(
            "Set-Content -NoNewline -LiteralPath inside-via-helper -Value ok; Set-Content -NoNewline -LiteralPath (Join-Path $env:TEMP 'private') -Value temp; [Console]::Write((Get-Content -Raw -LiteralPath '{}'))",
            readable.display().to_string().replace('\'', "''")
        )
    } else {
        format!(
            "printf ok > inside-via-helper; printf temp > \"$TMPDIR/private\"; cat '{}'",
            readable.display()
        )
    };
    let tool = call(tools::SHELL_TOOL, json!({"command":command}));
    let prepared = ready(
        service
            .prepare_tool(&tool, &config, &manager, &cancel)
            .await,
    );
    let result = service
        .run_tool(&tool, prepared, &config, &manager, &cancel, false)
        .await;
    assert!(
        !result.is_error,
        "Confined shell must actually be usable: {}",
        result.text
    );
    assert!(result.text.contains("outside-read-allowed"));
    assert_eq!(
        std::fs::read_to_string(root.path().join("inside-via-helper")).unwrap(),
        "ok"
    );
    for background in [false, true] {
        let path = outside.path().join("forbidden");
        let command = if cfg!(windows) {
            format!(
                "Set-Content -NoNewline -LiteralPath '{}' -Value forbidden",
                path.display().to_string().replace('\'', "''")
            )
        } else {
            format!("printf forbidden > '{}'", path.display())
        };
        let tool = call(
            tools::SHELL_TOOL,
            json!({"command":command,"background":background}),
        );
        let prepared = ready(
            service
                .prepare_tool(&tool, &config, &manager, &cancel)
                .await,
        );
        let result = service
            .run_tool(&tool, prepared, &config, &manager, &cancel, false)
            .await;
        if background {
            assert!(!result.is_error, "{}", result.text);
            let launch: Value = serde_json::from_str(&result.text).unwrap();
            let result = service
                .background_tool(
                    "wait_background",
                    json!({"id":launch["id"],"timeout_ms":10000}),
                    &cancel,
                )
                .await
                .unwrap();
            assert!(result.text.contains("failed"), "{}", result.text);
        } else {
            assert!(result.is_error, "{}", result.text);
        }
        assert!(!outside.path().join("forbidden").exists());
    }
    service.toggle_full_access().await.unwrap();
    let path = outside.path().join("allowed");
    let command = if cfg!(windows) {
        format!(
            "Set-Content -NoNewline -LiteralPath '{}' -Value allowed",
            path.display().to_string().replace('\'', "''")
        )
    } else {
        format!("printf allowed > '{}'", path.display())
    };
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
    assert_eq!(
        std::fs::read_to_string(outside.path().join("allowed")).unwrap(),
        "allowed"
    );
    assert!(!root.path().join("forbidden").exists());
    service.close().await.unwrap();
}

#[cfg(any(target_os = "linux", windows))]
#[tokio::test]
async fn approved_shell_escalation_runs_unconfined_for_that_call_only() {
    let (_root, service, config, manager) = service().await;
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("escalated");
    let command = if cfg!(windows) {
        format!(
            "Set-Content -NoNewline -LiteralPath '{}' -Value escalated",
            target.display().to_string().replace('\'', "''")
        )
    } else {
        format!("printf escalated > '{}'", target.display())
    };
    let tool = call(
        tools::SHELL_TOOL,
        json!({
            "command":command,
            "sandbox_permissions":"danger-full-access",
            "justification":"the test must write outside the workspace once",
        }),
    );
    let cancel = CancellationToken::new();
    let mut pending = Box::pin(service.prepare_tool(&tool, &config, &manager, &cancel));
    assert!(futures_util::poll!(pending.as_mut()).is_pending());
    let request = service.state().await.unwrap().permission_request.unwrap();
    assert_eq!(
        request.justification.as_deref(),
        Some("the test must write outside the workspace once")
    );
    service
        .respond(&request.id, PermissionDecision::AllowOnce, None)
        .await
        .unwrap();
    let prepared = ready(pending.await);
    assert!(prepared.elevated);
    assert!(prepared.args.get("sandbox_permissions").is_none());
    assert!(prepared.args.get("justification").is_none());
    let output = service
        .run_tool(&tool, prepared, &config, &manager, &cancel, false)
        .await;
    assert!(!output.is_error, "{}", output.text);
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "escalated",
        "an approved escalation must run without the write sandbox"
    );

    // The grant was for one call: the next call without escalation is confined.
    let unconfined = if cfg!(windows) {
        format!(
            "Set-Content -NoNewline -LiteralPath '{}' -Value denied",
            outside.path().join("again").display()
        )
    } else {
        format!(
            "printf denied > '{}'",
            outside.path().join("again").display()
        )
    };
    let tool = call(tools::SHELL_TOOL, json!({"command":unconfined}));
    let prepared = ready(
        service
            .prepare_tool(&tool, &config, &manager, &cancel)
            .await,
    );
    assert!(!prepared.elevated);
    let output = service
        .run_tool(&tool, prepared, &config, &manager, &cancel, false)
        .await;
    assert!(output.is_error, "{}", output.text);
    assert!(!outside.path().join("again").exists());
    service.close().await.unwrap();
}
