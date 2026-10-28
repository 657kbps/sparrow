//! FIFO reservations are made synchronously while the session is locked. The
//! disk worker owns an immutable COW snapshot; callers await without that lock.
use anyhow::{Context, Result, bail};
use std::{
    collections::VecDeque,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

type Work = Pin<Box<dyn Future<Output = Result<()>> + Send>>;

struct Entry {
    work: Work,
    reply: oneshot::Sender<Result<()>>,
}

#[derive(Default)]
struct State {
    running: bool,
    pending: VecDeque<Entry>,
}

#[derive(Default)]
pub(super) struct Writer(Mutex<State>);

pub(crate) struct Checkpoint {
    receive: oneshot::Receiver<Result<()>>,
    shutdown: Option<CancellationToken>,
}

impl Checkpoint {
    pub(crate) async fn wait(self) -> Result<()> {
        match self.shutdown {
            Some(shutdown) => tokio::select! {
                biased;
                _ = shutdown.cancelled() => bail!("Session writer stopped for exit"),
                result = self.receive => result.context("Session writer stopped before acknowledging checkpoint")?,
            },
            None => self
                .receive
                .await
                .context("Session writer stopped before acknowledging checkpoint")?,
        }
    }
}

impl Writer {
    pub fn enqueue(
        self: &Arc<Self>,
        shutdown: Option<CancellationToken>,
        work: impl Future<Output = Result<()>> + Send + 'static,
    ) -> Checkpoint {
        let (reply, receive) = oneshot::channel();
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        state.pending.push_back(Entry {
            work: Box::pin(work),
            reply,
        });
        if !state.running {
            state.running = true;
            let writer = self.clone();
            tokio::spawn(async move {
                loop {
                    let entry = {
                        let mut state = writer.0.lock().unwrap_or_else(|e| e.into_inner());
                        match state.pending.pop_front() {
                            Some(entry) => entry,
                            None => {
                                state.running = false;
                                return;
                            }
                        }
                    };
                    use futures_util::FutureExt;
                    let result = std::panic::AssertUnwindSafe(entry.work)
                        .catch_unwind()
                        .await
                        .unwrap_or_else(|_| Err(anyhow::anyhow!("Session writer failed")));
                    let _ = entry.reply.send(result);
                }
            });
        }
        Checkpoint { receive, shutdown }
    }
}
