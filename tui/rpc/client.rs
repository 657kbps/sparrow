use std::time::{Duration, Instant};

use crate::logging::{self, Level, log};
use anyhow::{Context, Result, bail};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

/// Only the JSON-RPC envelope and authenticated HTTP transport live here.
pub(super) struct RpcClient {
    client: reqwest::Client,
    endpoint: String,
    token: String,
    next_id: u64,
}

impl RpcClient {
    pub(super) fn new(token: String) -> Result<Self> {
        logging::register_secret(&token);
        Ok(Self {
            client: reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(15))
                .build()?,
            endpoint: String::new(),
            token,
            next_id: 0,
        })
    }

    pub(super) fn set_port(&mut self, port: u16) {
        self.endpoint = format!("http://127.0.0.1:{port}/rpc");
    }

    pub(super) async fn call<T: DeserializeOwned>(
        &mut self,
        method: &str,
        params: Value,
    ) -> Result<T> {
        self.next_id += 1;
        let started = Instant::now();
        let result = self.request(method, params, self.next_id).await;
        log(
            Level::Debug,
            "RPC request completed",
            json!({"method": method, "durationMs": started.elapsed().as_millis(), "success": result.is_ok()}),
        );
        result
    }

    async fn request<T: DeserializeOwned>(
        &self,
        method: &str,
        params: Value,
        id: u64,
    ) -> Result<T> {
        let response: Value = self
            .client
            .post(&self.endpoint)
            .bearer_auth(&self.token)
            .json(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Self::decode(response, id)
    }

    fn decode<T: DeserializeOwned>(response: Value, id: u64) -> Result<T> {
        if response["jsonrpc"] != "2.0" || response["id"] != id {
            bail!("Invalid RPC response envelope");
        }
        match (response.get("result"), response.get("error")) {
            (Some(result), None) => {
                serde_json::from_value(result.clone()).context("Invalid RPC result")
            }
            (None, Some(error)) => bail!(
                "{}",
                error["message"].as_str().unwrap_or("RPC request failed")
            ),
            _ => bail!("RPC response must contain exactly one of result or error"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_envelope_and_allows_null_results() {
        let result: Option<String> =
            RpcClient::decode(json!({"jsonrpc": "2.0", "id": 1, "result": null}), 1).unwrap();
        assert!(result.is_none());
        for response in [
            json!({"jsonrpc": "1.0", "id": 1, "result": true}),
            json!({"jsonrpc": "2.0", "id": 2, "result": true}),
            json!({"jsonrpc": "2.0", "id": 1}),
            json!({"jsonrpc": "2.0", "id": 1, "result": true, "error": {"message": "failed"}}),
        ] {
            assert!(RpcClient::decode::<Value>(response, 1).is_err());
        }
        assert!(
            RpcClient::decode::<u64>(
                json!({"jsonrpc": "2.0", "id": 1, "result": "wrong type"}),
                1
            )
            .is_err()
        );
        let error = RpcClient::decode::<Value>(
            json!({"jsonrpc": "2.0", "id": 1, "error": {"code": -32000, "message": "failed"}}),
            1,
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "failed");
    }
}
