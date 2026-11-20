//! Runtime context producers synchronize side-channel notices into the session
//! at boundaries where appending cannot split an assistant tool-call group.
use super::*;
use crate::core::RuntimeContextUpdate;
use anyhow::Context;

impl Active {
    /// Collect every producer update before mutating the session. New runtime
    /// context sources belong here so callers do not need to know which
    /// sources exist.
    fn runtime_context_updates(&mut self) -> Vec<RuntimeContextUpdate> {
        let updates = vec![self.permissions.runtime_context_update(&self.session)];
        // Future producers may add or drain one-shot updates here; give each
        // occurrence a unique value so state deduplication does not hide it.
        updates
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
