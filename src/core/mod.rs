pub(crate) mod auth;
mod compaction;
pub(crate) mod config;
mod context;
mod events;
pub(crate) use events::Event;
mod images;
pub(crate) mod mcp;
pub(crate) mod model;
pub(crate) mod model_catalog;
mod model_scope;
mod operation;
pub(crate) mod permissions;
mod process;
pub(crate) mod prompts;
pub(crate) mod registry;
mod service;
pub(crate) mod session;
mod settings;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod tests;
mod title;
pub(crate) mod tools;
mod worktree;
pub(crate) use operation::Operation;
pub(crate) use service::{Response, Service};
pub(crate) use settings::{InvalidSetting, SessionSettings};
