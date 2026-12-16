//! Child-session isolation and process-group ownership for cancellation and bounded UI shutdown.
//! The task-local scope associates short-lived bash/Git commands with one Service.
//! MCP transports capture that registry explicitly because their tasks outlive calls.
use anyhow::{Context, Result, bail};
use std::{
    future::Future,
    sync::{Arc, Mutex},
};

use std::collections::HashSet;

/// Detach tool/server children from Sparrow's controlling terminal on Unix.
pub(super) fn isolate_command(command: &mut tokio::process::Command) {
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
}

tokio::task_local! {
    static CURRENT: ChildProcesses;
}

#[derive(Default)]
struct State {
    stopped: bool,
    groups: HashSet<u32>,
    /// Shell groups released when their command completed; their background
    /// descendants are terminated at session boundaries and exit.
    background: HashSet<u32>,
}

#[derive(Clone)]
pub(super) struct ChildProcesses {
    state: Arc<Mutex<State>>,
    heavy_jobs: Arc<tokio::sync::Semaphore>,
}
impl Default for ChildProcesses {
    fn default() -> Self {
        Self {
            state: Arc::default(),
            heavy_jobs: Arc::new(tokio::sync::Semaphore::new(1)),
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

    pub fn group_alive(pid: u32) -> bool {
        #[cfg(unix)]
        {
            let Some(pgid) = i32::try_from(pid).ok().filter(|&pgid| pgid > 0) else {
                return false;
            };
            let rc = unsafe { libc::kill(-pgid, 0) };
            rc == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
        }
        #[cfg(not(unix))]
        {
            let _ = pid;
            false
        }
    }

    pub fn register(&self, pid: u32) -> Result<ProcessGroup> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.background.retain(|&pgid| Self::group_alive(pgid));
        if state.stopped {
            kill_group(pid);
            bail!("Child processes stopped for exit");
        }
        state.groups.insert(pid);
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

    /// Terminate released background groups when switching or closing a session.
    pub fn terminate_background(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        for pid in state.background.drain() {
            kill_group(pid);
        }
    }

    // No async/session locks or grace period here. Call at the exit deadline even
    // if an operation is stalled in disk I/O and cannot poll its cancellation.
    pub fn terminate(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.stopped = true;
        for pid in state.groups.drain() {
            kill_group(pid);
        }
        for pid in state.background.drain() {
            kill_group(pid);
        }
    }
}

pub(super) struct ProcessGroup {
    pid: u32,
    processes: ChildProcesses,
    started: std::time::Instant,
}
impl ProcessGroup {
    /// Forget an exited group with no surviving descendants so Drop neither
    /// signals a reaped PID nor retains it in background tracking.
    pub fn disarm(&self) {
        let mut state = self
            .processes
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        state.groups.remove(&self.pid);
    }

    /// Keep background descendants running after a normally completed command
    /// while transferring live groups to session-boundary cleanup.
    pub fn release(&self) {
        let mut state = self
            .processes
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        state
            .background
            .retain(|&pgid| ChildProcesses::group_alive(pgid));
        if state.groups.remove(&self.pid) && !state.stopped && ChildProcesses::group_alive(self.pid)
        {
            state.background.insert(self.pid);
        }
    }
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
        if state.groups.remove(&self.pid) {
            kill_group(self.pid);
        }
        drop(state);
        crate::logging::log(
            crate::logging::Level::Debug,
            "Child process released",
            serde_json::json!({"pid":self.pid,"lifetimeMs":self.started.elapsed().as_millis()}),
        );
    }
}

fn kill_group(pid: u32) {
    // Registrations own exclusively-created process groups, never the parent's.
    let Some(pgid) = i32::try_from(pid).ok().filter(|&pgid| pgid > 0) else {
        return;
    };
    unsafe {
        libc::kill(-pgid, libc::SIGKILL);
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
    async fn released_background_groups_survive_until_exit_cleanup() {
        let processes = ChildProcesses::default();
        let mut child = child();
        let pid = child.id().unwrap();
        let group = processes.register(pid).unwrap();
        group.release();
        drop(group);
        assert!(
            child.try_wait().unwrap().is_none(),
            "release killed the group"
        );
        processes.terminate();
        tokio::time::timeout(Duration::from_secs(2), child.wait())
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn exited_group_is_not_retained_for_pid_reuse_cleanup() {
        let processes = ChildProcesses::default();
        let mut child = child();
        let pid = child.id().unwrap();
        let group = processes.register(pid).unwrap();
        child.kill().await.unwrap();
        child.wait().await.unwrap();
        group.release();
        drop(group);
        let state = processes.state.lock().unwrap();
        assert!(state.groups.is_empty());
        assert!(state.background.is_empty());
    }

    #[tokio::test]
    async fn disarm_clears_registration_without_signaling_live_child() {
        let processes = ChildProcesses::default();
        let mut child = child();
        let pid = child.id().unwrap();
        let group = processes.register(pid).unwrap();
        group.disarm();
        drop(group);
        assert!(
            child.try_wait().unwrap().is_none(),
            "disarm must not signal the group"
        );
        assert!(processes.state.lock().unwrap().background.is_empty());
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
