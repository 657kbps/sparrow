//! The permission system: one flat rule list, one evaluation, and one
//! fail-closed gate pipeline over tool, path, and bash surfaces.
//!
//! The design mirrors pi-permission-system, the permission extension shipped
//! as `packages/pi-permission-system` of <https://github.com/gotgenes/pi-packages>:
//! every config entry, session approval, and synthesized default normalizes
//! into a `Rule`, a decision is the last matching rule, and a bare `path` /
//! `external_directory` query folds over its two directions most-restrictive.
//!
//! Each module below names the file it mirrors, always relative to that
//! package's `src/` directory.

pub mod bash;
mod intent;
mod normalize;
mod path;
mod rule;
mod surfaces;

pub use intent::Policy;
pub use normalize::validate;
pub use path::{canonical, resolve};
pub use rule::{Check, Rule, Ruleset, State};
