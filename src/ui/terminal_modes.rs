//! Paired terminal-mode cleanup shared by setup and the conversation UI.
use crossterm::{event::DisableBracketedPaste, execute};
use std::io::{self, Write};

pub(crate) fn disable_bracketed_paste(output: &mut impl Write) -> io::Result<()> {
    let result = execute!(output, DisableBracketedPaste);
    result
}
