//! Windows process-tree ownership via Job Objects and suspended process launch.
use anyhow::{Result, bail};
use std::time::Duration;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, OpenThread, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA,
    PROCESS_TERMINATE, ResumeThread, THREAD_SUSPEND_RESUME, TerminateProcess,
};

/// Safe RAII wrapper for a Windows kernel handle.
pub(super) struct AutoHandle(HANDLE);

impl AutoHandle {
    pub fn new(handle: HANDLE) -> Option<Self> {
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            None
        } else {
            Some(Self(handle))
        }
    }

    pub fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for AutoHandle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            unsafe {
                CloseHandle(self.0);
            }
            self.0 = INVALID_HANDLE_VALUE;
        }
    }
}

// Windows kernel handles are process-wide and thread-safe.
unsafe impl Send for AutoHandle {}
unsafe impl Sync for AutoHandle {}

/// Owns the Job Object and leader process handles for a registered child.
pub(super) struct ProcessEntry {
    job: AutoHandle,
    process: AutoHandle,
    terminated: bool,
}

impl ProcessEntry {
    pub fn new(job: AutoHandle, process: AutoHandle) -> Self {
        Self {
            job,
            process,
            terminated: false,
        }
    }

    pub fn terminate(&mut self) {
        if !self.terminated {
            self.terminated = true;
            unsafe {
                // Terminate all processes in the job object immediately (leader and descendants).
                TerminateJobObject(self.job.raw(), 1);
                // Also terminate the leader process handle explicitly.
                TerminateProcess(self.process.raw(), 1);
            }
        }
    }
}

impl Drop for ProcessEntry {
    fn drop(&mut self) {
        self.terminate();
    }
}

/// Forcibly terminate a process by PID. Used when registration is rejected or fails
/// while the process leader is still suspended.
pub(super) fn terminate_pid(pid: u32) {
    let handle = unsafe { OpenProcess(PROCESS_TERMINATE, 0, pid) };
    if let Some(proc) = AutoHandle::new(handle) {
        unsafe {
            TerminateProcess(proc.raw(), 1);
        }
    }
}

/// Resume all suspended threads belonging to `pid` using a ToolHelp snapshot.
fn resume_process(pid: u32) -> Result<()> {
    for attempt in 0..5 {
        let snapshot_handle = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
        let snapshot = match AutoHandle::new(snapshot_handle) {
            Some(handle) => handle,
            None => {
                if attempt < 4 {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                }
                bail!(
                    "CreateToolhelp32Snapshot failed: {}",
                    std::io::Error::last_os_error()
                );
            }
        };

        let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
        entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;

        let mut resumed = false;
        let mut ok = unsafe { Thread32First(snapshot.raw(), &mut entry) };
        while ok != 0 {
            if entry.th32OwnerProcessID == pid {
                let thread_handle =
                    unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) };
                if let Some(thread) = AutoHandle::new(thread_handle) {
                    let mut count = unsafe { ResumeThread(thread.raw()) };
                    while count > 1 && count != u32::MAX {
                        count = unsafe { ResumeThread(thread.raw()) };
                    }
                    if count != u32::MAX {
                        resumed = true;
                    }
                }
            }
            ok = unsafe { Thread32Next(snapshot.raw(), &mut entry) };
        }

        if resumed {
            return Ok(());
        }

        if attempt < 4 {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    bail!("Failed to resume main thread for child process {pid}");
}

/// Create a Job Object with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`, assign the
/// suspended child process to it, and resume the child's main thread.
/// On any failure, the still-suspended leader is guaranteed to be terminated.
pub(super) fn register_process(pid: u32) -> Result<ProcessEntry> {
    // 1. Create Job Object
    let job_handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    let job = match AutoHandle::new(job_handle) {
        Some(j) => j,
        None => {
            terminate_pid(pid);
            bail!(
                "CreateJobObjectW failed: {}",
                std::io::Error::last_os_error()
            );
        }
    };

    // 2. Configure KILL_ON_JOB_CLOSE
    let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE as _;
    let set_info_res = unsafe {
        SetInformationJobObject(
            job.raw(),
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const _,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    };
    if set_info_res == 0 {
        terminate_pid(pid);
        bail!(
            "SetInformationJobObject failed: {}",
            std::io::Error::last_os_error()
        );
    }

    // 3. Open Process handle
    let process_handle = unsafe {
        OpenProcess(
            PROCESS_SET_QUOTA | PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION,
            0,
            pid,
        )
    };
    let process = match AutoHandle::new(process_handle) {
        Some(p) => p,
        None => {
            terminate_pid(pid);
            bail!(
                "OpenProcess failed for PID {pid}: {}",
                std::io::Error::last_os_error()
            );
        }
    };

    // 4. Assign Process to Job (eliminates descendant-before-registration race)
    let assign_res = unsafe { AssignProcessToJobObject(job.raw(), process.raw()) };
    if assign_res == 0 {
        unsafe {
            TerminateProcess(process.raw(), 1);
        }
        bail!(
            "AssignProcessToJobObject failed for PID {pid}: {}",
            std::io::Error::last_os_error()
        );
    }

    // 5. Resume suspended main thread
    if let Err(e) = resume_process(pid) {
        unsafe {
            TerminateJobObject(job.raw(), 1);
            TerminateProcess(process.raw(), 1);
        }
        return Err(e);
    }

    Ok(ProcessEntry::new(job, process))
}
