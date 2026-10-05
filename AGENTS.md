# AGENTS.md

## Project

Sparrow — a terminal-native AI coding assistant in Rust.

- Single binary: core engine, TUI (Ratatui + Crossterm), and optional JSON-RPC server (Axum) run in one Tokio process.
- Model protocols: OpenAI Chat Completions and OpenAI Responses via reqwest, with async-openai types. MCP via rmcp.
- Config templates in `assets/` are embedded at build time; update them alongside the code that reads them.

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
