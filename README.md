# Sparrow

Sparrow is a terminal-native AI coding assistant written in pure Rust. It runs the core engine, Ratatui terminal interface, and optional ACP v1 stdio adapter in a single Tokio process, streaming OpenAI-compatible and Anthropic Messages model calls to inspect code, run shell commands, and manage projects.

![Sparrow Terminal UI](docs/assets/tui-preview.png)

## Features

- **Terminal-native TUI** — Built on Ratatui + Crossterm with adaptive terminal-relative theming, Markdown rendering, syntax highlighting, and mouse selection.
- **Multi-model, multi-protocol** — Supports OpenAI Chat Completions, OpenAI Responses, and Anthropic Messages via Rig Core 0.44.0.
- **Built-in tools** — Shell execution (`bash`), optional web search/fetch (`web_search`, `web_fetch`, SearXNG or Tavily), and MCP discovery/calls (`mcp`).
- **Write sandbox** — Shell commands are confined to the workspace, its Git metadata, `/tmp`, and `sandbox.writableRoots`; outside writes fail unless the model requests one-call escalation and you approve it (`Ctrl+Y` / `/full-access` toggles session full access). Hard confinement on Linux (Landlock) and macOS (Seatbelt).
- **Sessions & compaction** — Durable JSONL/WAL session storage (`--resume`) and local context compaction with bounded recent tails.
- **Skills, prompts & worktrees** — Progressive-disclosure [Agent Skills](https://agentskills.io/specification), Markdown slash prompts, and `/worktree` Git isolation.
- **ACP v1 integration** — Headless `--acp` stdio server with multimodal prompts, permission requests, and live model/thinking/mode configuration.

## Quick Start

### Requirements

- **Rust ≥ 1.99** (2024 edition)
- **C toolchain** (`cc` / `gcc` / `clang` and `make`) — required to build `syntect`'s `default-onig` (`onig_sys`) dependency
- **OS**: Linux or macOS terminal (including WSL)
  - Linux shell sandboxing requires **kernel 6.2+** (Landlock ABI v3)
  - macOS shell sandboxing uses Seatbelt (`sandbox_init`)
- **Bash** on `PATH`
- **Git** on `PATH` for Git/worktree features

### Build & Install

```bash
cargo build --release --locked
```

The binary is output to `target/release/sparrow`. To install on `PATH`:

```bash
cargo install --path . --locked
```

Always keep `--locked` when building or installing so Cargo uses the pinned dependency versions in `Cargo.lock` (notably `rig-*`, `rmcp`, and native TLS/C dependencies).

### First-Run Setup

Run `sparrow` in a project directory. When `~/.config/sparrow/models.json` is absent, an interactive two-step setup wizard configures a provider preset or custom OpenAI/Anthropic endpoint, discovers available models, and saves `~/.config/sparrow/config.json` and `models.json`.

- **API keys**: Prefer `$ENV_VAR` or `${ENV_VAR}` references over literal secrets in `models.json`.
- **Headless ACP**: Complete interactive setup or create `models.json` before running `sparrow --acp`.

## Usage

```bash
# Launch the terminal UI (new session by default)
sparrow

# Resume the latest session for the current directory
sparrow --resume

# Resume a specific session
sparrow --resume <session-id>

# Serve Agent Client Protocol v1 over stdin/stdout
sparrow --acp

# Print read-only statistics for a saved session snapshot
sparrow inspect /path/to/session.jsonl
```

On exit, Sparrow prints `Resume this session with: sparrow --resume <session-id>` for sessions with at least one user message.

### Keyboard Shortcuts

| Key | Action |
| --- | --- |
| `Enter` | Send message / queue while busy |
| `Alt+Enter` | Cancel current task and steer immediately |
| `Ctrl+O` | Queued messages picker |
| `Ctrl+↓` / `Ctrl+↑` | Restore last queued draft / steer first queued message |
| `Shift+Enter` / `Ctrl+J` | Insert newline |
| `Ctrl+V` / `Ctrl+C` | Paste text or image / copy and clear input |
| `↑` / `↓` | Input history |
| `Ctrl+P` / `Shift+Tab` | Switch model / cycle thinking level |
| `Ctrl+R` / `` Ctrl+` `` | Session list / MCP servers panel |
| `Ctrl+Y` | Toggle session full access |
| `Esc` / `Esc Esc` | Close popup or cancel turn / rewind conversation |
| `PageUp` / `PageDown` | Scroll messages |
| `Alt+↓` / `Alt+↑` | Jump to bottom / previous message |
| `Ctrl+D` | Press twice within 1 second to exit |

### Slash Commands

| Command | Description |
| --- | --- |
| `/help` | Show keyboard shortcut help |
| `/rewind` | Rewind conversation to an earlier user message |
| `/compact` | Compact current conversation context |
| `/copy` | Copy last completed agent reply |
| `/new` / `/resume` | Start a new session / switch sessions |
| `/reload` | Reload configuration, prompts, skills, and MCP servers |
| `/mcp` | Open the MCP servers panel |
| `/queued` | Open queued messages picker |
| `/worktree` | Create and switch to an isolated Git worktree |
| `/full-access` | Disable write sandbox for the current session |
| `/skill:name` | Load a skill's instructions into the next prompt |

## Documentation

- [Configuration & Theming](docs/configuration.md) — setup wizard, `config.json`, `models.json`, `enabledModels`, `theme.json`, compaction & retry controls
- [Terminal UI & CLI](docs/tui.md) — title/OSC 777 notifications, queued input, selection copy, exit semantics
- [Built-in Tools & Skills](docs/tools.md) — `bash`, SearXNG/Tavily `web_search`/`web_fetch`, MCP `mcp`, Agent Skills, `sparrow inspect`
- [MCP Servers](docs/mcp.md) — `mcp.json`, ranked tool search, OAuth PKCE/DCR login, `.sparrow/mcp.json` project overrides
- [Write Sandbox & Approvals](docs/sandbox.md) — permission modes, Linux Landlock & macOS Seatbelt enforcement, writable roots
- [Context Compaction](docs/compaction.md) — token budgeting, summary requests, checkpoints
- [Session Storage](docs/session-storage.md) — JSONL/WAL commit path, recovery, integrity boundaries
- [Terminal Color Probing](docs/terminal-colors.md) — OSC 10/11 probing, SSH delays, adaptive contrast
- [ACP v1 Integration](docs/acp.md) — headless protocol capabilities, permissions, T3 Code configuration
- [Testing Guide](docs/testing.md) — test layers, determinism, behavioral test rules

## Project Structure

```text
src/
├── main.rs              # Entry point: Tokio runtime and startup
├── core/                # Core engine
│   ├── config.rs        #   Configuration loading and model selection
│   ├── model/           #   Rig provider service and conversation/UI projections
│   ├── service.rs       #   Transport-independent Service boundary
│   ├── service/         #   Job lifecycle, session lifecycle, compaction, permissions, MCP/tools
│   ├── session.rs       #   Session state and JSONL/WAL persistence
│   ├── tools.rs         #   Shell tool (bash)
│   ├── mcp.rs           #   MCP server lifecycle and OAuth management
│   ├── sandbox/         #   Linux Landlock and macOS Seatbelt confinement
│   └── worktree.rs      #   Git worktree isolation
├── protocol/            # Internal state types shared by core and UI
├── ui/                  # Terminal UI (Ratatui + Crossterm)
├── acp/                 # ACP v1 stdio adapter (official Rust SDK)
├── runtime/             # CLI argument parsing, setup wizard, and run-mode dispatch
└── logging/             # Structured logging with sensitive-data redaction
assets/                  # Embedded prompts and manual examples
tests/                   # Process, ACP, CLI, setup, and PTY integration tests
vendor/tui-markdown/     # Locally patched tui-markdown fork (see PATCHES.md)
```

## Development

```bash
cargo check --all-targets --locked
cargo test --locked
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo build --release --locked
```

## License

[ISC License](LICENSE)
