//! Windows process-tree ownership and cancellation tests using pwsh (PowerShell 7).
use super::*;
use std::{process::Stdio, time::Duration};
use tokio::{io::AsyncBufReadExt, process::Command};
use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, WaitForSingleObject,
};

const SYNCHRONIZE: u32 = 0x00100000;
const WAIT_OBJECT_0: u32 = 0;
const STILL_ACTIVE: u32 = 259;

fn pwsh_child(script: &str) -> tokio::process::Child {
    let mut command = Command::new("pwsh");
    command
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            script,
        ])
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    isolate_command(&mut command);
    command
        .spawn()
        .expect("Failed to spawn pwsh; verify pwsh is available on Windows PATH")
}

#[tokio::test]
async fn forced_exit_is_scoped_rejects_new_children_and_terminates_still_suspended_leader() {
    let first = ChildProcesses::default();
    let second = ChildProcesses::default();
    let mut a = pwsh_child("Start-Sleep -Seconds 60");
    let mut b = pwsh_child("Start-Sleep -Seconds 60");
    let a_group = first.register(a.id().unwrap()).unwrap();
    let b_group = second.register(b.id().unwrap()).unwrap();

    // Terminating first should immediately terminate 'a', but leave 'b' unaffected.
    first.terminate();
    tokio::time::timeout(Duration::from_secs(5), a.wait())
        .await
        .expect("Child 'a' timed out waiting for exit after terminate")
        .expect("Child 'a' wait failed");

    // 'b' should still be alive in 'second'
    assert!(b.try_wait().unwrap().is_none());
    assert!(first.state.lock().unwrap().entries.is_empty());
    drop(a_group);

    // Registering after terminate must fail AND terminate the still-suspended leader
    let mut late = pwsh_child("Start-Sleep -Seconds 60");
    let late_id = late.id().unwrap();
    assert!(first.register(late_id).is_err());

    // 'late' was terminated while suspended; it should exit promptly without hanging
    tokio::time::timeout(Duration::from_secs(5), late.wait())
        .await
        .expect("Rejected child 'late' was not terminated")
        .expect("Wait on 'late' failed");

    // Clean up second
    drop(b_group);
    tokio::time::timeout(Duration::from_secs(5), b.wait())
        .await
        .expect("Child 'b' timed out waiting for exit")
        .expect("Child 'b' wait failed");
}

#[tokio::test]
async fn forced_termination_kills_process_tree_descendants() {
    let registry = ChildProcesses::default();
    let mut command = Command::new("pwsh");
    // Start a grandchild pwsh process via Start-Process, print its PID, and sleep
    command
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            r#"$p = Start-Process pwsh -ArgumentList '-NoLogo -NoProfile -NonInteractive -Command ""Start-Sleep 60""' -PassThru; [Console]::Out.WriteLine($p.Id); [Console]::Out.Flush(); Start-Sleep 60"#,
        ])
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    isolate_command(&mut command);

    let mut parent = command.spawn().expect("Failed to spawn parent pwsh");
    let group = registry.register(parent.id().unwrap()).unwrap();

    let mut stdout = tokio::io::BufReader::new(parent.stdout.take().unwrap());
    let mut line = String::new();
    tokio::time::timeout(Duration::from_secs(10), stdout.read_line(&mut line))
        .await
        .expect("Timed out reading descendant PID")
        .expect("Failed to read descendant PID");

    let descendant_pid: u32 = line.trim().parse().expect("Invalid descendant PID");

    // Open handle to descendant to monitor its lifecycle
    let descendant_handle = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE,
            0,
            descendant_pid,
        )
    };
    assert!(
        !descendant_handle.is_null() && descendant_handle != INVALID_HANDLE_VALUE,
        "Failed to open descendant process handle"
    );

    // Verify descendant is alive
    let mut exit_code = 0u32;
    let res = unsafe { GetExitCodeProcess(descendant_handle, &mut exit_code) };
    assert_ne!(res, 0);
    assert_eq!(exit_code, STILL_ACTIVE);

    // Terminate the registry; must kill parent and descendant via Job Object
    registry.terminate();

    // Parent must terminate
    tokio::time::timeout(Duration::from_secs(5), parent.wait())
        .await
        .expect("Parent timed out waiting for exit after terminate")
        .expect("Parent wait failed");

    // Descendant must also be terminated by Job Object kill
    let wait_res = unsafe { WaitForSingleObject(descendant_handle, 5000) };
    assert_eq!(
        wait_res, WAIT_OBJECT_0,
        "Descendant did not terminate within timeout"
    );

    unsafe {
        GetExitCodeProcess(descendant_handle, &mut exit_code);
        CloseHandle(descendant_handle);
    }
    assert_ne!(
        exit_code, STILL_ACTIVE,
        "Descendant is still active after job termination"
    );

    drop(group);
}

#[tokio::test]
async fn drop_closes_job_killing_descendants_after_leader_exits() {
    let registry = ChildProcesses::default();
    let mut command = Command::new("pwsh");
    // Parent spawns a descendant, prints its PID, and immediately exits normally (exit 0)
    command
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            r#"$p = Start-Process pwsh -ArgumentList '-NoLogo -NoProfile -NonInteractive -Command ""Start-Sleep 60""' -PassThru; [Console]::Out.WriteLine($p.Id); [Console]::Out.Flush(); exit 0"#,
        ])
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    isolate_command(&mut command);

    let mut parent = command.spawn().expect("Failed to spawn parent pwsh");
    let group = registry.register(parent.id().unwrap()).unwrap();

    let mut stdout = tokio::io::BufReader::new(parent.stdout.take().unwrap());
    let mut line = String::new();
    tokio::time::timeout(Duration::from_secs(10), stdout.read_line(&mut line))
        .await
        .expect("Timed out reading descendant PID")
        .expect("Failed to read descendant PID");

    let descendant_pid: u32 = line.trim().parse().expect("Invalid descendant PID");

    // Open handle to descendant to monitor its lifecycle
    let descendant_handle = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE,
            0,
            descendant_pid,
        )
    };
    assert!(
        !descendant_handle.is_null() && descendant_handle != INVALID_HANDLE_VALUE,
        "Failed to open descendant process handle"
    );

    // Wait for the parent leader to exit normally
    let status = parent.wait().await.expect("Parent wait failed");
    assert!(status.success());

    // Descendant should still be alive at this point
    let mut exit_code = 0u32;
    unsafe {
        GetExitCodeProcess(descendant_handle, &mut exit_code);
    }
    assert_eq!(exit_code, STILL_ACTIVE, "Descendant exited prematurely");

    // Dropping ProcessGroup must kill any remaining descendants in the job
    drop(group);

    // Descendant must be terminated
    let wait_res = unsafe { WaitForSingleObject(descendant_handle, 5000) };
    assert_eq!(
        wait_res, WAIT_OBJECT_0,
        "Descendant was not killed on job drop"
    );

    unsafe {
        GetExitCodeProcess(descendant_handle, &mut exit_code);
        CloseHandle(descendant_handle);
    }
    assert_ne!(
        exit_code, STILL_ACTIVE,
        "Descendant is still active after drop"
    );
}
