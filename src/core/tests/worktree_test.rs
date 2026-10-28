use super::*;
use crate::core::{
    config::{Provider, Selection, Timeouts},
    model,
    session::{Session, Store},
    worktree,
};
use std::{
    path::{Path, PathBuf},
    sync::atomic::Ordering,
    time::Duration,
};
use tokio_util::sync::CancellationToken;

async fn git_test_slot() -> Option<tokio::sync::SemaphorePermit<'static>> {
    if !cfg!(windows) {
        return None;
    }
    // Bound Git-heavy test cases, not operations within a case: the race tests
    // still run both services concurrently. Other test modules remain parallel.
    static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    Some(SLOTS.acquire().await.unwrap())
}

fn git(cwd: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .current_dir(cwd)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().into()
}
fn repository(path: &Path) {
    std::fs::create_dir_all(path).unwrap();
    git(path, &["init", "-b", "main"]);
    git(path, &["config", "user.name", "Test"]);
    git(path, &["config", "user.email", "test@example.invalid"]);
    std::fs::write(path.join("tracked.txt"), "baseline").unwrap();
    std::fs::write(path.join("AGENTS.md"), "baseline instructions").unwrap();
    git(path, &["add", "."]);
    git(path, &["commit", "-m", "baseline"]);
}
async fn repo_fixture(
    mode: &'static str,
) -> (
    tempfile::TempDir,
    PathBuf,
    Service,
    std::sync::Arc<MockState>,
    tokio::task::JoinHandle<()>,
) {
    repo_fixture_with_steering(mode, json!({"*":"allow"})).await
}
async fn repo_fixture_with_steering(
    mode: &'static str,
    steering: Value,
) -> (
    tempfile::TempDir,
    PathBuf,
    Service,
    std::sync::Arc<MockState>,
    tokio::task::JoinHandle<()>,
) {
    let (home, unused, mock, server) = fixture(mode, steering).await;
    unused.close().await.unwrap();
    let repo = home.path().join("repo");
    repository(&repo);
    let repo = std::fs::canonicalize(&repo).unwrap_or(repo);
    let service = Service::new(home.path().into(), repo.clone()).unwrap();
    initialize(&service).await;
    (home, repo, service, mock, server)
}
async fn generate_fixture(
    mode: &'static str,
) -> (
    tempfile::TempDir,
    Provider,
    Selection,
    Timeouts,
    reqwest::Client,
    std::sync::Arc<MockState>,
    tokio::task::JoinHandle<()>,
) {
    let (home, unused, mock, server) = fixture(mode, json!({"*":"allow"})).await;
    unused.close().await.unwrap();
    let (config, models) = crate::core::config::load(home.path()).await.unwrap();
    let provider = models.providers.get("test").unwrap().clone();
    let selection = models.fallback_selection(&config, None).unwrap();
    let client = reqwest::Client::new();
    let timeouts = config.agent.timeouts();
    (home, provider, selection, timeouts, client, mock, server)
}
async fn prompt(service: &Service, text: &str) {
    service
        .call("agent.prompt", json!({"text":text}))
        .await
        .unwrap();
    wait_idle(service).await;
}
async fn saved(home: &Path, owner: &Path) -> Session {
    let owner = std::fs::canonicalize(owner).unwrap_or_else(|_| owner.to_path_buf());
    Store::new(home, &owner).load(None).await.unwrap().unwrap()
}
async fn requested(mock: &MockState, service: &Service, minimum: usize) {
    let mut requests = mock.request_events.subscribe();
    // This is a deadlock watchdog, not a latency assertion. Real Git preflight
    // must finish before a request can arrive, especially under Windows CI load.
    let reached = tokio::time::timeout(
        Duration::from_secs(30),
        requests.wait_for(|received| *received >= minimum),
    )
    .await
    .is_ok_and(|result| result.is_ok());
    if !reached {
        let current = state(service).await;
        panic!(
            "expected at least {minimum} model requests, received {}; busy={}, error={:?}, items={:?}",
            mock.count.load(Ordering::Relaxed),
            current.busy,
            current.error,
            current.items
        );
    }
}
#[cfg(unix)]
async fn exists(path: &Path) {
    tokio::time::timeout(Duration::from_secs(3), async {
        while !path.exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

fn assert_random_branch(name: &str, base: &str) {
    let suffix = name.strip_prefix(base).unwrap().strip_prefix('-').unwrap();
    assert_eq!(suffix.len(), 8);
    assert!(
        suffix
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
    );
    assert!(name.len() <= 64);
}

#[test]
fn command_boundaries_normalization_and_suffixes() {
    for text in [
        " /worktree task",
        "body /worktree task",
        "/worktree-extra task",
        "/worktrees task",
    ] {
        assert_eq!(worktree::requirement(text), None);
    }
    assert_eq!(worktree::requirement("/worktree"), Some(""));
    assert_eq!(
        worktree::requirement("/worktree\t \nfirst\n  second"),
        Some("first\n  second")
    );
    assert_eq!(
        worktree::normalize("  \"MODIFY_Title@@Style\"  ").unwrap(),
        "modify-title-style"
    );
    for invalid in [
        "",
        "a",
        "one-two-three-four",
        "This is an explanation of the suggested branch name",
        "中文",
    ] {
        assert!(worktree::normalize(invalid).is_err(), "{invalid}");
    }
    let long = format!("{}-{}-{}", "a".repeat(20), "b".repeat(20), "c".repeat(22));
    assert_eq!(long.len(), 64);
    for _ in 0..16 {
        let name = worktree::candidate(&long).unwrap();
        assert!(name.len() <= 64);
        let (shortened, suffix) = name.rsplit_once('-').unwrap();
        assert_random_branch(&name, shortened);
        assert_eq!(suffix.len(), 8);
        assert_eq!(shortened.split('-').count(), 3);
        for (original, word) in long.split('-').zip(shortened.split('-')) {
            assert!(!word.is_empty());
            assert!(original.starts_with(word));
        }
        assert_random_branch(&worktree::candidate("title-style").unwrap(), "title-style");
    }
}

#[tokio::test]
async fn descendant_branch_conflicts_use_suffixes_for_loose_and_packed_refs() {
    let _git_slot = git_test_slot().await;
    for packed in [false, true] {
        let (home, repo, service, _, server) = repo_fixture("worktree").await;
        git(&repo, &["branch", "modify-title-style/topic"]);
        git(&repo, &["branch", "modify-title-style-2-extra"]);
        if packed {
            git(&repo, &["pack-refs", "--all", "--prune"]);
        }

        prompt(&service, "/worktree title task").await;
        let current = state(&service).await;
        assert_eq!(current.error, None);
        let target = PathBuf::from(&current.cwd);
        let branch = target.file_name().unwrap().to_str().unwrap();
        assert_random_branch(branch, "modify-title-style");
        assert_eq!(git(&target, &["branch", "--show-current"]), branch);
        assert_eq!(git(&repo, &["branch", "--show-current"]), "main");
        assert_eq!(saved(home.path(), &repo).await.cwd, current.cwd);
        service.close().await.unwrap();
        server.abort();
        let _ = server.await;
    }
}

#[tokio::test]
async fn descendant_branch_races_are_confirmed_without_retrying_other_git_errors() {
    let _git_slot = git_test_slot().await;
    let home = tempfile::tempdir().unwrap();
    let repo = home.path().join("repo");
    repository(&repo);
    let cancel = CancellationToken::new();
    let branch = "modify-title-style";
    let path = home.path().join(branch);
    git(&repo, &["branch", "modify-title-style-extra"]);
    assert!(
        !worktree::occupied(&repo, branch, &path, &cancel)
            .await
            .unwrap()
    );

    git(&repo, &["branch", "modify-title-style/topic"]);
    let output = worktree::git(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            branch,
            path.to_str().unwrap(),
            "HEAD",
        ],
        &cancel,
    )
    .await
    .unwrap();
    assert!(!output.status.success());
    assert!(
        worktree::naming_conflict(&output.error, branch, &path),
        "{}",
        output.error
    );
    assert!(
        worktree::occupied(&repo, branch, &path, &cancel)
            .await
            .unwrap()
    );
    for error in [
        "fatal: cannot lock ref 'refs/heads/modify-title-style': Permission denied",
        "fatal: cannot lock ref 'refs/heads/modify-title-style': Unable to create 'refs/heads/modify-title-style.lock': File exists.",
        "fatal: cannot lock ref 'refs/heads/another-branch': 'refs/heads/another-branch/topic' exists; cannot create 'refs/heads/another-branch'",
    ] {
        assert!(!worktree::naming_conflict(error, branch, &path), "{error}");
    }
}

#[tokio::test]
async fn successful_switch_preserves_dirty_original_and_uses_new_tools_and_history() {
    let _git_slot = git_test_slot().await;
    let (home, repo, service, mock, server) = repo_fixture("worktree-tool").await;
    let baseline = git(&repo, &["rev-parse", "HEAD"]);
    std::fs::write(repo.join("tracked.txt"), "staged").unwrap();
    git(&repo, &["add", "tracked.txt"]);
    std::fs::write(repo.join("tracked.txt"), "unstaged").unwrap();
    std::fs::write(repo.join("untracked.txt"), "untracked").unwrap();
    std::fs::write(repo.join("AGENTS.md"), "original uncommitted instructions").unwrap();
    service.call("agent.reload", json!({})).await.unwrap();
    let before = git(&repo, &["status", "--porcelain"]);
    let id = state(&service).await.session_id;
    let input = "/worktree   change the title\nkeep line breaks";
    prompt(&service, input).await;
    let state = state(&service).await;
    assert_eq!(state.error, None);
    assert_eq!(state.session_id, id);
    let target = PathBuf::from(&state.cwd);
    assert_ne!(target, repo);
    let expected_worktrees =
        std::fs::canonicalize(home.path().join(".local/share/sparrow/worktrees")).unwrap();
    assert!(target.starts_with(&expected_worktrees));
    assert_eq!(target.file_name().unwrap(), "modify-title-style");
    assert_eq!(
        git(&target, &["branch", "--show-current"]),
        "modify-title-style"
    );
    assert_eq!(git(&target, &["rev-parse", "HEAD"]), baseline);
    assert_eq!(
        std::fs::read_to_string(target.join("tracked.txt")).unwrap(),
        "baseline"
    );
    assert!(!target.join("untracked.txt").exists());
    assert_eq!(
        std::fs::read_to_string(target.join("created.txt")).unwrap(),
        "hello"
    );
    assert!(!repo.join("created.txt").exists());
    assert_eq!(git(&repo, &["branch", "--show-current"]), "main");
    assert_eq!(git(&repo, &["status", "--porcelain"]), before);
    assert_eq!(state.items[0].text, "Worktree created (modify-title-style)");
    assert_eq!(state.items[1].text, input);
    let snapshot = saved(home.path(), &repo).await;
    assert_eq!(snapshot.cwd, state.cwd);
    assert_eq!(snapshot.owner, repo.to_string_lossy());
    assert_eq!(
        snapshot.messages[0].text,
        "change the title\nkeep line breaks"
    );
    assert_eq!(snapshot.messages[0].display_text.as_deref(), Some(input));
    assert!(!snapshot.instructions.contains("original uncommitted"));
    let requests = mock.requests.lock().await;
    assert!(requests[0].get("tools").is_none());
    assert!(!requests[0].to_string().contains("baseline instructions"));
    let system = message_text(&requests[1]["messages"][0]["content"]);
    assert!(system.contains(&repo.to_string_lossy().to_string()));
    assert!(system.contains(&state.cwd));
    assert!(system.contains(&baseline));
    assert!(system.contains("Do not assume"));
    for request in requests.iter().skip(1) {
        assert!(!request.to_string().contains("/worktree   "));
    }
    drop(requests);
    allow_short_compaction(&service, home.path()).await;
    service.call("agent.compact", json!({})).await.unwrap();
    wait_idle(&service).await;
    assert_eq!(super::state(&service).await.error, None);
    let summary_request = mock.requests.lock().await.last().unwrap().clone();
    // Summarize the serialized messages only; the switched workspace lives in
    // the system prompt, which the next model request carries (asserted above).
    assert!(summary_request.get("tools").is_none());
    assert!(!summary_request.to_string().contains("/worktree   "));
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn successful_switch_refreshes_project_prompts_and_preserves_user_prompts() {
    let _git_slot = git_test_slot().await;
    let (home, repo, service, _, server) = repo_fixture("worktree").await;
    let project_prompts = repo.join(".sparrow/prompts");
    let user_prompts = home.path().join(".config/sparrow/prompts");
    std::fs::create_dir_all(&project_prompts).unwrap();
    std::fs::create_dir_all(&user_prompts).unwrap();
    std::fs::write(project_prompts.join("review.md"), "baseline review").unwrap();
    git(&repo, &["add", ".sparrow/prompts/review.md"]);
    git(&repo, &["commit", "-m", "add review template"]);
    std::fs::write(project_prompts.join("review.md"), "uncommitted review").unwrap();
    std::fs::write(project_prompts.join("local.md"), "original directory only").unwrap();
    std::fs::write(user_prompts.join("global.md"), "user template").unwrap();
    service.call("agent.reload", json!({})).await.unwrap();
    let before = state(&service).await;
    assert_eq!(before.prompts.len(), 3);
    assert_eq!(
        before
            .prompts
            .iter()
            .find(|p| p.name == "/review")
            .unwrap()
            .description,
        "uncommitted review"
    );

    prompt(&service, "/worktree refresh templates").await;
    let switched = state(&service).await;
    assert_eq!(switched.error, None);
    assert_ne!(switched.cwd, repo.to_string_lossy());
    assert_eq!(switched.prompts.len(), 2);
    assert!(!switched.prompts.iter().any(|p| p.name == "/local"));
    assert_eq!(
        switched
            .prompts
            .iter()
            .find(|p| p.name == "/review")
            .unwrap()
            .description,
        "baseline review"
    );
    assert_eq!(
        switched
            .prompts
            .iter()
            .find(|p| p.name == "/global")
            .unwrap()
            .description,
        "user template"
    );
    prompt(&service, "/review").await;
    let snapshot = saved(home.path(), &repo).await;
    assert_eq!(
        snapshot
            .messages
            .iter()
            .rfind(|m| m.role == "user")
            .unwrap()
            .text,
        "baseline review"
    );
    service
        .call("session.resume", json!({"id":switched.session_id}))
        .await
        .unwrap();
    assert_eq!(state(&service).await.prompts, switched.prompts);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn successful_switch_refreshes_project_skills_and_preserves_user_skills() {
    let _git_slot = git_test_slot().await;
    let (home, repo, service, _, server) = repo_fixture("worktree").await;
    let project_skills = repo.join(".sparrow/skills");
    let user_skills = home.path().join(".config/sparrow/skills");
    std::fs::create_dir_all(project_skills.join("review")).unwrap();
    std::fs::create_dir_all(user_skills.join("global")).unwrap();
    std::fs::write(
        project_skills.join("review/SKILL.md"),
        "---\nname: review\ndescription: Baseline review.\n---\nBaseline review body.\n",
    )
    .unwrap();
    std::fs::write(
        user_skills.join("global/SKILL.md"),
        "---\nname: global\ndescription: User skill.\n---\nUser body.\n",
    )
    .unwrap();
    git(&repo, &["add", ".sparrow/skills"]);
    git(&repo, &["commit", "-m", "add review skill"]);
    std::fs::create_dir_all(project_skills.join("local")).unwrap();
    std::fs::write(
        project_skills.join("local/SKILL.md"),
        "---\nname: local\ndescription: Original directory only.\n---\nOriginal body.\n",
    )
    .unwrap();
    service.call("agent.reload", json!({})).await.unwrap();
    let before = state(&service).await;
    assert!(
        before
            .skills
            .iter()
            .any(|skill| skill.name == "/skill:local"),
        "{:?}",
        before.skills
    );

    prompt(&service, "/worktree refresh skills").await;
    let switched = state(&service).await;
    assert_eq!(switched.error, None);
    assert_ne!(switched.cwd, repo.to_string_lossy());
    assert!(
        !switched
            .skills
            .iter()
            .any(|skill| skill.name == "/skill:local"),
        "{:?}",
        switched.skills
    );
    assert!(
        switched
            .skills
            .iter()
            .any(|skill| skill.name == "/skill:review"),
        "{:?}",
        switched.skills
    );
    assert!(
        switched
            .skills
            .iter()
            .any(|skill| skill.name == "/skill:global"),
        "{:?}",
        switched.skills
    );

    // The explicit command follows the switch into the worktree directory.
    prompt(&service, "/skill:review").await;
    let snapshot = saved(home.path(), &repo).await;
    let text = snapshot
        .messages
        .iter()
        .rfind(|message| message.role == "user")
        .unwrap()
        .text
        .clone();
    let expected_skill_dir = Path::new(&switched.cwd)
        .join(".sparrow")
        .join("skills")
        .join("review");
    assert!(
        text.contains(&format!(
            "Skill directory: {}",
            expected_skill_dir.display()
        )),
        "{text}"
    );
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn failed_switch_keeps_the_original_prompt_catalog() {
    let _git_slot = git_test_slot().await;
    let (home, repo, service, _, server) = repo_fixture("worktree-invalid").await;
    let project_prompts = repo.join(".sparrow/prompts");
    std::fs::create_dir_all(&project_prompts).unwrap();
    std::fs::write(project_prompts.join("local.md"), "original directory only").unwrap();
    service.call("agent.reload", json!({})).await.unwrap();
    let before = state(&service).await;
    prompt(&service, "/worktree cannot generate a branch name").await;
    let failed = state(&service).await;
    assert_eq!(failed.cwd, before.cwd);
    assert_eq!(failed.prompts, before.prompts);
    assert_eq!(
        failed.items.last().unwrap().status.as_deref(),
        Some("worktreeError")
    );
    assert_eq!(saved(home.path(), &repo).await.cwd, before.cwd);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn repeated_switches_share_one_store_resume_actual_branch_and_new_uses_current_directory() {
    let _git_slot = git_test_slot().await;
    let (home, repo, service, _, server) = repo_fixture("worktree").await;
    prompt(&service, "/worktree first task").await;
    let first = PathBuf::from(state(&service).await.cwd);
    let id = state(&service).await.session_id;
    prompt(&service, "/worktree second task").await;
    let second = PathBuf::from(state(&service).await.cwd);
    assert_random_branch(
        second.file_name().unwrap().to_str().unwrap(),
        "modify-title-style",
    );
    assert_eq!(saved(home.path(), &repo).await.workspace_changes.len(), 2);
    service.call("agent.reload", json!({})).await.unwrap();
    assert_eq!(state(&service).await.cwd, second.to_string_lossy());
    service.call("session.new", json!({})).await.unwrap();
    // A new session continues in the current session's working directory.
    assert_eq!(state(&service).await.cwd, second.to_string_lossy());
    service
        .call("session.resume", json!({"id":id}))
        .await
        .unwrap();
    assert_eq!(state(&service).await.cwd, second.to_string_lossy());
    service.close().await.unwrap();
    for startup in [&repo, &first, &second] {
        let restarted = Service::new(home.path().into(), startup.into()).unwrap();
        restarted
            .call("agent.initialize", json!({"resume":true}))
            .await
            .unwrap();
        assert_eq!(state(&restarted).await.cwd, second.to_string_lossy());
        assert_eq!(state(&restarted).await.session_id, id);
        if let Response::Sessions(list) = restarted.call("session.list", json!({})).await.unwrap() {
            assert_eq!(list.iter().filter(|entry| entry.id == id).count(), 1);
        } else {
            panic!();
        }
        restarted.call("session.new", json!({})).await.unwrap();
        assert_eq!(state(&restarted).await.cwd, second.to_string_lossy());
        if startup == &second {
            prompt(&restarted, "a normal request").await;
        }
        assert_eq!(
            saved(home.path(), &repo).await.owner,
            repo.to_string_lossy()
        );
        restarted.close().await.unwrap();
    }
    let manual = home.path().join("manual");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "manual-branch",
            manual.to_str().unwrap(),
        ],
    );
    assert_eq!(worktree::owner(home.path(), &manual).await.unwrap(), manual);
    git(&second, &["switch", "-c", "changed-manually"]);
    let restarted = Service::new(home.path().into(), repo.clone()).unwrap();
    initialize(&restarted).await;
    restarted
        .call("session.resume", json!({"id":id}))
        .await
        .unwrap();
    assert_eq!(state(&restarted).await.cwd, second.to_string_lossy());
    assert_eq!(
        git(&second, &["branch", "--show-current"]),
        "changed-manually"
    );
    assert_eq!(
        saved(home.path(), &repo).await.git_branch.as_deref(),
        Some("changed-manually")
    );
    assert!(
        state(&restarted).await.items[0]
            .text
            .contains("modify-title-style")
    );
    restarted.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn local_failures_and_empty_description_never_call_a_model_and_notice_only_sessions_restore()
{
    let _git_slot = git_test_slot().await;
    let (home, service, mock, server) = fixture("worktree", json!({"*":"allow"})).await;
    for input in ["/worktree", "/worktree \n\t"] {
        assert!(
            service
                .call("agent.prompt", json!({"text":input}))
                .await
                .err()
                .unwrap()
                .to_string()
                .contains("Missing requirement")
        );
    }
    assert!(state(&service).await.items.is_empty());
    let input = "/worktree change title";
    prompt(&service, input).await;
    assert_eq!(mock.count.load(Ordering::Relaxed), 0);
    let failed = state(&service).await;
    assert_eq!(failed.restored_input.as_deref(), Some(input));
    assert_eq!(failed.items.len(), 1);
    assert_eq!(failed.items[0].status.as_deref(), Some("worktreeError"));
    assert!(saved(home.path(), home.path()).await.messages.is_empty());
    service.close().await.unwrap();
    let restored = Service::new(home.path().into(), home.path().into()).unwrap();
    restored
        .call("agent.initialize", json!({"resume":true}))
        .await
        .unwrap();
    assert_eq!(
        state(&restored).await.restored_input.as_deref(),
        Some(input)
    );
    assert_eq!(state(&restored).await.items, failed.items);
    restored.close().await.unwrap();
    // An empty repository also fails before branch generation.
    let empty = home.path().join("empty");
    std::fs::create_dir(&empty).unwrap();
    git(&empty, &["init"]);
    let empty = std::fs::canonicalize(&empty).unwrap_or(empty);
    let service = Service::new(home.path().into(), empty.clone()).unwrap();
    initialize(&service).await;
    prompt(&service, input).await;
    assert_eq!(mock.count.load(Ordering::Relaxed), 0);
    assert_eq!(state(&service).await.cwd, empty.to_string_lossy());
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn invalid_name_and_main_model_failure_have_distinct_commit_boundaries() {
    let _git_slot = git_test_slot().await;
    for mode in ["worktree-invalid", "worktree-main-error"] {
        let (home, repo, service, mock, server) = repo_fixture(mode).await;
        prompt(&service, "/worktree title task").await;
        let snapshot = saved(home.path(), &repo).await;
        if mode == "worktree-invalid" {
            // The rejected name is retried up to 5 times with the error; exhaustion
            // fails the creation without duplicating the error as a transient one.
            assert_eq!(state(&service).await.error, None);
            assert_eq!(snapshot.cwd, repo.to_string_lossy());
            assert!(snapshot.messages.is_empty());
            assert_eq!(
                snapshot.notices[0].1.status.as_deref(),
                Some("worktreeError")
            );
            assert_eq!(mock.count.load(Ordering::Relaxed), 6);
        } else {
            assert!(state(&service).await.error.is_some());
            assert_ne!(snapshot.cwd, repo.to_string_lossy());
            assert_eq!(
                snapshot.notices[0].1.status.as_deref(),
                Some("worktreeCreated")
            );
            assert_eq!(snapshot.messages[0].text, "title task");
        }
        service.close().await.unwrap();
        server.abort();
        let _ = server.await;
    }
}

#[tokio::test]
async fn rejected_branch_names_are_retried_with_the_error_before_failing() {
    let _git_slot = git_test_slot().await;
    let (home, repo, service, mock, server) = repo_fixture("worktree-retry").await;
    prompt(&service, "/worktree title task").await;
    let state = state(&service).await;
    assert_eq!(state.error, None);
    let target = PathBuf::from(&state.cwd);
    assert_eq!(target.file_name().unwrap(), "modify-title-style");
    assert_eq!(
        git(&target, &["branch", "--show-current"]),
        "modify-title-style"
    );
    assert_eq!(state.items[0].status.as_deref(), Some("worktreeCreated"));
    let requests = mock.requests.lock().await;
    assert_eq!(requests.len(), 3);
    assert!(!requests[0].to_string().contains("<previous_output>"));
    assert!(requests[0].to_string().contains("<requirement>"));
    let retry = requests[1].to_string();
    assert!(retry.contains("Here is a branch name that describes your requirement"));
    assert!(retry.contains("Branch model must return 2–3 English words, at most 64 characters"));
    assert!(retry.contains("title task"));
    drop(requests);
    assert_eq!(saved(home.path(), &repo).await.cwd, state.cwd);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn a_successful_creation_drops_superseded_failure_notices() {
    let _git_slot = git_test_slot().await;
    let (home, repo, service, mock, server) = repo_fixture("worktree-fail-twice-then-create").await;
    let mut app = crate::ui::App::new(state(&service).await);
    let missing = service
        .call("agent.prompt", json!({"text":"/worktree"}))
        .await
        .err()
        .unwrap();
    app.update(crate::ui::Update::Error(
        Some(crate::ui::Action::Prompt),
        missing.to_string(),
    ));
    let input = "/worktree title task";
    prompt(&service, input).await;
    let failed = state(&service).await;
    assert_eq!(failed.items.len(), 1);
    assert_eq!(failed.items[0].status.as_deref(), Some("worktreeError"));
    assert_eq!(failed.restored_input.as_deref(), Some(input));
    assert_eq!(mock.count.load(Ordering::Relaxed), 6);
    app.update(crate::ui::Update::Applied(
        crate::ui::Action::Prompt,
        failed.clone(),
    ));
    let text = crate::ui::render_test::rendered_screen(&mut app);
    assert!(!text.contains("Worktree creation failed"));
    assert_eq!(text.matches("Branch model must return").count(), 1);
    assert_eq!(
        text.matches("Residual branch/worktree status is unknown")
            .count(),
        1
    );
    assert!(text.contains("Missing requirement"));

    prompt(&service, input).await;
    let failed_again = state(&service).await;
    assert_eq!(failed_again.items.len(), 2);
    assert_eq!(mock.count.load(Ordering::Relaxed), 12);
    app.update(crate::ui::Update::Applied(
        crate::ui::Action::Prompt,
        failed_again,
    ));
    assert_eq!(
        crate::ui::render_test::rendered_screen(&mut app)
            .matches("Branch model must return")
            .count(),
        2
    );

    prompt(&service, input).await;
    let created = state(&service).await;
    assert_eq!(created.error, None);
    assert_ne!(created.cwd, repo.to_string_lossy());
    assert_eq!(created.items[0].status.as_deref(), Some("worktreeCreated"));
    assert_eq!(created.items[1].text, input);
    assert!(
        !created
            .items
            .iter()
            .any(|item| item.status.as_deref() == Some("worktreeError"))
    );
    let snapshot = saved(home.path(), &repo).await;
    assert_eq!(snapshot.notices.len(), 2);
    assert_eq!(
        snapshot.notices[0].1.status.as_deref(),
        Some("worktreeCreated")
    );
    assert_eq!(snapshot.notices[1].1.status.as_deref(), Some("worked"));
    assert_eq!(snapshot.messages.len(), 2);
    assert_eq!(snapshot.messages[0].text, "title task");
    app.update(crate::ui::Update::Applied(
        crate::ui::Action::Prompt,
        created.clone(),
    ));
    let text = crate::ui::render_test::rendered_screen(&mut app);
    assert!(text.contains(input));
    for removed in [
        "Missing requirement",
        "Branch model must return",
        "Residual branch/worktree",
        "Worktree creation failed",
    ] {
        assert!(
            !text.contains(removed),
            "stale preparation message {removed}: {text}"
        );
    }
    // A later poll must not clear errors belonging to the new conversation.
    app.update(crate::ui::Update::Error(
        None,
        "NEW_CONVERSATION_ERROR".into(),
    ));
    app.update(crate::ui::Update::State(created));
    assert!(crate::ui::render_test::rendered_screen(&mut app).contains("NEW_CONVERSATION_ERROR"));
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn empty_branch_outputs_are_retried_with_an_accurate_error() {
    let _git_slot = git_test_slot().await;
    for mode in ["worktree-empty-retry", "worktree-empty"] {
        let (home, repo, service, mock, server) = repo_fixture(mode).await;
        prompt(&service, "/worktree title task").await;
        let current = state(&service).await;
        let succeeded = mode == "worktree-empty-retry";
        assert_eq!(current.cwd != repo.to_string_lossy(), succeeded);
        assert_eq!(current.error, None);
        assert_eq!(
            mock.count.load(Ordering::Relaxed),
            if succeeded { 3 } else { 6 }
        );
        let requests = mock.requests.lock().await;
        let retry = requests[1].to_string();
        assert!(retry.contains("<previous_output>"));
        assert!(retry.contains("<rejection>"));
        assert!(retry.contains("Branch model returned an empty branch name"));
        assert!(!retry.contains("empty summary"));
        drop(requests);
        let snapshot = saved(home.path(), &repo).await;
        if !succeeded {
            assert!(snapshot.messages.is_empty());
            assert!(
                snapshot.notices[0]
                    .1
                    .output
                    .as_ref()
                    .unwrap()
                    .contains("empty branch name")
            );
        }
        service.close().await.unwrap();
        server.abort();
        let _ = server.await;
    }
}

#[tokio::test]
async fn branch_transport_failures_are_not_guided_retries() {
    let _git_slot = git_test_slot().await;
    let (_home, repo, service, mock, server) = repo_fixture("worktree-http-error").await;
    prompt(&service, "/worktree title task").await;
    let current = state(&service).await;
    assert_eq!(current.cwd, repo.to_string_lossy());
    assert_eq!(current.items[0].status.as_deref(), Some("worktreeError"));
    assert!(
        current
            .error
            .as_deref()
            .unwrap()
            .contains(r#"{"error":{"message":"invalid credentials"}}"#)
    );
    // Persisted notices and exported transcripts must not replay provider errors.
    assert!(
        !serde_json::to_string(&saved(_home.path(), &repo).await)
            .unwrap()
            .contains("invalid credentials")
    );
    assert_eq!(mock.count.load(Ordering::Relaxed), 6);
    let requests = mock.requests.lock().await;
    assert_eq!(requests.len(), 6);
    for request in requests.iter() {
        assert!(!request.to_string().contains("<previous_output>"));
        assert!(!request.to_string().contains("<rejection>"));
    }
    drop(requests);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn retry_attempts_use_configured_per_attempt_timeout_independent_of_elapsed_time() {
    let _git_slot = git_test_slot().await;
    for (mode, succeeds) in [
        ("worktree-retry-floor", true),
        ("worktree-retry-budget", false),
    ] {
        let (home, repo, service, mock, server) = repo_fixture(mode).await;
        let path = home.path().join(".config/sparrow/config.json");
        let mut config: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        config["agent"] = json!({"requestTimeoutMs":1000});
        std::fs::write(path, serde_json::to_vec(&config).unwrap()).unwrap();
        service.call("agent.reload", json!({})).await.unwrap();
        prompt(&service, "/worktree title task").await;
        let current = state(&service).await;
        assert_eq!(current.cwd != repo.to_string_lossy(), succeeds);
        assert_eq!(
            mock.count.load(Ordering::Relaxed),
            if succeeds { 3 } else { 6 }
        );
        if !succeeds {
            assert!(
                current.items[0]
                    .output
                    .as_ref()
                    .unwrap()
                    .contains("timed out")
            );
        }
        service.close().await.unwrap();
        server.abort();
        let _ = server.await;
    }
}

#[tokio::test]
async fn cancellation_during_correction_does_not_create_a_worktree() {
    let _git_slot = git_test_slot().await;
    let (home, repo, service, mock, server) = repo_fixture("worktree-retry-cancel").await;
    service
        .call("agent.prompt", json!({"text":"/worktree title task"}))
        .await
        .unwrap();
    requested(&mock, &service, 2).await;
    tokio::time::timeout(
        Duration::from_secs(1),
        service.call("agent.cancel", json!({})),
    )
    .await
    .unwrap()
    .unwrap();
    let current = state(&service).await;
    assert!(!current.busy);
    assert_eq!(current.cwd, repo.to_string_lossy());
    assert_eq!(current.items[0].text, "Worktree creation cancelled");
    assert_eq!(mock.count.load(Ordering::Relaxed), 2);
    assert!(saved(home.path(), &repo).await.messages.is_empty());
    assert_eq!(git(&repo, &["branch", "--list"]), "* main");
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn successful_creation_clears_preparation_notices_but_keeps_conversation_history() {
    let _git_slot = git_test_slot().await;
    for established in [false, true] {
        let mode = if established {
            "worktree"
        } else {
            "worktree-fail-then-create"
        };
        let (home, repo, service, _mock, server) = repo_fixture(mode).await;
        // Ensure there is a saved session even in the notice-only case.
        if established {
            prompt(&service, "ORIGINAL_QUESTION").await;
        } else {
            prompt(&service, "/worktree initial task").await;
        }
        let current = state(&service).await;
        let id = current.session_id.clone();
        service.close().await.unwrap();
        let store = Store::new(home.path(), &repo);
        let mut session = store.load(Some(&id)).await.unwrap().unwrap();
        let mut historical = crate::protocol::ConversationItem {
            kind: crate::protocol::ItemKind::Notice,
            text: "PREPARATION_NOTICE".into(),
            status: None,
            started_at: Some(100),
            finished_at: Some(200),
            tool_name: None,
            command: None,
            output: None,
            file_preview: None,
        };
        if established {
            historical.text = "HISTORICAL_NOTICE".into();
            session.notices.insert(0, (0, historical.clone()));
            let mut compacted = historical.clone();
            compacted.text = "Context compacted".into();
            compacted.status = Some("compacted".into());
            session.notices.push((session.messages.len(), compacted));
        }
        historical.text = "PREPARATION_NOTICE".into();
        session.notices.push((session.messages.len(), historical));
        store.save(&session).await.unwrap();
        let service = Service::new(home.path().into(), repo.clone()).unwrap();
        service
            .call("agent.initialize", json!({"resume":true}))
            .await
            .unwrap();
        let before = state(&service).await;
        let mut app = crate::ui::App::new(before.clone());
        if established {
            // Even an error anchored after the last reply is conversation
            // history, rather than a worktree preparation error.
            app.update(crate::ui::Update::Error(
                None,
                "HISTORICAL_DIAGNOSTIC".into(),
            ));
        }
        app.editor.insert_str("/worktree final task");
        app.update(crate::ui::Update::Error(
            Some(crate::ui::Action::Prompt),
            "PREPARATION_DIAGNOSTIC".into(),
        ));
        prompt(&service, "/worktree final task").await;
        let after = state(&service).await;
        app.update(crate::ui::Update::Applied(crate::ui::Action::Prompt, after));
        let text = crate::ui::render_test::rendered_screen(&mut app);
        assert!(text.contains("/worktree final task"));
        assert!(!text.contains("PREPARATION_NOTICE"));
        assert!(!text.contains("PREPARATION_DIAGNOSTIC"));
        assert_eq!(text.contains("ORIGINAL_QUESTION"), established);
        assert_eq!(text.contains("HISTORICAL_NOTICE"), established);
        assert_eq!(text.contains("HISTORICAL_DIAGNOSTIC"), established);
        if established {
            assert!(
                text.find("HISTORICAL_DIAGNOSTIC").unwrap()
                    < text.find("/worktree final task").unwrap()
            );
        }
        let snapshot = saved(home.path(), &repo).await;
        assert_eq!(
            snapshot
                .notices
                .iter()
                .any(|(_, notice)| notice.status.as_deref() == Some("compacted")),
            established
        );
        assert!(
            !snapshot
                .notices
                .iter()
                .any(|(_, notice)| notice.text == "PREPARATION_NOTICE")
        );
        assert_eq!(snapshot.messages.len(), if established { 4 } else { 2 });
        service.close().await.unwrap();
        server.abort();
        let _ = server.await;
    }
}

#[tokio::test]
async fn cancellation_and_interrupted_recovery_keep_input_without_user_history() {
    let _git_slot = git_test_slot().await;
    let (home, repo, service, mock, server) = repo_fixture("worktree-gated").await;
    let input = "/worktree title task";
    service
        .call("agent.prompt", json!({"text":input}))
        .await
        .unwrap();
    requested(&mock, &service, 1).await;
    for method in [
        "session.new",
        "session.resume",
        "agent.reload",
        "model.cycle",
        "thinking.cycle",
        "agent.compact",
        "agent.prompt",
    ] {
        assert!(
            service
                .call(
                    method,
                    json!({"id":state(&service).await.session_id,"text":"blocked"})
                )
                .await
                .is_err(),
            "{method}"
        );
    }
    let interrupted = saved(home.path(), &repo).await;
    assert_eq!(interrupted.cwd, repo.to_string_lossy());
    assert_eq!(interrupted.restored_input.as_deref(), Some(input));
    assert_eq!(
        interrupted.notices[0].1.text,
        "Worktree creation interrupted"
    );
    assert!(
        interrupted.notices[0]
            .1
            .output
            .as_deref()
            .unwrap()
            .starts_with("Worktree creation interrupted\n")
    );
    assert!(interrupted.messages.is_empty());
    let activity = interrupted.last_activity_at();
    assert_eq!(activity, saved(home.path(), &repo).await.last_activity_at());
    service.call("agent.cancel", json!({})).await.unwrap();
    assert!(!state(&service).await.busy);
    assert_eq!(
        state(&service).await.items[0].text,
        "Worktree creation cancelled"
    );
    assert_eq!(state(&service).await.restored_input.as_deref(), Some(input));
    assert_eq!(mock.count.load(Ordering::Relaxed), 1);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn filesystem_conflicts_use_random_suffixes_and_pin_head_in_subdirectory() {
    let _git_slot = git_test_slot().await;
    let (home, repo, unused, mock, server) = repo_fixture("worktree-gated").await;
    unused.close().await.unwrap();
    let subdir = repo.join("subdir");
    std::fs::create_dir(&subdir).unwrap();
    let subdir = std::fs::canonicalize(&subdir).unwrap_or(subdir);
    let service = Service::new(home.path().into(), subdir.clone()).unwrap();
    initialize(&service).await;
    let plan = worktree::preflight(home.path(), &subdir, &CancellationToken::new())
        .await
        .unwrap();
    std::fs::write(plan.base.join("modify-title-style"), "do not overwrite").unwrap();
    service
        .call("agent.prompt", json!({"text":"/worktree title task"}))
        .await
        .unwrap();
    requested(&mock, &service, 1).await;
    std::fs::write(repo.join("tracked.txt"), "new HEAD").unwrap();
    git(&repo, &["add", "tracked.txt"]);
    git(&repo, &["commit", "-m", "external change"]);
    // The model cannot release creation until the external HEAD change is done.
    mock.branch_responses.add_permits(1);
    wait_idle(&service).await;
    let target = PathBuf::from(state(&service).await.cwd);
    assert_random_branch(
        target.file_name().unwrap().to_str().unwrap(),
        "modify-title-style",
    );
    assert_eq!(git(&target, &["rev-parse", "HEAD"]), plan.baseline);
    assert_eq!(
        saved(home.path(), &subdir).await.owner,
        subdir.to_string_lossy()
    );
    assert_eq!(
        std::fs::read_to_string(plan.base.join("modify-title-style")).unwrap(),
        "do not overwrite"
    );
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn destination_outside_workspaces_and_repository_identity_checks() {
    let _git_slot = git_test_slot().await;
    let home = tempfile::tempdir().unwrap();
    let first = home.path().join("one/repo");
    let second = home.path().join("two/repo");
    repository(&first);
    repository(&second);
    let cancel = CancellationToken::new();
    let a = worktree::preflight(home.path(), &first, &cancel)
        .await
        .unwrap();
    let b = worktree::preflight(home.path(), &second, &cancel)
        .await
        .unwrap();
    assert_ne!(a.base, b.base);
    assert!(
        worktree::preflight(&first, &first, &cancel)
            .await
            .err()
            .unwrap()
            .to_string()
            .contains("inside a repository")
    );
    #[cfg(unix)]
    {
        let linked_home = home.path().join("linked");
        std::fs::create_dir(&linked_home).unwrap();
        std::os::unix::fs::symlink(&first, linked_home.join(".local")).unwrap();
        assert!(
            worktree::preflight(&linked_home, &second, &cancel)
                .await
                .err()
                .unwrap()
                .to_string()
                .contains("inside a repository")
        );
    }
}

#[tokio::test]
async fn missing_or_replaced_worktree_preserves_history_blocks_tasks_and_allows_new() {
    let _git_slot = git_test_slot().await;
    let (_home, repo, service, mock, server) = repo_fixture("worktree").await;
    prompt(&service, "/worktree title task").await;
    let state_before = state(&service).await;
    let target = PathBuf::from(&state_before.cwd);
    service.call("session.new", json!({})).await.unwrap();
    // A new session continues in the current session's working directory.
    assert_eq!(state(&service).await.cwd, state_before.cwd);
    // Move instead of deleting the workspace: its association is now unavailable.
    std::fs::rename(&target, target.with_file_name("retained-backup")).unwrap();
    service
        .call("session.resume", json!({"id":state_before.session_id}))
        .await
        .unwrap();
    assert_eq!(state(&service).await.cwd, state_before.cwd);
    assert_eq!(state(&service).await.items, state_before.items);
    assert!(state(&service).await.error.unwrap().contains("unavailable"));
    let calls = mock.count.load(Ordering::Relaxed);
    assert!(
        service
            .call("agent.prompt", json!({"text":"do not run"}))
            .await
            .is_err()
    );
    assert!(service.call("agent.compact", json!({})).await.is_err());
    assert_eq!(mock.count.load(Ordering::Relaxed), calls);
    service.call("session.new", json!({})).await.unwrap();
    assert_eq!(state(&service).await.cwd, repo.to_string_lossy());
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[cfg(unix)]
fn hook(repo: &Path, script: &str) {
    use std::os::unix::fs::PermissionsExt;
    let path = repo.join(".git/hooks/post-checkout");
    std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn cancel_git_kills_and_waits_for_hooks_and_retains_residuals() {
    let _git_slot = git_test_slot().await;
    let (home, repo, service, _, server) = repo_fixture("worktree").await;
    let started = home.path().join("hook-started");
    let late = home.path().join("hook-late");
    hook(
        &repo,
        &format!(
            "touch '{}'; sleep 1; touch '{}'",
            started.display(),
            late.display()
        ),
    );
    service
        .call("agent.prompt", json!({"text":"/worktree title task"}))
        .await
        .unwrap();
    exists(&started).await;
    service.call("agent.cancel", json!({})).await.unwrap();
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert!(!late.exists());
    let state = state(&service).await;
    assert_eq!(state.cwd, repo.to_string_lossy());
    assert_eq!(state.items[0].text, "Worktree creation cancelled");
    assert!(
        state.items[0]
            .output
            .as_ref()
            .unwrap()
            .contains("modify-title-style")
    );
    assert!(saved(home.path(), &repo).await.messages.is_empty());
    assert!(git(&repo, &["branch", "--list", "modify-title-style"]).contains("modify-title-style"));
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[cfg(unix)]
#[tokio::test]
async fn final_save_failure_keeps_old_directory_and_retained_worktree() {
    let _git_slot = git_test_slot().await;
    let (home, repo, service, mock, server) = repo_fixture("worktree").await;
    let prompts = repo.join(".sparrow/prompts");
    std::fs::create_dir_all(&prompts).unwrap();
    std::fs::write(prompts.join("local.md"), "original directory only").unwrap();
    service.call("agent.reload", json!({})).await.unwrap();
    let original_prompts = state(&service).await.prompts;
    let started = home.path().join("hook-started");
    let release = home.path().join("hook-release");
    hook(
        &repo,
        &format!(
            "touch '{}'; while [ ! -f '{}' ]; do sleep 0.01; done",
            started.display(),
            release.display()
        ),
    );
    service
        .call("agent.prompt", json!({"text":"/worktree title task"}))
        .await
        .unwrap();
    exists(&started).await;
    let id = state(&service).await.session_id;
    let snapshot = Store::new(home.path(), &repo).snapshot_path_for_test(&id);
    std::fs::rename(&snapshot, snapshot.with_extension("backup")).unwrap();
    std::fs::create_dir(&snapshot).unwrap();
    std::fs::write(&release, "release").unwrap();
    wait_idle(&service).await;
    let state = state(&service).await;
    assert_eq!(state.cwd, repo.to_string_lossy());
    assert_eq!(state.items.len(), 1);
    assert_eq!(state.items[0].status.as_deref(), Some("worktreeError"));
    assert!(
        state.items[0]
            .output
            .as_ref()
            .unwrap()
            .contains("Cannot save completed worktree state")
    );
    assert!(state.error.unwrap().contains("Cannot save session"));
    assert_eq!(state.prompts, original_prompts);
    assert_eq!(mock.count.load(Ordering::Relaxed), 1);
    assert!(service.close().await.is_err());
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn concurrent_creations_use_distinct_names_and_share_the_catalog() {
    let _git_slot = git_test_slot().await;
    let (home, repo, first, mock, server) = repo_fixture("worktree-gated").await;
    let second = Service::new(home.path().into(), repo.clone()).unwrap();
    initialize(&second).await;
    let (a, b) = tokio::join!(
        first.call("agent.prompt", json!({"text":"/worktree first task"})),
        second.call("agent.prompt", json!({"text":"/worktree second task"}))
    );
    a.unwrap();
    b.unwrap();
    // Both services must pin their baseline before either gets a branch name.
    requested(&mock, &first, 2).await;
    mock.branch_responses.add_permits(2);
    tokio::join!(wait_idle(&first), wait_idle(&second));
    let a = state(&first).await;
    let b = state(&second).await;
    assert_eq!(a.error, None);
    assert_eq!(b.error, None);
    assert_ne!(a.cwd, b.cwd);
    let mut names = [
        PathBuf::from(&a.cwd)
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned(),
        PathBuf::from(&b.cwd)
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned(),
    ];
    names.sort();
    assert_eq!(names[0], "modify-title-style");
    assert_random_branch(&names[1], "modify-title-style");
    assert_eq!(
        Store::new(home.path(), &repo).list().await.unwrap().len(),
        2
    );
    assert_eq!(
        worktree::owner(home.path(), Path::new(&a.cwd))
            .await
            .unwrap(),
        repo
    );
    assert_eq!(
        worktree::owner(home.path(), Path::new(&b.cwd))
            .await
            .unwrap(),
        repo
    );
    first.close().await.unwrap();
    second.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn retired_sessions_are_rejected_without_rewriting_ownership_or_history() {
    let _git_slot = git_test_slot().await;
    let (home, repo, service, _, server) = repo_fixture("worktree").await;
    prompt(&service, "legacy task").await;
    let old = saved(home.path(), &repo).await;
    let timestamp = old.last_activity_at();
    let path = Store::new(home.path(), &repo).snapshot_path_for_test(&old.id);
    // A session saved before ownership tracking carries no owner in either line.
    let header = json!({
        "formatVersion":1,
        "id":old.id.clone(),
        "cwd":old.cwd.clone(),
        "title":old.title(),
        "updatedAt":timestamp
    });
    let mut legacy = serde_json::to_value(&old).unwrap();
    legacy.as_object_mut().unwrap().remove("owner");
    std::fs::write(&path, format!("{header}\n{legacy}\n")).unwrap();
    let before = std::fs::read(&path).unwrap();
    let store = Store::new(home.path(), &repo);
    assert!(
        store
            .load(Some(&old.id))
            .await
            .unwrap_err()
            .to_string()
            .contains("Unsupported session format version")
    );
    assert!(store.list().await.unwrap().is_empty());
    assert_eq!(std::fs::read(&path).unwrap(), before);
    let written = std::fs::read_to_string(&path).unwrap();
    let snapshot = written.split_once('\n').unwrap().1;
    assert_eq!(
        serde_json::from_str::<Value>(snapshot.trim_end()).unwrap(),
        legacy
    );
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn changed_worktree_identity_remains_read_only_even_when_started_from_that_directory() {
    let _git_slot = git_test_slot().await;
    let (home, repo, service, _, server) = repo_fixture("worktree").await;
    prompt(&service, "/worktree title task").await;
    let before = state(&service).await;
    let target = PathBuf::from(&before.cwd);
    let git_dir = git(&target, &["rev-parse", "--absolute-git-dir"]);
    let git_dir = std::fs::canonicalize(&git_dir).unwrap_or_else(|_| PathBuf::from(&git_dir));
    std::fs::write(
        git_dir.join("sparrow-identity"),
        uuid::Uuid::new_v4().to_string(),
    )
    .unwrap();
    service.close().await.unwrap();
    for startup in [&repo, &target] {
        let restored = Service::new(home.path().into(), startup.into()).unwrap();
        restored
            .call("agent.initialize", json!({"resume":true}))
            .await
            .unwrap();
        let current = state(&restored).await;
        assert_eq!(current.items, before.items);
        assert_eq!(current.cwd, before.cwd);
        assert!(current.error.unwrap().contains("associated worktree"));
        assert!(
            restored
                .call("agent.prompt", json!({"text":"blocked"}))
                .await
                .is_err()
        );
        restored.close().await.unwrap();
    }
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn cancelled_snapshot_commit_does_not_replace_the_original_session() {
    let _git_slot = git_test_slot().await;
    let home = crate::core::test_support::configured_home();
    let (config, models) = crate::core::config::load(home.path()).await.unwrap();
    let mut original = Session::new(
        home.path(),
        &models.default_selection(&config).unwrap(),
        String::new(),
    );
    original
        .messages
        .push(crate::core::session::Message::user("original task".into()));
    let store = Store::new(home.path(), home.path());
    store.save(&original).await.unwrap();
    let mut switched = original.clone();
    switched.cwd = home.path().join("other").to_string_lossy().into_owned();
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(store.save_cancellable(&switched, &cancel).await.is_err());
    assert_eq!(store.load(None).await.unwrap().unwrap().cwd, original.cwd);
}

#[tokio::test]
async fn auxiliary_branch_model_does_not_change_main_selection_and_timeout_is_a_creation_failure() {
    let _git_slot = git_test_slot().await;
    let (home, repo, service, mock, server) = repo_fixture("worktree").await;
    let settings = home.path().join(".config/sparrow");
    let mut models: Value =
        serde_json::from_slice(&std::fs::read(settings.join("models.json")).unwrap()).unwrap();
    let mut auxiliary = models["providers"]["test"]["models"][0].clone();
    auxiliary["id"] = json!("auxiliary");
    auxiliary["name"] = json!("Auxiliary");
    models["providers"]["test"]["models"]
        .as_array_mut()
        .unwrap()
        .push(auxiliary);
    std::fs::write(
        settings.join("models.json"),
        serde_json::to_vec(&models).unwrap(),
    )
    .unwrap();
    let mut config: Value =
        serde_json::from_slice(&std::fs::read(settings.join("config.json")).unwrap()).unwrap();
    config["auxiliaryModel"] = json!("test/auxiliary");
    std::fs::write(
        settings.join("config.json"),
        serde_json::to_vec(&config).unwrap(),
    )
    .unwrap();
    service.call("agent.reload", json!({})).await.unwrap();
    prompt(&service, "/worktree title task").await;
    assert_eq!(state(&service).await.model_name, "Mock");
    let requests = mock.requests.lock().await;
    // The branch-name request is first; the title and conversation requests follow.
    assert_eq!(requests[0]["model"], "auxiliary");
    assert!(
        requests
            .iter()
            .any(|request| request["model"] == "model" && request.get("tools").is_some()),
        "the conversation turn must keep using the main model"
    );
    drop(requests);
    assert_ne!(saved(home.path(), &repo).await.cwd, repo.to_string_lossy());
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;

    for mode in ["slow", "worktree-stalled-stream"] {
        let (home, repo, service, mock, server) = repo_fixture(mode).await;
        let path = home.path().join(".config/sparrow/config.json");
        let mut config: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        // This checks failed creation and the retry budget, not sub-30ms
        // performance. A tiny deadline can expire during request preparation
        // before the mock sees it, making its exact request count load-dependent.
        // Keep ample scheduling room while still timing out the 30s/stalled mock.
        config["agent"] = json!({"requestTimeoutMs":1000});
        std::fs::write(path, serde_json::to_vec(&config).unwrap()).unwrap();
        service.call("agent.reload", json!({})).await.unwrap();
        prompt(&service, "/worktree title task").await;
        assert_eq!(state(&service).await.cwd, repo.to_string_lossy());
        assert_eq!(
            state(&service).await.items[0].text,
            "Worktree creation failed"
        );
        assert!(
            state(&service).await.items[0]
                .output
                .as_deref()
                .unwrap()
                .contains("timed out"),
            "{mode}: creation must fail because of the configured deadline"
        );
        assert_eq!(mock.count.load(Ordering::Relaxed), 6);
        assert!(saved(home.path(), &repo).await.messages.is_empty());
        service.close().await.unwrap();
        server.abort();
        let _ = server.await;
    }
}

#[tokio::test]
async fn environment_preparation_failure_does_not_commit_switch_and_initial_save_failure_does_not_start_git()
 {
    let _git_slot = git_test_slot().await;
    let (home, repo, service, mock, server) = repo_fixture("worktree").await;
    // Commit invalid project instructions but keep usable instructions in the original working tree.
    std::fs::rename(repo.join("AGENTS.md"), repo.join("original-agents.backup")).unwrap();
    std::fs::create_dir(repo.join("AGENTS.md")).unwrap();
    std::fs::write(repo.join("AGENTS.md/invalid"), "not a file").unwrap();
    git(&repo, &["add", "AGENTS.md"]);
    git(&repo, &["commit", "-m", "invalid new instructions"]);
    std::fs::rename(repo.join("AGENTS.md"), repo.join("invalid-agents.backup")).unwrap();
    std::fs::rename(repo.join("original-agents.backup"), repo.join("AGENTS.md")).unwrap();
    prompt(&service, "/worktree title task").await;
    let snapshot = saved(home.path(), &repo).await;
    assert_eq!(snapshot.cwd, repo.to_string_lossy());
    assert!(snapshot.messages.is_empty());
    assert!(
        snapshot.notices[0]
            .1
            .output
            .as_ref()
            .unwrap()
            .contains("Cannot read instructions")
    );
    assert_eq!(mock.count.load(Ordering::Relaxed), 1);
    assert!(git(&repo, &["branch", "--list", "modify-title-style"]).contains("modify-title-style"));
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;

    let (home, repo, service, mock, server) = repo_fixture("worktree").await;
    let data = home.path().join(".local/share/sparrow");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("sessions"), "not a directory").unwrap();
    assert!(
        service
            .call("agent.prompt", json!({"text":"/worktree title task"}))
            .await
            .err()
            .unwrap()
            .to_string()
            .contains("Cannot save session")
    );
    assert!(state(&service).await.items.is_empty());
    assert_eq!(mock.count.load(Ordering::Relaxed), 0);
    assert!(!home.path().join(".local/share/sparrow/worktrees").exists());
    assert_eq!(git(&repo, &["branch", "--list"]), "* main");
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

async fn wait_permission_or_idle(
    service: &Service,
    stage: &str,
) -> Result<Option<crate::protocol::PermissionRequest>, String> {
    // Subscribe before reading state so a transition between the snapshot and
    // changed().await is not lost. Permission and idle must use the same snapshot.
    let mut changes = service.subscribe();
    let mut last_state = "no snapshot received".to_owned();
    let budget = Duration::from_secs(if cfg!(windows) { 15 } else { 3 });
    tokio::time::timeout(budget, async {
        loop {
            let current = state(service).await;
            last_state = format!(
                "revision={}, busy={}, error={:?}, permission={:?}, items={}",
                current.revision,
                current.busy,
                current.error,
                current
                    .permission_request
                    .as_ref()
                    .map(|request| &request.id),
                current.items.len()
            );
            if let Some(error) = current.error {
                return Err(format!("{stage}: generation failed: {error}"));
            }
            if let Some(request) = current.permission_request {
                return Ok(Some(request));
            }
            if !current.busy {
                return Ok(None);
            }
            changes.changed().await.map_err(|e| {
                format!("{stage}: subscription ended before permission or idle: {e}")
            })?;
        }
    })
    .await
    .map_err(|_| {
        format!("{stage}: timed out waiting for permission or idle; last state: {last_state}")
    })?
}

#[tokio::test]
async fn full_access_is_cleared_on_worktree_switch() {
    let _git_slot = git_test_slot().await;
    let (_home, repo, service, _, server) =
        repo_fixture_with_steering("worktree-permission", json!({"*":"ask"})).await;
    service
        .call("agent.prompt", json!({"text":"establish grants"}))
        .await
        .unwrap();

    // A write can request escalation through more than one surface. Wait for
    // either the next request or completion, never guess completion from a fixed sleep.
    while let Some(request) = wait_permission_or_idle(&service, "establish session grants")
        .await
        .unwrap_or_else(|err| panic!("{err}"))
    {
        service
            .call(
                "permission.respond",
                json!({"id":request.id,"decision":"allow_session"}),
            )
            .await
            .unwrap();
    }
    assert!(repo.join("created.txt").exists());
    assert!(state(&service).await.full_access);
    service
        .call("agent.prompt", json!({"text":"/worktree title task"}))
        .await
        .unwrap();
    let request = wait_permission_or_idle(&service, "write in the new worktree")
        .await
        .unwrap_or_else(|err| panic!("{err}"))
        .expect("The new worktree must request permission instead of reusing session Full Access");
    assert!(
        !state(&service).await.full_access,
        "The new worktree must reset the old session's Full Access"
    );
    let cwd = PathBuf::from(state(&service).await.cwd);
    assert_ne!(cwd, repo);
    assert!(!cwd.join("created.txt").exists());
    service
        .call(
            "permission.respond",
            json!({"id":request.id,"decision":"deny"}),
        )
        .await
        .unwrap();
    wait_idle(&service).await;
    assert!(!cwd.join("created.txt").exists());
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn permission_or_idle_waits_for_busy_to_idle_transition_without_sleep() {
    let (_home, service, _, server) = fixture("slow", json!({"*":"allow"})).await;
    service
        .call("agent.prompt", json!({"text":"hold until cancelled"}))
        .await
        .unwrap();
    assert!(state(&service).await.busy);
    let waiting = wait_permission_or_idle(&service, "busy-to-idle without another permission");
    tokio::pin!(waiting);
    // Poll before ending the turn: the waiter must actually start while busy.
    assert!(futures_util::poll!(&mut waiting).is_pending());
    service.cancel_prompt().await.unwrap();
    assert!(waiting.await.unwrap().is_none());
    assert!(!state(&service).await.busy);
    // Already-idle snapshots must also return immediately without awaiting a change.
    assert!(
        wait_permission_or_idle(&service, "already idle")
            .await
            .unwrap()
            .is_none()
    );
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[cfg(unix)]
#[tokio::test]
async fn worktree_switch_refreshes_mcp_prompt_catalog_without_rewriting_history() {
    let _git_slot = git_test_slot().await;
    let (home, repo, service, mock, server) = repo_fixture("worktree").await;
    let config_path = home.path().join(".config/sparrow/mcp.json");
    tokio::fs::write(
        &config_path,
        serde_json::to_vec(&json!({"mcpServers":{
            "original-server":{"command":"must-not-start", "description":"Original purpose"}
        }}))
        .unwrap(),
    )
    .await
    .unwrap();
    service.call("agent.reload", json!({})).await.unwrap();
    prompt(&service, "repository session").await;
    let original = saved(home.path(), &repo).await;
    assert_eq!(original.initial_mcp_catalog[0].name, "original-server");
    tokio::fs::write(
        &config_path,
        serde_json::to_vec(&json!({"mcpServers":{
            "worktree-server":{"command":"must-not-start", "description":"Worktree purpose"}
        }}))
        .unwrap(),
    )
    .await
    .unwrap();
    prompt(&service, "/worktree title task").await;
    let snapshot = saved(home.path(), &repo).await;
    assert_eq!(snapshot.initial_mcp_catalog[0].name, "original-server");
    assert_eq!(
        snapshot.mcp_catalog_at(snapshot.messages.len())[0].name,
        "worktree-server"
    );
    assert!(
        state(&service)
            .await
            .mcp_servers
            .iter()
            .all(|server| server.status == crate::protocol::McpStatus::NotConnected)
    );
    let requests = mock.requests.lock().await;
    let text = message_text(&requests.last().unwrap()["messages"][0]["content"]);
    assert!(text.contains("Worktree purpose"));
    assert!(text.contains("baseline instructions"));
    assert!(text.contains(&snapshot.cwd));
    assert!(!text.contains("Original purpose"));
    drop(requests);
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[cfg(unix)]
#[tokio::test]
async fn switching_replaces_stdio_mcp_connections_with_relative_and_absolute_cwds() {
    let _git_slot = git_test_slot().await;
    use crate::protocol::McpStatus;
    let (home, repo, service, _, server) = repo_fixture("worktree").await;
    std::fs::create_dir(repo.join("environment")).unwrap();
    std::fs::write(repo.join("environment/keep"), "tracked").unwrap();
    git(&repo, &["add", "environment"]);
    git(&repo, &["commit", "-m", "environment"]);
    let absolute = home.path().join("absolute");
    std::fs::create_dir(&absolute).unwrap();
    let script = r#"
printf '%s' "$$" > mcp.pid
pwd > mcp.cwd
while IFS= read -r request; do
    id_pattern='"id":([0-9]+|"[^"]+")'
    [[ $request =~ $id_pattern ]] || continue
    id=${BASH_REMATCH[1]}
    if [[ $request == *'"method":"initialize"'* ]]; then
        version_pattern='"protocolVersion":"([^"]+)"'
        [[ $request =~ $version_pattern ]] || exit 1
        result='{"protocolVersion":"'${BASH_REMATCH[1]}'","capabilities":{"tools":{}},"serverInfo":{"name":"cwd-fixture","version":"1"}}'
    elif [[ $request == *'"method":"tools/list"'* ]]; then
        result='{"tools":[{"name":"cwd-tool","inputSchema":{"type":"object"}}]}'
    else
        continue
    fi
    printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
"#;
    std::fs::write(
        home.path().join(".config/sparrow/mcp.json"),
        serde_json::to_vec(&json!({"mcpServers":{
            "root":{"command":"bash","args":["-c",script]},
            "relative":{"command":"bash","args":["-c",script],"cwd":"environment"},
            "absolute":{"command":"bash","args":["-c",script],"cwd":absolute}
        }}))
        .unwrap(),
    )
    .unwrap();
    service.call("agent.reload", json!({})).await.unwrap();
    async fn connect(service: &Service) {
        for name in ["root", "relative", "absolute"] {
            service
                .call("mcp.discover", json!({"server":name}))
                .await
                .unwrap();
        }
        let mut changes = service.subscribe();
        tokio::time::timeout(Duration::from_secs(3), async {
            while state(service)
                .await
                .mcp_servers
                .iter()
                .any(|server| server.status != McpStatus::Connected)
            {
                changes.changed().await.unwrap();
            }
        })
        .await
        .unwrap();
    }
    fn pid(path: &Path) -> i32 {
        std::fs::read_to_string(path.join("mcp.pid"))
            .unwrap()
            .parse()
            .unwrap()
    }
    prompt(&service, "repository session").await;
    let repository_session = state(&service).await.session_id;
    service.call("session.new", json!({})).await.unwrap();
    // A new session continues in the current session's working directory.
    assert_eq!(state(&service).await.cwd, repo.to_string_lossy());
    connect(&service).await;
    let old = [pid(&repo), pid(&repo.join("environment")), pid(&absolute)];
    prompt(&service, "/worktree title task").await;
    let target = PathBuf::from(state(&service).await.cwd);
    assert!(
        state(&service)
            .await
            .mcp_servers
            .iter()
            .all(|server| !server.tools_known && server.status == McpStatus::NotConnected)
    );
    for id in old {
        assert_ne!(unsafe { libc::kill(id, 0) }, 0);
    }
    connect(&service).await;
    for path in [&target, &target.join("environment"), &absolute] {
        assert_eq!(
            std::fs::read_to_string(path.join("mcp.cwd"))
                .unwrap()
                .trim(),
            path.to_string_lossy()
        );
    }
    let switched = [
        pid(&target),
        pid(&target.join("environment")),
        pid(&absolute),
    ];
    service
        .call("session.resume", json!({"id":repository_session}))
        .await
        .unwrap();
    for id in switched {
        assert_ne!(unsafe { libc::kill(id, 0) }, 0);
    }
    assert_eq!(state(&service).await.cwd, repo.to_string_lossy());
    connect(&service).await;
    assert_eq!(
        std::fs::read_to_string(repo.join("mcp.cwd"))
            .unwrap()
            .trim(),
        repo.to_string_lossy()
    );
    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn branch_request_truncates_long_input_and_includes_trailing_prompt() {
    let _git_slot = git_test_slot().await;
    let (_home, _repo, service, mock, server) = repo_fixture("worktree").await;
    let long_req = format!("/worktree 任务需求：{}", "详细长指令".repeat(200));
    prompt(&service, &long_req).await;

    let requests = mock.requests.lock().await;
    let branch_request = requests
        .iter()
        .find(|req| {
            req["messages"][1]["content"]
                .as_str()
                .is_some_and(|c| c.contains("<requirement>"))
        })
        .unwrap();

    let content = branch_request["messages"][1]["content"].as_str().unwrap();
    let start = content.find("<requirement>\n").unwrap() + "<requirement>\n".len();
    let end = content.find("\n</requirement>").unwrap();
    let requirement_text = &content[start..end];
    assert_eq!(requirement_text.chars().count(), 800);
    assert!(content.contains("\n</requirement>\n\nGenerate a 2-3 word lowercase git branch name"));

    let system_instructions = branch_request["messages"][0]["content"][0]["text"]
        .as_str()
        .or_else(|| branch_request["messages"][0]["content"].as_str())
        .unwrap();
    assert!(system_instructions.contains("Examples:"));
    assert!(system_instructions.contains("implement-oauth-login"));
    drop(requests);

    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn branch_generation_does_not_retry_http_429() {
    let (_home, provider, selection, timeouts, client, mock, server) =
        generate_fixture("worktree-rate-limit").await;
    let error = worktree::generate(
        &client,
        &provider,
        &selection,
        "title task",
        timeouts,
        &CancellationToken::new(),
    )
    .await
    .unwrap_err();
    assert_eq!(mock.count.load(Ordering::Relaxed), 1);
    assert!(model::error_for_user(&error).contains("original branch rate limit"));
    assert!(model::is_rate_limit_error(&error));
    assert!(!model::is_retryable_error(&error));
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn branch_generation_succeeds_on_fifth_retry() {
    let (_home, provider, selection, timeouts, client, mock, server) =
        generate_fixture("worktree-retry-fifth").await;
    let cancel = CancellationToken::new();
    let name = worktree::generate(
        &client,
        &provider,
        &selection,
        "title task",
        timeouts,
        &cancel,
    )
    .await
    .unwrap();
    assert_eq!(name, "modify-title-style");
    assert_eq!(mock.count.load(Ordering::Relaxed), 6);
    let requests = mock.requests.lock().await;
    assert_eq!(requests.len(), 6);
    assert!(!requests[0].to_string().contains("<previous_output>"));
    for request in &requests[1..] {
        assert!(request.to_string().contains("<previous_output>"));
    }
    drop(requests);
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn branch_generation_recovers_from_transient_transport_error() {
    let (_home, provider, selection, timeouts, client, mock, server) =
        generate_fixture("worktree-transport-transient").await;
    let cancel = CancellationToken::new();
    let name = worktree::generate(
        &client,
        &provider,
        &selection,
        "title task",
        timeouts,
        &cancel,
    )
    .await
    .unwrap();
    assert_eq!(name, "modify-title-style");
    assert_eq!(mock.count.load(Ordering::Relaxed), 2);
    let requests = mock.requests.lock().await;
    assert_eq!(requests.len(), 2);
    assert!(!requests[0].to_string().contains("<previous_output>"));
    assert!(!requests[1].to_string().contains("<previous_output>"));
    drop(requests);
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn branch_generation_exhausts_after_six_attempts() {
    for mode in ["worktree-invalid", "worktree-http-error"] {
        let (_home, provider, selection, timeouts, client, mock, server) =
            generate_fixture(mode).await;
        let cancel = CancellationToken::new();
        let result = worktree::generate(
            &client,
            &provider,
            &selection,
            "title task",
            timeouts,
            &cancel,
        )
        .await;
        assert!(result.is_err());
        assert_eq!(mock.count.load(Ordering::Relaxed), 6);
        server.abort();
        let _ = server.await;
    }
}

#[tokio::test]
async fn branch_generation_updates_to_latest_rejection_across_invalid_attempts() {
    let (_home, provider, selection, timeouts, client, mock, server) =
        generate_fixture("worktree-rejection-update").await;
    let cancel = CancellationToken::new();
    let name = worktree::generate(
        &client,
        &provider,
        &selection,
        "title task",
        timeouts,
        &cancel,
    )
    .await
    .unwrap();
    assert_eq!(name, "modify-title-style");
    assert_eq!(mock.count.load(Ordering::Relaxed), 3);
    let requests = mock.requests.lock().await;
    assert_eq!(requests.len(), 3);
    assert!(!requests[0].to_string().contains("<previous_output>"));
    let first_retry = requests[1].to_string();
    assert!(first_retry.contains("<previous_output>"));
    assert!(first_retry.contains("Branch model returned an empty branch name"));
    assert!(!first_retry.contains("Second invalid explanation without branch"));
    let second_retry = requests[2].to_string();
    assert!(second_retry.contains("<previous_output>"));
    assert!(second_retry.contains("Second invalid explanation without branch"));
    assert!(
        second_retry.contains("Branch model must return 2–3 English words, at most 64 characters")
    );
    assert!(!second_retry.contains("Branch model returned an empty branch name"));
    assert!(second_retry.contains("^[a-z]+-[a-z]+(-[a-z]+)?$"));
    drop(requests);
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn branch_generation_retains_rejection_across_transport_errors() {
    let (_home, provider, selection, timeouts, client, mock, server) =
        generate_fixture("worktree-invalid-then-transport").await;
    let cancel = CancellationToken::new();
    let name = worktree::generate(
        &client,
        &provider,
        &selection,
        "title task",
        timeouts,
        &cancel,
    )
    .await
    .unwrap();
    assert_eq!(name, "modify-title-style");
    assert_eq!(mock.count.load(Ordering::Relaxed), 3);
    let requests = mock.requests.lock().await;
    assert_eq!(requests.len(), 3);
    assert!(!requests[0].to_string().contains("<previous_output>"));
    let failed_transport = requests[1].to_string();
    assert!(failed_transport.contains("<previous_output>"));
    assert!(failed_transport.contains("Here is a branch name that describes your requirement"));
    assert!(failed_transport.contains("<rejection>"));
    let recovered_retry = requests[2].to_string();
    assert!(recovered_retry.contains("<previous_output>"));
    assert!(recovered_retry.contains("Here is a branch name that describes your requirement"));
    assert!(recovered_retry.contains("<rejection>"));
    drop(requests);
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn branch_generation_cancellation_aborts_immediately_without_retries() {
    let (_home, provider, selection, timeouts, client, mock, server) =
        generate_fixture("worktree-gated").await;
    let cancel = CancellationToken::new();
    cancel.cancel();
    let result = worktree::generate(
        &client,
        &provider,
        &selection,
        "title task",
        timeouts,
        &cancel,
    )
    .await;
    assert!(result.is_err());
    assert_eq!(mock.count.load(Ordering::Relaxed), 0);
    server.abort();
    let _ = server.await;
}
