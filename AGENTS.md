# AGENTS.md

## Project Overview

Sparrow is a terminal-oriented AI coding assistant with a TypeScript core service and a separate Rust terminal interface.

- Core service: runs on Node.js, with `@earendil-works/pi-ai` selected for model calls and Hono and `json-rpc-2.0` for communication.
- Terminal interface: built with Rust, using Ratatui, Crossterm, and Tokio.
- Tooling: pnpm, tsx, and Biome for TypeScript; Cargo for Rust.

## Document Scope

- This file covers the project overview and development guidelines, not specific functions, business logic, interface behavior, or implementation progress.
- Place business descriptions and design documents in `docs/`. Code and tests are the source of truth for implementation details.

## Change Guidelines

- Keep changes focused on the current task. Do not rewrite unrelated code or configuration.
- Update the corresponding lockfile when changing dependencies. Do not edit lockfiles manually.
- Do not commit generated artifacts such as `node_modules/` or `target/`.

## TypeScript Nullability Guidelines

- `undefined` means not defined or not provided, such as optional parameters, omitted CLI arguments, or missing object properties.
- `null` represents an explicitly empty value. When a variable or state we define needs to represent "currently empty," initialize it with `null` and declare its type with `| null`. Do not use `undefined` for empty state.
- Preserve this semantic distinction. Do not convert omitted parameters from `undefined` to `null` merely for consistency.

## Testing and Validation Guidelines

- Use the pnpm version specified in `package.json`.
- Use the built-in Node.js test framework for TypeScript tests. Name test files `*.test.ts` and place them alongside the related code.
- Add or update tests for behavior changes, covering normal cases, errors, and relevant edge cases.
- Run checks appropriate to the scope of the changes. Documentation-only changes do not require a build.
- Report check results and any checks not run honestly. Do not claim that checks passed if they were not executed.
- Prefer project-installed tools over downloading different versions on demand.

```bash
# TypeScript type checking, tests, and formatting checks
pnpm exec tsc --noEmit
pnpm run test:core
pnpm run biome:check

# Rust build checks, tests, and formatting checks
cargo check
cargo test
cargo fmt --check
```
