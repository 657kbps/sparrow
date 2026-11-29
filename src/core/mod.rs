pub(crate) mod auth;
mod compaction;
pub(crate) mod config;
mod context;
mod events;
mod file_identity;
pub(crate) use events::{CompactionState, Event};

/// Lowercase hexadecimal SHA-256 digest used for stable short identities.
pub(crate) fn digest_hex(bytes: impl AsRef<[u8]>) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(bytes.as_ref()))
}
mod images;
pub(crate) mod mcp;
pub(crate) mod model;
pub(crate) mod model_catalog;
mod model_scope;
mod operation;
mod paths;
mod permissions;
mod process;
pub(crate) mod prompts;
pub(crate) mod provider_registry;
pub(crate) mod registry;
pub(crate) mod sandbox;
mod service;
pub(crate) mod session;
mod settings;
pub(crate) mod skills;
#[cfg(test)]
pub(crate) mod test_support;
#[cfg(test)]
mod tests;
mod title;
pub(crate) mod tools;
mod web;
mod worktree;
pub(crate) use context::{
    RUNTIME_CONTEXT_PREFIX, RuntimeContextNotice, RuntimeContextSource, RuntimeContextUpdate,
    runtime_notice,
};
pub(crate) use operation::{Operation, Prompt};
pub(crate) use permissions::{
    PermissionDecision, PermissionKind, PermissionMode, PermissionPrompt, PermissionRequest,
};
pub(crate) use service::{JobState, Response, Service, Transcript, TurnOutcome};
pub(crate) use settings::{InvalidSetting, SessionSettings};
