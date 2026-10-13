# Sparrow

Sparrow is a terminal-native AI coding assistant written in pure Rust. It runs the core engine and terminal interface in a single process, streaming calls to OpenAI-compatible LLM APIs to help you read and write code, run commands, and manage projects.

## Features

- **Terminal-native TUI** — Full-featured terminal interface built on Ratatui + Crossterm with keyboard shortcuts, Markdown rendering, and syntax highlighting.
- **Multi-model, multi-protocol** — Supports OpenAI Chat Completions, OpenAI Responses, and OpenAI Codex Responses, connecting to DeepSeek, OpenAI (including ChatGPT subscriptions), Xiaomi MiMo, and other providers.
- **Built-in tools** — Five tools out of the box: `read`, `write`, `edit`, `bash`, and `mcp`. The model can read and write files, run shell commands, and interact with MCP servers directly.
- **MCP integration** — Connects to external MCP servers via rmcp (stdio and Streamable HTTP transports), dynamically discovering and invoking third-party tools.
- **Permission control** — Configurable permission system with allow / ask / deny policies for file access, command execution, and MCP calls, with glob pattern matching.
- **Session management** — Automatically persists conversation history. Resume the last session with `--resume` or start a new one.
- **Context compaction** — Automatically compacts context in long conversations, retaining recent content within the token budget.
- **Thinking levels** — Per-model reasoning depth configuration (off / minimal / low / medium / high / max), switchable at runtime.
- **Image support** — Paste and send images in conversations with automatic format detection and resizing per model limits.
- **Custom prompts** — Drop Markdown files into `~/.config/sparrow/prompts/` or `.sparrow/prompts/` to register them as slash commands.
- **Skills** — Install [Agent Skills](https://agentskills.io/specification) (a directory with `SKILL.md`) in `~/.config/sparrow/skills/`, `~/.agents/skills/`, `.sparrow/skills/`, or `.agents/skills/`. Only names and descriptions reach the system prompt; the model loads full instructions on demand, or you force one with `/skill:name`.
- **Worktree isolation** — The `/worktree` command runs changes in an isolated Git worktree.
- **ACP v1 integration** — Start in headless mode with `--acp` and connect editors or external clients over standard input/output, with standard model/thinking selectors and live configuration updates.

## Quick Start

### Requirements

- Rust ≥ 1.95 (2024 edition)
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
      "rigProvider": "deepseek",
      "api": "openai-completions",
      "baseUrl": "https://api.deepseek.com",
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

`rigProvider` chooses the Rig dialect (`openai`, `deepseek`, `xiaomimimo`, or
`chatgpt`), independently of the catalog label. `api` selects the route. API keys
can be written directly or referenced from environment variables with `$ENV_VAR`.

### OpenAI Codex subscription login

Run `/login` and confirm **ChatGPT subscription — Device code**. Rig 0.44.0
owns device authorization, credential decoding and refresh. Browser/PKCE login
is no longer supported. Esc cancels login independently of agent work.

The default cache is `~/.config/sparrow/chatgpt-auth.json`. A provider can set an
absolute `oauthCachePath` in `models.json`. Sparrow wraps Rig's cache writes in
private staging files, atomic replacement and a cross-process `.lock` file.
Unix caches must have mode 0600; symlink caches are rejected. Ordinary generation
never starts interactive login, even if refresh fails.

`openai-codex-responses` selects Rig's ChatGPT subscription provider at
`https://chatgpt.com/backend-api/codex`. With no `apiKey`, it uses the OAuth cache.
An explicitly configured `apiKey: "$CHATGPT_ACCESS_TOKEN"` instead supplies an
access token (not an OpenAI API key) and is not refreshed by Sparrow. Public
OpenAI API keys use `openai-completions` or `openai-responses` at
`https://api.openai.com/v1`; the two credential types are not interchangeable.

After login, Ctrl+P selects a bundled Codex model. Login does not synchronize
the model catalog. Old `auth.json` is neither imported nor deleted: sign in again
with Rig, leaving the original credential file intact.

### Built-in Codex model catalog

Sparrow loads a bundled Codex catalog at startup and overlays any user overrides
from `models.json`. Catalog presence is **not** a guarantee that your subscription
has access to a model; Codex models become selectable only after local login.
Models for explicitly keyless local/custom providers remain selectable without login.

Existing `models.json` is never rewritten. Its provider settings and per-model
fields take priority over bundled data; Codex model entries merge by ID.
For example, this overrides one model's token limit without maintaining the catalog:

```json
{
  "providers": {
    "openai-codex": {
      "models": [{ "id": "gpt-5.5", "maxTokens": 32768 }]
    }
  }
}
```

Other providers retain their existing configuration behavior.

Provider encoding, streaming and provider-native reasoning replay now come from
Rig Core 0.44.0. Sparrow uses HTTP/SSE only, JSON-schema function tools and complete
request snapshots. The old Codex WebSocket, zstd, grammar-tool and incremental
protocol implementations have been removed. See [Rig migration](docs/rig-migration.md)
for the architecture, breaking changes and limitations.

### Limit model cycling

Set `enabledModels` in `~/.config/sparrow/config.json` to keep startup selection
and Ctrl+P cycling focused. No model catalog needs to be edited:

```json
{
  "enabledModels": [
    "openai-codex/gpt-5.5",
    "openai-codex/gpt-5.3-codex-spark:high"
  ]
}
```

Patterns follow pi's common model-scope rules: case-insensitive `provider/modelId`
or bare model IDs, partial IDs/names (one preferred alias or latest dated model),
and `*`, `?`, `[]` globs. `**` can span slashes in model IDs. A suffix such as
`:high` sets the thinking level when that model is selected. Patterns retain
configuration order, and the first match wins for duplicates. Use a glob such as
`openai-codex/gpt-5.*` to select multiple matching models.

An omitted/empty array means all available models. Like pi, unmatched patterns
produce log warnings; if no pattern matches, cycling remains unrestricted.
Invalid glob syntax rejects configuration loading/reloading. Cycling still checks
provider credentials. New sessions keep the configured default if it is in scope,
otherwise choose the first scoped model. Existing/resumed conversations retain
their current model, even outside the scope; the next Ctrl+P enters the scope.
Auxiliary models are unaffected. Apply manual edits with `/reload`.

### Context usage and automatic compaction

The context percentage shows the latest completed model request's total token
usage. Before each model call, automatic compaction follows Codex CLI's accounting:
it starts with the latest compatible server total (input plus output, including
reasoning), then estimates only subsequently added user messages and tool results.
Local text uses a coarse four-bytes-per-token estimate; supported images have a
separate bounded estimate. Encrypted reasoning and provider replay metadata are
not charged again on top of measured usage.

Without a compatible measurement, Sparrow estimates model-visible content, not
transport JSON or base64 length. Model/provider/account changes, tool-context
changes, and compaction invalidate the old measurement; changing only the thinking
level does not. The displayed percentage can therefore lag newly added content.
After compaction it stays unknown until the next ordinary response reports usage.

The pinned Codex policy defaults to a 90% automatic limit and a 95% effective
window, with model overrides (`autoCompactTokenLimit`,
`effectiveContextWindowPercent`). Config `compaction.autoCompactTokenLimit` takes
precedence; an explicitly supplied legacy `reserveTokens` instead preserves
`contextWindow - reserveTokens` as the automatic limit. The effective window is
checked independently. Equality triggers compaction. `summaryMaxTokens` (8,192 by
default) is a separate local-summary budget. Legacy `keepRecentTokens` is accepted
but no longer controls retention. `/compact` bypasses automatic limits and
`enabled`, including for short conversations.

Local compaction sends native history through Rig, makes one handoff summary, and
keeps up to 20K tokens of recent user text rather than assistant/tool suffixes.
The complete transcript and original attachments remain saved. Both backends
install a versioned checkpoint only after an atomic save succeeds; new checkpoint
snapshots use session format 2, which older Sparrow binaries cannot resume.
Legacy sessions remain readable without a model call.

**OpenAI Codex remote V2 compaction:** Rig's ChatGPT adapter carries native
`compaction_trigger` and opaque compaction items without a separate HTTP/SSE/OAuth
stack. It is enabled by default for the built-in `openai-codex` provider,
including newly added models using its Codex protocol. No model override is needed.
To disable it for one model, set `remoteCompaction` to `null` in `models.json`:

```json
{
  "providers": {
    "openai-codex": {
      "models": [{"id": "gpt-5.5", "remoteCompaction": null}]
    }
  }
}
```

`compaction.mode` defaults to `auto` (remote for Codex by default, otherwise based
on the model capability). Use `local` to force local summaries, or
`remote` (strict: requires the capability and never silently falls back). Remote
V2 retains recent user messages/images with a 64K text budget. Only an explicit
unsupported-capability response permits `auto` to fall back; authentication,
network, malformed and incomplete responses do not. Native checkpoints are bound
to the model, endpoint and account; switch back or rewind before the checkpoint
when changing sources. Adapter/protocol tests use mocks; live account/model
availability has not been verified. See [implementation and limitations](docs/codex-compaction-implementation.md).

### Prompt cache hit rate

After cache activity, the input status shows the latest usable assistant request's
cache hit rate next to its context usage, for example `0.0%/272K · 92.1%`. This
follows pi's footer calculation: cached input tokens divided by **all input tokens**,
not output tokens or a session average. Sparrow's input total already includes
cached tokens, so they are not added twice. Before the conversation starts or
before cache activity, the extra label is hidden. After cache activity, both a
measured miss and a missing cache counter with a known positive input total display
`0.0%`, matching pi. While a newer request has no usable usage (missing usage,
missing input count, or zero input total), the last known rate stays visible; a
newer valid measurement replaces it. Resumed sessions restore the rate from saved
usage.

For `openai-codex-responses`, Sparrow pins the outbound `session-id` and
`x-client-request-id` headers to its session UUID, matching pi's Codex SSE requests
and the body's `prompt_cache_key`. Rig's distinct `session_id` header is retained
with that same stable value instead of its random per-request value. The key
survives session resume; a new conversation gets a new key. Consistent identity
headers do not guarantee a hit: cache availability and prefix eligibility still
depend on the backend. A measured zero remains `0.0%`; it is never replaced by
an earlier nonzero rate.

Rig content telemetry is disabled. Sparrow reports sanitized error classifications
and HTTP status only, not provider error bodies or request contents. Usage is
committed only after the response has completed successfully. Final text and
reasoning replace provisional deltas, including provider restatements and reordered
parts; auxiliary generation uses the same completed content.

`agent.requestTimeoutMs` separately bounds credential resolution and waiting for
model response headers. `agent.streamIdleTimeoutMs` measures raw response bytes,
so SSE comments and lifecycle frames count as activity; `0` disables the body idle
timeout without disabling cancellation.

Small MCP structured results remain JSON. Text plus serialized JSON has a 50 KiB
budget; oversized JSON is omitted with a visible notice while retaining useful
text, images and the original error status.

Current workspace instructions and tools replace the request header on each model
call. Historical directories and context changes remain in session metadata;
compaction or tool-catalog changes may reduce prefix-cache reuse.

Interrupted streams retry the identical request up to three times with backoff,
discarding provisional output. No tool runs until the response has ended normally,
arguments are complete, Rig validates the advertised tool names, and Sparrow has
saved all intentions. Unknown or unadvertised tool names return tool error
results with the exact allowed names, and generation continues without an
invalid-tool retry limit. No tools from that turn execute; other calls receive
not-executed results. Truncation, filtering, unknown finish reasons and
malformed arguments fail closed. There is no finish-reason opt-out.

Legacy `compat` model/provider fields and `toolGrammars` settings are rejected;
remove them explicitly when adopting the new configuration. Existing files are
not automatically rewritten. Sessions with old provider replay state are rejected
rather than silently losing encrypted reasoning.

### Usage

```bash
# Launch the terminal UI (new session by default)
sparrow

# Resume the previous session
sparrow --resume

# Serve Agent Client Protocol v1 over stdin/stdout
sparrow --acp
```

ACP clients initialize the connection, create or load a session, and send `session/prompt` requests. Sparrow streams `session/update` notifications and asks clients for tool permissions. Multiple sessions are independent; each session accepts one active turn. The old HTTP `/rpc` endpoint, `--rpc`, and `--port` have been removed. See [ACP integration](docs/acp.md) for capabilities, authentication, extensions, and migration details.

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
A turn that ends in an error holds the queue too: the next message starts
automatically only after Ctrl+↑ sends one manually or a later turn completes
successfully.
Shift+Enter and Ctrl+J still insert newlines.

## Slash Commands

Type `/` in the input box to open the command menu:

| Command      | Description                          |
| ------------ | ------------------------------------ |
| `/help`      | Show keyboard shortcut help          |
| `/login`     | Sign in to an OpenAI Codex subscription |
| `/rewind`    | Rewind the conversation to an earlier message |
| `/compact`   | Compact the current conversation     |
| `/new`       | Start a new session                  |
| `/resume`    | Resume a previous session            |
| `/reload`    | Reload configuration, prompts and model catalog |
| `/mcp`       | Open the MCP servers panel           |
| `/worktree`  | Run changes in an isolated worktree  |
| `/custom`    | User-defined prompt template command |
| `/skill:name` | Load a skill's instructions, with arguments appended as a request |

## Skills

A skill is a directory containing `SKILL.md` with frontmatter and instructions,
plus optional bundled scripts, references and assets:

```
pdf-tools/
├── SKILL.md
└── scripts/
    └── extract.sh
```

```markdown
---
name: pdf-tools
description: Extract text and tables from PDF files. Use when reading or inspecting PDFs.
---

# PDF tools

Read `scripts/extract.sh` relative to this skill directory.
```

Sparrow scans `~/.config/sparrow/skills/` and `~/.agents/skills/`, plus
`.sparrow/skills/` in the working directory and `.agents/skills/` there and in
its ancestors up to the git root. Directories holding `SKILL.md` are discovered
recursively. Like pi-agent, most frontmatter violations only produce warnings;
skills without a description are skipped and name collisions keep the first
skill found.

Each skill's name, description and `SKILL.md` location are advertised in the
system prompt. The model reads the file when a task matches its description, so
full instructions stay out of context until needed. `/skill:name` loads a skill
explicitly, appending trailing arguments as a user request. Set
`disable-model-invocation: true` to keep a skill out of the system prompt while
leaving its command available. `/reload` picks up skill changes during a
session.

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

### Project overrides

A project can patch the global configuration with `.sparrow/mcp.json` in the working directory. It shares the `mcpServers` / `settings` shape with the global file, but its entries are field-level patches: every field present in a project entry replaces the corresponding global value and absent fields inherit it, so a project only lists what it changes. A project entry may also define a server that does not exist globally. Explicit `null` clears the nullable `command`, `description`, `cwd`, `url`, and `type` fields, which lets a project switch a server between stdio and HTTP:

```json
{
  "mcpServers": {
    "filesystem": { "disabled": false },
    "remote": { "command": null, "url": "http://localhost:4000/mcp", "type": "http" }
  },
  "settings": { "timeoutMs": 10000 }
}
```

The collection fields `args`, `env`, and `headers` are replaced as whole values when present; `settings` merges per field. Precedence is global < project < ACP client configuration: client-supplied `mcpServers` replace whole entries. Project files are untrusted project content like `AGENTS.md` — enabling a server and connecting to it runs its command — while `mcp` connects and calls still go through the permission system.

Enabled server names and optional `description` metadata are included in the system prompt before the first model request. Descriptions are normalized and limited to 200 characters. Disabled servers, connection settings, credentials, live status, and full tool schemas are not included in this directory. Listing a server does not verify its connection or grant permission to call it.

Servers remain lazy: the model discovers, lists, and calls server-provided tools through the built-in `mcp` gateway, which loads selected tool schemas on demand. Use `mcp({})` for live connection status; idle disconnects and failures do not remove enabled servers from the prompt directory.

After editing, adding, or removing servers in either `mcp.json`, run `/reload` while the agent is idle. Invalid reloads preserve the previous configuration. Runtime enable/disable actions in `/mcp` take effect in the next model request, including follow-up requests in a tool loop; they do not rewrite a request already in flight or persist the switch to `mcp.json`. Restoring a session or switching workspaces refreshes the directory from configuration. There is no automatic file watching or remote tool-change notification handling.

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

Reading `~/.config/sparrow/skills/` is allowed by default: it is Sparrow's own instruction root, so it never crosses the `external_directory` boundary and never prompts. Symbolic links only inherit this allowance when their resolved target remains inside that root. A rule naming the directory explicitly can still restrict it, and writes there follow the normal rules.

The rule engine and the shell-command analysis pipeline follow [pi-permission-system](https://github.com/gotgenes/pi-packages/tree/main/packages/pi-permission-system):
the last matching rule decides, the most restrictive rule wins across surfaces (`deny` > `ask` > `allow`), every command in a shell chain is evaluated on its own, and anything the analyzer cannot prove — an unparseable command, or an indirection wrapper such as `sudo` or `bash -c` — fails closed to `ask` rather than running ungated.

## Project Structure

```
src/
├── main.rs            # Entry point: Tokio runtime and startup
├── core/              # Core engine
│   ├── config.rs      #   Configuration loading and model selection
│   ├── model/         #   Rig provider service and conversation/UI projections
│   ├── service.rs     #   Application lifecycle; generation delegates to Rig AgentRun
│   ├── session.rs     #   Session state and persistence
│   ├── tools.rs       #   Built-in tool implementations (read/write/edit/bash/mcp)
│   ├── mcp.rs         #   MCP server lifecycle management
│   ├── permissions/   #   Permission rule engine
│   ├── prompts.rs     #   Custom prompt template loading
│   ├── skills.rs      #   Agent Skills discovery and progressive disclosure
│   ├── registry.rs    #   Tool declaration registry
│   ├── context.rs     #   Context change tracking
│   └── worktree.rs    #   Git worktree isolation
├── protocol/          # Internal state types shared by core and UI (not ACP wire types)
├── ui/                # Terminal UI (Ratatui + Crossterm)
│   ├── app.rs         #   Application state and event loop
│   ├── keyboard.rs    #   Keyboard event handling
│   ├── render.rs      #   Conversation and tool-call rendering
│   ├── markdown.rs    #   Markdown rendering
│   ├── slash.rs       #   Slash command menu
│   └── ...
├── acp/               # ACP v1 stdio adapter (official Rust SDK)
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
