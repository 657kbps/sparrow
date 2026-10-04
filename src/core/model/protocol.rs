//! Registry and request preparation; adapters do not execute tools or own sessions.
pub(super) use super::adapter::{ProtocolAdapter, StreamDecoder};
use super::{chat::ChatCompletions, responses::Responses, types::*};
use crate::core::config::Provider;
use anyhow::{Context, Result, ensure};
use std::{collections::BTreeMap, sync::Arc};

#[derive(Clone)]
pub struct ProtocolRegistry {
    adapters: BTreeMap<String, Arc<dyn ProtocolAdapter>>,
}
impl Default for ProtocolRegistry {
    fn default() -> Self {
        let mut registry = Self {
            adapters: BTreeMap::new(),
        };
        registry
            .register(Arc::new(ChatCompletions))
            .expect("Unique built-in protocol");
        registry
            .register(Arc::new(Responses))
            .expect("Unique built-in protocol");
        registry
    }
}
impl ProtocolRegistry {
    pub fn register(&mut self, protocol: Arc<dyn ProtocolAdapter>) -> Result<()> {
        ensure!(
            !self.adapters.contains_key(protocol.id()),
            "Protocol already registered"
        );
        self.adapters.insert(protocol.id().into(), protocol);
        Ok(())
    }
    pub fn get(&self, id: &str) -> Result<Arc<dyn ProtocolAdapter>> {
        self.adapters
            .get(id)
            .cloned()
            .context("Unsupported provider API")
    }
}
pub fn adapter(provider: &Provider) -> Result<Arc<dyn ProtocolAdapter>> {
    ProtocolRegistry::default().get(&provider.api)
}
pub fn source(provider: &Provider) -> String {
    adapter(provider)
        .expect("Validated provider API")
        .source(provider)
}
pub struct PreparedCall {
    pub endpoint: reqwest::Url,
    pub request: PreparedRequest,
    pub protocol: Arc<dyn ProtocolAdapter>,
}
pub fn prepare(provider: &Provider, request: &CompletionRequest) -> Result<PreparedCall> {
    prepare_with(&ProtocolRegistry::default(), provider, request)
}
pub fn prepare_with(
    registry: &ProtocolRegistry,
    provider: &Provider,
    request: &CompletionRequest,
) -> Result<PreparedCall> {
    let protocol = registry.get(&provider.api)?;
    let options = DecoderOptions {
        protocol: protocol.id().into(),
        model: request.model.clone(),
        source: protocol.source(provider),
        ..Default::default()
    };
    let prepared = protocol.prepare(request, &options)?;
    ensure!(
        prepared.protocol == protocol.id() && prepared.model == request.model,
        "Adapter request identity mismatch"
    );
    Ok(PreparedCall {
        endpoint: protocol.endpoint(provider)?,
        request: prepared,
        protocol,
    })
}
