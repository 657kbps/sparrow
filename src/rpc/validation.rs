use crate::{
    core::{Response, Service},
    protocol::PROTOCOL_VERSION,
};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Debug, serde::Serialize)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
}
impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for RpcError {}
impl RpcError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Initialize {
    protocol_version: u32,
    #[serde(default)]
    resume: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Prompt {
    text: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Resume {
    id: String,
}
/// Rewinds to before one user message. The index counts user messages only
/// (`agent.state` items with kind `user`), so notice drift cannot move it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rewind {
    index: usize,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Server {
    server: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Enabled {
    server: String,
    enabled: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Permission {
    id: String,
    decision: String,
    #[serde(default)]
    reason: Option<String>,
}
fn parse<T: serde::de::DeserializeOwned>(params: &Value) -> Result<T, RpcError> {
    serde_json::from_value(params.clone())
        .map_err(|_| RpcError::new(-32602, "Invalid params: missing, unknown, or invalid field"))
}
fn require(valid: bool) -> Result<(), RpcError> {
    if valid {
        Ok(())
    } else {
        Err(RpcError::new(-32602, "Invalid params"))
    }
}
pub fn validate(method: &str, params: Option<Value>) -> Result<Value, RpcError> {
    let params = params.unwrap_or_else(|| json!({}));
    match method {
        "agent.initialize" => {
            let p: Initialize = parse(&params)?;
            require(p.protocol_version == PROTOCOL_VERSION)?;
            let _ = p.resume;
        }
        "agent.prompt" | "agent.steer" => {
            let p: Prompt = parse(&params)?;
            require(!p.text.trim().is_empty() && p.text.encode_utf16().count() <= 1_000_000)?;
        }
        "session.resume" | "session.delete" => {
            let p: Resume = parse(&params)?;
            require(uuid::Uuid::parse_str(&p.id).is_ok())?;
        }
        "mcp.discover" => {
            let p: Server = parse(&params)?;
            require(!p.server.is_empty())?;
        }
        "mcp.setEnabled" => {
            let p: Enabled = parse(&params)?;
            require(!p.server.is_empty())?;
            let _ = p.enabled;
        }
        "permission.respond" => {
            let p: Permission = parse(&params)?;
            require(
                uuid::Uuid::parse_str(&p.id).is_ok()
                    && ["allow_once", "allow_session", "deny"].contains(&p.decision.as_str()),
            )?;
            if let Some(reason) = p.reason {
                require(
                    p.decision == "deny"
                        && (1..=4000).contains(&reason.trim().encode_utf16().count()),
                )?;
            }
            require(params.get("reason").is_none_or(Value::is_string))?;
        }
        "agent.rewind" => {
            let p: Rewind = parse(&params)?;
            let _ = p.index;
        }
        "agent.state" | "agent.cancel" | "agent.compact" | "agent.reload" | "session.new"
        | "session.list" | "model.cycle" | "thinking.cycle" => {
            require(params.as_object().is_some_and(|o| o.is_empty()))?
        }
        _ => return Err(RpcError::new(-32601, "Method not found")),
    }
    Ok(params)
}
pub async fn dispatch(
    service: &Service,
    method: &str,
    params: Option<Value>,
) -> Result<Response, RpcError> {
    let params = validate(method, params)?;
    service.call(method, params).await.map_err(|error| {
        let message = crate::logging::redact(&error.to_string());
        crate::logging::log(
            crate::logging::Level::Warn,
            "Core operation rejected",
            json!({"method":method,"error":message}),
        );
        RpcError::new(-32000, message)
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_invalid_and_unknown_fields() {
        for (method, params) in [
            ("agent.initialize", json!({"protocolVersion":4})),
            (
                "agent.initialize",
                json!({"protocolVersion":5,"cwd":"/tmp"}),
            ),
            ("agent.state", json!({"extra":true})),
            ("agent.state", Value::Null),
            ("agent.compact", Value::Null),
            ("agent.reload", Value::Null),
            ("agent.reload", json!({"force":true})),
            ("agent.compact", json!({"force":true})),
            ("session.resume", json!({"id":"../file"})),
            ("session.delete", json!({"id":"../file"})),
            ("session.delete", json!({})),
            ("agent.prompt", json!({"text":" "})),
            ("agent.steer", json!({"text":" "})),
            ("agent.steer", json!({"text":"next", "extra":true})),
            ("agent.steer", json!({})),
            ("agent.steer", json!({"text":123})),
            (
                "permission.respond",
                json!({"id":uuid::Uuid::new_v4().to_string(),"decision":"allow_once","reason":"because"}),
            ),
        ] {
            assert_eq!(validate(method, Some(params)).unwrap_err().code, -32602);
        }
        assert!(validate("agent.steer", Some(json!({"text":"next"}))).is_ok());
        assert!(
            validate(
                "session.delete",
                Some(json!({"id": uuid::Uuid::new_v4().to_string()}))
            )
            .is_ok()
        );
        assert!(validate("agent.state", None).is_ok());
        assert!(validate("agent.compact", None).is_ok());
        assert!(validate("agent.reload", None).is_ok());
        assert!(validate("agent.reload", Some(json!({}))).is_ok());
        assert!(validate("agent.compact", Some(json!({}))).is_ok());
        assert_eq!(validate("missing", None).unwrap_err().code, -32601);
    }
}
