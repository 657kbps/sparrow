//! A file-effect sandbox, not a confidentiality or network boundary.
//! File tools use canonical containment; shell children use an OS write fence.
use anyhow::{Context, Result, bail, ensure};
use std::{
    future::Future,
    path::{Path, PathBuf},
    sync::{
        Arc,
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
    full_access: AtomicBool,
}
impl Sandbox {
    pub(crate) fn new(workspace: &Path) -> Result<Arc<Self>> {
        Ok(Arc::new(Self {
            workspace: super::paths::canonical(workspace)
                .context("Cannot resolve sandbox workspace")?,
            temp: tempfile::Builder::new()
                .prefix("sparrow-sandbox-")
                .tempdir()
                .context("Cannot create sandbox temporary directory")?,
            full_access: AtomicBool::new(false),
        }))
    }
    pub(crate) fn full_access(&self) -> bool {
        self.full_access.load(Ordering::Acquire)
    }
    pub(crate) fn set_full_access(&self, enabled: bool) {
        self.full_access.store(enabled, Ordering::Release);
    }
    pub(crate) fn toggle(&self) -> bool {
        !self.full_access.fetch_xor(true, Ordering::AcqRel)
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
        Ok(false)
    }
    fn configure(&self, command: &mut Command) -> Result<()> {
        // The shell gets a private temporary directory, never the entire OS temp.
        command
            .env("TMPDIR", self.temp.path())
            .env("TMP", self.temp.path())
            .env("TEMP", self.temp.path());
        #[cfg(target_os = "linux")]
        return linux::configure(command, &self.workspace, self.temp.path());
        #[cfg(target_os = "macos")]
        return macos::configure(command, &self.workspace, self.temp.path());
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
