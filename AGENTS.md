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

## Checks

Run what is relevant to the change. Report results honestly.

```bash
cargo check --all-targets --locked
cargo test --locked
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo build --release --locked
```
