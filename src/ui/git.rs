use std::{process::Stdio, time::Duration};

/// Ask Git rather than reading .git/HEAD: Git also handles worktrees and nested directories.
/// An unborn branch has a symbolic HEAD; a detached HEAD deliberately has no branch label.
pub(super) async fn branch(cwd: String) -> Option<String> {
    let output = tokio::time::timeout(
        Duration::from_secs(1),
        tokio::process::Command::new("git")
            .args(["symbolic-ref", "--quiet", "--short", "HEAD"])
            .current_dir(cwd)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !output.status.success() {
        return None;
    }
    let name = String::from_utf8(output.stdout).ok()?;
    let name = name.trim();
    (!name.is_empty()).then(|| name.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn git(cwd: &Path, args: &[&str]) {
        let output = std::process::Command::new("git")
            .current_dir(cwd)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output);
    }

    #[tokio::test]
    async fn detects_unborn_nested_and_changed_branches_and_detached_head() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_string_lossy().into_owned();
        assert_eq!(branch(cwd.clone()).await, None);
        git(dir.path(), &["init", "--initial-branch=main"]);
        assert_eq!(branch(cwd.clone()).await.as_deref(), Some("main"));
        let nested = dir.path().join("nested");
        std::fs::create_dir(&nested).unwrap();
        assert_eq!(
            branch(nested.to_string_lossy().into_owned())
                .await
                .as_deref(),
            Some("main")
        );
        git(
            dir.path(),
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--allow-empty",
                "-m",
                "initial",
            ],
        );
        git(dir.path(), &["checkout", "-b", "feature/menu"]);
        assert_eq!(branch(cwd.clone()).await.as_deref(), Some("feature/menu"));
        git(dir.path(), &["checkout", "--detach"]);
        assert_eq!(branch(cwd).await, None);
    }

    #[tokio::test]
    async fn detects_linked_worktrees_and_ignores_missing_directories() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "--initial-branch=main"]);
        git(
            &repo,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--allow-empty",
                "-m",
                "initial",
            ],
        );
        git(&repo, &["worktree", "add", "-b", "linked", "../linked"]);
        assert_eq!(
            branch(dir.path().join("linked").to_string_lossy().into_owned())
                .await
                .as_deref(),
            Some("linked")
        );
        assert_eq!(
            branch(dir.path().join("missing").to_string_lossy().into_owned()).await,
            None
        );
    }
}
