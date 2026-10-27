//! Paired terminal-mode cleanup shared by setup and the conversation UI.
use crossterm::{event::DisableBracketedPaste, execute};
use std::io::{self, Write};

pub(crate) fn disable_bracketed_paste(output: &mut impl Write) -> io::Result<()> {
    let result = execute!(output, DisableBracketedPaste);
    // In the pinned Windows backend the paired VT-input restoration hook runs
    // AFTER writing/flushing the ANSI disable sequence. A broken output stream
    // must not prevent restoring console input: raw-mode restoration preserves
    // the VT bit. Retry against an infallible sink to run that WinAPI hook even
    // on partial-enable/cleanup failures, while reporting the original error.
    // This is cleanup only; it cannot repair a disconnected terminal's state.
    #[cfg(windows)]
    if result.is_err() {
        let _ = execute!(io::sink(), DisableBracketedPaste);
    }
    result
}
