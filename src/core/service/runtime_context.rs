//! Runtime context producers synchronize side-channel notices into the session
//! at boundaries where appending cannot split an assistant tool-call group.
use super::*;
use crate::core::RuntimeContextUpdate;
use anyhow::Context;

impl Active {
    /// Collect every producer update before mutating the session. Session state
    /// sources are built by `SessionPermissions::runtime_context_updates`; one-shot
    /// producers may be added or drained here.
    fn runtime_context_updates(&mut self) -> Vec<RuntimeContextUpdate> {
        // Future one-shot producers may append here; give each occurrence a
        // unique value so state deduplication does not hide it.
        self.permissions.runtime_context_updates(&self.session)
    }

    pub(super) fn sync_runtime_context(&mut self) -> bool {
        let before = self.session.runtime_context.clone();
        for update in self.runtime_context_updates() {
            self.session.sync_runtime_context(update);
        }
        self.session.runtime_context != before
    }
}

impl Service {
    pub(super) async fn sync_runtime_context(&self) -> Result<()> {
        let mut data = self.shared.data.lock().await;
        let active = data.as_mut().context("Agent unavailable")?;
        if active.sync_runtime_context() {
            self.changed();
        }
        Ok(())
    }
}
