//! Keep Ratatui's destructor from reporting a failed cursor restore to stderr.
//! TerminalGuard owns mode/cursor restoration, including when the TTY is gone.
use std::io::{self, Write};

use ratatui::backend::CrosstermBackend;

pub(super) struct Terminal<W: Write> {
    pub(super) inner: ratatui::Terminal<CrosstermBackend<Output<W>>>,
}

impl<W: Write> Terminal<W> {
    pub(super) fn new(writer: W) -> io::Result<Self> {
        let backend = CrosstermBackend::new(Output(Some(writer)));
        Ok(Self {
            inner: ratatui::Terminal::new(backend)?,
        })
    }
}

impl<W: Write> Drop for Terminal<W> {
    fn drop(&mut self) {
        // Ratatui's Drop uses eprintln! if showing its hidden cursor fails. A
        // hung-up stderr would panic there, even while already unwinding.
        // Retire its writer before field destruction; the guard restores the
        // real terminal separately with best-effort I/O.
        *self.inner.backend_mut() = CrosstermBackend::new(Output(None));
    }
}

pub(super) struct Output<W>(Option<W>);

impl<W: Write> Write for Output<W> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        match &mut self.0 {
            Some(writer) => writer.write(buffer),
            None => Ok(buffer.len()),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match &mut self.0 {
            Some(writer) => writer.flush(),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{TerminalOptions, Viewport, layout::Rect};
    use std::{cell::Cell, rc::Rc};

    #[derive(Clone, Default)]
    struct Writer {
        broken: Rc<Cell<bool>>,
        calls: Rc<Cell<usize>>,
    }

    impl Writer {
        fn attempt(&self) -> io::Result<()> {
            self.calls.set(self.calls.get() + 1);
            if self.broken.get() {
                Err(io::ErrorKind::BrokenPipe.into())
            } else {
                Ok(())
            }
        }
    }

    impl Write for Writer {
        fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
            self.attempt()?;
            Ok(buffer.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            self.attempt()
        }
    }

    fn terminal(writer: Writer) -> Terminal<Writer> {
        let backend = CrosstermBackend::new(Output(Some(writer)));
        Terminal {
            inner: ratatui::Terminal::with_options(
                backend,
                TerminalOptions {
                    viewport: Viewport::Fixed(Rect::new(0, 0, 80, 24)),
                },
            )
            .unwrap(),
        }
    }

    #[test]
    fn active_output_propagates_write_and_flush_errors() {
        let writer = Writer::default();
        writer.broken.set(true);
        let mut output = Output(Some(writer.clone()));
        assert_eq!(
            output.write_all(b"frame").unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
        assert_eq!(
            output.flush().unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
        assert_eq!(writer.calls.get(), 2);
    }

    #[test]
    fn dropping_a_hidden_cursor_terminal_does_not_write_after_hangup() {
        let writer = Writer::default();
        let mut terminal = terminal(writer.clone());
        terminal.inner.hide_cursor().unwrap();
        writer.broken.set(true);
        assert!(terminal.inner.backend_mut().write_all(b"frame").is_err());
        let calls = writer.calls.get();
        drop(terminal);
        assert_eq!(writer.calls.get(), calls);
    }

    #[test]
    fn unwinding_with_a_hidden_cursor_does_not_write_after_hangup() {
        let writer = Writer::default();
        let calls_before_unwind = Cell::new(0);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut terminal = terminal(writer.clone());
            terminal.inner.hide_cursor().unwrap();
            writer.broken.set(true);
            calls_before_unwind.set(writer.calls.get());
            panic!("simulate a render panic after terminal hangup");
        }));
        assert!(result.is_err());
        assert_eq!(writer.calls.get(), calls_before_unwind.get());
    }
}
