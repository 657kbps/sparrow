# AGENTS.md

## Project Overview

Sparrow is a terminal-oriented AI coding assistant implemented as one native Rust project under `src/`.

- Core and terminal interface run in one process using Tokio, Ratatui, and Crossterm.
- Model calls use reqwest with OpenAI-compatible Chat Completions or standard OpenAI Responses, reusing async-openai protocol types; optional HTTP JSON-RPC uses Axum, and MCP uses rmcp.
- Build, dependency management, tests, formatting, and linting use Cargo and the Rust toolchain.

## Document Scope

- This file covers the project overview and development guidelines, not specific functions, business logic, interface behavior, or implementation progress.
- There is no `docs/` directory: keep this file as the only project document.
- Place example config templates in `assets/` (`config.example.json`, `models.example.json`). They are embedded into the binary at build time, so update them together with the code that reads them. Code and tests are the source of truth for implementation details.

## Change Guidelines

- Keep changes focused on the current task. Do not rewrite unrelated code or configuration.
- Update `Cargo.lock` when changing dependencies. Do not edit the lockfile manually.
- Do not commit generated artifacts such as `target/` or `dist/`.

## Testing and Validation Guidelines

- Add or update tests for behavior changes, covering normal cases, errors, and relevant edge cases.
- Keep unit tests alongside the related Rust code; place executable-level integration tests in `tests/`.
- Run checks appropriate to the scope of the changes. Documentation-only changes do not require a build.
- Report check results and any checks not run honestly. Do not claim that checks passed if they were not executed.
- Prefer installed tools over downloading different versions on demand.

```bash
cargo check --all-targets --locked
cargo test --locked
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo build --release --locked
```
