//! A file-effect sandbox, not a confidentiality or network boundary.
//! File tools use canonical containment; shell children use an OS write fence.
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
    pub(crate) workspace: PathBuf,
    temp: tempfile::TempDir,
    writable_roots: RwLock<Vec<PathBuf>>,
    full_access: AtomicBool,
}
impl Sandbox {
    pub(crate) fn new(workspace: &Path) -> Result<Arc<Self>> {
        Self::with_writable_roots(workspace, &[])
    }
    pub(crate) fn with_writable_roots(
        workspace: &Path,
        writable_roots: &[PathBuf],
    ) -> Result<Arc<Self>> {
        Ok(Arc::new(Self {
            workspace: super::paths::canonical(workspace)
                .context("Cannot resolve sandbox workspace")?,
            temp: tempfile::Builder::new()
                .prefix("sparrow-sandbox-")
                .tempdir()
                .context("Cannot create sandbox temporary directory")?,
            writable_roots: RwLock::new(Self::resolve_writable_roots(writable_roots)?),
            full_access: AtomicBool::new(false),
        }))
    }
    /// Resolve configured roots once so path containment and platform rules use
    /// the same canonical paths. Missing roots are configuration errors; a
    /// deleted root fails closed when the next shell is configured.
    pub(crate) fn resolve_writable_roots(roots: &[PathBuf]) -> Result<Vec<PathBuf>> {
        let mut resolved: Vec<PathBuf> = Vec::new();
        for root in roots {
            ensure!(
                root.is_absolute(),
                "sandbox.writableRoots entries must be absolute paths"
            );
            let canonical = std::fs::canonicalize(root).with_context(|| {
                format!("Cannot resolve sandbox writable root {}", root.display())
            })?;
            ensure!(
                canonical.is_dir(),
                "Sandbox writable root is not a directory: {}",
                root.display()
            );
            if !resolved.contains(&canonical) {
                resolved.push(canonical);
            }
        }
        Ok(resolved)
    }
    /// Replace roots already resolved by `resolve_writable_roots`.
    pub(crate) fn replace_writable_roots(&self, roots: Vec<PathBuf>) {
        *self.writable_roots.write().unwrap() = roots;
    }
    pub(crate) fn full_access(&self) -> bool {
        self.full_access.load(Ordering::Acquire)
    }
    pub(crate) fn set_full_access(&self, enabled: bool) {
        self.full_access.store(enabled, Ordering::Release);
    }
    pub(crate) fn allows_write(&self, target: &Path) -> Result<bool> {
        let target = super::paths::canonical(target)?;
        for root in [&self.workspace, &std::env::temp_dir()] {
            let root =
                std::fs::canonicalize(root).context("Cannot resolve sandbox writable root")?;
            if contains(&target, &root) {
                return Ok(true);
            }
        }
        #[cfg(unix)]
        if contains(&target, Path::new("/tmp")) {
            return Ok(true);
        }
        for root in self.writable_roots.read().unwrap().iter() {
            if contains(&target, root) {
                return Ok(true);
            }
        }
        Ok(false)
    }
    fn configure(&self, command: &mut Command) -> Result<()> {
        // The shell gets a private temporary directory, never the entire OS temp.
        command
            .env("TMPDIR", self.temp.path())
            .env("TMP", self.temp.path())
            .env("TEMP", self.temp.path());
        let writable_roots = self.writable_roots.read().unwrap().clone();
        #[cfg(target_os = "linux")]
        return linux::configure(command, &self.workspace, self.temp.path(), &writable_roots);
        #[cfg(target_os = "macos")]
        return macos::configure(command, &self.workspace, self.temp.path(), &writable_roots);
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        bail!(
            "SANDBOX_UNAVAILABLE: no write sandbox for this platform; request explicit escalation"
        )
    }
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
/// Carries confinement into the foreground or a detached background task without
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
    // unconfined: direct host entry points get the same default fence, with a
    // live temp guard.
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
    if !matches!(tool, "write" | "edit" | "bash") {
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
            assert!(take_escalation("write", &mut value.clone()).is_err());
        }
        let mut value = serde_json::json!({"path":"a", "sandbox_permissions":"danger-full-access", "justification":"install dependency"});
        assert_eq!(
            take_escalation("write", &mut value).unwrap().as_deref(),
            Some("install dependency")
        );
        assert_eq!(value, serde_json::json!({"path":"a"}));
    }
    #[test]
    fn configured_writable_roots_are_canonical_deduplicated_and_writable() {
        let target = std::env::current_dir().unwrap().join("target");
        std::fs::create_dir_all(&target).unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let extra = tempfile::Builder::new()
            .prefix("sparrow-sandbox-extra-")
            .tempdir_in(&target)
            .unwrap();
        let outside = tempfile::Builder::new()
            .prefix("sparrow-sandbox-outside-")
            .tempdir_in(&target)
            .unwrap();
        let sandbox = Sandbox::with_writable_roots(
            workspace.path(),
            &[extra.path().to_path_buf(), extra.path().to_path_buf()],
        )
        .unwrap();
        assert_eq!(sandbox.writable_roots.read().unwrap().len(), 1);
        assert!(
            sandbox
                .allows_write(&extra.path().join("new/file"))
                .unwrap()
        );
        assert!(
            !sandbox
                .allows_write(&outside.path().join("new/file"))
                .unwrap()
        );
    }

    #[test]
    fn configured_writable_roots_must_be_existing_directories() {
        let workspace = tempfile::tempdir().unwrap();
        let file = workspace.path().join("file");
        std::fs::write(&file, "not a directory").unwrap();
        for root in [workspace.path().join("missing"), file] {
            let error = match Sandbox::with_writable_roots(workspace.path(), &[root]) {
                Ok(_) => panic!("invalid writable root was accepted"),
                Err(error) => error,
            };
            assert!(
                error.to_string().to_lowercase().contains("writable root"),
                "{error}"
            );
        }
    }

    #[test]
    fn canonical_containment_follows_links_and_missing_parents() {
        let root = tempfile::tempdir().unwrap();
        let sandbox = Sandbox::new(root.path()).unwrap();
        assert!(
            sandbox
                .allows_write(&root.path().join("missing/new"))
                .unwrap()
        );
        assert!(!contains(&root.path().with_extension("other"), root.path()));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/etc", root.path().join("escape")).unwrap();
            assert!(
                !sandbox
                    .allows_write(&root.path().join("escape/new"))
                    .unwrap()
            );
            std::os::unix::fs::symlink("/etc/missing", root.path().join("dangling")).unwrap();
            assert!(
                !sandbox
                    .allows_write(&root.path().join("dangling/new"))
                    .unwrap()
            );
        }
    }
}
