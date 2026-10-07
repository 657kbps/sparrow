//! Job control is coordinated by the UI task, never by doing terminal I/O in
//! a signal handler. Non-Unix platforms retain their existing key behavior.
use anyhow::Result;
use crossterm::event::Event;

pub(super) struct JobControl {
    #[cfg(unix)]
    stop: tokio::signal::unix::Signal,
    #[cfg(unix)]
    tty: std::fs::File,
}

impl JobControl {
    pub fn new() -> Result<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            use tokio::signal::unix::{SignalKind, signal};
            Ok(Self {
                tty: std::fs::OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NOCTTY | libc::O_CLOEXEC)
                    .open("/dev/tty")?,
                stop: signal(SignalKind::from_raw(libc::SIGTSTP))?,
            })
        }
        #[cfg(not(unix))]
        Ok(Self {})
    }

    pub async fn requested(&mut self) {
        #[cfg(unix)]
        if self.stop.recv().await.is_some() {
            return;
        }
        std::future::pending::<()>().await;
    }

    pub async fn suspend(&self) -> Result<()> {
        #[cfg(unix)]
        {
            use std::{os::fd::AsRawFd, time::Duration};
            // SAFETY: raise targets this thread, so it cannot return before
            // SIGCONT (kill(getpid(), ...) could be delivered to another thread
            // while this one starts re-enabling modes). SIGSTOP stops all threads
            // and cannot be swallowed by our SIGTSTP subscription. Detached tool
            // sessions are not signalled.
            if unsafe { libc::raise(libc::SIGSTOP) } != 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            loop {
                // SAFETY: read-only queries on our owned controlling-terminal FD.
                let foreground = unsafe { libc::tcgetpgrp(self.tty.as_raw_fd()) };
                if foreground == -1 {
                    return Err(std::io::Error::last_os_error().into());
                }
                if foreground == unsafe { libc::getpgrp() } {
                    break;
                }
                // A background SIGCONT must not turn raw mode back on or read
                // the shell's input. Do not steal foreground ownership from it.
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        Ok(())
    }
}

pub(super) fn is_suspend_key(event: &Event) -> bool {
    #[cfg(unix)]
    {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        matches!(
            event,
            Event::Key(KeyEvent {
                code: KeyCode::Char('z'),
                modifiers: KeyModifiers::CONTROL,
                ..
            })
        )
    }
    #[cfg(not(unix))]
    {
        let _ = event;
        false
    }
}
