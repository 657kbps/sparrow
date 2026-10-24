use super::{Action, App, Update, render_test::app, terminal_integration::Notification};
use crate::protocol::{ConversationItem, PermissionRequest};

fn take(app: &mut App) -> Vec<Notification> {
    std::mem::take(&mut app.notifications)
}

fn item(kind: &str, text: &str) -> ConversationItem {
    serde_json::from_value(serde_json::json!({"kind": kind, "text": text})).unwrap()
}

fn complete(text: &str) -> Notification {
    let mut state = app().state;
    state.items = vec![item("assistant", text)];
    Notification::completed(&state)
}

fn permission(id: &str) -> PermissionRequest {
    serde_json::from_value(serde_json::json!({
        "id": id, "tool": "bash", "input": "git status", "rules": ["bash:*"],
    }))
    .unwrap()
}

fn permission_notice() -> Notification {
    Notification::permission(&permission("any-id"))
}

#[test]
fn worktree_failures_notify_once_per_attempt_without_local_messages() {
    for fast in [false, true] {
        let mut app = app();
        let mut state = app.state.clone();
        for attempt in 0..2 {
            if !fast {
                state.busy = true;
                let mut pending = item("notice", "Creating worktree");
                pending.status = Some("creatingWorktree".into());
                state.items.push(pending);
                app.update(Update::Applied(Action::Prompt, state.clone()));
            }
            let mut failure = item("notice", "Worktree creation failed");
            failure.status = Some("worktreeError".into());
            failure.output = Some("invalid branch name".into());
            failure.started_at = Some(100 + attempt);
            failure.finished_at = Some(200 + attempt);
            if fast {
                state.items.push(failure);
            } else {
                *state.items.last_mut().unwrap() = failure;
            }
            state.busy = false;
            let update = if fast {
                Update::Applied(Action::Prompt, state.clone())
            } else {
                Update::State(state.clone())
            };
            app.update(update);
            assert_eq!(take(&mut app), [Notification::error("invalid branch name")]);
            assert!(app.diagnostics.is_empty());
            app.update(Update::State(state.clone()));
            app.update(Update::Applied(Action::Selection, state.clone()));
            assert!(take(&mut app).is_empty());
        }
    }
}

#[test]
fn restored_worktree_errors_do_not_notify_as_new_failures() {
    let mut state = app().state;
    let mut failure = item("notice", "Worktree creation interrupted");
    failure.status = Some("worktreeError".into());
    failure.output = Some("interrupted".into());
    state.items.push(failure);
    let mut restored = App::new(state.clone());
    assert!(take(&mut restored).is_empty());
    restored.update(Update::Applied(Action::Session, state.clone()));
    assert!(take(&mut restored).is_empty());
    state.session_id = "another session".into();
    restored.update(Update::Applied(Action::Session, state));
    assert!(take(&mut restored).is_empty());
}

#[test]
fn completion_is_once_per_busy_to_idle_transition_not_per_snapshot() {
    let mut app = app();
    let mut state = app.state.clone();
    app.update(Update::State(state.clone()));
    app.update(Update::Applied(Action::Selection, state.clone()));
    assert!(take(&mut app).is_empty());
    for _ in 0..2 {
        state.busy = true;
        app.update(Update::Applied(Action::Prompt, state.clone()));
        app.update(Update::State(state.clone()));
        assert!(take(&mut app).is_empty());
        state.busy = false;
        state.items = vec![item("user", "request"), item("assistant", "Tests passed.")];
        app.update(Update::State(state.clone()));
        assert_eq!(take(&mut app), [complete("Tests passed.")]);
        app.update(Update::State(state.clone()));
        app.update(Update::Applied(Action::Selection, state.clone()));
        assert!(take(&mut app).is_empty());
    }
}

#[test]
fn fast_response_can_complete_before_the_prompt_acknowledgement() {
    let mut app = app();
    app.pending_prompt = true;
    let mut state = app.state.clone();
    state.items = vec![item("user", "request"), item("assistant", "Fast reply")];
    app.update(Update::Applied(Action::Prompt, state));
    assert!(!app.pending_prompt);
    assert_eq!(take(&mut app), [complete("Fast reply")]);
    app.update(Update::State(app.state.clone()));
    assert!(take(&mut app).is_empty());
}

#[test]
fn manual_compaction_notifies_on_completion_but_not_cancellation() {
    let mut app = app();
    let mut state = app.state.clone();
    state.items = vec![item("user", "goal"), item("assistant", "previous reply")];
    let mut notice = item("notice", "Context compacted");
    notice.status = Some("compacted".into());
    state.items.push(notice);
    app.pending_prompt = true;
    app.update(Update::Applied(Action::Compact, state.clone()));
    assert!(!app.pending_prompt);
    assert_eq!(take(&mut app), [complete("Context compacted")]);
    app.update(Update::State(state.clone()));
    assert!(take(&mut app).is_empty());
    state.busy = true;
    state.items.last_mut().unwrap().status = Some("compacting".into());
    app.update(Update::Applied(Action::Compact, state.clone()));
    state.busy = false;
    state.items.last_mut().unwrap().status = Some("compactionError".into());
    state.items.last_mut().unwrap().text = "Context compaction cancelled".into();
    app.update(Update::State(state));
    assert!(take(&mut app).is_empty());
}

#[test]
fn completion_shows_final_reply_parts_without_old_turns_thinking_or_tool_output() {
    let mut app = app();
    app.state.busy = true;
    let mut state = app.state.clone();
    state.busy = false;
    state.items = vec![
        item("user", "old request"),
        item("assistant", "old response"),
        item("user", "new request"),
        item("assistant", "I'll inspect the project"),
        item("toolCall", "private command and output"),
        item("thinking", "private reasoning"),
        item("assistant", "Fixed the bug."),
        item("assistant", "测试已通过。"),
    ];
    app.update(Update::State(state));
    assert_eq!(take(&mut app), [complete("Fixed the bug. 测试已通过。")]);
}

#[test]
fn completion_without_text_does_not_reuse_a_previous_reply() {
    let mut state = app().state;
    state.items = vec![
        item("user", "old request"),
        item("assistant", "old response"),
        item("user", "new request"),
        item("thinking", "reasoning only"),
    ];
    assert_eq!(Notification::completed(&state), complete(""));
    state
        .items
        .push(item("assistant", "intermediate commentary"));
    state.items.push(item("toolResult", "output"));
    assert_eq!(Notification::completed(&state), complete(""));
}

#[test]
fn fast_repeated_failures_notify_each_turn_but_never_signal_completion() {
    let mut app = app();
    let mut state = app.state.clone();
    state.error = Some("same failure".into());
    for _ in 0..2 {
        app.update(Update::Applied(Action::Prompt, state.clone()));
        assert_eq!(take(&mut app), [Notification::error("same failure")]);
        app.update(Update::State(state.clone()));
        assert!(take(&mut app).is_empty());
    }
}

#[test]
fn waiting_for_permission_is_not_a_completed_response_even_in_an_idle_snapshot() {
    let mut app = app();
    app.state.busy = true;
    let mut state = app.state.clone();
    state.busy = false;
    state.permission_request = Some(permission("pending"));
    app.update(Update::Applied(Action::Prompt, state));
    assert_eq!(take(&mut app), [permission_notice()]);
}

#[test]
fn session_changes_and_restored_history_do_not_signal_completion() {
    let mut app = app();
    app.state.busy = true;
    let mut state = app.state.clone();
    state.session_id = "restored".into();
    state.busy = false;
    app.update(Update::Applied(Action::Session, state.clone()));
    assert!(take(&mut app).is_empty());
    let mut restored = App::new(state);
    assert!(take(&mut restored).is_empty());
}

#[test]
fn new_permissions_notify_once_per_request_even_while_model_remains_busy() {
    let mut app = app();
    let mut state = app.state.clone();
    state.busy = true;
    state.permission_request = Some(permission("first"));
    app.update(Update::State(state.clone()));
    assert_eq!(take(&mut app), [permission_notice()]);
    state.revision += 1;
    app.update(Update::State(state.clone()));
    app.update(Update::Applied(Action::Permission, state.clone()));
    assert!(take(&mut app).is_empty());
    let mut next = permission("second");
    next.command = Some("git diff".into());
    state.permission_request = Some(next.clone());
    app.update(Update::State(state.clone()));
    assert_eq!(take(&mut app), [Notification::permission(&next)]);
    state.permission_request = None;
    app.update(Update::Applied(Action::Permission, state.clone()));
    assert!(take(&mut app).is_empty());
    state.busy = false;
    app.update(Update::State(state));
    assert_eq!(take(&mut app), [complete("")]);
}

#[test]
fn startup_and_session_changes_notify_pending_permissions() {
    let mut state = app().state;
    state.permission_request = Some(permission("same-id"));
    let mut app = App::new(state.clone());
    assert_eq!(take(&mut app), [permission_notice()]);
    state.session_id = "new-session".into();
    app.update(Update::Applied(Action::Session, state));
    assert_eq!(take(&mut app), [permission_notice()]);
}

#[test]
fn errors_never_signal_success_and_repeated_poll_errors_are_deduplicated() {
    let mut app = app();
    let mut state = app.state.clone();
    state.busy = true;
    app.update(Update::State(state.clone()));
    state.busy = false;
    state.error = Some("provider unavailable".into());
    app.update(Update::State(state.clone()));
    assert_eq!(
        take(&mut app),
        [Notification::error("provider unavailable")]
    );
    state.revision += 1;
    app.update(Update::State(state.clone()));
    assert!(take(&mut app).is_empty());
    app.update(Update::Error(None, "connection lost".into()));
    app.update(Update::Error(None, "connection lost".into()));
    assert_eq!(take(&mut app), [Notification::error("connection lost")]);
    app.update(Update::State(state));
    assert!(take(&mut app).is_empty());
    app.update(Update::Error(None, "connection lost".into()));
    assert_eq!(take(&mut app), [Notification::error("connection lost")]);
}

#[test]
fn failed_operations_and_local_errors_notify_details_without_losing_the_draft() {
    let mut app = app();
    app.editor.insert_str("draft");
    app.pending_prompt = true;
    app.update(Update::Error(Some(Action::Prompt), "cannot submit".into()));
    assert_eq!(take(&mut app), [Notification::error("cannot submit")]);
    assert_eq!(app.editor.lines().join("\n"), "draft");
    app.record_error("Cannot copy to clipboard".into());
    assert_eq!(
        take(&mut app),
        [Notification::error("Cannot copy to clipboard")]
    );
    let mut state = app.state.clone();
    state.error = Some("initial error".into());
    let mut initial = App::new(state);
    assert_eq!(take(&mut initial), [Notification::error("initial error")]);
}

#[test]
fn pwsh_permissions_extract_command_from_json_input() {
    let request: PermissionRequest = serde_json::from_value(serde_json::json!({
        "id": "pwsh-req",
        "tool": "pwsh",
        "input": "{\"command\": \"Get-Process | Select-Object -First 5\"}",
        "rules": ["pwsh: Get-Process *"],
    }))
    .unwrap();
    let notification = Notification::permission(&request);
    let mut plain = permission("expected");
    plain.input = "Get-Process | Select-Object -First 5".into();
    assert_eq!(notification, Notification::permission(&plain));
}
