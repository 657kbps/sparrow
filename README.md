# Sparrow

Sparrow is a terminal-native AI coding assistant written in pure Rust. It runs the core engine and terminal interface in a single process, streaming calls to OpenAI-compatible LLM APIs to help you read and write code, run commands, and manage projects.

## Features

- **Terminal-native TUI** — Full-featured terminal interface built on Ratatui + Crossterm with keyboard shortcuts, Markdown rendering, and syntax highlighting.
- **Multi-model, multi-protocol** — Supports both OpenAI Chat Completions and OpenAI Responses protocols, connecting to DeepSeek, OpenAI, Xiaomi MiMo, and other providers.
- **Built-in tools** — Five tools out of the box: `read`, `write`, `edit`, `bash`, and `mcp`. The model can read and write files, run shell commands, and interact with MCP servers directly.
- **MCP integration** — Connects to external MCP servers via rmcp (stdio and Streamable HTTP transports), dynamically discovering and invoking third-party tools.
- **Permission control** — Configurable permission system with allow / ask / deny policies for file access, command execution, and MCP calls, with glob pattern matching.
- **Session management** — Automatically persists conversation history. Resume the last session with `--resume` or start a new one.
- **Context compaction** — Automatically compacts context in long conversations, retaining recent content within the token budget.
- **Thinking levels** — Per-model reasoning depth configuration (off / minimal / low / medium / high / max), switchable at runtime.
- **Image support** — Paste and send images in conversations with automatic format detection and resizing per model limits.
- **Custom prompts** — Drop Markdown files into `~/.config/sparrow/prompts/` or `.sparrow/prompts/` to register them as slash commands.
- **Worktree isolation** — The `/worktree` command runs changes in an isolated Git worktree.
- **JSON-RPC service** — Start in headless mode with `--rpc` and integrate with external programs over HTTP JSON-RPC.

## Quick Start

### Requirements

- Rust ≥ 1.90 (2024 edition)
- Linux / macOS terminal

### Build

```bash
cargo build --release --locked
```

The binary is located at `target/release/sparrow`.

### Configuration

On first run Sparrow generates default configuration files under `~/.config/sparrow/`. You can also create them manually using the examples in `assets/`:

- **`config.json`** — Default model, thinking level, timeouts, permission rules, and other global settings.
- **`models.json`** — Model providers, API endpoints, keys, and model definitions.

Example:

```jsonc
// models.json — configure a provider with an OpenAI-compatible API
{
  "providers": {
    "deepseek": {
      "api": "openai-completions",
      "baseUrl": "http://localhost:33000/v1",
      "apiKey": "$SPARROW_API_KEY",
      "models": [
        {
          "id": "deepseek-flash",
          "name": "deepseek-flash",
          "reasoning": true,
          "input": ["text", "image"],
          "contextWindow": 384000,
          "maxTokens": 384000
        }
      ]
    }
  }
}
```

API keys can be written directly in the config or referenced from environment variables with the `$ENV_VAR` syntax.

### Usage

```bash
# Launch the terminal UI (new session by default)
sparrow

# Resume the previous session
sparrow --resume

# Start in JSON-RPC service mode
sparrow --rpc --port 8080
```

### Exiting the terminal UI

Exiting cancels active work immediately and skips the final session save. Resuming uses the last persisted checkpoint, so in-flight output may be lost. Sparrow allows up to one second for process and connection cleanup, then forcibly terminates any remaining owned process groups (including bash children, Git hooks, and stdio MCP servers). Cancelling generation without exiting and switching sessions retain their normal save behavior.

## Keyboard Shortcuts

| Key                       | Action                            |
| ------------------------- | --------------------------------- |
| `Enter`                   | Send message / queue while busy   |
| `Alt+Enter`               | Cancel current task and send now  |
| `Ctrl+O`                  | Expand / collapse message queue   |
| `Ctrl+↓`                  | Restore last queued message to input |
| `Ctrl+↑`                  | Cancel task and send first queued message |
| `Shift+Enter` / `Ctrl+J` | New line                          |
| `Ctrl+V`                  | Paste text or image               |
| `Ctrl+C`                  | Copy and clear input              |
| `↑` / `↓`                | Input history                     |
| `Ctrl+P`                  | Switch model                      |
| `Shift+Tab`               | Cycle thinking level              |
| `Ctrl+R`                  | Session list                      |
| `` Ctrl+` ``              | MCP servers panel                 |
| `Esc`                     | Close popup / cancel generation   |
| `Esc Esc`                 | Rewind to an earlier message      |
| `PageUp` / `PageDown`     | Scroll messages                   |
| `Alt+↓` / `Alt+↑`        | Jump to bottom / previous message |
| `Ctrl+D`                  | Exit                              |

### Message Queue

While a task is running (including tool calls), Enter queues messages in FIFO order.
After the entire task finishes, the first queued message starts automatically. Alt+Enter
uses **Steer** instead: it cancels the current generation and tool calls, waits for their
cleanup, then sends the input immediately. Other queued messages remain in order.

The queue appears between the transcript and input as a borderless, indented list,
with one blank row before the input panel (reduced in short terminals). It is
collapsed by default as `[+] 2 messages queued`, without a trailing rule or shortcut
hint. Ctrl+O expands it under a `[-] -----` heading whose rule fills the available
width. Below the heading are at most four single-line previews, indented four
columns to align with the start of the rule: for longer queues, the first two
messages, `⋮  N more`, and the last message.
Long previews end with an ellipsis.
Ctrl+↓ removes the last message and replaces the input with its complete draft;
Ctrl+↑ removes and immediately steers with the first message.

The queue is local to the current TUI session and is cleared when switching sessions.
If submitting a queued message fails, it stays at the front and automatic sending pauses;
use Ctrl+↑ to retry immediately, or Enter to add another message and resume the queue.
Shift+Enter and Ctrl+J still insert newlines.

## Slash Commands

Type `/` in the input box to open the command menu:

| Command      | Description                          |
| ------------ | ------------------------------------ |
| `/help`      | Show keyboard shortcut help          |
| `/rewind`    | Rewind the conversation to an earlier message |
| `/compact`   | Compact the current conversation     |
| `/new`       | Start a new session                  |
| `/resume`    | Resume a previous session            |
| `/reload`    | Reload configuration and prompts     |
| `/mcp`       | Open the MCP servers panel           |
| `/worktree`  | Run changes in an isolated worktree  |
| `/custom`    | User-defined prompt template command |

## MCP Servers

Configure MCP servers in `~/.config/sparrow/mcp.json`:

```json
{
  "mcpServers": {
    "filesystem": {
      "command": "npx",
      "description": "Read and manage files in the configured directory",
      "args": ["-y", "@modelcontextprotocol/server-filesystem", "/path/to/dir"]
    },
    "remote": {
      "url": "http://localhost:3000/mcp",
      "type": "http"
    }
  }
}
```

Enabled server names and optional `description` metadata are included in the system prompt before the first model request. Descriptions are normalized and limited to 200 characters. Disabled servers, connection settings, credentials, live status, and full tool schemas are not included in this directory. Listing a server does not verify its connection or grant permission to call it.

Servers remain lazy: the model discovers, lists, and calls server-provided tools through the built-in `mcp` gateway, which loads selected tool schemas on demand. Use `mcp({})` for live connection status; idle disconnects and failures do not remove enabled servers from the prompt directory.

After editing, adding, or removing servers in `mcp.json`, run `/reload` while the agent is idle. Invalid reloads preserve the previous configuration. Runtime enable/disable actions in `/mcp` take effect in the next model request, including follow-up requests in a tool loop; they do not rewrite a request already in flight or persist the switch to `mcp.json`. Restoring a session or switching workspaces refreshes the directory from configuration. There is no automatic file watching or remote tool-change notification handling.

## Permission System

The `permission` field in `config.json` controls tool-call permissions with fine-grained, glob-based rules:

```jsonc
{
  "permission": {
    "*": "ask",                    // default: require confirmation
    "read": {
      "*": "allow",               // allow file reads by default
      "*.env": "deny"             // deny reading .env files
    },
    "bash": {
      "*": "ask",
      "git status": "allow",      // auto-allow git status
      "rm *": "deny"              // deny rm commands
    }
  }
}
```

Three policies: `allow` (auto-approve), `ask` (prompt for confirmation), `deny` (silently reject).

The rule engine and the shell-command analysis pipeline follow [pi-permission-system](https://github.com/gotgenes/pi-packages/tree/main/packages/pi-permission-system):
the last matching rule decides, the most restrictive rule wins across surfaces (`deny` > `ask` > `allow`), every command in a shell chain is evaluated on its own, and anything the analyzer cannot prove — an unparseable command, or an indirection wrapper such as `sudo` or `bash -c` — fails closed to `ask` rather than running ungated.

## Project Structure

```
src/
├── main.rs            # Entry point: Tokio runtime and startup
├── core/              # Core engine
│   ├── config.rs      #   Configuration loading and model selection
│   ├── model/         #   Model requests, protocol adapters, and streaming
│   ├── service.rs     #   Agent loop: prompt → generation → tool calls
│   ├── session.rs     #   Session state and persistence
│   ├── tools.rs       #   Built-in tool implementations (read/write/edit/bash/mcp)
│   ├── mcp.rs         #   MCP server lifecycle management
│   ├── permissions/   #   Permission rule engine
│   ├── prompts.rs     #   Custom prompt template loading
│   ├── registry.rs    #   Tool declaration registry
│   ├── context.rs     #   Context change tracking
│   └── worktree.rs    #   Git worktree isolation
├── protocol/          # Shared data types between core, UI, and RPC
├── ui/                # Terminal UI (Ratatui + Crossterm)
│   ├── app.rs         #   Application state and event loop
│   ├── keyboard.rs    #   Keyboard event handling
│   ├── render.rs      #   Conversation and tool-call rendering
│   ├── markdown.rs    #   Markdown rendering
│   ├── slash.rs       #   Slash command menu
│   └── ...
├── rpc/               # Optional HTTP JSON-RPC service (Axum)
├── runtime/           # CLI argument parsing and run-mode dispatch
├── logging/           # Structured logging with sensitive-data redaction
assets/                # Embedded config templates
tests/                 # Integration tests
vendor/                # Locally patched third-party dependencies
```

## Development

```bash
# Type-check
cargo check --all-targets --locked

# Run tests
cargo test --locked

# Format check
cargo fmt --check

# Lint
cargo clippy --all-targets --locked -- -D warnings

# Release build
cargo build --release --locked
```

## License

[ISC License](LICENSE)
