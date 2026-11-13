pub(crate) mod auth;
mod compaction;
pub(crate) mod config;
mod context;
mod file_identity;
mod images;
pub(crate) mod mcp;
pub(crate) mod model;
pub(crate) mod model_catalog;
mod model_scope;
mod operation;
mod paths;
mod process;
pub(crate) mod prompts;
pub(crate) mod provider_registry;
pub(crate) mod registry;
mod service;
pub(crate) mod session;
pub(crate) mod skills;
#[cfg(test)]
pub(crate) mod test_support;
#[cfg(test)]
mod tests;
mod title;
pub(crate) mod tools;
mod web;
mod worktree;
pub(crate) use operation::Operation;
pub(crate) use service::{Response, Service};
