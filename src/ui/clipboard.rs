use base64::{Engine, engine::general_purpose::STANDARD};
use std::io::{self, Write};

/// OSC 52 works locally and over SSH without a desktop clipboard process.
pub fn copy(text: &str) -> io::Result<()> {
    if text.len() > 1_048_576 {
        return Err(io::Error::other(
            "Selection exceeds the clipboard size limit",
        ));
    }
    let sequence = format!("\x1b]52;c;{}\x07", STANDARD.encode(text));
    let sequence = if std::env::var_os("TMUX").is_some() {
        format!("\x1bPtmux;{}\x1b\\", sequence.replace('\x1b', "\x1b\x1b"))
    } else {
        sequence
    };
    let mut output = io::stdout().lock();
    output.write_all(sequence.as_bytes())?;
    output.flush()
}
