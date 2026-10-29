//! Exercise the actual Crossterm Windows source, not a fabricated Event::Paste.
//! A child with its own console keeps mode changes and injected input away from
//! the developer's console and other tests. No PowerShell process is needed.
use super::*;
use crossterm::{
    event::{DisableBracketedPaste, EnableBracketedPaste, EventStream, KeyEventKind},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode},
};
use futures_util::StreamExt;
use std::{
    io::{self, Write},
    os::windows::{io::AsRawHandle, io::FromRawHandle, io::OwnedHandle, process::CommandExt},
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::INVALID_HANDLE_VALUE,
    Storage::FileSystem::{
        CreateFileW, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        OPEN_EXISTING,
    },
    System::{
        Console::{
            ENABLE_ECHO_INPUT, ENABLE_LINE_INPUT, ENABLE_PROCESSED_INPUT,
            ENABLE_VIRTUAL_TERMINAL_INPUT, FlushConsoleInputBuffer, GetConsoleMode, INPUT_RECORD,
            KEY_EVENT, LEFT_CTRL_PRESSED, SHIFT_PRESSED, WriteConsoleInputW,
        },
        Threading::CREATE_NEW_CONSOLE,
    },
};

fn console_input() -> OwnedHandle {
    let path: Vec<u16> = "CONIN$\0".encode_utf16().collect();
    // SAFETY: a nul-terminated name and null optional pointers; this opens a
    // fresh owned handle to the child's console, not its inherited stdio pipes.
    let handle = unsafe {
        CreateFileW(
            path.as_ptr(),
            FILE_GENERIC_READ | FILE_GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    assert_ne!(
        handle,
        INVALID_HANDLE_VALUE,
        "{}",
        io::Error::last_os_error()
    );
    // SAFETY: CreateFileW succeeded and ownership is transferred exactly once.
    unsafe { OwnedHandle::from_raw_handle(handle) }
}

fn mode(input: &OwnedHandle) -> u32 {
    let mut mode = 0;
    // SAFETY: the handle is live and mode points to writable storage.
    assert_ne!(
        unsafe { GetConsoleMode(input.as_raw_handle(), &mut mode) },
        0
    );
    mode
}

fn inject(input: &OwnedHandle, text: &str) {
    inject_records(input, text, 0, 0, true);
}

fn inject_records(input: &OwnedHandle, text: &str, vk: u16, modifiers: u32, down: bool) {
    let records: Vec<_> = text
        .encode_utf16()
        .map(|ch| {
            let mut record = INPUT_RECORD {
                EventType: KEY_EVENT as u16,
                ..INPUT_RECORD::default()
            };
            // SAFETY: EventType selects the KeyEvent union member. VT input
            // arrives as character-bearing records with no virtual-key code.
            unsafe {
                let key = &mut record.Event.KeyEvent;
                key.bKeyDown = i32::from(down);
                key.wRepeatCount = 1;
                key.wVirtualKeyCode = vk;
                key.dwControlKeyState = modifiers;
                key.uChar.UnicodeChar = ch;
            }
            record
        })
        .collect();
    let mut written = 0;
    // SAFETY: the array is initialized, lives across the call, and its length
    // fits u32 for these fixed test strings.
    assert_ne!(
        unsafe {
            WriteConsoleInputW(
                input.as_raw_handle(),
                records.as_ptr(),
                records.len() as u32,
                &mut written,
            )
        },
        0
    );
    assert_eq!(written as usize, records.len());
}

struct BrokenOutput {
    fail_flush: bool,
    successful_flushes: usize,
}

impl Write for BrokenOutput {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.fail_flush {
            Ok(bytes.len())
        } else {
            Err(io::ErrorKind::BrokenPipe.into())
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.successful_flushes > 0 {
            self.successful_flushes -= 1;
            Ok(())
        } else {
            Err(io::ErrorKind::BrokenPipe.into())
        }
    }
}

#[test]
fn native_console_paste_waits_for_explicit_enter_and_restores_mode() {
    const CHILD: &str = "SPARROW_WINDOWS_PASTE_TEST";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "ui::app_test::windows_input::native_console_paste_waits_for_explicit_enter_and_restores_mode",
                "--nocapture",
            ])
            .env(CHILD, "1")
            // Make ANSI support deterministic even with piped test output.
            .env("TERM", "xterm-256color")
            .creation_flags(CREATE_NEW_CONSOLE)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let input = console_input();
    let original = mode(&input);
    enable_raw_mode().unwrap();
    let mut output = Vec::new();
    execute!(output, EnableBracketedPaste).unwrap();
    assert_eq!(mode(&input) & ENABLE_VIRTUAL_TERMINAL_INPUT, 0);
    assert_eq!(output, b"\x1b[?2004h");
    // Discard console-creation focus/resize records before the reader starts.
    // SAFETY: only this child owns this console; no input reader exists yet.
    assert_ne!(unsafe { FlushConsoleInputBuffer(input.as_raw_handle()) }, 0);

    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let mut events = EventStream::new();
            let (tx, mut rx) = mpsc::channel(8);
            let mut app = App::new(state());

            // The opener and payload span separate console batches. Newlines
            // must remain opaque even while the input queue is temporarily empty.
            inject(&input, "\x1b[200~first\r\n第二行😀\r");
            assert!(
                tokio::time::timeout(Duration::from_millis(100), events.next())
                    .await
                    .is_err(),
                "Incomplete paste leaked a key event"
            );
            // Some hosts retain key metadata during paste. A shifted CR
            // within the pending paste must remain payload, never a newline key.
            inject_records(&input, "\r", 0x0D, SHIFT_PRESSED, true);
            inject(&input, "third\n\x1b[201~");
            let pasted = tokio::time::timeout(Duration::from_secs(3), events.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert_eq!(pasted, Event::Paste("first\r\n第二行😀\r\rthird\n".into()));
            app.handle(pasted, &tx);
            assert_eq!(app.editor.lines().join("\n"), "first\n第二行😀\n\nthird\n");
            assert!(rx.try_recv().is_err(), "Pasting must never submit");
            assert!(
                tokio::time::timeout(Duration::from_millis(100), events.next())
                    .await
                    .is_err(),
                "Paste left stray Enter or delimiter events"
            );

            // Windows Terminal represents an image-only Ctrl+V paste as an
            // empty bracketed paste sequence (\x1b[200~\x1b[201~). Sparrow
            // recognizes this empty paste and reads the system clipboard image.
            inject(&input, "\x1b[200~\x1b[201~");
            let empty_paste = tokio::time::timeout(Duration::from_secs(3), events.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert_eq!(empty_paste, Event::Paste("".into()));
            app.handle(empty_paste, &tx);
            assert!(app.clipboard_paste_pending);
            app.finish_clipboard_paste(Ok(crate::ui::ClipboardPaste::Text(
                " screenshot.png".into(),
            )));
            assert_eq!(app.editor.lines().join("\n"), "first\n第二行😀\n\nthird\n screenshot.png");
            assert!(rx.try_recv().is_err(), "Empty paste must not submit");
            for _ in 0.." screenshot.png".chars().count() {
                app.handle(key(KeyCode::Backspace, KeyModifiers::NONE), &tx);
            }
            assert_eq!(app.editor.lines().join("\n"), "first\n第二行😀\n\nthird\n");

            // A supplementary character arrives as UTF-16 pairs on both press
            // and release. Even interleaved halves must produce only one press.
            let before = app.editor.expanded_text();
            {
                let units: Vec<_> = "😀".encode_utf16().collect();
                let records: Vec<_> = units.into_iter().flat_map(|unit| {
                    [true, false].map(|down| {
                        let mut record = INPUT_RECORD { EventType: KEY_EVENT as u16, ..INPUT_RECORD::default() };
                        // SAFETY: EventType selects the initialized KeyEvent member.
                        unsafe {
                            let key = &mut record.Event.KeyEvent;
                            key.bKeyDown = i32::from(down);
                            key.wRepeatCount = 1;
                            key.wVirtualKeyCode = 0xE7; // VK_PACKET
                            key.uChar.UnicodeChar = unit;
                        }
                        record
                    })
                }).collect();
                let mut written = 0;
                // SAFETY: initialized records and a live isolated console handle.
                assert_ne!(unsafe { WriteConsoleInputW(input.as_raw_handle(), records.as_ptr(), records.len() as u32, &mut written) }, 0);
                assert_eq!(written as usize, records.len());
            }
            for kind in [KeyEventKind::Press, KeyEventKind::Release] {
                let event = tokio::time::timeout(Duration::from_secs(3), events.next()).await.unwrap().unwrap().unwrap();
                let Event::Key(character) = event else { panic!("Expected native emoji") };
                assert_eq!(character.code, KeyCode::Char('😀'));
                assert_eq!(character.kind, kind);
                app.handle(Event::Key(character), &tx);
            }
            assert_eq!(app.editor.expanded_text(), format!("{before}😀"));
            app.handle(key(KeyCode::Backspace, KeyModifiers::NONE), &tx);
            assert_eq!(app.editor.expanded_text(), before);

            // With the terminal's text-paste binding unbound, native Ctrl+V
            // reaches Sparrow and requests a clipboard read exactly once.
            for down in [true, false] {
                inject_records(&input, "\u{16}", 0x56, LEFT_CTRL_PRESSED, down);
                let event = tokio::time::timeout(Duration::from_secs(3), events.next())
                    .await.unwrap().unwrap().unwrap();
                let Event::Key(paste) = event else { panic!("Expected Ctrl+V") };
                assert_eq!(paste.code, KeyCode::Char('v'));
                assert_eq!(paste.modifiers, KeyModifiers::CONTROL);
                assert_eq!(paste.kind, if down { KeyEventKind::Press } else { KeyEventKind::Release });
                app.handle(Event::Key(paste), &tx);
                assert_eq!(app.clipboard_paste_pending, down);
                app.clipboard_paste_pending = false;
            }
            assert_eq!(app.editor.expanded_text(), before);
            assert!(rx.try_recv().is_err(), "Ctrl+V must not submit");

            // Native Shift+Enter retains modifiers on press AND release with
            // hybrid parser active. It inserts a newline without submitting the draft.
            for down in [true, false] {
                inject_records(&input, "\r", 0x0D, SHIFT_PRESSED, down);
                let event = tokio::time::timeout(Duration::from_secs(3), events.next())
                    .await.unwrap().unwrap().unwrap();
                let Event::Key(shift_enter) = event else { panic!("Expected Shift+Enter") };
                assert_eq!(shift_enter.code, KeyCode::Enter);
                assert_eq!(shift_enter.modifiers, KeyModifiers::SHIFT, "down={down}, event={shift_enter:?}");
                assert_eq!(shift_enter.kind, if down { KeyEventKind::Press } else { KeyEventKind::Release });
                app.handle(Event::Key(shift_enter), &tx);
            }
            // A configured CSI-u Shift+Enter binding also works.
            inject(&input, "\x1b[13;2u");
            let event = tokio::time::timeout(Duration::from_secs(3), events.next())
                .await.unwrap().unwrap().unwrap();
            assert_eq!(event, key(KeyCode::Enter, KeyModifiers::SHIFT));
            app.handle(event, &tx);
            assert_eq!(app.editor.expanded_text(), "first\n第二行😀\n\nthird\n\n\n");
            assert!(rx.try_recv().is_err(), "Shift+Enter must never submit");

            // Ordinary VT navigation and Ctrl shortcuts still decode as keys.
            for (bytes, code, modifiers) in [
                ("\x1b[A", KeyCode::Up, KeyModifiers::NONE),
                ("\x03", KeyCode::Char('c'), KeyModifiers::CONTROL),
                ("\r", KeyCode::Enter, KeyModifiers::NONE),
            ] {
                inject(&input, bytes);
                let event = tokio::time::timeout(Duration::from_secs(3), events.next())
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap();
                assert_eq!(event, key(code, modifiers));
                if code == KeyCode::Enter {
                    app.handle(event, &tx);
                }
            }
            assert!(matches!(rx.try_recv().unwrap(), Command::Prompt(text) if text == "first\n第二行😀\n\nthird\n\n\n"));
            assert!(rx.try_recv().is_err());
        });

    execute!(output, DisableBracketedPaste).unwrap();
    assert_eq!(
        mode(&input) & ENABLE_VIRTUAL_TERMINAL_INPUT,
        original & ENABLE_VIRTUAL_TERMINAL_INPUT
    );
    disable_raw_mode().unwrap();
    let restored_bits = ENABLE_LINE_INPUT
        | ENABLE_ECHO_INPUT
        | ENABLE_PROCESSED_INPUT
        | ENABLE_VIRTUAL_TERMINAL_INPUT;
    assert_eq!(mode(&input) & restored_bits, original & restored_bits);

    // A failed ANSI write/flush must not strand VT input, even when enabling
    // bracketed paste failed partway through. Exercise the shared cleanup used
    // by both first-run setup and TerminalGuard.
    for fail_flush in [false, true] {
        for partial_enable in [false, true] {
            enable_raw_mode().unwrap();
            if partial_enable {
                let mut broken = BrokenOutput {
                    fail_flush,
                    // Let the pre-enable flush succeed, then fail after the
                    // WinAPI hook has already selected native input.
                    successful_flushes: 1,
                };
                assert!(execute!(broken, EnableBracketedPaste).is_err());
            } else {
                execute!(output, EnableBracketedPaste).unwrap();
            }
            assert_eq!(mode(&input) & ENABLE_VIRTUAL_TERMINAL_INPUT, 0);
            let error = crate::ui::disable_bracketed_paste(&mut BrokenOutput {
                fail_flush,
                successful_flushes: 0,
            })
            .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
            assert_eq!(
                mode(&input) & ENABLE_VIRTUAL_TERMINAL_INPUT,
                original & ENABLE_VIRTUAL_TERMINAL_INPUT
            );
            disable_raw_mode().unwrap();
            assert_eq!(mode(&input) & restored_bits, original & restored_bits);
        }
    }
}
