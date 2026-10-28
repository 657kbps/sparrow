//! Child-session isolation and process-group ownership for cancellation and bounded UI shutdown.
//! The task-local scope associates short-lived bash/Git commands with one Service.
//! MCP transports capture that registry explicitly because their tasks outlive calls.
use anyhow::{Context, Result, bail};
use std::{
    future::Future,
    sync::{Arc, Mutex},
};

#[cfg(unix)]
use std::collections::HashSet;

#[cfg(windows)]
mod windows;

/// Detach tool/server children from Sparrow's controlling terminal on Unix,
/// or launch them suspended without a console window on Windows so they can
/// be assigned to a Job Object before executing any instructions.
pub(super) fn isolate_command(command: &mut tokio::process::Command) {
    #[cfg(unix)]
    // SAFETY: the post-fork hook only calls the async-signal-safe setsid syscall
    // and retrieves errno on failure. Do not combine this with process_group(0):
    // a process-group leader cannot create a new session.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    #[cfg(windows)]
    {
        command.creation_flags(
            windows_sys::Win32::System::Threading::CREATE_SUSPENDED
                | windows_sys::Win32::System::Threading::CREATE_NO_WINDOW,
        );
    }
    #[cfg(not(any(unix, windows)))]
    let _ = command;
}

tokio::task_local! {
    static CURRENT: ChildProcesses;
}

#[derive(Default)]
struct State {
    stopped: bool,
    #[cfg(unix)]
    groups: HashSet<u32>,
    #[cfg(windows)]
    entries: std::collections::HashMap<u32, windows::ProcessEntry>,
}

#[derive(Clone)]
pub(super) struct ChildProcesses {
    state: Arc<Mutex<State>>,
    heavy_jobs: Arc<tokio::sync::Semaphore>,
    pub(crate) validations: Arc<super::tools::validation::Cache>,
}
impl Default for ChildProcesses {
    fn default() -> Self {
        Self {
            state: Arc::default(),
            heavy_jobs: Arc::new(tokio::sync::Semaphore::new(1)),
            validations: Arc::default(),
        }
    }
}
impl ChildProcesses {
    /// Best-effort scheduling, not a security classifier: opaque scripts can
    /// still launch arbitrary processes. Never reuse results of shell scripts.
    pub async fn shell_slot(
        &self,
        command: &str,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<Option<tokio::sync::OwnedSemaphorePermit>> {
        let heavy = command
            .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '.' || ch == '-'))
            .any(|word| {
                matches!(
                    word.to_ascii_lowercase().as_str(),
                    "cargo"
                        | "cargo.exe"
                        | "rustc"
                        | "rustc.exe"
                        | "cmake"
                        | "cmake.exe"
                        | "ninja"
                        | "ninja.exe"
                        | "make"
                        | "make.exe"
                        | "msbuild"
                        | "msbuild.exe"
                        | "dotnet"
                        | "dotnet.exe"
                )
            });
        if !heavy {
            return Ok(None);
        }
        let started = std::time::Instant::now();
        let permit = tokio::select! {
            biased;
            _ = cancel.cancelled() => bail!("Build queue cancelled; command was not started"),
            permit = self.heavy_jobs.clone().acquire_owned() => permit.context("Build queue closed")?,
        };
        crate::logging::log(
            crate::logging::Level::Info,
            "Build slot acquired",
            serde_json::json!({"queueMs":started.elapsed().as_millis()}),
        );
        Ok(Some(permit))
    }

    pub fn current() -> Self {
        CURRENT.try_with(Clone::clone).unwrap_or_default()
    }

    pub async fn scope<F: Future>(self, future: F) -> F::Output {
        CURRENT.scope(self, future).await
    }

    pub fn register(&self, pid: u32) -> Result<ProcessGroup> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.stopped {
            #[cfg(unix)]
            kill_group(pid);
            #[cfg(windows)]
            windows::terminate_pid(pid);
            bail!("Child processes stopped for exit");
        }
        #[cfg(unix)]
        state.groups.insert(pid);
        #[cfg(windows)]
        {
            let entry = windows::register_process(pid)?;
            state.entries.insert(pid, entry);
        }
        crate::logging::log(
            crate::logging::Level::Debug,
            "Child process registered",
            serde_json::json!({"pid":pid}),
        );
        Ok(ProcessGroup {
            pid,
            processes: self.clone(),
            started: std::time::Instant::now(),
        })
    }

    // No async/session locks or grace period here. Call at the exit deadline even
    // if an operation is stalled in disk I/O and cannot poll its cancellation.
    pub fn terminate(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.stopped = true;
        #[cfg(unix)]
        for pid in state.groups.drain() {
            kill_group(pid);
        }
        #[cfg(windows)]
        for (_pid, mut entry) in state.entries.drain() {
            entry.terminate();
        }
    }
}

pub(super) struct ProcessGroup {
    pid: u32,
    processes: ChildProcesses,
    started: std::time::Instant,
}
impl Drop for ProcessGroup {
    fn drop(&mut self) {
        let mut state = self
            .processes
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // Forced exit already removed the registration. Never signal it again after a
        // subsequent await/reap, when the OS might have reused it.
        #[cfg(unix)]
        if state.groups.remove(&self.pid) {
            kill_group(self.pid);
        }
        #[cfg(windows)]
        if let Some(mut entry) = state.entries.remove(&self.pid) {
            entry.terminate();
        }
        drop(state);
        crate::logging::log(
            crate::logging::Level::Debug,
            "Child process released",
            serde_json::json!({"pid":self.pid,"lifetimeMs":self.started.elapsed().as_millis()}),
        );
    }
}

#[cfg(unix)]
fn kill_group(pid: u32) {
    // Registrations own exclusively-created process groups, never the parent's.
    unsafe {
        libc::kill(-(pid as i32), libc::SIGKILL);
    }
}

#[cfg(test)]
mod scheduling_tests {
    use super::*;
    use tokio_util::sync::CancellationToken;
    #[tokio::test]
    async fn heavy_jobs_share_one_cancellable_slot_without_blocking_light_reads() {
        let owner = ChildProcesses::default();
        let worker = owner.clone();
        let cancel = CancellationToken::new();
        let held = owner
            .shell_slot("cargo test --locked", &cancel)
            .await
            .unwrap()
            .unwrap();
        assert!(
            worker
                .shell_slot("rg needle src", &cancel)
                .await
                .unwrap()
                .is_none()
        );
        let waiter = worker.shell_slot("cargo check", &cancel);
        tokio::pin!(waiter);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(10), &mut waiter)
                .await
                .is_err()
        );
        cancel.cancel();
        assert!(waiter.await.is_err());
        drop(held);
        assert!(
            worker
                .shell_slot("rustc --version", &CancellationToken::new())
                .await
                .unwrap()
                .is_some()
        );
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{process::Stdio, time::Duration};
    use tokio::process::Command;

    fn child() -> tokio::process::Child {
        let mut command = Command::new("sleep");
        command
            .arg("60")
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        isolate_command(&mut command);
        command.spawn().unwrap()
    }

    #[tokio::test]
    async fn isolated_child_is_session_and_process_group_leader() {
        let mut child = child();
        let pid = child.id().unwrap() as libc::pid_t;
        // SAFETY: querying IDs of the still-running child does not mutate state.
        unsafe {
            assert_eq!(libc::getsid(pid), pid);
            assert_eq!(libc::getpgid(pid), pid);
            assert_ne!(libc::getsid(0), pid);
            assert_ne!(libc::getpgrp(), pid);
        }
        child.kill().await.unwrap();
        child.wait().await.unwrap();
    }

    #[tokio::test]
    async fn forced_exit_is_scoped_rejects_new_children_and_does_not_resignal_old_pids() {
        let first = ChildProcesses::default();
        let second = ChildProcesses::default();
        let mut a = child();
        let mut b = child();
        let a_group = first.register(a.id().unwrap()).unwrap();
        let b_group = second.register(b.id().unwrap()).unwrap();

        first.terminate();
        tokio::time::timeout(Duration::from_secs(2), a.wait())
            .await
            .unwrap()
            .unwrap();
        assert!(b.try_wait().unwrap().is_none());
        assert!(first.state.lock().unwrap().groups.is_empty());
        drop(a_group);

        let mut late = child();
        assert!(first.register(late.id().unwrap()).is_err());
        tokio::time::timeout(Duration::from_secs(2), late.wait())
            .await
            .unwrap()
            .unwrap();
        drop(b_group);
        tokio::time::timeout(Duration::from_secs(2), b.wait())
            .await
            .unwrap()
            .unwrap();
    }
}

#[cfg(all(test, windows))]
mod windows_tests;
