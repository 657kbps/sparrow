//! Persistent JSON-schema tool declarations, independent of provider wire types.
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum Target {
    Builtin,
    Mcp {
        server: String,
        tool: String,
        source: String,
    },
}
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Declaration {
    pub name: String,
    pub description: String,
    pub parameters: Value,
    pub target: Target,
}
