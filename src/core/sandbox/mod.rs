//! A file-effect sandbox, not a confidentiality or network boundary.
//! Shell children run under an OS write fence; canonical containment backs the
//! fence's root checks.
use anyhow::{Context, Result, bail, ensure};
use std::{
    future::Future,
    path::{Path, PathBuf},
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::process::Command;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;

pub(crate) struct Sandbox {
    state: RwLock<SandboxState>,
    full_access: AtomicBool,
}

struct SandboxState {
    workspace: PathBuf,
    git_roots: Vec<PathBuf>,
    git_protected: Vec<PathBuf>,
    configured_roots: Vec<PathBuf>,
}

impl Sandbox {
    pub(crate) fn new(workspace: &Path) -> Result<Arc<Self>> {
        Self::with_writable_roots(workspace, &[])
    }
    pub(crate) fn with_writable_roots(
        workspace: &Path,
        writable_roots: &[PathBuf],
    ) -> Result<Arc<Self>> {
        let workspace =
            super::paths::canonical(workspace).context("Cannot resolve sandbox workspace")?;
        let (git_roots, git_protected) = discover_git(&workspace);
        Ok(Arc::new(Self {
            state: RwLock::new(SandboxState {
                workspace,
                git_roots,
                git_protected,
                configured_roots: Self::resolve_writable_roots(writable_roots)?,
            }),
            full_access: AtomicBool::new(false),
        }))
    }
    /// Resolve configured roots once so path containment and platform rules use
    /// the same canonical paths. Missing directories are allowed so caches or
    /// uninitialized repositories do not break session start or `/reload`;
    /// existing non-directory paths are rejected as configuration errors.
    pub(crate) fn resolve_writable_roots(roots: &[PathBuf]) -> Result<Vec<PathBuf>> {
        let mut resolved: Vec<PathBuf> = Vec::new();
        for root in roots {
            ensure!(
                root.is_absolute(),
                "sandbox.writableRoots entries must be absolute paths"
            );
            let canonical = super::paths::canonical(root).with_context(|| {
                format!("Cannot resolve sandbox writable root {}", root.display())
            })?;
            let mut probe = canonical.as_path();
            loop {
                match std::fs::metadata(probe) {
                    Ok(metadata) => {
                        ensure!(
                            metadata.is_dir(),
                            "Sandbox writable root is not a directory: {}",
                            root.display()
                        );
                        break;
                    }
                    Err(error)
                        if error.kind() == std::io::ErrorKind::NotFound
                            || error.kind() == std::io::ErrorKind::NotADirectory =>
                    {
                        probe = probe.parent().with_context(|| {
                            format!("Cannot resolve sandbox writable root {}", root.display())
                        })?;
                    }
                    Err(error) => {
                        return Err(error).with_context(|| {
                            format!("Cannot resolve sandbox writable root {}", root.display())
                        });
                    }
                }
            }
            if !resolved.contains(&canonical) {
                resolved.push(canonical);
            }
        }
        Ok(resolved)
    }
    /// Replace roots already resolved by `resolve_writable_roots`.
    pub(crate) fn replace_writable_roots(&self, roots: Vec<PathBuf>) {
        self.state
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .configured_roots = roots;
    }
    /// Switch the sandbox workspace (e.g. after `/worktree`) and recompute
    /// derived Git metadata roots while keeping configured writable roots.
    pub(crate) fn set_workspace(&self, workspace: &Path) -> Result<()> {
        let workspace =
            super::paths::canonical(workspace).context("Cannot resolve sandbox workspace")?;
        let (git_roots, git_protected) = discover_git(&workspace);
        let mut state = self.state.write().unwrap_or_else(|e| e.into_inner());
        state.workspace = workspace;
        state.git_roots = git_roots;
        state.git_protected = git_protected;
        Ok(())
    }
    pub(crate) fn full_access(&self) -> bool {
        self.full_access.load(Ordering::Acquire)
    }
    pub(crate) fn set_full_access(&self, enabled: bool) {
        self.full_access.store(enabled, Ordering::Release);
    }
    pub(crate) fn allows_write(&self, target: &Path) -> Result<bool> {
        let target = super::paths::canonical(target)?;
        let state = self.state.read().unwrap_or_else(|e| e.into_inner());
        if state
            .git_protected
            .iter()
            .any(|protected| contains(&target, protected))
        {
            return Ok(false);
        }
        let workspace = std::fs::canonicalize(&state.workspace)
            .context("Cannot resolve sandbox writable root")?;
        if contains(&target, &workspace) {
            return Ok(true);
        }
        #[cfg(unix)]
        if let Ok(tmp) = super::paths::canonical(Path::new("/tmp"))
            && contains(&target, &tmp)
        {
            return Ok(true);
        }
        #[cfg(not(unix))]
        if let Ok(tmp) = std::fs::canonicalize(std::env::temp_dir())
            && contains(&target, &tmp)
        {
            return Ok(true);
        }
        for root in state.git_roots.iter().chain(state.configured_roots.iter()) {
            let root = super::paths::canonical(root).unwrap_or_else(|_| root.clone());
            if contains(&target, &root) {
                return Ok(true);
            }
        }
        Ok(false)
    }
    fn configure(&self, command: &mut Command) -> Result<()> {
        let (workspace, writable_roots, denied_paths) = {
            let state = self.state.read().unwrap_or_else(|e| e.into_inner());
            let mut roots = Vec::new();
            for root in state.git_roots.iter().chain(state.configured_roots.iter()) {
                let resolved = super::paths::canonical(root).unwrap_or_else(|_| root.clone());
                if let Ok(metadata) = std::fs::metadata(&resolved) {
                    ensure!(
                        metadata.is_dir(),
                        "Sandbox writable root is not a directory: {}",
                        root.display()
                    );
                }
                if !roots.contains(&resolved) {
                    roots.push(resolved);
                }
            }
            (state.workspace.clone(), roots, state.git_protected.clone())
        };
        #[cfg(not(target_os = "macos"))]
        let _ = &denied_paths;
        #[cfg(target_os = "linux")]
        linux::configure(command, &workspace, &writable_roots)?;
        #[cfg(target_os = "macos")]
        macos::configure(command, &workspace, &writable_roots, &denied_paths)?;
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = (&workspace, &writable_roots);
            bail!(
                "SANDBOX_UNAVAILABLE: no write sandbox for this platform; request explicit escalation"
            )
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            configure_temp_env(command, &workspace, &writable_roots, |key| {
                std::env::var_os(key)
            });
            Ok(())
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn configure_temp_env<F>(
    command: &mut Command,
    workspace: &Path,
    writable_roots: &[PathBuf],
    lookup: F,
) where
    F: Fn(&str) -> Option<std::ffi::OsString>,
{
    let Ok(tmp) = super::paths::canonical(Path::new("/tmp")) else {
        return;
    };
    if !tmp.is_dir() {
        return;
    }
    let is_allowed = |value: &std::ffi::OsStr| {
        let path = Path::new(value);
        path.is_absolute()
            && super::paths::canonical(path).is_ok_and(|resolved| {
                contains(&resolved, workspace)
                    || contains(&resolved, &tmp)
                    || writable_roots.iter().any(|root| contains(&resolved, root))
            })
    };
    if lookup("TMPDIR")
        .as_deref()
        .is_none_or(|val| !is_allowed(val))
    {
        command.env("TMPDIR", "/tmp");
    }
    for key in ["TMP", "TEMP"] {
        if let Some(val) = lookup(key)
            && !is_allowed(&val)
        {
            command.env(key, "/tmp");
        }
    }
}

fn is_valid_git_common_dir(dir: &Path) -> bool {
    dir.is_dir()
        && dir.join("HEAD").is_file()
        && dir.join("objects").is_dir()
        && dir.join("refs").is_dir()
}

fn is_valid_git_worktree_dir(gitdir: &Path, commondir: &Path) -> bool {
    if gitdir == commondir {
        return is_valid_git_common_dir(commondir);
    }
    gitdir.is_dir()
        && gitdir.join("HEAD").is_file()
        && gitdir.join("gitdir").is_file()
        && gitdir.parent() == Some(commondir.join("worktrees").as_path())
}

/// Discover Git metadata directories and protected execution/config surfaces
/// for a workspace (including external linked worktrees and subdirectories).
fn discover_git(workspace: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut git_roots = Vec::new();
    let mut git_protected = Vec::new();
    for ancestor in workspace.ancestors() {
        let dot_git = ancestor.join(".git");
        let Ok(metadata) = std::fs::symlink_metadata(&dot_git) else {
            continue;
        };
        if metadata.file_type().is_symlink() {
            break;
        }
        if metadata.is_dir() {
            if let Ok(git_dir) = std::fs::canonicalize(&dot_git)
                && is_valid_git_common_dir(&git_dir)
            {
                if !contains(&git_dir, workspace) {
                    git_roots.push(git_dir.clone());
                }
                git_protected.push(git_dir.join("hooks"));
                git_protected.push(git_dir.join("config"));
                git_protected.push(git_dir.join("config.worktree"));
            }
            break;
        }
        if metadata.is_file() {
            if let Ok(canonical_dot_git) = std::fs::canonicalize(&dot_git) {
                git_protected.push(canonical_dot_git);
            }
            if metadata.len() > 8192 {
                break;
            }
            let Ok(content) = std::fs::read_to_string(&dot_git) else {
                break;
            };
            let Some(raw_gitdir) = content
                .lines()
                .next()
                .and_then(|line| line.strip_prefix("gitdir:"))
                .map(str::trim)
                .filter(|path| !path.is_empty())
            else {
                break;
            };
            let gitdir_candidate = if Path::new(raw_gitdir).is_absolute() {
                PathBuf::from(raw_gitdir)
            } else {
                ancestor.join(raw_gitdir)
            };
            let Ok(gitdir) = std::fs::canonicalize(&gitdir_candidate) else {
                break;
            };
            let commondir = match std::fs::read_to_string(gitdir.join("commondir")) {
                Ok(common) if common.len() <= 8192 => {
                    let raw = common.trim();
                    let candidate = if Path::new(raw).is_absolute() {
                        PathBuf::from(raw)
                    } else {
                        gitdir.join(raw)
                    };
                    match std::fs::canonicalize(candidate) {
                        Ok(dir) => dir,
                        Err(_) => break,
                    }
                }
                _ => gitdir.clone(),
            };
            if is_valid_git_common_dir(&commondir) && is_valid_git_worktree_dir(&gitdir, &commondir)
            {
                for root in [&gitdir, &commondir] {
                    if !contains(root, workspace) && !git_roots.contains(root) {
                        git_roots.push((*root).clone());
                    }
                }
                git_protected.push(gitdir.join("config.worktree"));
                git_protected.push(commondir.join("hooks"));
                git_protected.push(commondir.join("config"));
                git_protected.push(commondir.join("config.worktree"));
            }
            break;
        }
    }
    (git_roots, git_protected)
}

/// Canonicalize resolves short names/junctions before this comparison. Never
/// case-fold a permission boundary: some filesystems support case-sensitive
/// directories even when the host platform usually does not.
pub(crate) fn contains(path: &Path, root: &Path) -> bool {
    path.starts_with(root)
        || path
            .ancestors()
            .any(|ancestor| super::file_identity::same_destination(ancestor, root))
}

tokio::task_local! { static SHELL_ACCESS: (Arc<Sandbox>, bool); }
/// Carries confinement into a foreground shell future without
/// process-global environment variables or a session mutex in polled tool futures.
pub(crate) async fn scope<T>(
    sandbox: Arc<Sandbox>,
    elevated: bool,
    future: impl Future<Output = T>,
) -> T {
    SHELL_ACCESS.scope((sandbox, elevated), future).await
}
pub(crate) fn shell_context() -> Option<(Arc<Sandbox>, bool)> {
    SHELL_ACCESS.try_with(|context| context.clone()).ok()
}
pub(crate) fn configure_shell(command: &mut Command, cwd: &Path) -> Result<(Arc<Sandbox>, bool)> {
    // On Linux and macOS a missing task-local scope is never permission to run
    // unconfined: direct host entry points get the same default fence.
    let (sandbox, elevated) = match shell_context() {
        Some(context) => context,
        None => (Sandbox::new(cwd)?, false),
    };
    let confined = !elevated && !sandbox.full_access();
    if confined {
        sandbox
            .configure(command)
            .context("SANDBOX_UNAVAILABLE: cannot confine shell; no unconfined fallback")?;
    }
    Ok((sandbox, confined))
}

/// Elevation is available only on effectful built-ins and is stripped before
/// their strict argument deserialization. Read and opaque MCP schemas never gain it.
pub(crate) fn take_escalation(tool: &str, args: &mut serde_json::Value) -> Result<Option<String>> {
    if !matches!(tool, "bash" | "write" | "edit") {
        return Ok(None);
    }
    let object = args
        .as_object_mut()
        .context("Tool arguments must be an object")?;
    let permission = object.remove("sandbox_permissions");
    let justification = object.remove("justification");
    match (permission, justification) {
        (None, None) => Ok(None),
        (Some(permission), Some(justification)) => {
            ensure!(
                permission.as_str() == Some("danger-full-access"),
                "Invalid sandbox_permissions; use danger-full-access"
            );
            let justification = justification
                .as_str()
                .context("justification must be a string")?
                .trim();
            ensure!(
                !justification.is_empty() && justification.chars().count() <= 4000,
                "Escalation requires a nonempty justification of at most 4000 characters"
            );
            Ok(Some(justification.to_owned()))
        }
        _ => bail!("Escalation requires sandbox_permissions and justification together"),
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use super::*;
    #[test]
    fn escalation_is_explicit_and_validated() {
        for value in [
            serde_json::json!({"sandbox_permissions":"danger-full-access"}),
            serde_json::json!({"justification":"need it"}),
            serde_json::json!({"sandbox_permissions":"danger-full-access","justification":" "}),
        ] {
            assert!(take_escalation("bash", &mut value.clone()).is_err());
        }
        let mut value = serde_json::json!({"command":"true", "sandbox_permissions":"danger-full-access", "justification":"install dependency"});
        assert_eq!(
            take_escalation("bash", &mut value).unwrap().as_deref(),
            Some("install dependency")
        );
        assert_eq!(value, serde_json::json!({"command":"true"}));
        let mut other = serde_json::json!({
            "sandbox_permissions": "danger-full-access",
            "justification": "not a shell",
        });
        assert_eq!(take_escalation("mcp", &mut other).unwrap(), None);
        assert!(other.get("sandbox_permissions").is_some());
    }
    #[test]
    fn configured_writable_roots_are_canonical_and_deduplicated() {
        let target = std::env::current_dir().unwrap().join("target");
        std::fs::create_dir_all(&target).unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let extra = tempfile::Builder::new()
            .prefix("sparrow-sandbox-extra-")
            .tempdir_in(&target)
            .unwrap();
        let sandbox = Sandbox::with_writable_roots(
            workspace.path(),
            &[extra.path().to_path_buf(), extra.path().to_path_buf()],
        )
        .unwrap();
        assert_eq!(sandbox.state.read().unwrap().configured_roots.len(), 1);
    }

    #[test]
    fn configured_writable_roots_allow_missing_directories_and_reject_files() {
        let workspace = tempfile::tempdir().unwrap();
        let missing = workspace.path().join("missing/cache");
        let sandbox =
            Sandbox::with_writable_roots(workspace.path(), std::slice::from_ref(&missing)).unwrap();
        assert_eq!(sandbox.state.read().unwrap().configured_roots.len(), 1);

        let file = workspace.path().join("file");
        std::fs::write(&file, "not a directory").unwrap();
        for root in [file.clone(), file.join("child")] {
            let error = match Sandbox::with_writable_roots(workspace.path(), &[root]) {
                Ok(_) => panic!("file writable root was accepted"),
                Err(error) => error,
            };
            assert!(
                error.to_string().to_lowercase().contains("writable root"),
                "{error}"
            );
        }
    }

    #[test]
    fn worktree_discovers_shared_git_metadata_and_protects_hooks_and_config() {
        let target = std::env::current_dir().unwrap().join("target");
        std::fs::create_dir_all(&target).unwrap();
        let root = tempfile::Builder::new()
            .prefix("sparrow-sandbox-git-")
            .tempdir_in(&target)
            .unwrap();
        let repo = root.path().join("repo");
        let wt = root.path().join("worktree");
        std::fs::create_dir_all(&repo).unwrap();
        for args in [
            vec!["init", "-q"],
            vec!["config", "user.email", "test@example.com"],
            vec!["config", "user.name", "test"],
            vec!["commit", "-q", "--allow-empty", "-m", "init"],
            vec![
                "worktree",
                "add",
                "-q",
                "-b",
                "feature",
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
        let sandbox = Sandbox::new(&wt).unwrap();
        let state = sandbox.state.read().unwrap();
        // The worktree's own tree and the shared Git metadata are writable fence
        // roots, while the main checkout's working tree is not.
        assert!(contains(&wt.join("src/lib.rs"), &state.workspace));
        assert!(
            state
                .git_roots
                .iter()
                .any(|root| contains(&repo.join(".git/refs"), root))
        );
        assert!(!contains(&repo.join("src/lib.rs"), &state.workspace));
        // Native deny rules keep hooks and config read-only.
        for path in [
            repo.join(".git/hooks/pre-commit"),
            repo.join(".git/config"),
            repo.join(".git/worktrees/worktree/config.worktree"),
        ] {
            assert!(
                state
                    .git_protected
                    .iter()
                    .any(|protected| contains(&path, protected)),
                "{}",
                path.display()
            );
        }
        drop(state);
        assert!(sandbox.allows_write(&wt.join("src/lib.rs")).unwrap());
        assert!(!sandbox.allows_write(&repo.join("tracked.txt")).unwrap());
        assert!(
            !sandbox
                .allows_write(&repo.join(".git/hooks/pre-commit"))
                .unwrap()
        );
        assert!(!sandbox.allows_write(&repo.join(".git/config")).unwrap());
    }

    #[test]
    fn canonical_containment_follows_links_and_missing_parents() {
        let root = tempfile::tempdir().unwrap();
        assert!(contains(&root.path().join("missing/new"), root.path()));
        assert!(!contains(&root.path().with_extension("other"), root.path()));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/etc", root.path().join("escape")).unwrap();
            std::os::unix::fs::symlink("/etc/missing", root.path().join("dangling")).unwrap();
            for alias in ["escape/new", "dangling/new"] {
                let target = super::super::paths::canonical(&root.path().join(alias)).unwrap();
                assert!(!contains(&target, root.path()), "{alias}");
            }
        }
    }

    #[test]
    fn temp_env_overrides_outside_os_temp_and_preserves_allowed_locations() {
        let target = std::env::current_dir().unwrap().join("target");
        std::fs::create_dir_all(&target).unwrap();
        let workspace = tempfile::Builder::new()
            .prefix("sparrow-sandbox-ws-")
            .tempdir_in(&target)
            .unwrap();
        let writable = tempfile::Builder::new()
            .prefix("sparrow-sandbox-wr-")
            .tempdir_in(&target)
            .unwrap();
        let outside = tempfile::Builder::new()
            .prefix("sparrow-sandbox-outside-")
            .tempdir_in(&target)
            .unwrap();
        let ws = super::super::paths::canonical(workspace.path()).unwrap();
        let wr = super::super::paths::canonical(writable.path()).unwrap();

        let envs = |cmd: &Command| -> std::collections::HashMap<String, Option<String>> {
            cmd.as_std()
                .get_envs()
                .map(|(k, v)| {
                    (
                        k.to_string_lossy().into_owned(),
                        v.map(|v| v.to_string_lossy().into_owned()),
                    )
                })
                .collect()
        };

        // Outside TMPDIR/TMP/TEMP (such as macOS /var/folders/...) must be redirected to /tmp.
        let mut outside_cmd = Command::new("bash");
        configure_temp_env(
            &mut outside_cmd,
            &ws,
            std::slice::from_ref(&wr),
            |key| match key {
                "TMPDIR" | "TMP" | "TEMP" => Some(outside.path().as_os_str().to_owned()),
                _ => None,
            },
        );
        let got = envs(&outside_cmd);
        assert_eq!(got.get("TMPDIR").and_then(|v| v.as_deref()), Some("/tmp"));
        assert_eq!(got.get("TMP").and_then(|v| v.as_deref()), Some("/tmp"));
        assert_eq!(got.get("TEMP").and_then(|v| v.as_deref()), Some("/tmp"));

        // Missing TMPDIR also defaults to /tmp without inventing TMP/TEMP.
        let mut missing_cmd = Command::new("bash");
        configure_temp_env(&mut missing_cmd, &ws, std::slice::from_ref(&wr), |_| None);
        let got = envs(&missing_cmd);
        assert_eq!(got.get("TMPDIR").and_then(|v| v.as_deref()), Some("/tmp"));
        assert!(!got.contains_key("TMP"));
        assert!(!got.contains_key("TEMP"));

        // Allowed temp dirs (/tmp, workspace, writable_roots) stay untouched.
        for allowed in [
            PathBuf::from("/tmp/sparrow-sub"),
            ws.join("tmp"),
            wr.join("cache"),
        ] {
            let mut allowed_cmd = Command::new("bash");
            configure_temp_env(
                &mut allowed_cmd,
                &ws,
                std::slice::from_ref(&wr),
                |key| match key {
                    "TMPDIR" => Some(allowed.as_os_str().to_owned()),
                    _ => None,
                },
            );
            assert!(
                !envs(&allowed_cmd).contains_key("TMPDIR"),
                "allowed TMPDIR {} should be preserved",
                allowed.display()
            );
        }
    }
}
