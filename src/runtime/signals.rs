//! Subscribe before starting services: terminal hangup must run the same bounded
//! cleanup as a normal exit, not terminate before detached tool groups are killed.
use anyhow::Result;
use tokio::signal::unix::{Signal, SignalKind, signal};

pub(crate) struct ShutdownSignals {
    hangup: Signal,
    terminate: Signal,
    interrupt: Signal,
}

impl ShutdownSignals {
    pub(crate) fn new() -> Result<Self> {
        Ok(Self {
            hangup: signal(SignalKind::hangup())?,
            terminate: signal(SignalKind::terminate())?,
            interrupt: signal(SignalKind::interrupt())?,
        })
    }

    pub(crate) async fn recv(&mut self) {
        tokio::select! {
            _ = self.hangup.recv() => {},
            _ = self.terminate.recv() => {},
            _ = self.interrupt.recv() => {},
        }
    }
}
