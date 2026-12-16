# AGENTS.md

## Project

Sparrow is a terminal-native AI coding assistant in Rust. It streams OpenAI-compatible Chat Completions and Responses through Rig to run sandboxed shell commands, call optional SearXNG web tools and MCP servers, manage durable compacted sessions, load Agent Skills/prompts, and isolate work in Git worktrees.

- Single Rust binary (Tokio): core engine, TUI (Ratatui + Crossterm), optional ACP v1 stdio adapter. Core operations/events are transport-independent; Axum is test-only.
- Rig Core/Agent 0.44.0 + rig-reqwest for model protocols; rmcp for MCP.
- `assets/` is embedded at build time—update it with its readers. `*.example.json` are manual examples; fixed test config lives in `tests/fixtures/`.

## Code & tests

- Keep changes focused; code and tests are the source of truth. Never edit `Cargo.lock` manually. Read [docs/testing.md](docs/testing.md) before changing tests.
- Organize by responsibility and module ownership: `foo.rs` + `foo/` (existing `foo/mod.rs` valid; no `mod.rs`-only leaf directory). Small tests stay inline under `#[cfg(test)]`, larger suites use `foo/tests.rs`, cross-module tests go under a parent `tests/`, and root `tests/` is integration-only. Don't split or move files just for counts; keep layout refactors separate from behavior changes.
- Test observable behavior at the lowest layer, deterministically; no trivial or implementation-detail tests. Every bug fix needs a regression test; deleting a test requires covered behavior or a retired contract. UI tests assert outcomes, not pixels.

## Prompt cache stability

- Keep system prompts/instructions byte-stable during an active run; put bounded runtime advisories at the request tail, never rewrite the saved prefix.
- Tool/MCP enable/disable is a catalog change: append an `addTool`/`removeTool`/`addMcpServer`/`removeMcpServer` tail notice (`catalog_delta` in `src/core/model.rs`); never fold the live catalog into the prompt.
- Verify the final wire request (Chat Completions and Responses), not just internal projection: prior content must stay unchanged and ordered, with additions only at the tail. Keep token accounting, compaction, and worker isolation correct.

## Checks

Run what is relevant and report actual results:

```bash
cargo check --all-targets --locked
cargo test --locked
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo build --release --locked
```
