# AGENTS.md

## Project

Sparrow — a terminal-native AI coding assistant in Rust.

- Single binary: core engine, TUI (Ratatui + Crossterm), and optional ACP v1 stdio adapter (official agent-client-protocol SDK) run in one Tokio process. Core operations and events are transport-independent; TUI stays in-process. Axum is only a test dependency.
- Model protocols and agent decisions: Rig Core/Agent 0.44.0 with rig-reqwest; ChatGPT OAuth via Rig Authenticator. Sparrow retains product lifecycle and tool coordination. MCP via rmcp.
- Runtime assets in `assets/` (including the built-in model catalog and prompts) are embedded at build time; update them alongside the code that reads them. `config.example.json` and `models.example.json` are manual examples only, not runtime defaults. Fixed test configuration lives in `tests/fixtures/`.

## Conventions

- Keep changes focused. Code and tests are the source of truth.
- Unit tests live next to the code; integration tests go in `tests/`.
- Add or update tests for behavior changes.
- Do not edit `Cargo.lock` manually; let Cargo update it when dependencies change.

## File organization

- Organize files by responsibility and module ownership. Put related implementations and tests under their owning module; keep shared modules at the nearest common parent. Name modules for what they actually do.
- Prefer `foo.rs` as a module entry point and `foo/` for its child modules. Existing `foo/mod.rs` entry points are valid; do not move them solely to enforce a uniform spelling. Avoid creating a directory containing only `mod.rs` for a leaf module.
- A directory containing only a test file is valid: `foo.rs` plus `foo/tests.rs` keeps implementation and substantial tests separate. Do not add child modules or move the entry point just to increase the directory's file count.
- Keep small unit tests inline under `#[cfg(test)]`. Larger suites can use `#[cfg(test)] mod tests;` with `foo/tests.rs`, or `foo/tests/mod.rs` and focused child suites. Keep crate-internal tests that span modules in a suitable parent module's `tests/` directory; project-root `tests/` is for integration tests compiled separately from the application.
- Match physical file locations to Rust module ownership and prefer default module lookup. Use `#[path]` only for a concrete layout requirement, not to reach misplaced source or test files.
- Split implementation when responsibilities or dependencies justify it. Consider production code and test code separately when judging file size. File counts, line counts and directory symmetry alone are not reasons to split or move files.
- Keep layout refactors separate from behavior changes. Preserve existing work, test registration, conditional compilation, visibility and embedded asset/fixture targets; update imports and relative paths, then run checks relevant to the move, including affected platform module paths.

## Prompt cache stability

- Cache-prefix stability takes priority over where a runtime reminder appears. Keep system prompts/instructions byte-stable during an active agent run: do not prepend, append, rewrite or reorder them for collaboration state, task IDs, revisions, progress, timestamps or other dynamic runtime feedback.
- Put bounded, source-labelled runtime advisories at the request tail, after existing conversation inputs. Do not rewrite the saved conversation prefix, promote worker/tool content to system instructions, or rely on a stable `prompt_cache_key` to compensate for changed prefix content.
- Genuine user-requested instruction/configuration or workspace changes are explicit context boundaries, not a mechanism for injecting runtime notices. Preserve the existing prefix wherever the requested change does not require invalidation.
- Verify the final provider wire request, not just internal projection: reminders appearing/changing/disappearing must leave system instructions, tools, cache identity and all preceding conversation content unchanged and in order. If the SDK merges adjacent user messages or changes a single text part's JSON envelope, verify exact prior content-part preservation and tail-only addition; do not allow earlier content to be rewritten. Cover Chat Completions, Responses and Codex Responses when changing this path; keep token accounting, compaction and worker isolation correct.

## Checks

Run what is relevant to the change. Report results honestly.

```bash
cargo check --all-targets --locked
cargo test --locked
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo build --release --locked
```
