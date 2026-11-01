#![cfg(windows)]
#![allow(non_snake_case, clippy::upper_case_acronyms)]

use std::{
    ffi::c_void,
    fs::File,
    io::{Read, Write},
    os::windows::ffi::OsStrExt,
    os::windows::io::FromRawHandle,
    path::Path,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList,
    EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess, InitializeProcThreadAttributeList,
    LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION, STARTUPINFOEXW, TerminateProcess,
    UpdateProcThreadAttribute, WaitForSingleObject,
};
use windows_sys::core::BOOL;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct COORD {
    X: i16,
    Y: i16,
}

type HPCON = *mut c_void;

const PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE: usize = 0x00020016;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreatePipe(
        hReadPipe: *mut HANDLE,
        hWritePipe: *mut HANDLE,
        lpPipeAttributes: *const SECURITY_ATTRIBUTES,
        nSize: u32,
    ) -> BOOL;

    fn CreatePseudoConsole(
        size: COORD,
        hInput: HANDLE,
        hOutput: HANDLE,
        dwFlags: u32,
        phPC: *mut HPCON,
    ) -> i32;

    fn ClosePseudoConsole(hPC: HPCON);
}

struct AttributeListGuard {
    list: LPPROC_THREAD_ATTRIBUTE_LIST,
    _storage: Vec<usize>,
}

impl Drop for AttributeListGuard {
    fn drop(&mut self) {
        if !self.list.is_null() {
            unsafe {
                DeleteProcThreadAttributeList(self.list);
            }
        }
    }
}

fn create_attribute_list(h_pc: HPCON) -> AttributeListGuard {
    let mut size: usize = 0;
    unsafe {
        InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut size);
    }
    assert!(
        size > 0,
        "InitializeProcThreadAttributeList returned 0 size"
    );

    let mut storage = vec![0usize; size.div_ceil(std::mem::size_of::<usize>())];
    let list = storage.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST;
    let ok = unsafe { InitializeProcThreadAttributeList(list, 1, 0, &mut size) };
    assert!(
        ok != 0,
        "InitializeProcThreadAttributeList failed: {}",
        std::io::Error::last_os_error()
    );

    let update_ok = unsafe {
        UpdateProcThreadAttribute(
            list,
            0,
            PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE,
            h_pc,
            std::mem::size_of::<HPCON>(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    assert!(
        update_ok != 0,
        "UpdateProcThreadAttribute failed: {}",
        std::io::Error::last_os_error()
    );

    AttributeListGuard {
        list,
        _storage: storage,
    }
}

struct ProcessGuard {
    process: HANDLE,
    conpty: HPCON,
    terminated: bool,
}

impl ProcessGuard {
    fn new(process: HANDLE, conpty: HPCON) -> Self {
        Self {
            process,
            conpty,
            terminated: false,
        }
    }

    fn wait(&mut self, timeout_ms: u32) -> Option<u32> {
        let res = unsafe { WaitForSingleObject(self.process, timeout_ms) };
        if res == WAIT_OBJECT_0 {
            let mut code: u32 = 0;
            let ok = unsafe { GetExitCodeProcess(self.process, &mut code) };
            if ok != 0 {
                self.terminated = true;
                return Some(code);
            }
        }
        None
    }

    fn close_conpty(&mut self) {
        if !self.conpty.is_null() {
            unsafe {
                ClosePseudoConsole(self.conpty);
            }
            self.conpty = std::ptr::null_mut();
        }
    }
}

impl Drop for ProcessGuard {
    fn drop(&mut self) {
        if !self.terminated && !self.process.is_null() && self.process != INVALID_HANDLE_VALUE {
            unsafe {
                TerminateProcess(self.process, 1);
                WaitForSingleObject(self.process, 2000);
            }
            self.terminated = true;
        }
        self.close_conpty();
        if !self.process.is_null() && self.process != INVALID_HANDLE_VALUE {
            unsafe {
                CloseHandle(self.process);
            }
            self.process = std::ptr::null_mut();
        }
    }
}

unsafe impl Send for ProcessGuard {}
unsafe impl Sync for ProcessGuard {}

struct JobGuard(HANDLE);

impl Drop for JobGuard {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            unsafe {
                CloseHandle(self.0);
            }
            self.0 = std::ptr::null_mut();
        }
    }
}

fn create_isolated_environment(home: &Path, osc: bool) -> Vec<u16> {
    let mut vars: std::collections::BTreeMap<String, String> = std::collections::BTreeMap::new();
    for (k, v) in std::env::vars() {
        vars.insert(k, v);
    }
    let home_str = home.to_string_lossy().into_owned();
    let log_str = home.join("logs").to_string_lossy().into_owned();

    vars.retain(|k, _| {
        !k.eq_ignore_ascii_case("HOME")
            && !k.eq_ignore_ascii_case("USERPROFILE")
            && !k.eq_ignore_ascii_case("SPARROW_LOG_DIR")
            && !k.eq_ignore_ascii_case("APPDATA")
            && !k.eq_ignore_ascii_case("LOCALAPPDATA")
            && !k.eq_ignore_ascii_case("TERM")
            && !k.eq_ignore_ascii_case("COLORTERM")
            && !k.eq_ignore_ascii_case("TMUX")
            && !k.eq_ignore_ascii_case("NO_COLOR")
    });

    vars.insert(
        "SPARROW_CONPTY_CHILD".to_string(),
        if osc { "osc" } else { "native" }.to_string(),
    );
    vars.insert("HOME".to_string(), home_str.clone());
    vars.insert("USERPROFILE".to_string(), home_str.clone());
    vars.insert("SPARROW_LOG_DIR".to_string(), log_str);
    vars.insert(
        "APPDATA".to_string(),
        home.join("AppData")
            .join("Roaming")
            .to_string_lossy()
            .into_owned(),
    );
    vars.insert(
        "LOCALAPPDATA".to_string(),
        home.join("AppData")
            .join("Local")
            .to_string_lossy()
            .into_owned(),
    );

    let mut entries: Vec<(String, String)> = vars.into_iter().collect();
    entries.sort_by_key(|entry| entry.0.to_uppercase());

    let mut block = Vec::new();
    for (k, v) in entries {
        block.extend(k.encode_utf16());
        block.push('=' as u16);
        block.extend(v.encode_utf16());
        block.push(0);
    }
    block.push(0);
    block
}

/// Cargo's redirected standard handles can otherwise survive CreateProcessW
/// even though CONIN$/CONOUT$ belong to the new pseudoconsole. Rebind all three
/// streams explicitly before launching Sparrow, as a real terminal would.
#[test]
fn native_conpty_child() {
    let Ok(role) = std::env::var("SPARROW_CONPTY_CHILD") else {
        return;
    };
    let osc = role == "osc";
    let input = File::options()
        .read(true)
        .write(true)
        .open("CONIN$")
        .unwrap();
    let output = File::options()
        .read(true)
        .write(true)
        .open("CONOUT$")
        .unwrap();
    // Only this test's private ConPTY palette is changed. The values are
    // deliberately non-grayscale to expose channel/index conversion errors.
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Console::{
        CONSOLE_SCREEN_BUFFER_INFOEX, GetConsoleScreenBufferInfoEx, SetConsoleScreenBufferInfoEx,
        SetConsoleTextAttribute,
    };
    let handle = output.as_raw_handle() as HANDLE;
    let mut info = CONSOLE_SCREEN_BUFFER_INFOEX {
        cbSize: std::mem::size_of::<CONSOLE_SCREEN_BUFFER_INFOEX>() as u32,
        ..Default::default()
    };
    assert_ne!(
        unsafe { GetConsoleScreenBufferInfoEx(handle, &mut info) },
        0
    );
    info.ColorTable[0] = if osc { 0x000c0c0c } else { 0x001f1e1d };
    info.ColorTable[7] = if osc { 0x00cccccc } else { 0x00cbcac9 };
    info.wAttributes = 7;
    info.srWindow.Right += 1;
    info.srWindow.Bottom += 1;
    assert_ne!(unsafe { SetConsoleScreenBufferInfoEx(handle, &info) }, 0);
    assert_ne!(unsafe { SetConsoleTextAttribute(handle, 7) }, 0);
    let producer = if osc {
        let input = input.try_clone().unwrap();
        let output = output.try_clone().unwrap();
        use windows_sys::Win32::System::Console::{
            ENABLE_VIRTUAL_TERMINAL_INPUT, GetConsoleMode, SetConsoleMode,
        };
        let mut original_mode = 0;
        let input_handle = input.as_raw_handle() as HANDLE;
        assert_ne!(
            unsafe { GetConsoleMode(input_handle, &mut original_mode) },
            0
        );
        assert_ne!(
            unsafe { SetConsoleMode(input_handle, original_mode & !ENABLE_VIRTUAL_TERMINAL_INPUT) },
            0
        );
        Some(thread::spawn(move || {
            use windows_sys::Win32::System::Console::{
                COORD, ENABLE_VIRTUAL_TERMINAL_INPUT, GetConsoleMode, INPUT_RECORD, INPUT_RECORD_0,
                KEY_EVENT, KEY_EVENT_RECORD, KEY_EVENT_RECORD_0, ReadConsoleOutputCharacterW,
                WriteConsoleInputW,
            };
            let handle = input.as_raw_handle() as HANDLE;
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let mut mode = 0;
                assert_ne!(unsafe { GetConsoleMode(handle, &mut mode) }, 0);
                if mode & ENABLE_VIRTUAL_TERMINAL_INPUT != 0 {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "startup probe never enabled VT input"
                );
                thread::sleep(Duration::from_millis(1));
            }
            // Simulate a terminal whose actual defaults differ from the legacy
            // console table, plus real startup typing that must be replayed.
            let expected_text = format!("typeahead{}", "tail".repeat(50));
            // Trailing input exceeds one 128-record read batch: verify it is
            // not moved ahead of the prefix when native records are replayed.
            let text = format!(
                "typeahead\x1b]10;rgb:cc/cc/cc\x07\x1b]11;rgb:1e/1e/1e\x1b\\{}",
                "tail".repeat(50)
            );
            let records: Vec<_> = text
                .encode_utf16()
                .map(|ch| INPUT_RECORD {
                    EventType: KEY_EVENT as u16,
                    Event: INPUT_RECORD_0 {
                        KeyEvent: KEY_EVENT_RECORD {
                            bKeyDown: 1,
                            wRepeatCount: 1,
                            wVirtualKeyCode: if ch <= 127 && (ch as u8).is_ascii_alphabetic() {
                                u16::from((ch as u8).to_ascii_uppercase())
                            } else {
                                0
                            },
                            uChar: KEY_EVENT_RECORD_0 { UnicodeChar: ch },
                            ..Default::default()
                        },
                    },
                })
                .collect();
            let mut written = 0;
            assert_ne!(
                unsafe {
                    WriteConsoleInputW(handle, records.as_ptr(), records.len() as u32, &mut written)
                },
                0
            );
            assert_eq!(written as usize, records.len());
            let mut cells = [0u16; 80 * 24];
            let expected: Vec<u16> = expected_text.encode_utf16().collect();
            loop {
                let mut read = 0;
                assert_ne!(
                    unsafe {
                        ReadConsoleOutputCharacterW(
                            output.as_raw_handle() as HANDLE,
                            cells.as_mut_ptr(),
                            cells.len() as u32,
                            COORD { X: 0, Y: 0 },
                            &mut read,
                        )
                    },
                    0
                );
                let letters: Vec<u16> = cells[..read as usize]
                    .iter()
                    .copied()
                    .filter(|ch| *ch <= 127 && (*ch as u8).is_ascii_alphabetic())
                    .collect();
                if letters.windows(expected.len()).any(|s| s == expected) {
                    std::fs::write("startup-typeahead-preserved", b"ok").unwrap();
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "startup typeahead was lost or corrupted"
                );
                thread::sleep(Duration::from_millis(10));
            }
        }))
    } else {
        None
    };
    let error = output.try_clone().unwrap();
    let status = std::process::Command::new(env!("CARGO_BIN_EXE_sparrow"))
        .stdin(input)
        .stdout(output)
        .stderr(error)
        .status()
        .unwrap();
    assert!(status.success(), "Sparrow exited with {status}");
    if let Some(producer) = producer {
        producer.join().unwrap();
    }
}

#[test]
fn native_conpty_tui_render_and_ctrl_d_exit() {
    exercise(false);
}

#[test]
fn native_conpty_terminal_defaults_override_legacy_palette_and_preserve_typeahead() {
    exercise(true);
}

fn exercise(osc: bool) {
    let temp = tempfile::tempdir().expect("create temp dir");
    let home = temp.path().join("home");
    let workspace = temp.path().join("workspace");
    let config_dir = home.join(".config").join("sparrow");

    std::fs::create_dir_all(&home).expect("create home dir");
    std::fs::create_dir_all(&workspace).expect("create workspace dir");
    std::fs::create_dir_all(&config_dir).expect("create config dir");

    std::fs::write(
        config_dir.join("config.json"),
        include_bytes!("fixtures/config.json"),
    )
    .expect("write default config.json");
    std::fs::write(
        config_dir.join("models.json"),
        include_bytes!("fixtures/models.json"),
    )
    .expect("write default models.json");

    // 1. Create pipes for ConPTY
    let mut pipe_in_read: HANDLE = std::ptr::null_mut();
    let mut pipe_in_write: HANDLE = std::ptr::null_mut();
    let mut pipe_out_read: HANDLE = std::ptr::null_mut();
    let mut pipe_out_write: HANDLE = std::ptr::null_mut();

    let in_pipe_ok =
        unsafe { CreatePipe(&mut pipe_in_read, &mut pipe_in_write, std::ptr::null(), 0) };
    assert!(
        in_pipe_ok != 0,
        "CreatePipe for stdin failed: {}",
        std::io::Error::last_os_error()
    );

    let out_pipe_ok =
        unsafe { CreatePipe(&mut pipe_out_read, &mut pipe_out_write, std::ptr::null(), 0) };
    if out_pipe_ok == 0 {
        unsafe {
            CloseHandle(pipe_in_read);
            CloseHandle(pipe_in_write);
        }
        panic!(
            "CreatePipe for stdout failed: {}",
            std::io::Error::last_os_error()
        );
    }

    // 2. Create PseudoConsole
    let size = COORD { X: 80, Y: 24 };
    let mut h_pc: HPCON = std::ptr::null_mut();
    let hr = unsafe { CreatePseudoConsole(size, pipe_in_read, pipe_out_write, 0, &mut h_pc) };

    // Close the ConPTY-side pipe handles; the PseudoConsole has its own references
    unsafe {
        CloseHandle(pipe_in_read);
        CloseHandle(pipe_out_write);
    }

    if hr != 0 {
        unsafe {
            CloseHandle(pipe_in_write);
            CloseHandle(pipe_out_read);
        }
        panic!("CreatePseudoConsole failed with HRESULT 0x{hr:08X}");
    }

    // Wrap the user-facing pipe ends in RAII File handles
    let mut stdin_writer = unsafe { File::from_raw_handle(pipe_in_write as _) };
    let stdout_reader = unsafe { File::from_raw_handle(pipe_out_read as _) };

    // 3. Background thread to drain ConPTY output immediately so it will not block
    let output_buffer = Arc::new(Mutex::new(Vec::<u8>::new()));
    let output_clone = Arc::clone(&output_buffer);

    let drain_thread = thread::Builder::new()
        .name("conpty-drain".into())
        .spawn(move || {
            let mut reader = stdout_reader;
            let mut buf = [0u8; 4096];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let mut data = output_clone.lock().unwrap();
                        data.extend_from_slice(&buf[..n]);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        })
        .expect("spawn conpty drain thread");

    // 4. Prepare ConPTY attribute list and STARTUPINFOEXW
    let attr_guard = create_attribute_list(h_pc);
    let mut si_ex: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
    si_ex.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
    si_ex.lpAttributeList = attr_guard.list;

    // 5. Prepare command line and isolated environment
    let exe = std::env::current_exe().unwrap();
    let mut cmd_line: Vec<u16> = format!(
        "\"{}\" --exact native_conpty_child --nocapture",
        exe.display()
    )
    .encode_utf16()
    .chain(Some(0))
    .collect();

    let cwd_w: Vec<u16> = workspace.as_os_str().encode_wide().chain(Some(0)).collect();

    let env_block = create_isolated_environment(&home, osc);

    // 6. Spawn child process attached to PseudoConsole
    let mut proc_info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    let created = unsafe {
        CreateProcessW(
            std::ptr::null(),
            cmd_line.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
            env_block.as_ptr() as *const c_void,
            cwd_w.as_ptr(),
            &si_ex.StartupInfo,
            &mut proc_info,
        )
    };

    if created == 0 {
        let err = std::io::Error::last_os_error();
        unsafe {
            ClosePseudoConsole(h_pc);
        }
        let _ = drain_thread.join();
        panic!("CreateProcessW failed: {err}");
    }

    // Immediately close thread handle as it is not needed
    unsafe {
        CloseHandle(proc_info.hThread);
    }

    // Drop attribute list now that process has launched
    drop(attr_guard);

    // 7. RAII guard for bounded process cleanup on failure
    let mut proc_guard = ProcessGuard::new(proc_info.hProcess, h_pc);

    // Optional Job Object for additional process-tree kill-on-close safety
    let job_handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    let _job_guard = if !job_handle.is_null() && job_handle != INVALID_HANDLE_VALUE {
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE as _;
        let ok = unsafe {
            SetInformationJobObject(
                job_handle,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const _,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if ok != 0 {
            unsafe {
                AssignProcessToJobObject(job_handle, proc_info.hProcess);
            }
        }
        Some(JobGuard(job_handle))
    } else {
        None
    };

    // 8. Assert TUI starts rendering
    let render_start = Instant::now();
    let render_timeout = Duration::from_secs(15);
    let mut rendered = false;

    while render_start.elapsed() < render_timeout {
        {
            let data = output_buffer.lock().unwrap();
            // Ratatui enters alternate screen and renders ANSI escape sequences (e.g. \x1b[)
            if !data.is_empty()
                && (data.windows(2).any(|w| w == b"\x1b[" || w == b"\x1b]") || data.len() > 40)
            {
                rendered = true;
                break;
            }
        }
        thread::sleep(Duration::from_millis(50));
    }

    assert!(
        rendered,
        "Sparrow TUI failed to start rendering within 15s. Output bytes: {}",
        output_buffer.lock().unwrap().len()
    );

    // No Unix color hints. The OSC fixture reproduces a #1e1e1e Terminal
    // background over a legacy #0c0c0c slot; input must become #2f2f2f, not #1f1f1f.
    let expected_panel: &[u8] = if osc {
        b"48;2;47;47;47"
    } else {
        b"48;2;46;47;48"
    };
    let reply_start = Instant::now();
    let mut rgb_panel = false;
    while reply_start.elapsed() < render_timeout {
        let output = output_buffer.lock().unwrap();
        // input background = 90% [29,30,31] + 10% [201,202,203].
        if output
            .windows(expected_panel.len())
            .any(|w| w == expected_panel)
        {
            rgb_panel = true;
            break;
        }
        drop(output);
        thread::sleep(Duration::from_millis(20));
    }
    let captured = output_buffer.lock().unwrap().clone();
    assert!(
        rgb_panel,
        "Windows console palette did not produce the expected RGB panel: {:?}",
        String::from_utf8_lossy(&captured)
    );
    if osc {
        let started = Instant::now();
        while !workspace.join("startup-typeahead-preserved").is_file() {
            assert!(
                started.elapsed() < render_timeout,
                "startup typing was not rendered"
            );
            thread::sleep(Duration::from_millis(20));
        }
        // Clear only the verified prefix + 200-character tail, then exit.
        stdin_writer.write_all(&[0x7f; 209]).unwrap();
    }

    // 9. Two distinct Ctrl-D presses must arrive within the one-second exit
    // confirmation window. A 1500ms retry only re-arms the expired hint.
    thread::sleep(Duration::from_millis(150));
    stdin_writer
        .write_all(&[0x04])
        .expect("write Ctrl-D (0x04) to stdin");
    stdin_writer.flush().expect("flush Ctrl-D to stdin");
    thread::sleep(Duration::from_millis(100));
    stdin_writer
        .write_all(&[0x04])
        .expect("confirm Ctrl-D exit");
    stdin_writer.flush().expect("flush Ctrl-D confirmation");

    // 10. Wait for process exit with bounded timeout and retry
    let exit_start = Instant::now();
    let exit_timeout = Duration::from_secs(10);
    let mut exited = false;
    let mut exit_code = 0;
    let mut last_send = Instant::now();

    while exit_start.elapsed() < exit_timeout {
        if let Some(code) = proc_guard.wait(150) {
            exit_code = code;
            exited = true;
            break;
        }
        if last_send.elapsed() >= Duration::from_millis(300) {
            let _ = stdin_writer.write_all(&[0x04]);
            let _ = stdin_writer.flush();
            last_send = Instant::now();
        }
    }

    assert!(
        exited,
        "Sparrow process did not exit after double Ctrl-D within 10s"
    );
    assert_eq!(
        exit_code, 0,
        "Sparrow exited with non-zero exit code: {exit_code}"
    );

    // 11. Clean teardown: close stdin, close ConPTY, join drain thread
    drop(stdin_writer);
    proc_guard.close_conpty();
    let _ = drain_thread.join();

    // 12. Final verification of captured output
    let captured = output_buffer.lock().unwrap().clone();
    assert!(
        !captured.is_empty(),
        "Captured ConPTY output should not be empty"
    );
    assert!(
        captured.windows(2).any(|w| w == b"\x1b["),
        "Captured output should contain ANSI escape sequences from TUI"
    );
}
