# ACP v1 Integration

Sparrow provides an Agent Client Protocol v1 adapter over stdio using the
official `agent-client-protocol` crate (5.4). The core engine and TUI use
in-process operations and events; ACP is an external protocol boundary and does
not route core work through RPC method strings.

## Transport and process model

```bash
sparrow --acp
```

```text
                         ┌─ TUI: in-process Operation + merged state snapshots
Core Service / storage ──┤
                         └─ ACP: Operation + ordered events → SDK → stdio
```

The client starts Sparrow as a child process and exchanges UTF-8,
newline-delimited JSON-RPC 2.0 messages over stdin/stdout. Stdout carries ACP
messages only. Logs go to the log file; ChatGPT login prompts and device codes go
to stderr. The initialization response exposes the log path at
`agentCapabilities._meta["sparrow/logFile"]`.

External integration is stdio-only: there is no HTTP `/rpc`, `--rpc`,
`--port`, Bearer-token, or `ready` interface. `SPARROW_RPC_TOKEN` and
`SPARROW_MANAGED` are not external protocol settings, and clients must not poll
`agent.state` over HTTP.

The ACP adapter lives in `src/acp/`. `src/core/operation.rs` defines typed
operations and input validation, `src/core/events.rs` defines model content and
message events, `src/core/service.rs` owns the turn's job state, and
`src/runtime/worker.rs` keeps TUI communication in-process.

Each ACP session has its own `Service`, working directory, model selection, and
MCP manager. Sessions run independently. A session accepts one active turn at a
time. Clients route later requests by the `sessionId` returned by the setup
response.

## Initialization

`initialize` returns `agentInfo`, authentication methods, and these capabilities:

- `loadSession: true`;
- `promptCapabilities`: image, audio, and embedded context;
- `mcpCapabilities.http: true`;
- `sessionCapabilities`: list, delete, resume, and close;
- one `chatgpt` authentication method.

`agentCapabilities._meta["sparrow/session"].version` is `1`. A second
`initialize` request returns an error.

`authenticate` accepts only `methodId: "chatgpt"`. It runs ChatGPT device-code
login, writes the URL and code to stderr, and refreshes authentication state for
all open sessions. API keys are configured only through the configuration file.

## Methods

| Method | Behavior |
| --- | --- |
| `initialize` | Negotiates ACP v1 and returns agent capabilities; creates no session. |
| `authenticate` | Runs the `chatgpt` device-code login. |
| `session/new` | Creates and saves a session at an absolute `cwd`, attaching client MCP servers. |
| `session/load` | Restores a session and replays its history through `session/update` before responding. |
| `session/resume` | Restores a session without replaying history and sends current session metadata. |
| `session/list` | Returns saved session metadata, optionally filtered by absolute `cwd`; returns the whole result without a cursor. |
| `session/close` | Cancels an active turn, releases resources, and stops background commands while keeping saved history. |
| `session/delete` | Deletes a closed saved session. An active session must be closed first. |
| `session/set_config_option` | Sets the model or thinking level and returns the complete `configOptions` set. |
| `session/prompt` | Runs a turn and returns `stopReason` after it ends. |
| `session/cancel` | A notification with no response; the original prompt eventually returns `cancelled`. |

`session/new`, `session/load`, and `session/resume` accept `mcpServers` and
reject non-empty `additionalDirectories`. `session/load` and `session/resume`
require the restored working directory to match the saved session. Reloading an
active session in the same connection requires the same working directory and MCP
configuration; use `session/close` before changing either.

A client sends `session/cancel` without a request ID. The matching
`session/prompt` returns `stopReason: "cancelled"`. `session/close` cancels and
waits for an active turn; the closed session ID accepts no further prompts.

## Prompt content

`session/prompt` accepts a `prompt` array of ContentBlock values:

- `text`: plain text, also used as display text;
- `image`: base64 image data passed as a model image attachment; the model's
  `models.json` `input` list must include `image`;
- `audio`: base64 audio passed as a model audio attachment; the model must
  declare `audio`. Supported formats are WAV, MP3/MPEG, AIFF, AAC, OGG, FLAC,
  M4A/MP4, PCM16, and PCM24;
- `resource`: `TextResourceContents` is embedded as model-visible text.
  `BlobResourceContents` is converted to an image, audio, or PDF attachment when
  its MIME type identifies one; other decodable text MIME types are embedded as
  text, and unknown binary content remains a resource reference;
- `resource_link`: adds the resource name, URI, MIME type, and description; the
  model can use a local read tool to access it.

Each attachment is limited to 10 MiB and a prompt may contain at most 20
attachments. Text is limited to 1,000,000 UTF-16 characters. Oversized
attachments, invalid base64, unsupported MIME types, and too many attachments
return `-32602` without starting a partial turn.

Sparrow does not use client filesystem or terminal delegation capabilities. Tools
run locally under Sparrow's own policy.

## Tool permissions and `permission_mode`

Read-only tools are `read`, `wait_background`, `view_background`,
`web_search`, and `web_fetch`. In `workspace_write` mode Sparrow asks through
`session/request_permission` only when its own sandbox cannot decide the call:

- `write` and `edit` whose canonical target lies outside the write sandbox (the
  session workspace, the operating-system temp directory, on Unix including
  `/tmp`, configured `sandbox.writableRoots`, the repository's Git metadata
  directories, and session-approved paths), or hits a protected Git file such as
  `.git/hooks`, `.git/config`, `config.worktree`, or a worktree `.git` pointer;
- `bash` that requests explicit escalation; a confined shell runs directly;
- `read` and `search` when the client opts into read gating.

A confined edit or shell command therefore runs exactly as it does in the
terminal UI, and `sandbox.writableRoots` keeps its meaning on both transports
instead of being re-judged by a client that cannot see it. MCP tools are not
fenced at all, so they also run without asking on both transports.

Each request carries:

- `toolCall.toolCallId`: the same ID used by the preceding `tool_call` update;
- `toolCall.kind`: `read`, `search`, `edit`, or `execute`; `read`, `write`, and
  `edit` include absolute `locations`;
- `rawInput`: the tool arguments; when an explicit sandbox escalation is
  requested, `toolCall.title` includes the justification;
- `options`: `allow_once`, `allow_session`, and `deny`, mapped to AllowOnce,
  AllowAlways, and RejectOnce.

`allow_once` permits only the current tool call. For a write outside the
sandbox, `allow_session` grants that target's directory (or the exact file for
a protected Git path or a direct child of `$HOME` or `/`) for the rest of the
session without disabling the sandbox for other paths (a write that is both
outside the sandbox and escalated grants that target, not full access). For an
escalated tool call it switches the session to `full_access`
(`permission_mode = "full_access"`, `full_access = true`), so later tools do not
ask. On a gated read it grants nothing. `deny` prevents the tool from executing
and returns an error as the tool result; the turn continues.

Sessions expose a standard `permission_mode` selector (`category: "mode"`):

| `permission_mode` | Write sandbox | `write`/`edit`/`bash` inside the sandbox, MCP tools | Fence-crossing writes, escalated shells | Read/search tools |
| --- | --- | --- | --- | --- |
| `read_only` | Active | Blocked without prompting | Blocked without prompting | Run locally, or request ACP permission when `gateReads` is opted in |
| `workspace_write` (default) | Active | Execute directly without prompting | Request ACP permission (`allow_once` retains the write sandbox) | Run locally, or request ACP permission when `gateReads` is opted in |
| `full_access` | Disabled (`full_access = true`) | Execute directly without prompting | Execute directly without prompting | Execute directly |

If `initialize` passes
`clientCapabilities._meta.sparrow.permissions.gateReads: true`, Sparrow also
routes `Read` and `Search` calls through `session/request_permission` when
`permission_mode` is `read_only` or `workspace_write`, letting ACP clients
enforce readable path roots and network-access policies. Generic ACP clients
without `gateReads` retain prompt-free local reads and searches.

The model-facing system prompt describes all three modes but never names the
active one. The active mode is injected as a bounded runtime permission notice
before the first user message and appended whenever the mode changes, including
at a tool-call boundary during generation. A mode change therefore takes effect
for the next tool authorization immediately, without rewriting the system
prompt or earlier conversation content.

## Model, thinking, and permission selectors

`session/new`, `session/load`, and `session/resume` return standard
`configOptions`; clients do not need Sparrow-specific metadata to discover model,
thinking, or permission choices.

- `id: "model"`, `category: "model"`: the current model and model list. Values
  use `provider/model`; `%` and `/` in a provider name are encoded as `%25` and
  `%2F`. Model IDs themselves may contain `/`. Clients must pass values back
  unchanged.
- `id: "thought_level"`, `category: "thought_level"`: the canonical thinking
  levels `off`, `minimal`, `low`, `medium`, `high`, `xhigh`, and `max`. The
  model's `thinkingLevelMap` supplies display labels; a map value of `null`
  removes that level. Non-reasoning models expose only `off`.
- `id: "permission_mode"`, `category: "mode"`: `read_only`, `workspace_write`,
  or `full_access`. Switching `permission_mode` via `session/set_config_option`
  synchronizes `sandbox.full_access` (`false` when switching away from
  `full_access`).

Model choices follow the same candidate rules as TUI model cycling. They follow
the order and scope of `enabledModels`, fall back to the full catalog when no
scope matches, and exclude providers without configured credentials or login.
Explicitly credential-free local providers remain available. The current model is
retained even when it is outside the scope or temporarily unavailable so
`currentValue` always names an option. Selectability does not guarantee that a
remote account is authorized for the model.

Example requests:

```json
{"jsonrpc":"2.0","id":5,"method":"session/set_config_option","params":{"sessionId":"<session-id>","configId":"model","value":"openai-codex/gpt-5.5"}}
{"jsonrpc":"2.0","id":6,"method":"session/set_config_option","params":{"sessionId":"<session-id>","configId":"thought_level","value":"high"}}
```

Responses contain the complete configuration set, not only the changed option.
Changing models applies that model's default or scoped thinking level; selecting
the current model again does not reset the level. Unknown options, unlisted
models, unsupported levels, and wrong value types return `-32602` and leave the
session unchanged. A save failure returns a service error and restores the
in-memory selection.

Selection is session-local and is saved before the response. It survives close,
restart, load, and resume, and never rewrites global configuration. A selection
made during a turn applies to the next turn while the running turn continues with
the original model.

Model or thinking changes, configuration reloads, login completion, and
background catalog changes publish the complete option set through a
`session/update` `config_option_update`. Unchanged configurations do not produce
duplicate notifications. The options are rebuilt from a dedicated settings
subscription rather than from every text delta.

## MCP servers

`session/new`, `session/load`, and `session/resume` accept client-provided MCP
servers:

- stdio: `command` must be absolute; arguments and environment are passed from
  the request;
- Streamable HTTP: URL and headers are supported;
- legacy SSE transport is not supported.

Client configuration applies only to that session and is not written to
`mcp.json`. It survives configuration reloads and worktree changes. Client
definitions replace same-named global or project servers. A human-readable
server name that cannot be used directly as a Sparrow tool alias is converted to
a stable `acp_<hash>` internal name while the original name remains in the
description.

## Context compaction

Automatic compaction and the `compact` extension action share one lifecycle.
When the client advertises `session.compaction` in `clientCapabilities.session`,
Sparrow publishes the standard `compaction_update` session update: `in_progress`
before the summary request, then `completed`, `failed` (with `error`), or
`cancelled`. A completed compaction reports the ID of the checkpoint it
installs.

Clients without the capability receive no compaction updates; the compaction is
visible only through the smaller `usage_update` that follows it. Sparrow does
not stream `compaction_summary_chunk`: the original transcript stays in place and
the summary replaces only the context sent to the model.

## Sparrow extension

The initialization response advertises extension version 1 at
`agentCapabilities._meta["sparrow/session"]`. The extension uses the
underscore-prefixed method `_sparrow/session`; the SDK may also dispatch it as
`sparrow/session` after stripping the prefix.

```json
{"jsonrpc":"2.0","id":4,"method":"_sparrow/session","params":{"sessionId":"<session-id>","action":{"type":"reload"}}}
```

| `action.type` | Extra fields | Response |
| --- | --- | --- |
| `state` | none | Current Sparrow state, including `backgroundTasks`; available during a turn. |
| `stop_background` | `id` | Stops and removes a background shell task; available during a turn. |
| `steer` | `text` | Cancels the old turn, then runs the new turn and returns its stop reason. |
| `compact` | none | Runs manual compaction and returns the stop reason. |
| `reload` | none | Reloads configuration and returns state. |
| `rewind` | `index` | Rewinds by user-message index and returns state. |
| `cycle_model` | none | Switches to the next model and returns state. |
| `cycle_thinking` | none | Switches to the next thinking level and returns state. |
| `set_mcp_enabled` | `server`, `enabled` | Updates an MCP server and returns state. |
| `discover_mcp` | `server` | Starts MCP discovery and returns state. |

Except for `state`, `steer`, and `stop_background`, extension operations require
an idle session. `steer` validates its input before cancelling the old turn.
Rewind changes Sparrow's history without a standard ACP history-deletion
notification; clients implementing rewind should rebuild their local history
from the returned state.

`session_info_update._meta["sparrow/state"]` contains `cwd`, `modelName`,
`thinkingLevel`, `busy`, and `cacheHitRate`. Context usage is sent through the
standard `usage_update`; prompt commands and skills use
`available_commands_update`.

## Background shell commands

The model starts a background command with `bash` and `background: true`; the
tool immediately returns a standard UUID `id`. The `backgroundTasks` state lists
command IDs, kinds, statuses, descriptions, and output previews.

- `wait_background` accepts one `id` or up to 64 `ids` (not both), with
  `timeout_ms` defaulting to 10,000 and a maximum of 86,400,000. `mode` is `any`
  or `all`, and `until_done: true` waits without a deadline. The response contains
  `backgrounds` and `timed_out`. A timeout or cancelled wait leaves commands
  running and publishes a state heartbeat every second.
- `view_background` reads immediately and accepts no wait parameters. The
  summary view returns `backgrounds` with `offset`, `total_count`, and
  `next_offset`, at most 64 entries per page; `limit` controls only output pages.
  With one `id`, `view: "output"` pages retained output by Unicode-character
  `offset` and `limit`, returning `page.next_offset`.
- `stop_background` accepts one `id`, terminates its process group, waits for
  cleanup, and removes it from the list. Unknown IDs return an error.

Foreground completion, `steer`, and `session/cancel` do not stop background
commands. `session/close`, session replacement or resume, reload, rewind,
workspace switching, and process exit stop running commands and clear the active
registry. IDs are scoped to the live session and cannot be reattached after a
restart or resume. See [Background Shell Tasks](background-tasks.md).

## Event ordering and shutdown

- TUI state watches coalesce updates; ACP uses a separate ordered event queue and
  does not treat a watch value as a complete event stream.
- Model text is sent as incremental events rather than by copying the full
  session for each chunk. The event queue is bounded and advisory: a receiver
  that falls behind re-subscribes past the gap and replays a consistent history
  snapshot taken under the session lock. Updates already queued behind the gap
  are part of that snapshot and are not sent twice, and the turn never fails
  just because a receiver fell behind. The queue carries no replica of the whole
  transcript, so a long conversation does not replay itself onto it when a turn
  ends.
- The turn's terminal status travels on a per-job watch channel, not through the
  lossy queue. A transport therefore learns whether the turn ended, was
  cancelled, or failed even if it missed every queued update, and it reconciles
  the transcript before answering `session/prompt`.
- Internal failures use the JSON-RPC/ACP internal error code (`-32603`). ACP
  reserves `-32000` for `auth_required`; clients turn that code into a sign-in
  prompt, so Sparrow never reports a busy session, an internal fault, or a
  provider failure with it.
- Messages carry stable IDs. Older snapshots without an ID remain readable. Tool
  wire IDs combine message identity and model call ID so reused model call IDs
  and rewinds cannot collide.
- ACP v1 text chunks cannot be retracted. Network retries or final-content
  corrections that replace output use a new message or revision ID; displayed
  failed attempts are not falsely deleted. The core's final saved history remains
  authoritative.
- Tool intents are published only after Rig validates and persists them; tool
  results are published after persistence. The transcript is reconciled from
  saved history before the prompt response, so queued notifications and the
  response never disagree.
- stdin EOF, SIGINT, and SIGTERM cancel all sessions, stop the connection and
  child processes, and use the last saved checkpoint. Cleanup is bounded; after
  the timeout remaining process groups are terminated.

## T3 Code configuration

T3 Code connects through its ACP v1 compatibility layer. After building a
long-lived binary, add a local ACP provider in T3 under **Settings → Providers →
Add provider → Show more → Local ACP command**:

- Executable: the absolute path to `target/release/sparrow`, or `sparrow` on
  `PATH`;
- Arguments: one argument per line, including `--acp`.

To accept images or audio, add the corresponding types to the model's `input`
list in `models.json` (for example `["text", "image", "audio"]`). Embedded PDF
input requires `document`.

## Verification

`tests/acp.rs` covers official SDK client interoperability, tool-call updates,
turn completion, cancellation, parallel sessions, steer, disconnects, compaction
notifications, and history replay. `tests/acp_config.rs` covers standard `configOptions`, strict
selection, session isolation, restart recovery, reload and cycle notifications,
selection during a turn, and idle catalog updates. `tests/cli.rs` covers
negotiation, CLI behavior, working directories, session catalog and deletion,
and MCP stdio output isolation. `tests/persistence.rs` covers recovery after a
forced exit without executing completed tools twice.

References:

- [ACP v1 overview](https://agentclientprotocol.com/protocol/overview)
- [Transport](https://agentclientprotocol.com/protocol/transports)
- [Session setup](https://agentclientprotocol.com/protocol/session-setup)
- [Session configuration options](https://agentclientprotocol.com/protocol/session-config-options)
- [Prompt turns](https://agentclientprotocol.com/protocol/prompt-turn)
- [Tool calls](https://agentclientprotocol.com/protocol/tool-calls)
- [Official Rust SDK](https://github.com/agentclientprotocol/rust-sdk)
