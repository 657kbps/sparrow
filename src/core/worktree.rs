use super::{
    config::Timeouts,
    model, permissions,
    process::{ChildProcesses, isolate_command},
    session::atomic_json,
};
use anyhow::{Context, Result, ensure};
use rand::distr::{Alphanumeric, SampleString};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    borrow::Cow,
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
    time::Duration,
};
use tokio::{io::AsyncReadExt, process::Command};
use tokio_util::sync::CancellationToken;

pub(super) fn requirement(text: &str) -> Option<&str> {
    let rest = text.strip_prefix("/worktree")?;
    if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
        return None;
    }
    Some(rest.trim_start_matches(char::is_whitespace))
}

pub(super) fn normalize(text: &str) -> Result<String> {
    ensure!(
        !text.trim().is_empty(),
        "Branch model returned an empty branch name"
    );
    let text = text.trim().trim_matches(['\"', '\'', '`']).trim();
    let mut name = String::new();
    for c in text.chars() {
        if c.is_ascii_alphabetic() {
            name.push(c.to_ascii_lowercase());
        } else if !name.is_empty() && !name.ends_with('-') {
            name.push('-');
        }
    }
    let name = name.trim_end_matches('-').to_owned();
    let words = name.split('-').count();
    ensure!(
        (2..=3).contains(&words) && name.len() <= 64 && !name.is_empty(),
        "Branch model must return 2–3 English words, at most 64 characters"
    );
    Ok(name)
}

pub(super) fn candidate(base: &str) -> Result<String> {
    let suffix = format!(
        "-{}",
        Alphanumeric
            .sample_string(&mut rand::rng(), 8)
            .to_ascii_lowercase()
    );
    let mut words: Vec<String> = base.split('-').map(String::from).collect();
    let budget = 64usize.saturating_sub(suffix.len());
    while words.iter().map(String::len).sum::<usize>() + words.len() - 1 > budget {
        let longest = words.iter_mut().max_by_key(|word| word.len()).unwrap();
        ensure!(longest.len() > 1, "Branch suffix exceeds the length limit");
        longest.pop();
    }
    Ok(format!("{}{suffix}", words.join("-")))
}

pub(super) struct GitOutput {
    pub status: ExitStatus,
    pub text: String,
    pub error: String,
}

/// Git for Windows rejects verbatim paths in `worktree add` even though Rust
/// returns them from canonicalize. Keep native canonical paths internally and
/// convert only filesystem path arguments at the external-command boundary.
pub(super) fn git_path_argument(path: &Path) -> Result<Cow<'_, str>> {
    let text = path.to_str().context("Worktree path is not UTF-8")?;
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        let ordinary = match path.components().next() {
            Some(Component::Prefix(prefix)) => match prefix.kind() {
                Prefix::VerbatimDisk(_) => Cow::Borrowed(&text[4..]),
                Prefix::VerbatimUNC(_, _) => Cow::Owned(format!(r"\\{}", &text[8..])),
                _ => Cow::Borrowed(text),
            },
            _ => Cow::Borrowed(text),
        };
        Ok(Cow::Owned(ordinary.replace('\\', "/")))
    }
    #[cfg(not(windows))]
    Ok(Cow::Borrowed(text))
}

// Kill and reap the process (and its descendants) before acknowledging cancellation.
pub(super) async fn git(
    cwd: &Path,
    args: &[&str],
    cancel: &CancellationToken,
) -> Result<GitOutput> {
    ensure!(!cancel.is_cancelled(), "Worktree creation cancelled");
    let mut command = Command::new("git");
    command
        .current_dir(cwd)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // Repository selection must follow cwd, not variables inherited from a git hook or shell.
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
    ] {
        command.env_remove(key);
    }
    isolate_command(&mut command);
    let mut child = command.spawn().context("Cannot start git")?;
    let group =
        ChildProcesses::current().register(child.id().context("Missing git process ID")?)?;
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let mut out = Vec::new();
    let mut err = Vec::new();
    let result = tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(anyhow::anyhow!("Worktree creation cancelled")),
        _ = tokio::time::sleep(Duration::from_secs(30)) => Err(anyhow::anyhow!("Git operation timed out after 30 seconds")),
        result = async { tokio::try_join!(child.wait(), stdout.read_to_end(&mut out), stderr.read_to_end(&mut err)) } => result.map(|(status, _, _)| status).map_err(Into::into),
    };
    match result {
        Ok(status) => Ok(GitOutput {
            status,
            text: String::from_utf8(out).context("Git output is not UTF-8")?,
            error: String::from_utf8_lossy(&err).trim().into(),
        }),
        Err(error) => {
            drop(group);
            let _ = child.kill().await;
            let _ = child.wait().await;
            Err(error)
        }
    }
}
async fn checked(cwd: &Path, args: &[&str], cancel: &CancellationToken) -> Result<String> {
    let output = git(cwd, args, cancel).await?;
    ensure!(output.status.success(), "Git failed: {}", output.error);
    Ok(output.text.trim().into())
}

pub(super) struct Repository {
    pub baseline: String,
    pub common: PathBuf,
    pub base: PathBuf,
}

async fn workspaces(cwd: &Path, cancel: &CancellationToken) -> Result<Vec<PathBuf>> {
    let output = checked(cwd, &["worktree", "list", "--porcelain", "-z"], cancel).await?;
    Ok(output
        .split('\0')
        .filter_map(|line| line.strip_prefix("worktree ").map(PathBuf::from))
        .collect())
}

pub(super) async fn preflight(
    home: &Path,
    cwd: &Path,
    cancel: &CancellationToken,
) -> Result<Repository> {
    checked(cwd, &["rev-parse", "--show-toplevel"], cancel).await?;
    let baseline = checked(cwd, &["rev-parse", "--verify", "HEAD^{commit}"], cancel).await?;
    let common = checked(
        cwd,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        cancel,
    )
    .await?;
    let common = tokio::fs::canonicalize(common).await?;
    let workspaces = workspaces(cwd, cancel).await?;
    let repo_name = workspaces
        .first()
        .and_then(|p| p.file_name())
        .unwrap_or_default()
        .to_string_lossy();
    let name: String = repo_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let hash = format!("{:x}", Sha256::digest(common.to_string_lossy().as_bytes()));
    let base = home
        .join(".local/share/sparrow/worktrees")
        .join(format!("{name}-{}", &hash[..24]));
    outside_workspaces(cwd, &base, cancel).await?;
    tokio::fs::create_dir_all(&base)
        .await
        .context("Cannot create worktree destination")?;
    let base = tokio::fs::canonicalize(base).await?;
    outside_workspaces(cwd, &base, cancel).await?;
    // Probe permissions without leaving a file in the destination.
    let _probe =
        tempfile::NamedTempFile::new_in(&base).context("Worktree destination is not writable")?;
    Ok(Repository {
        baseline,
        common,
        base,
    })
}

pub(super) async fn outside_workspaces(
    cwd: &Path,
    target: &Path,
    cancel: &CancellationToken,
) -> Result<()> {
    let real = permissions::canonical(target)?;
    for workspace in workspaces(cwd, cancel).await? {
        let workspace = permissions::canonical(&workspace)?;
        ensure!(
            !real.starts_with(&workspace),
            "Worktree destination is inside a repository workspace: {}",
            workspace.display()
        );
    }
    // Also reject a destination inside an unrelated repository.
    let mut ancestor = real.as_path();
    while !ancestor.exists() {
        ancestor = ancestor
            .parent()
            .context("Cannot resolve worktree destination")?;
    }
    let enclosing = git(ancestor, &["rev-parse", "--show-toplevel"], cancel).await?;
    ensure!(
        !enclosing.status.success(),
        "Worktree destination is inside a repository workspace: {}",
        enclosing.text.trim()
    );
    ensure!(
        enclosing.error.contains("not a git repository"),
        "Cannot check worktree destination: {}",
        enclosing.error
    );
    Ok(())
}

pub(super) fn naming_conflict(error: &str, branch: &str, path: &Path) -> bool {
    let git_path = git_path_argument(path).unwrap_or_else(|_| path.to_string_lossy());
    let branch_exists = format!("fatal: a branch named '{branch}' already exists");
    let reference = format!("refs/heads/{branch}");
    let lock_error = format!("fatal: cannot lock ref '{reference}': ");
    let descendant = format!("'{reference}/");
    let cannot_create = format!("exists; cannot create '{reference}'");
    error.lines().any(|line| {
        line == branch_exists
            || (line.starts_with(&lock_error)
                && line.contains(&descendant)
                && line.ends_with(&cannot_create))
            || (line.starts_with("fatal: ")
                && ((line.contains(&reference) && line.contains("reference already exists"))
                    || ((line.contains(path.to_string_lossy().as_ref())
                        || line.contains(git_path.as_ref()))
                        && [
                            "already exists",
                            "already registered",
                            "already checked out",
                        ]
                        .iter()
                        .any(|phrase| line.contains(phrase)))))
    })
}

pub(super) async fn occupied(
    cwd: &Path,
    name: &str,
    path: &Path,
    cancel: &CancellationToken,
) -> Result<bool> {
    match tokio::fs::symlink_metadata(path).await {
        Ok(_) => return Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).context("Cannot check worktree directory conflict"),
    }
    let reference = format!("refs/heads/{name}");
    let output = git(
        cwd,
        &["for-each-ref", "--format=%(refname)", &reference],
        cancel,
    )
    .await?;
    ensure!(
        output.status.success(),
        "Cannot check branch conflict: {}",
        output.error
    );
    // A descendant ref also prevents Git from creating the candidate branch.
    let prefix = format!("{reference}/");
    if output
        .text
        .lines()
        .any(|existing| existing == reference || existing.starts_with(&prefix))
    {
        return Ok(true);
    }
    Ok(workspaces(cwd, cancel)
        .await?
        .iter()
        .any(|p| permissions::canonical(p).is_ok_and(|p| p == path)))
}

#[derive(Serialize, Deserialize)]
struct Origin {
    path: String,
    owner: String,
    identity: String,
}
fn origin_path(home: &Path, cwd: &Path) -> PathBuf {
    let hash = format!("{:x}", Sha256::digest(cwd.to_string_lossy().as_bytes()));
    home.join(".local/share/sparrow/worktree-origins")
        .join(format!("{hash}.json"))
}
pub(super) async fn branch(cwd: &Path, cancel: &CancellationToken) -> Result<String> {
    let output = git(cwd, &["symbolic-ref", "--quiet", "--short", "HEAD"], cancel).await?;
    if output.status.success() {
        return Ok(output.text.trim().into());
    }
    ensure!(
        output.status.code() == Some(1),
        "Cannot read worktree branch: {}",
        output.error
    );
    Ok("HEAD (detached)".into())
}
async fn git_directory(cwd: &Path, cancel: &CancellationToken) -> Result<PathBuf> {
    let path = checked(cwd, &["rev-parse", "--absolute-git-dir"], cancel).await?;
    Ok(tokio::fs::canonicalize(path).await?)
}
pub(super) async fn identity(cwd: &Path, cancel: &CancellationToken) -> Result<String> {
    let directory = git_directory(cwd, cancel).await?;
    let marker = tokio::fs::read_to_string(directory.join("sparrow-identity"))
        .await
        .context("Missing Sparrow worktree identity")?;
    uuid::Uuid::parse_str(marker.trim()).context("Invalid Sparrow worktree identity")?;
    Ok(format!("{}:{}", directory.display(), marker.trim()))
}
pub(super) async fn mark_identity(cwd: &Path, cancel: &CancellationToken) -> Result<String> {
    use tokio::io::AsyncWriteExt;
    let directory = git_directory(cwd, cancel).await?;
    let marker = directory.join("sparrow-identity");
    match tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(marker)
        .await
    {
        Ok(mut file) => {
            file.write_all(uuid::Uuid::new_v4().to_string().as_bytes())
                .await?;
            file.sync_all().await?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    identity(cwd, cancel).await
}
pub(super) async fn register(home: &Path, cwd: &Path, owner: &str, identity: &str) -> Result<()> {
    let path = origin_path(home, cwd);
    tokio::fs::create_dir_all(path.parent().unwrap()).await?;
    atomic_json(
        &path,
        Origin {
            path: cwd.to_string_lossy().into_owned(),
            owner: owner.into(),
            identity: identity.into(),
        },
    )
    .await
}
async fn origin(home: &Path, cwd: &Path) -> Result<Option<Origin>> {
    let bytes = match tokio::fs::read(origin_path(home, cwd)).await {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let origin: Origin = serde_json::from_slice(&bytes).context("Invalid worktree origin")?;
    ensure!(
        origin.path == cwd.to_string_lossy(),
        "Invalid worktree origin path"
    );
    Ok(Some(origin))
}
pub(super) async fn owner(home: &Path, cwd: &Path) -> Result<PathBuf> {
    // Keep the catalog available even when the recorded association can no longer be used.
    Ok(origin(home, cwd)
        .await?
        .map(|origin| PathBuf::from(origin.owner))
        .unwrap_or_else(|| cwd.into()))
}
pub(super) async fn origin_identity(home: &Path, cwd: &Path) -> Result<Option<String>> {
    Ok(origin(home, cwd).await?.map(|origin| origin.identity))
}
pub(super) async fn available(cwd: &Path, expected: Option<&str>) -> Result<()> {
    ensure!(
        tokio::fs::metadata(cwd).await?.is_dir(),
        "Working directory is not a directory"
    );
    let _ = tokio::fs::read_dir(cwd)
        .await
        .context("Working directory is not accessible")?;
    if let Some(expected) = expected {
        ensure!(
            identity(cwd, &CancellationToken::new()).await? == expected,
            "Working directory is not the original associated worktree"
        );
    }
    Ok(())
}

pub(super) async fn generate(
    client: &reqwest::Client,
    provider: &super::config::Provider,
    selection: &super::config::Selection,
    requirement: &str,
    timeouts: Timeouts,
    cancel: &CancellationToken,
) -> Result<String> {
    const TOTAL_TIMEOUT: Duration = Duration::from_secs(180);
    const MAX_RETRIES: usize = 5;
    let deadline = tokio::time::Instant::now() + TOTAL_TIMEOUT;

    let generation = async {
        let mut rejection: Option<(String, String)> = None;
        let mut retries = 0;
        loop {
            ensure!(!cancel.is_cancelled(), "Worktree creation cancelled");
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            ensure!(
                !remaining.is_zero(),
                "Branch name generation timed out after 3 minutes"
            );
            let error = match branch_name(
                client,
                provider,
                selection,
                requirement,
                rejection
                    .as_ref()
                    .map(|(output, error)| (output.as_str(), error.as_str())),
                Timeouts {
                    response: timeouts.response.min(remaining),
                    ..timeouts
                },
                cancel,
            )
            .await
            {
                Ok(output) => match normalize(&output) {
                    Ok(name) => return Ok(name),
                    Err(error) => {
                        // Keep the most recent rejection, including across transport
                        // failures, so the next request can correct the invalid answer.
                        rejection = Some((output, format!("{error:#}")));
                        error
                    }
                },
                Err(error) => error,
            };
            ensure!(!cancel.is_cancelled(), "Worktree creation cancelled");
            // This loop also retries rejected branch names, independently of
            // the foreground retry driver. Never let it retry HTTP 429 either.
            if super::model::is_rate_limit_error(&error) || retries == MAX_RETRIES {
                return Err(error);
            }
            retries += 1;
        }
    };
    // All attempts share one hard deadline; neither a guided correction nor a
    // transport retry may extend it. Per-request and idle timeouts still apply.
    tokio::select! {
        biased;
        _ = cancel.cancelled() => anyhow::bail!("Worktree creation cancelled"),
        result = tokio::time::timeout_at(deadline, generation) => {
            result.context("Branch name generation timed out after 3 minutes")?
        }
    }
}

async fn branch_name(
    client: &reqwest::Client,
    provider: &super::config::Provider,
    selection: &super::config::Selection,
    requirement: &str,
    rejection: Option<(&str, &str)>,
    timeouts: Timeouts,
    cancel: &CancellationToken,
) -> Result<String> {
    // The transport only bounds response headers and idle stalls; branch naming also
    // needs a deadline for the entire response.
    tokio::time::timeout(
        timeouts.response,
        model::complete_text_output(
            client,
            provider,
            model::branch_request(requirement, rejection, selection, provider),
            timeouts,
            cancel,
            "Branch model",
        ),
    )
    .await
    .context("Branch name generation timed out")?
    .context("Branch name generation failed")
}

#[cfg(test)]
#[path = "worktree_generation_test.rs"]
mod generation_tests;

#[cfg(all(test, windows))]
#[test]
fn git_path_arguments_strip_only_windows_verbatim_filesystem_prefixes() {
    for (input, expected) in [
        (r"\\?\C:\Users\test\repo", "C:/Users/test/repo"),
        (r"\\?\UNC\server\share\repo", "//server/share/repo"),
        (r"C:\Users\test\项目", "C:/Users/test/项目"),
        (r"\\server\share\repo", "//server/share/repo"),
    ] {
        assert_eq!(git_path_argument(Path::new(input)).unwrap(), expected);
    }
    assert!(naming_conflict(
        "fatal: 'C:/Users/test/repo' already exists",
        "branch",
        Path::new(r"\\?\C:\Users\test\repo"),
    ));
}

#[cfg(all(test, unix))]
mod process_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[tokio::test]
    async fn dropping_git_request_terminates_hooks_and_their_children() {
        let root = tempfile::tempdir().unwrap();
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .current_dir(root.path())
                .status()
                .unwrap()
                .success()
        );
        let hooks = root.path().join("hooks");
        std::fs::create_dir(&hooks).unwrap();
        let hook = hooks.join("pre-commit");
        std::fs::write(
            &hook,
            "#!/bin/sh\n(while [ ! -f release ]; do sleep 0.01; done; touch late) &\nprintf ready > started\nwait\n",
        )
        .unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        let cancel = CancellationToken::new();
        let mut operation = Box::pin(git(
            root.path(),
            &[
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.com",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=hooks",
                "commit",
                "--allow-empty",
                "-m",
                "test",
            ],
            &cancel,
        ));
        tokio::select! {
            result = &mut operation => panic!("Git finished before its hook was released: {:?}", result.err()),
            ready = tokio::time::timeout(Duration::from_secs(3), async {
                while !root.path().join("started").exists() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }) => ready.unwrap(),
        }
        // Dropping the async request (not just cancelling its token) must kill
        // the whole process group before any hook can continue its side effects.
        drop(operation);
        std::fs::write(root.path().join("release"), "go").unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!root.path().join("late").exists());
    }
}
