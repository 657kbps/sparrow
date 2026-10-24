//! A bounded startup-only probe, before Crossterm starts owning console input.
//! VT input mode exposes OSC replies that the native key parser would discard.
//! Only validated color replies are consumed; other input records are replayed.
use super::{palette::Rgb, query::rgb};
use std::ops::Range;

#[derive(Default)]
struct Replies {
    foreground: Option<Rgb>,
    background: Option<Rgb>,
    consumed: Vec<Range<usize>>,
}

impl Replies {
    fn colors(&self) -> Option<(Rgb, Rgb)> {
        Some((self.foreground?, self.background?))
    }
}

fn parse(bytes: &[u8]) -> Replies {
    let mut replies = Replies::default();
    let mut index = 0;
    while index < bytes.len() {
        let rest = &bytes[index..];
        let foreground = if rest.starts_with(b"\x1b]10;") {
            true
        } else if rest.starts_with(b"\x1b]11;") {
            false
        } else {
            index += 1;
            continue;
        };
        let start = index;
        index += 5;
        let value_start = index;
        while index < bytes.len() && bytes[index] != 7 && bytes[index] != 27 {
            index += 1;
        }
        let end = if bytes.get(index) == Some(&7) {
            index + 1
        } else if bytes.get(index..index + 2) == Some(b"\x1b\\") {
            index + 2
        } else {
            // A new escape can introduce the next valid reply; don't consume
            // unrelated or unfinished sequences just because they contain OSC.
            continue;
        };
        if let Some(color) = std::str::from_utf8(&bytes[value_start..index])
            .ok()
            .and_then(rgb)
        {
            if foreground {
                replies.foreground = Some(color);
            } else {
                replies.background = Some(color);
            }
            replies.consumed.push(start..end);
        }
        index = end;
    }
    replies
}

#[cfg(windows)]
mod console {
    use super::*;
    use std::{
        io,
        io::Write,
        thread,
        time::{Duration, Instant},
    };
    use windows_sys::Win32::{
        Foundation::{HANDLE, INVALID_HANDLE_VALUE},
        System::Console::{
            ENABLE_VIRTUAL_TERMINAL_INPUT, GetConsoleMode, GetNumberOfConsoleInputEvents,
            GetStdHandle, INPUT_RECORD, KEY_EVENT, ReadConsoleInputW, STD_INPUT_HANDLE,
            SetConsoleMode, WriteConsoleInputW,
        },
    };

    const MAX_RECORDS: usize = 8192;

    struct Input {
        handle: HANDLE,
        original_mode: Option<u32>,
        records: Vec<INPUT_RECORD>,
    }

    impl Input {
        fn open() -> io::Result<Self> {
            // Borrowed standard handle; never closed by this probe.
            let handle = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
            if handle.is_null() || handle == INVALID_HANDLE_VALUE {
                return Err(io::Error::other("Console input is unavailable"));
            }
            let mut mode = 0;
            // SAFETY: handle is borrowed, and mode points to writable storage.
            if unsafe { GetConsoleMode(handle, &mut mode) } == 0 {
                return Err(io::Error::last_os_error());
            }
            if unsafe { SetConsoleMode(handle, mode | ENABLE_VIRTUAL_TERMINAL_INPUT) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self {
                handle,
                original_mode: Some(mode),
                records: Vec::new(),
            })
        }

        fn read_available(&mut self) -> io::Result<()> {
            let mut available = 0;
            // No competing reader exists: this runs before EventStream::new().
            if unsafe { GetNumberOfConsoleInputEvents(self.handle, &mut available) } == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut batch = [INPUT_RECORD::default(); 128];
            let count = (available as usize)
                .min(batch.len())
                .min(MAX_RECORDS - self.records.len());
            if count == 0 {
                return Ok(());
            }
            let mut read = 0;
            // SAFETY: count fits batch, and only this probe consumes the queue.
            if unsafe {
                ReadConsoleInputW(self.handle, batch.as_mut_ptr(), count as u32, &mut read)
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            self.records.extend_from_slice(&batch[..read as usize]);
            Ok(())
        }

        fn replies(&self) -> (Replies, Vec<usize>) {
            let mut bytes = Vec::new();
            let mut indices = Vec::new();
            for (index, record) in self.records.iter().enumerate() {
                if record.EventType != KEY_EVENT as u16 {
                    continue;
                }
                // SAFETY: EventType identifies the active union member.
                let key = unsafe { record.Event.KeyEvent };
                let ch = unsafe { key.uChar.UnicodeChar };
                if key.bKeyDown != 0 {
                    // Non-ASCII input is a delimiter, never part of an OSC RGB
                    // value. Preserve the original UTF-16 record for replay.
                    for _ in 0..key.wRepeatCount.max(1) {
                        bytes.push(u8::try_from(ch).ok().filter(u8::is_ascii).unwrap_or(0xff));
                        indices.push(index);
                    }
                }
            }
            (parse(&bytes), indices)
        }

        fn consume(&mut self, replies: &Replies, indices: &[usize]) {
            let mut consumed = vec![false; self.records.len()];
            for range in &replies.consumed {
                for &index in &indices[range.clone()] {
                    consumed[index] = true;
                    // Synthetic replies normally contain key-down records
                    // only. If a matching key-up exists, remove that too.
                    if let Some(next) = self.records.get(index + 1)
                        && next.EventType == KEY_EVENT as u16
                    {
                        let key = unsafe { self.records[index].Event.KeyEvent };
                        let release = unsafe { next.Event.KeyEvent };
                        if release.bKeyDown == 0
                            && release.wVirtualKeyCode == key.wVirtualKeyCode
                            && unsafe { release.uChar.UnicodeChar == key.uChar.UnicodeChar }
                        {
                            consumed[index + 1] = true;
                        }
                    }
                }
            }
            let mut index = 0;
            self.records.retain(|_| {
                let keep = !consumed[index];
                index += 1;
                keep
            });
        }

        fn restore(&mut self) -> io::Result<()> {
            if let Some(mode) = self.original_mode {
                if unsafe { SetConsoleMode(self.handle, mode) } == 0 {
                    return Err(io::Error::last_os_error());
                }
                self.original_mode = None;
            }
            while !self.records.is_empty() {
                let mut written = 0;
                // Replay full native records, not reconstructed characters:
                // preserve shortcuts, repeats, surrogate pairs and mouse input.
                if unsafe {
                    WriteConsoleInputW(
                        self.handle,
                        self.records.as_ptr(),
                        self.records.len() as u32,
                        &mut written,
                    )
                } == 0
                {
                    return Err(io::Error::last_os_error());
                }
                if written == 0 {
                    return Err(io::ErrorKind::WriteZero.into());
                }
                self.records.drain(..written as usize);
            }
            Ok(())
        }
    }

    impl Drop for Input {
        fn drop(&mut self) {
            // Also restore/replay on a failed write/read or early return.
            let _ = self.restore();
        }
    }

    pub(crate) fn query() -> io::Result<Option<(Rgb, Rgb)>> {
        let mut input = match Input::open() {
            Ok(input) => input,
            // Unsupported/redirected input keeps the native console fallback.
            Err(_) => return Ok(None),
        };
        let deadline = Instant::now() + Duration::from_millis(180);
        {
            let mut out = std::io::stdout().lock();
            out.write_all(b"\x1b]10;?\x1b\\\x1b]11;?\x1b\\")?;
            out.flush()?;
        }
        loop {
            input.read_available()?;
            let (replies, _) = input.replies();
            let colors = replies.colors();
            if colors.is_some() || Instant::now() >= deadline || input.records.len() >= MAX_RECORDS
            {
                // Include already queued trailing typeahead before replaying:
                // WriteConsoleInput appends, so leaving a queued tail unread
                // would deterministically put it ahead of earlier input.
                while input.records.len() < MAX_RECORDS {
                    let before = input.records.len();
                    input.read_available()?;
                    if input.records.len() == before {
                        break;
                    }
                }
                let (replies, indices) = input.replies();
                let colors = replies.colors();
                input.consume(&replies, &indices);
                input.restore()?;
                return Ok(colors);
            }
            thread::sleep(Duration::from_millis(2));
        }
    }
}

#[cfg(windows)]
pub(super) use console::query;

#[cfg(test)]
mod tests {
    use super::*;

    fn remainder(bytes: &[u8], replies: &Replies) -> Vec<u8> {
        bytes
            .iter()
            .enumerate()
            .filter(|(i, _)| !replies.consumed.iter().any(|range| range.contains(i)))
            .map(|(_, byte)| *byte)
            .collect()
    }

    #[test]
    fn terminal_defaults_override_legacy_black_and_preserve_typeahead() {
        let bytes = b"before\x1b]10;rgb:cccc/cccc/cccc\x07between\x1b]11;rgb:1e/1e/1e\x1b\\after";
        let replies = parse(bytes);
        assert_eq!(replies.colors(), Some(([204; 3], [30; 3])));
        assert_eq!(remainder(bytes, &replies), b"beforebetweenafter");
    }

    #[test]
    fn incomplete_invalid_and_unrelated_escape_sequences_are_not_swallowed() {
        for bytes in [
            b"\x1b[A".as_slice(),
            b"\x1b]11;rgb:xx/00/00\x07",
            b"\x1b]11;rgb:1e/1e/1e",
            b"\x1b]0;title\x07",
        ] {
            let replies = parse(bytes);
            assert_eq!(replies.colors(), None);
            assert_eq!(remainder(bytes, &replies), bytes);
        }
    }

    #[test]
    fn subsequent_complete_reply_is_found_after_an_abandoned_reply() {
        let bytes = b"\x1b]11;incomplete\x1b]11;#1e1e1e\x07\x1b]10;#cccccc\x1b\\";
        let replies = parse(bytes);
        assert_eq!(replies.colors(), Some(([204; 3], [30; 3])));
        assert_eq!(remainder(bytes, &replies), b"\x1b]11;incomplete");
    }
}
