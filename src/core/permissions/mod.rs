//! The permission system: one flat rule list, one evaluation, and one
//! fail-closed gate pipeline over tool, path, and bash surfaces.
//!
//! Every config entry, session approval, and synthesized default normalizes
//! into a `Rule`. The last matching rule decides, and a bare `path` /
//! `external` query folds over its two directions most-restrictive.

pub mod bash;
#[cfg(test)]
mod directory_test;
mod intent;
mod normalize;
mod path;
pub mod pwsh;
mod rule;
mod surfaces;

pub use intent::Policy;
pub use normalize::validate;
pub use path::{canonical, resolve};
pub use rule::{Check, Rule, Ruleset, State};
