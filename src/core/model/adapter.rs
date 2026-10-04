use super::types::*;
use crate::core::config::{Compat, Provider, credential};
use anyhow::{Result, ensure};
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// Implement one adapter and add it to ProtocolRegistry to extend protocols. Agent execution,
/// permissions, persistence and the HTTP/SSE transport use the same contract.
pub trait ProtocolAdapter: Send + Sync {
    fn id(&self) -> &'static str;
    fn capabilities(&self, compat: &Compat) -> Capabilities;
    fn endpoint(&self, provider: &Provider) -> Result<reqwest::Url>;
    fn prepare(
        &self,
        request: &CompletionRequest,
        options: &DecoderOptions,
    ) -> Result<PreparedRequest>;
    fn decoder(&self, options: DecoderOptions) -> Box<dyn StreamDecoder>;
    fn headers(&self, provider: &Provider) -> Result<HeaderMap> {
        let mut headers = HeaderMap::new();
        if let Some(key) = credential(provider.api_key.as_deref())? {
            let mut value = HeaderValue::from_str(&format!("Bearer {key}"))
                .map_err(|_| anyhow::anyhow!("Invalid API authorization header"))?;
            value.set_sensitive(true);
            headers.insert(AUTHORIZATION, value);
        }
        Ok(headers)
    }
    fn source(&self, provider: &Provider) -> String {
        // Loading/estimating a session is allowed before its credential is available.
        // Include the resolved value when available so rotating an environment token
        // cannot replay another account's continuation state.
        let resolved = credential(provider.api_key.as_deref()).ok().flatten();
        let identity =
            serde_json::to_vec(&(self.id(), &provider.base_url, &provider.api_key, resolved))
                .expect("serializable source identity");
        format!("{:x}", Sha256::digest(identity))
    }
}
pub trait StreamDecoder: Send {
    fn decode(&mut self, payload: Value) -> Result<Vec<StreamEvent>>;
    /// Called after [DONE] or clean EOF; incomplete output is an error, not success.
    fn finish(&mut self) -> Result<()>;
    fn response(&mut self, payload: Value) -> Result<Vec<StreamEvent>>;
    // Chat decodes trailing usage; Responses only drains HTTP after its terminal event.
    fn terminal(&self) -> bool {
        false
    }
}
pub fn endpoint(base: &str, suffix: &str) -> Result<reqwest::Url> {
    let mut url = reqwest::Url::parse(base).map_err(|_| anyhow::anyhow!("Invalid provider URL"))?;
    ensure!(
        matches!(url.scheme(), "http" | "https"),
        "Invalid provider URL scheme"
    );
    let root = url.path().trim_end_matches('/');
    let path = if root.ends_with(suffix) {
        root.into()
    } else {
        format!("{root}{suffix}")
    };
    url.set_path(&path);
    url.set_fragment(None);
    Ok(url)
}
