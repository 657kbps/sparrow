# Sparrow

Sparrow is a terminal-native AI coding assistant written in pure Rust. It runs the core engine and terminal interface in a single process, streaming calls to OpenAI-compatible LLM APIs to help you read and write code, run commands, and manage projects.

## Features

- **Terminal-native TUI** — Full-featured terminal interface built on Ratatui + Crossterm with keyboard shortcuts, Markdown rendering, and syntax highlighting.
- **Multi-model, multi-protocol** — Supports OpenAI Chat Completions, OpenAI Responses, and OpenAI Codex Responses, connecting to DeepSeek, OpenAI (including ChatGPT subscriptions), Xiaomi MiMo, and other providers.
- **Built-in tools** — File operations (`read`, `write`, `edit`), shell execution (`bash`), optional SearXNG web search/page fetching (`web_search`, `web_fetch`), MCP discovery/calls (`mcp`), and session-owned background shell task management (`wait_background`, `view_background`, `stop_background`).
- **Write sandbox** — Workspace, temp, and configured writable-root writes run without prompts; writes outside those roots or explicit shell escalation require approval. Use `Ctrl+Y` / `/full-access` for the current session. Linux and macOS shell confinement are fail-closed; reads, network access, and MCP are not confined. See [Write sandbox and approvals](docs/sandbox.md).
- **Background shell jobs** — Run shell commands in the background; wait on, inspect, and stop jobs with `wait_background`, `view_background`, `stop_background`, `Ctrl+O`, or `/tasks`.
- **MCP integration** — Connects to external MCP servers via rmcp (stdio and Streamable HTTP transports), with OAuth login, automatic token refresh, and dynamic tool discovery.
- **Session management** — Automatically persists conversation history. Resume the last session with `--resume` or start a new one.
- **Context compaction** — Automatically compacts context in long conversations, retaining recent content within the token budget.
- **Thinking levels** — Per-model reasoning depth configuration (off / minimal / low / medium / high / max), switchable at runtime.
- **Image support** — Paste and send images in conversations with automatic format detection and resizing per model limits.
- **Custom prompts** — Drop Markdown files into `~/.config/sparrow/prompts/` or `.sparrow/prompts/` to register them as slash commands.
- **Skills** — Install [Agent Skills](https://agentskills.io/specification) (a directory with `SKILL.md`) in `~/.config/sparrow/skills/`, `~/.agents/skills/`, `.sparrow/skills/`, or `.agents/skills/`. Only names and descriptions reach the system prompt; the model loads full instructions on demand, or you force one with `/skill:name`.
- **Worktree isolation** — The `/worktree` command runs changes in an isolated Git worktree.
- **ACP v1 integration** — Start in headless mode with `--acp` and connect editors or external clients over standard input/output, with rich image/audio/embedded-resource prompts, standard permission approvals, model/thinking selectors and live configuration updates.

## Quick Start

### Requirements

- Rust ≥ 1.99 (2024 edition)
- Linux or macOS terminal (including WSL)
- Bash on `PATH`
- Git on `PATH` for Git/worktree features

### Build

```bash
cargo build --release --locked
```

The binary is located at `target/release/sparrow`.

To install the checked-out version on `PATH`, run:

```bash
cargo install --path . --locked
```

Keep `--locked` when building or installing Sparrow. `cargo install` otherwise
resolves dependencies again instead of using the versions in `Cargo.lock`.
For example, an unlocked installation can select a newer `aws-lc-sys` and `cc`
than a successful `cargo build --release --locked`, so the two commands can
exercise different native TLS library builds.

### Configuration

On first interactive run (when `models.json` is missing), Sparrow opens a setup
wizard before creating a session:

The wizard has two steps; model discovery runs automatically between them:

1. **Configure a provider.** Choose a Rig provider preset or `custom` for an
   OpenAI-compatible service. Presets fill `rigProvider`, Base URL, API type and
   the provider's API-key environment variable name. Use ↑/↓ or the mouse wheel
   to scroll, PgUp/PgDn to page, and Home/End to jump through the provider list.
   The list shows provider names only; unsupported native Anthropic/Gemini
   formats are omitted. Review the provider name, URL, API type and optional
   key; include any reverse-proxy prefix in the URL. The wizard accepts a full
   `/models` URL and saves the service base required by the selected Rig dialect,
   removing the discovery suffix and any version already included in SDK paths.
   `rigProvider` stays internal to the preset rather than appearing as a form
   field. Ctrl+P reopens the provider list.
   Keys are masked; `$ENV_VAR` and `${ENV_VAR}` references are supported. The
   wizard shows the concrete variable name (for example `OPENAI_API_KEY`), and
   preselects its reference if set. Ctrl+U clears a field. Literal keys are saved
   in `models.json`; prefer environment references to avoid storing secrets.
2. **Enable models, or finish manually.** After automatic discovery, all returned
   models are selected initially. Use ↑/↓, PgUp/PgDn, Space to toggle, and A to
   select/deselect all. At least one model must remain enabled. Enter saves and
   starts a **new session**, with the first enabled model as the default.
   If discovery fails or returns no models, the wizard instead explains how to
   complete `providers["<name>"].models` in `models.json`. Press B to correct the
   provider and retry, or Enter to save an incomplete provider and exit. In that
   case no session starts: add model definitions and restart Sparrow. Startup
   rejects an incomplete setup rather than silently choosing a built-in model.

Esc or Ctrl+C cancels setup without saving.

Configuration is saved under `~/.config/sparrow/`. Existing model configuration
is not replaced and skips the wizard. Discovery lists model IDs, not guaranteed
capabilities: models without metadata use conservative text-only, non-reasoning
settings (32,768 context tokens and 4,096 output tokens). Review `models.json` for
provider-specific context limits, vision, and reasoning support. Providers without
an OpenAI-compatible `/models` endpoint can be configured manually using `assets/`.
Headless `--acp` never starts the wizard: complete interactive setup or create
`models.json` before using it.

Configuration, sessions, default logs, user themes, and UI home-path
abbreviations all use the system home directory (explicit log-directory
overrides still apply). The configuration files are:

- **`config.json`** — Default model (`provider/model[/thinkingLevel]`), timeouts, sandbox writable roots, and other global settings.
- **`models.json`** — Model providers, API endpoints, keys, and model definitions.

The files `assets/config.example.json` and `assets/models.example.json` are
**manual examples only**: they are not embedded or installed as runtime defaults.
Their provider choices and thinking levels are illustrative,
not the settings generated by the wizard.
Tests use separate fixed inputs in `tests/fixtures/`.

Both initial loading and reload require an existing `models.json`; if it is
missing, Sparrow reports that setup is required instead of creating a provider.
If only `config.json` is missing, normal loading creates global settings using a
default model resolved from the existing catalog; reload uses those settings in
memory without creating files. Existing configuration files are not rewritten.

Model references in `defaultModel` and `auxiliaryModel` use
strict `provider/model[/thinkingLevel]` (bare model IDs are not accepted; the thinking
suffix can be omitted). Wrap provider names or model IDs containing slashes in angle brackets,
for example `custom-provider/<deepseek/deepseek-flash>/high`, `<custom/provider>/model/low`,
or `<custom/provider>/<namespace/model>/high`. Literal `%` sequences are not decoded in these
configuration references; ACP model option values retain their existing percent-encoding rules.
The old `defaultProvider` and `defaultThinkingLevel` fields are no longer used.

Model identities in `defaultThinkingLevels` mapping keys and `enabledModels`
share the same component parser and bracketed syntax:
`<provider/name>/<org/model>` or `magpie/<org/model>`. `enabledModels`
also accepts bare `<org/model>` where unambiguous. Legacy unbracketed namespaced
model IDs remain supported in identity contexts.

Thinking settings use built-in values: `off`, `minimal`, `low`, `medium`, `high`,
`xhigh`, or `max`. In `defaultThinkingLevels`, keys accept bracketed model identities
the same as other references, while the thinking level remains the mapping value.
Keys must include a provider and must not include a thinking suffix; malformed
references reject loading/reloading rather than silently ignoring the override.
For example:

```json
{
  "defaultModel": "deepseek/deepseek-flash/high",
  "auxiliaryModel": "<custom/provider>/<namespace/model>/low",
  "defaultThinkingLevels": {
    "deepseek/deepseek-flash": "max",
    "<custom/provider>/<namespace/model>": "high"
  }
}
```

In a model definition in `models.json`, `thinkingLevelMap` maps those built-in keys
to display labels, e.g. `{"off": "Thinking off", "high": "Thinking on"}`. A nonempty
map lists the supported levels; `null` disables a key. Display labels appear in the
UI and ACP option names, but configuration values, stored
selections, ACP option values, and provider requests always use the built-in values.

Unknown fields in these files, including nested settings, are silently ignored.
Known fields still undergo type and value validation, and loading does not rewrite existing files.
The same unknown-field tolerance applies to `mcp.json`. In `theme.json`, unknown
roles and root fields are ignored, but color recipe fields are validated.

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

`rigProvider` chooses the Rig dialect independently of the catalog label.
All OpenAI-format dialects in the bundled Rig registry are accepted, including
`openai`, `deepseek`, `xiaomimimo`, `groq`, `openrouter`, `ollama`, and `chatgpt`;
canonical names such as `deepseek/openai` are also accepted. Native Anthropic
and Gemini formats are not supported. `api` selects a compatible route (ChatGPT
requires `openai-codex-responses`). Copilot's completions preset preserves Rig's
model-based routing (Codex models use Responses); it requires an exchanged
Copilot session token, not a GitHub OAuth token. API keys can be written directly
or referenced from environment variables with `$ENV_VAR`.

**TUI theme.** An optional `~/.config/sparrow/theme.json` customizes TUI colors.
It is loaded once at TUI startup and is never created automatically; edit the
file and restart Sparrow to apply changes (no hot reload). Values merge
recursively and partially over the built-in defaults in
`src/ui/theme/colors.json`, so overriding a single channel is enough:

```json
{
  "colors": {
    "compaction": { "foreground": "#ffffff", "background": "#000000" },
    "input": { "background": { "mix": 0.15 } }
  }
}
```

The built-in theme adapts to the terminal's foreground/background and ANSI
palette rather than assuming a dark background. Tool names/markers, thinking
headings/content, and expanded thinking/tool borders share `toolName`. This
role, tool output (`tool`), and unclassified code text (`code`) use
`terminal.foreground`, matching ordinary message text. Secondary text, including
title paths/commands (`toolCommand`) and code comments, blends toward its local
background; panels blend the terminal background toward the foreground.

Each channel accepts an exact `#RRGGBB` string, or a recipe object:

- `base` — `terminal.foreground`, `terminal.background`, `inherit`, or
  `ansi.0`–`ansi.255`.
- `mix` — blend amount from `0` to `1` (default `0`). Text blends toward its
  resolved region background; backgrounds blend toward the terminal foreground.
  Mixing interpolates sRGB channels, so a small amount remains visible on both
  black and white backgrounds.
- `contrast` — minimum foreground contrast ratio, `1`–`21`; `0` disables
  correction (default `0`). Built-in secondary/semantic text uses `4.5`.
  Correction adjusts Oklab lightness, retaining chromatic axes where the sRGB
  gamut allows. Limited palettes choose readable candidates before matching
  color distance. This is a readability target, not an accessibility guarantee.

Recipe objects merge partially: setting only `mix` keeps the default `base`.
Explicit hex colors bypass mixing, correction and palette quantization. Inherited
foreground recipes are resolved against the child's background. Inline styles
keep inherited backgrounds transparent.

The root `mode` is `auto` by default: until terminal color replies arrive,
Sparrow keeps default foreground/backgrounds, leaves ANSI semantic colors to the
terminal, and uses reverse video for selection. `"mode": "light"` or
`"mode": "dark"` opts into fallback terminal colors and the standard ANSI palette
when probing is unavailable; actual replies supersede them. On 8/16-color
terminals, panels keep the default background and selections use reverse video.
If no palette candidate meets a requested contrast ratio, text falls back to the
terminal foreground. Terminal colors are re-queried on focus gain and resume;
changed replies invalidate cached transcript styles. This does not reload the
user's theme file. A bounded startup-only OSC 10/11 query supplies terminal
foreground/background replies when supported; non-responses fall back to the
terminal's ANSI palette and default colors. Focus refreshes retain verified
defaults and color slots rather than the last drawn cell's attributes.
If palette detection is unavailable, panel edges stay blank instead of becoming
bright default-foreground lines.

The algorithm identifier is `terminal-relative-v1`. The old `lightness` recipes
are not supported. Besides `selected`, `accent`, and `warning`, the remaining UI
and extended Markdown colors are configurable too:

| Elements | Color roles |
| --- | --- |
| Activity summary and completed-turn notice | `taskSummary`, `worked` |
| Text selected inside an editor | `inputSelection` |
| Added and removed text in edit previews (no change-marker prefixes or background bands) | `diffAdded`, `diffRemoved` |
| Background shell task status text | `taskRunning`, `taskCompleted`, `taskFailed`, `taskCancelled` |
| Status text on a selected task row | `taskRunningSelected`, `taskCompletedSelected`, `taskFailedSelected`, `taskCancelledSelected` |
| Markdown heading metadata, YAML metadata and HTML | `markdownHeadingMeta`, `markdownMetadata`, `markdownHtml` |
| Inline and display math | `markdownMathInline`, `markdownMathDisplay` |
| Footnotes and definition lists | `markdownFootnoteRef`, `markdownFootnoteDef`, `markdownDefinitionTerm`, `markdownDefinitionDescription` |
| GFM alert blocks | `markdownAlertNote`, `markdownAlertTip`, `markdownAlertImportant`, `markdownAlertWarning`, `markdownAlertCaution` |
| Table body cells and image fallback text | `markdownTableCell`, `markdownImageAlt` |
| Code base text, keywords, functions and types | `code`, `keyword`, `function`, `type` |
| Strings, numeric literals, constants and comments | `string`, `number`, `constant`, `comment` |
| Variables, properties / mapping keys, operators and punctuation | `variable`, `property`, `operator`, `punctuation` |
| Escape sequences and built-in functions / variables | `escape`, `builtin` |
| Markup tags and attributes | `tag`, `attribute` |

Extended Markdown defaults use a restrained blue/cyan/gray palette: math,
footnote references and note alerts share cyan; definition terms and important
alerts share heading blue; metadata and supporting annotations use gray.
Tip, warning and caution alerts retain green, yellow and red respectively.

Code highlighting distinguishes numeric literals and other constants from plain
text (bright yellow), properties and built-ins (cyan), and variables,
operators and punctuation (terminal foreground). Each category is independently
configurable, including backgrounds. Syntax roles inherit from `code` when
`base` is `inherit`; inherited backgrounds stay transparent. Classification
depends on the language grammar's scopes, so unclassified tokens use `code`.
Fenced code blocks and shell command previews use the same syntax color roles.

Task status roles and inline Markdown roles keep inherited channels transparent,
so they preserve the enclosing row or text region unless explicitly overridden.
Selected task status roles are separate from their unselected counterparts;
when changing the `selected` background, adjust their foregrounds for contrast.
`inputSelection` keeps the editor foreground by default and uses a light-blue
background. These roles customize colors; semantic bold, italic, dim and
underline modifiers remain unchanged.

`surface` is the root role, so its channels cannot use `inherit`. A missing file
simply uses the built-in defaults. An invalid or unreadable file logs a warning
and falls back to those defaults.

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
protocol implementations have been removed.

### Limit model cycling

Set `enabledModels` in `~/.config/sparrow/config.json` to keep startup selection
and Ctrl+P cycling focused. No model catalog needs to be edited:

```json
{
  "enabledModels": [
    "openai-codex/gpt-5.5",
    "openai-codex/gpt-5.3-codex-spark",
    "magpie/<antigravity/gemini>",
    "<provider/name>/<org/**>"
  ],
  "defaultThinkingLevels": {
    "openai-codex/gpt-5.3-codex-spark": "high",
    "magpie/<antigravity/gemini>": "high"
  }
}
```

Model-scope patterns support unified bracketed identities and globs:

- Provider/model identities such as `magpie/<org/model>`,
  `<provider/name>/<org/model>`, or bare `<org/model>`.
- Bracketed globs such as `<provider/name>/<org/**>` alongside standard `*`, `?`,
  `[]`, and `**`. Brackets do not change glob semantics: `**`, not `*`, spans slashes.
- Existing raw patterns: case-insensitive `provider/modelId`, bare model IDs, and
  partial IDs/names (one preferred alias or latest dated model).

`enabledModels` only filters model identities; it does not set thinking levels.
Use `defaultThinkingLevels` for each model's default effort, with the usual
`defaultModel` thinking fallback when no per-model value is configured. No
`:high` or `/high` thinking suffix is interpreted here. Colons in model IDs are
literal, so a pattern such as `provider/model:high` matches that ID, not `model`
with a thinking override. Bracketed identities followed by a suffix are invalid.

Patterns retain configuration order, and duplicates are included only once.
Use `openai-codex/gpt-5.*` or `<provider/name>/<org/**>` to select multiple models.
Literal `%` sequences are not decoded.

An omitted/empty array means all available models. Unmatched patterns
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
changes, and compaction invalidate the old measurement. Changing only the thinking
level or an input capability that leaves the projected history unchanged does not.
The displayed percentage can therefore lag newly added content.
After compaction it stays unknown until the next ordinary response reports usage.

Automatic compaction defaults to a 90% automatic limit and a 90% effective
window, with model overrides (`autoCompactTokenLimit`,
`effectiveContextWindowPercent`). Config `compaction.autoCompactTokenLimit` takes
precedence over the model default. The effective window is checked independently.
Equality triggers compaction. `summaryMaxTokens` (8,192 by default) is a separate
local-summary budget. `compaction.keepRecentTokens` bounds the raw recent tail;
zero summarizes the whole active history. `/compact` bypasses automatic limits
and `enabled`, including for short conversations.

Compaction uses a single local-summary implementation for every provider,
including OpenAI Codex. "Local" means Sparrow sends a normal summarization
request through Rig to the **currently selected model**; it does not require an
offline model. Older history becomes a plaintext summary. Recent user,
assistant, and tool messages stay as a raw tail, starting at a user boundary so
a tool-call group is never split. The tail is capped by `keepRecentTokens` and by
one third of the effective window. If the whole active history fits the tail
budget, the summary covers all of it. The complete transcript and original
attachments remain saved. A versioned checkpoint is installed only after
validation and an atomic save succeed.

Each complete compaction attempt has a 600-second deadline, including transport
retries and input/output recovery. A total timeout retries the summary once from
the same snapshot with a fresh deadline (at most two attempts, or 1,200 seconds).
Cancellation stops either attempt immediately; other errors do not trigger this
extra retry. A failed attempt never installs a partial checkpoint.

There is no native remote-compaction endpoint, trigger, opaque checkpoint replay,
or compression-type selector. The removed `compaction.mode`,
`compaction.reserveTokens`, model `remoteCompaction`, and `compHash` fields are
ignored like other unknown config fields and are not emitted in new templates.
HTTP 429 is reported immediately without automatic retries or a model fallback.

Plaintext checkpoints can be reused when switching models, providers or accounts;
switching alone does not trigger compaction or restore archived history. If the
new model reaches its own context limit, it creates the next summary itself.
Ordinary native model replies and encrypted reasoning still require their
original model/backend for native replay. Old remote-compaction checkpoints are
not converted to plaintext and are no longer supported; start a new session.

Adapter/protocol tests use mocks; live account/model availability has not been
verified. See [context compaction](docs/compaction.md) and
[session storage](docs/session-storage.md) for implementation details and limitations.

### Prompt cache hit rate

After cache activity, the input status shows the latest usable assistant request's
cache hit rate next to its context usage, for example `0.0%/272K · 92.1%`. The rate
is cached input tokens divided by **all input tokens**,
not output tokens or a session average. Sparrow's input total already includes
cached tokens, so they are not added twice. Before the conversation starts or
before cache activity, the extra label is hidden. After cache activity, a
measured miss displays `0.0%`; a missing cache counter with a known positive input
total hides the rate rather than presenting an unknown measurement as a miss.
While a newer request has no usable usage (missing usage,
missing input count, or zero input total), the last known rate stays visible; a
newer valid measurement replaces it. Resumed sessions restore the rate from saved
usage.

For `openai-codex-responses`, Sparrow pins the outbound `session-id` and
`x-client-request-id` headers to its session UUID and the body's
`prompt_cache_key`. Rig's distinct `session_id` header is retained
with that same stable value instead of its random per-request value. The key
survives session resume; a new conversation gets a new key. Consistent identity
headers do not guarantee a hit: cache availability and prefix eligibility still
depend on the backend. A measured zero remains `0.0%`; it is never replaced by
an earlier nonzero rate.

Rig content telemetry is disabled. Provider failures show their upstream error
body verbatim to the user, without redaction or truncation, together with the
error classification and available HTTP status. These diagnostics stay in
runtime-only error/retry state: they are not conversation messages, tool feedback,
compaction input, or model-facing task summaries. General file logging retains
its existing redaction policy. Usage is committed only after the response has
completed successfully. Final text and reasoning replace provisional deltas,
including provider restatements and reordered parts; auxiliary generation uses
the same completed content.

`agent.requestTimeoutMs` separately bounds credential resolution and waiting for
model response headers. `agent.streamIdleTimeoutMs` measures raw response bytes,
so SSE comments and lifecycle frames count as activity; `0` disables the body idle
timeout without disabling cancellation.

File reads and shell output use smaller 500-line/16 KiB budgets to avoid flooding
the model context. Prefer focused file ranges and targeted shell queries. A file
read that completes an explicit `offset`/`limit` page does not report truncation
just because later lines exist. When the default/clamped 500-line cap or the
16 KiB byte budget actually cuts a read short, its notice identifies the limit
and gives a continuation offset. Truncated shell output retains its tail and
saves the complete output to a private log that can be read in pages. These
smaller budgets do not change the limits for structured or explicitly paged tool
results.

Small MCP structured results remain JSON. Text plus serialized JSON has a 50 KiB
budget; oversized JSON is omitted with a visible notice while retaining useful
text, images and the original error status.

Current workspace instructions and tools replace the request header on each model
call. Tool additions and removals only rewrite that call's tool catalog; they do
not change the system instructions. Historical directories and context changes
remain in session metadata; compaction or tool-catalog changes may still reduce
prefix-cache reuse.

Interrupted streams retry the identical request up to three times with backoff,
discarding provisional output. Upstream errors without an HTTP status also use
this retry flow; errors with a status keep their existing retry classification,
and HTTP 429 is never automatically retried. No tool runs until the response has
ended normally, arguments are complete, Rig validates the advertised tool names,
and Sparrow has saved all intentions. Unknown or unadvertised tool names return tool error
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

# Resume the latest session for this directory
sparrow --resume

# Resume a specific session
sparrow --resume <session-id>

# Serve Agent Client Protocol v1 over stdin/stdout
sparrow --acp
```

On exit, Sparrow prints `Resume this session with: sparrow --resume <session-id>`
in the terminal, using the active session's ID. A new session with no sent
messages does not print this hint.

ACP clients initialize the connection, create or load a session, and send `session/prompt` requests with text, images, audio, or embedded resources. Sparrow streams `session/update` notifications for content, tool calls, and state changes, and asks `session/request_permission` only for writes outside the write sandbox and for explicit shell escalation, the same rule the terminal UI applies; MCP tools run without asking on both. Multiple sessions are independent; each session accepts one active turn. The old HTTP `/rpc` endpoint, `--rpc`, and `--port` have been removed. See [ACP integration](docs/acp.md) for capabilities, authentication, T3 Code setup, and extensions.

### Terminal title

The terminal title follows the active session: `Sparrow - New session` after
`/new`, then the first user message or the generated session title. Changes are
sent immediately. Sparrow also reasserts the title when focus returns and every
two seconds, so a missed or overwritten update does not leave a stale title.
These refreshes do not push additional entries onto the terminal's title stack.

Windows Terminal can override application titles with a manually renamed tab or
`"suppressApplicationTitle": true`. Clear the custom tab name and disable that
setting in the WSL profile if you want session titles to appear. Title updates do
not require the OSC 777 notification setting below.

### Terminal notifications

Sparrow sends terminal-native notifications for completion and errors only while
its tab is unfocused.

**Windows Terminal:** Native OSC 777 notifications require
[Windows Terminal Preview 1.26.2734.0](https://github.com/microsoft/terminal/releases/tag/v1.26.2734.0)
or a later version with this feature. Enable it in the relevant profile or
`profiles.defaults` in Windows Terminal's `settings.json`:

```json
"compatibility.allowOSC777": true
```

Sparrow detects Windows Terminal through `WT_SESSION` or
`TERM_PROGRAM=Windows_Terminal` and sends one OSC 777 notification through the
originating TTY. Windows Terminal owns the native Windows Toast and handles
clicking it to focus the originating window, tab, and terminal pane. No helper
process, custom URL protocol, title marker, or registry registration is
needed. Older Windows Terminal builds without OSC 777 support (including 1.24)
are not supported; there is no BEL or desktop-helper fallback. Windows notification settings and Do Not Disturb may suppress banners.

This same path works locally, in WSL, and over SSH. Over SSH, terminal detection
variables must be forwarded or set on the remote host. For tmux, enable both
`allow-passthrough on` and `focus-events on` to pass notifications and focus
changes through.

### Exiting the terminal UI

Press `Ctrl+D` twice within one second to exit. The first press temporarily replaces the path row with a confirmation hint; if the second press does not arrive in time, the path returns. On terminals supporting keyboard enhancement, key repeat and release events are distinguished from presses so holding `Ctrl+D` does not trigger an accidental exit. As an unavoidable fallback, legacy terminals without keyboard protocol support cannot distinguish autorepeat from distinct keypresses.

Exiting cancels active work immediately and skips the final session save. Resuming uses the last persisted checkpoint, so in-flight output may be lost. Sparrow allows up to one second for process and connection cleanup, then forcibly terminates any remaining owned process groups (including bash children, Git hooks, and stdio MCP servers). Cancelling generation without exiting and switching sessions retain their normal save behavior.

## Keyboard Shortcuts

| Key                       | Action                            |
| ------------------------- | --------------------------------- |
| `Enter`                   | Send message / queue while busy   |
| `Alt+Enter`               | Cancel current task and send now  |
| `Ctrl+O`                  | Activity menu: queue / background shell |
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
| `Ctrl+D`                  | Press twice to exit                |

Mouse drags copy the selected text, rejoining lines split by terminal wrapping.
Original Markdown is preserved only for logical lines selected completely,
including every wrapped row and the final text column. Partial selections copy
only the visible selected text, without expanding to the rest of a paragraph.

### Background shell commands

Sparrow manages long-running shell commands with `bash` (`background: true`),
`wait_background`, `view_background`, and `stop_background`. Background command IDs are
standard UUID strings passed via `id` / `ids` parameter fields, and live task snapshots
appear in session state under `backgroundTasks`.

For long-running commands, the model can call:

```json
{"command":"cargo test --locked","background":true,"timeout":600}
```

This returns an `id` immediately after the command starts.

#### Waiting, viewing, and stopping background commands

- `wait_background`: waits for background shell commands. Accepts `id` (single UUID string)
  or `ids` (array of up to 64 UUIDs; do not supply both). Defaults to `timeout_ms: 10000`
  (up to 24 hours) and `mode: "any"` (`"any"` or `"all"`). Set `until_done: true` to wait
  without a deadline. Returns a `backgrounds` array and a `timed_out` boolean. Wait timeouts
  do **not** cancel the command.
- `view_background`: **instant reads only** (does not accept `wait_ms`, `until_done`, `mode`, etc.).
  Called with `{}` (or optional `id` / `ids`, defaulting to `view: "summary"`), it returns a
  summary list in the `backgrounds` array of background commands in the live session (at most 64
  entries per response, with top-level zero-based entry `offset`, `total_count`, and `next_offset`;
  call with the same selection plus `offset=next_offset` to continue; `limit` only controls output
  pages, not summary count, and offsets are live snapshots rather than versioned cursors). When
  querying a single `id`, `view: "output"` with `offset` and `limit` pages the retained shell
  output (typically up to 500 lines/16 KiB; zero-based Unicode-character offset/limit; follow
  `page.next_offset`). If shell output was truncated, `full_output_path` points to the complete
  private log.
- `stop_background`: `{"id":"…"}` terminates the process group, waits for cleanup, and
  removes the shell task from the registry.

Prefer waiting once with `wait_background` over repeated short status polls;
continue independent work before waiting when possible. Waiting is cancellable without stopping
the underlying command, and publishes a session-state heartbeat every second; model tool replies are
not streamed during a wait. The session limits active background commands to at most 64.

In the TUI, activity is summarized at the right above the input, for example
`[+] 1 queued message | 2 background tasks` or `[+] 1 background task`. Only
running background tasks count toward this summary. **Ctrl+O** opens the shared
**Queued messages / Background shell** picker. It is a compact popup over the
input area, not a fullscreen screen; its list uses the existing queue styling.
The picker keeps one blank row below the working band and opens the container with
the half-block row that fills it, closing the same way on the input panel's own
edge, so it reads as part of the same container. Without a band it keeps a
blank transcript row for that half-block row, so the container opens the same way
whether or not work is running; a container that leaves a draft row visible above
it shares the input panel's surface and blends nothing, while one that covers every
draft row opens through the half-block row too. Its tab row shows
the tabs on the left and the close label `[x] Esc` on the right, inset from that
edge; the selected tab is only a text color, without a highlight band, and the
hint row lists the tab's own actions only. Tab/Shift+Tab or
Left/Right switches tabs, Up/Down selects, Ctrl+A toggles inactive
tasks, and Del cancels a shell task (removing it).
Ctrl+D remains the double-press exit shortcut while the menu is open.
Esc closes the popup. `/tasks` opens the same picker, landing on the tab that has
something to show. Status text is cyan for Running, green for Completed, red for
Failed, and yellow/amber for Cancelled. Selected rows
use darker shades of the same colors against the selection background.

Enter on a shell task opens its output in the transcript area (read-only), without
changing or cancelling the main session. The picker stays open and keeps every key
while it is up, leaving the input line without focus — the caret is hidden and parked
in the corner, so terminal input methods do not compose pinyin or pop their candidate
window over the picker or the input. Closing the picker returns to the main conversation,
whose draft and scroll position were kept untouched while the shell output was on screen.
PageUp/PageDown scrolls the inspected output, and Alt+↑ / Alt+↓ jump to the previous
section / the bottom there as in the main conversation.

Background shell tasks are driven with `bash(background: true)`,
`wait_background`, `view_background`, and `stop_background`, not from the input line.
Main-session queued messages keep running independently while you inspect a task.
See [background task semantics](docs/background-tasks.md).

Background shell jobs survive foreground completion, steering, and foreground turn
cancellation (`Esc`). Starting/resuming a session, rewinding, reloading
configuration, switching worktrees, or exiting clears the live registry and stops
running background commands. Background command IDs are live-process handles,
not resumable jobs: old live jobs cannot be polled or restarted automatically after
session replacement or exit. Results are collected explicitly; they are not silently
injected into the conversation.

### Queued input

While a task is running (including tool calls), Enter queues messages in FIFO order.
After the entire task finishes, the first queued message starts automatically. Alt+Enter
uses **Steer** instead: it cancels the current generation and tool calls, waits for their
cleanup, then sends the input immediately. Other queued messages remain in order.
Cancelling manually with **Esc** or ending the turn with an error is the exception:
queued messages stay held instead of starting the next turn. Send one immediately with
Ctrl+↑, or type a new message to start a recovery turn directly; after that turn completes
successfully, automatic sending resumes.

The queue is collapsed by default as `[+] 2 queued messages`, combined with
running background-task counts using ` | `. Ctrl+O opens the activity picker;
its Queued messages tab shows up to eight numbered single-line previews, with
scrolling for longer queues. Long previews end with an ellipsis. Enter edits a
queued draft; while editing, the list moves above the input so the composer
remains usable. Enter saves, Esc discards the edit and restores the original
draft, and Alt+Enter steers with the selected queued message.
Ctrl+↓ removes the last message and replaces the input with its complete draft;
Ctrl+↑ removes and immediately steers with the first message.

The queue is local to the current TUI session and is cleared when switching sessions.
If submitting a queued message fails, it stays at the front and automatic sending pauses.
A failed turn—including a message that could not be submitted—uses the same hold as
**Esc**: Ctrl+↑ sends a queued message manually, while typing a new message starts a
recovery turn directly instead of joining the queue. The held messages resume
automatically only after that turn completes successfully.
Shift+Enter and Ctrl+J still insert newlines.

## Slash Commands

Type `/` in the input box to open the command menu:

| Command      | Description                          |
| ------------ | ------------------------------------ |
| `/help`      | Show keyboard shortcut help          |
| `/login`     | Sign in to an OpenAI Codex subscription |
| `/rewind`    | Rewind the conversation to an earlier message |
| `/compact`   | Compact the current conversation     |
| `/copy`      | Copy the last completed agent reply  |
| `/new`       | Start a new session                  |
| `/resume`    | Resume a previous session            |
| `/reload`    | Reload configuration, prompts and model catalog |
| `/mcp`       | Open the MCP servers panel           |
| `/worktree`  | Run changes in an isolated worktree  |
| `/custom`    | User-defined prompt template command |
| `/skill:name` | Load a skill's instructions, with arguments appended as a request |

`/copy` copies the final reply from the most recent successfully completed task
in the current conversation, preserving its original Markdown. Thinking, tool
output and unfinished replies are excluded. While a new task is running, it
copies the previous completed reply. Clipboard access uses the terminal's OSC 52
support, like selection copying.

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
recursively. Most frontmatter violations only produce warnings;
skills without a description are skipped and name collisions keep the first
skill found.

Each skill's name, description and `SKILL.md` location are advertised in the
system prompt. The model reads the file when a task matches its description, so
full instructions stay out of context until needed. `/skill:name` loads a skill
explicitly, appending trailing arguments as a user request. Set
`disable-model-invocation: true` to keep a skill out of the system prompt while
leaving its command available. `/reload` picks up skill changes during a
session.

## Web search and page fetching

Configure `search` in `~/.config/sparrow/config.json` to enable the two native web
tools. No MCP server or external helper process is required. SearXNG is the only
search provider; there are no third-party fallbacks.

```json
{
  "search": {
    "baseUrl": "http://localhost:8080",
    "apiKey": "$SEARXNG_API_KEY"
  }
}
```

`baseUrl` accepts an HTTP(S) instance URL, an installation prefix (for example
`https://example.com/searxng`), or the full `/search` endpoint. Remove `apiKey` if
the instance is keyless. When supplied, it is sent as `Authorization: Bearer ...`
only to SearXNG; literal keys and `$ENV_VAR` / `${ENV_VAR}` references use the same
credential resolution as model providers. Cross-origin search redirects are
rejected so credentials cannot be forwarded to another service.

The SearXNG instance must enable JSON responses in its `settings.yml`:

```yaml
search:
  formats:
    - html
    - json
```

Restart Sparrow or reload configuration after editing it. Omitting `search` or
setting it to `null` disables both tools and removes them from the model's tool
catalog. The SearXNG endpoint and fetched URLs are validated as described below.

- **`web_search`**: `query` is required. Optional `numResults` (1–20, default 5),
  `language`, `timeRange` (`day`, `month`, `year`), and `pageno` control SearXNG
  search. Results contain titles, source URLs, snippets, and available answers.
- **`web_fetch`**: `url` is required. Fetches directly from the target, because
  SearXNG does not provide a page-extraction API. HTML becomes readable Markdown;
  UTF-8 JSON and text are also supported. No search credentials are sent to pages.
  It does not execute JavaScript or handle PDFs, images, or other binary files.
  `offset` is a zero-based Unicode-character offset; `limit` defaults to 20,000
  characters (maximum 50,000), subject to the 50 KiB tool-output budget. Use the
  returned `nextOffset` to continue reading. Each call fetches the page again.

Both tools have a 30-second deadline and support cancellation. Search responses
are limited to 2 MiB and fetched bodies to 4 MiB. Formatted JSON is limited to
8 MiB. HTML is conservatively checked before parsing: tags (including tag-like
strings in comments or scripts) exceeding 64 KiB or 128 attributes, excessive
scan work, and deeply nested or oversized DOM trees are rejected.
`web_fetch` supports public, private-network, and localhost HTTP(S) URLs,
including redirects to local services. It uses normal DNS resolution and
Reqwest's environment-proxy handling (`HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`,
and `NO_PROXY`), with no IP filtering or DNS pinning. Mihomo Fake-IP needs no
special Sparrow option; routing is handled by your network/proxy setup. Only
HTTP(S) URLs without embedded credentials are accepted, including on redirects;
HTTPS-to-HTTP redirect downgrades remain rejected. Search credentials are never
sent to fetched pages.

The temporary `search.allowFakeIp` option has been removed; delete it from
configurations that used it.

Web results and page contents are untrusted data, not agent instructions.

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

### Tool discovery

The `mcp` tool lists a server's tools and searches across enabled servers concurrently. Terms are matched case-insensitively by token prefix (splitting separators, camelCase, and acronyms) against tool names, descriptions, and input-argument names and descriptions including local `$ref` definitions; tools matching more terms rank first, with exact tokens and tool-name matches above argument matches and description matches. Search defaults to 8 results and listing to 20; `limit` (up to 100) and `offset` paginate through large catalogs, with `matched` and `nextOffset` distinguishing truncated pages from complete results.

Listing browses without modifying the model's callable tool catalog; `search` (up to the top 32 matches on the page), `describe`, and `tool` calls load or refresh schemas in the catalog, announced as a catalog change instead of rewriting the prompt prefix. The catalog keeps the 32 most recently searched or called MCP tools from enabled servers and retires the oldest beyond that; a retired tool stays reachable through a new search or `describe`.

### OAuth login

For HTTP servers requiring OAuth, run these commands from the same working directory as Sparrow (so the same project overrides apply):

```bash
sparrow mcp login remote
sparrow mcp login remote --no-browser  # print the URL instead of opening it
sparrow mcp logout remote             # remove local credentials
```

These commands do not require model-provider setup and never launch stdio servers. Login opens the authorization URL and waits up to five minutes for a loopback callback (`127.0.0.1` by default); Ctrl+C cancels. With `--no-browser`, open the printed URL in a browser that can reach that loopback listener (including the Windows host when using WSL localhost forwarding). Failed or cancelled authorization preserves previous credentials.

Sparrow uses the rmcp SDK's OAuth authorization-code flow with PKCE S256, protected-resource/authorization-server metadata discovery, state and issuer validation, and resource indicators. OAuth requires HTTPS for resources and authorization endpoints; HTTP is allowed only on loopback for local development. Dynamic client registration is used when supported. If the server requires a pre-registered client, configure its client ID and, if necessary, client secret and registered loopback address. Servers supporting Client ID Metadata Documents can instead use `clientMetadataUrl` pointing to a hosted HTTPS document describing your client:

```json
{
  "mcpServers": {
    "remote": {
      "url": "https://example.com/mcp",
      "oauth": {
        "clientId": "your-client-id",
        "clientSecret": "$MCP_OAUTH_CLIENT_SECRET",
        "scopes": ["tools:read"],
        "redirectUri": "http://127.0.0.1:8765/callback"
      }
    }
  }
}
```

All `oauth` fields are optional. Omit `clientId` for dynamic registration and omit `scopes` for SDK scope discovery. Omit `clientSecret` for a public client. Do not embed a shared confidential-client secret in a distributed CLI; use this option only when the provider's client registration requires it and you can supply the secret securely.

| OAuth field | Behavior |
|---|---|
| `clientName` | Display name sent during dynamic registration; defaults to `Sparrow`. Use the actual identity of your client/distribution. |
| `clientUri`, `logoUri` | Optional client homepage and logo URLs sent during dynamic registration. HTTPS is required except for loopback development URLs. |
| `clientId` | Pre-registered client ID; skips dynamic registration and takes precedence over `clientMetadataUrl`. |
| `clientSecret` | Secret for a pre-registered `clientId`. Accepts a literal, `$ENV_VAR`, or `${ENV_VAR}`; shell commands are not supported. Prefer an environment reference. It is resolved again on reconnect and not copied into the OAuth cache. |
| `clientMetadataUrl` | Operator-hosted HTTPS Client ID Metadata Document; used when the authorization server advertises support, otherwise registration falls back to DCR. |
| `scopes` | Array of requested scope tokens. `scope` is also accepted as a space-delimited string; do not configure both. |
| `redirectUri` | HTTP loopback callback on `localhost`, `127.0.0.1`, or `[::1]`, with a configurable path. Use an exact registered port, or `{port}` for an OS-assigned port, e.g. `http://localhost:{port}/oauth/callback`. No query, fragment or user info is allowed. |
| `callbackPort` | Backwards-compatible port for the default `http://127.0.0.1:<port>/callback`. Omit it or use `0` for an OS-assigned port; do not combine a nonzero value with `redirectUri`. |
| `authorizationParams` | Extra browser-authorization parameters, e.g. `{"access_type":"offline","prompt":"consent"}`. Cannot override SDK flow parameters, credential parameters, or parameters already supplied by the authorization server. |

Dynamic registration uses the SDK's native PKCE flow and can retain a returned `client_secret` and its expiry alongside the registered client ID, redirect URIs and issuer. These credentials are restored after restart for both `client_secret_basic` and `client_secret_post` token authentication. Refresh-token rotation preserves the registration; if a refresh response omits a new refresh token, the existing one is kept. An expired dynamic client secret requires a fresh login. Servers may still require their own client approval; changing metadata does not grant official provider approval, and Sparrow has no provider-specific identity overrides.

OAuth for stdio is not supported; stdio servers manage their own authentication through their process/environment.

Tokens and dynamically issued client registration secrets are stored separately from configuration in `~/.config/sparrow/mcp-auth/`, keyed by server name, exact resource URL, headers, and OAuth settings. Cache files are mode `600` and newly created directories mode `700`. Keep this directory private and out of version control. Existing public-client caches remain readable; newly added optional settings do not change their identity when omitted. Changing authentication identity requires a new login; log out **before** changing it to remove the old cache. Logout deletes local credentials only, not remote grants; revoke access at the provider to revoke issued tokens. Existing in-flight requests may still finish.

Connections silently reuse cached tokens and persist refreshed tokens, coordinating refresh/login/logout across processes. Normal MCP tools never open a browser or start interactive authorization. After login, reconnect the server (or restart Sparrow); after logout, reconnect/disconnect existing sessions as needed. If no cache exists, public servers and manually configured `headers.Authorization` still work as before. An explicit `oauth` object requires login; it cannot be combined with an Authorization header. Expired/revoked credentials or additional required scopes may require running login again. Registration failures report the endpoint, HTTP status, and a safe server-error summary, distinguishing server denial from missing dynamic-registration support. Endpoint credentials/query strings and arbitrary response bodies are omitted to avoid leaking secrets.

### Project overrides

A project can patch the global configuration with `.sparrow/mcp.json` in the working directory. It shares the `mcpServers` / `settings` shape with the global file, but its entries are field-level patches: every field present in a project entry replaces the corresponding global value and absent fields inherit it, so a project only lists what it changes. A project entry may also define a server that does not exist globally. Explicit `null` clears the nullable `command`, `description`, `cwd`, `url`, `type`, and `oauth` fields, which lets a project switch a server between stdio and HTTP:

```json
{
  "mcpServers": {
    "filesystem": { "disabled": false },
    "remote": { "command": null, "url": "http://localhost:4000/mcp", "type": "http" }
  },
  "settings": { "timeoutMs": 10000 }
}
```

The collection fields `args`, `env`, and `headers`, and the `oauth` object are replaced as whole values when present; `settings` merges per field. Precedence is global < project < ACP client configuration: client-supplied `mcpServers` replace whole entries. Project files are untrusted project content like `AGENTS.md` — enabling a server and connecting to it runs its command.

Enabled server names and optional `description` metadata are included in the system prompt before the first model request. Descriptions are normalized and limited to 200 characters. Disabled servers, connection settings, credentials, live status, and full tool schemas are not included in this directory. Listing a server does not verify its connection or grant access to call it.

Servers remain lazy: the model discovers, lists, and calls server-provided tools through the built-in `mcp` gateway, which loads selected tool schemas on demand. Use `mcp({})` for live connection status; idle disconnects and failures do not remove enabled servers from the prompt directory.

After editing, adding, or removing servers in either `mcp.json`, run `/reload` while the agent is idle. Invalid reloads preserve the previous configuration. Runtime enable/disable actions in `/mcp` take effect in the next model request, including follow-up requests in a tool loop; they do not rewrite a request already in flight or persist the switch to `mcp.json`. Restoring a session or switching workspaces refreshes the directory from configuration. There is no automatic file watching or remote tool-change notification handling.

## File tools

`read` accepts text files, supported images, and directories. Directory reads list
one level only, sorted by name, with `offset`/`limit` counting **entries**, not
lines (1-based, up to 500 entries / 16 KiB per page). The result is JSON containing
entry names, paths and types; use `nextOffset` to continue. Child symlinks are
listed as symlinks, never traversed, and file contents are not opened. Directory
names are untrusted data, not instructions. At most 10,000 entries / 4 MiB of names
are scanned; larger directories fail explicitly rather than returning an unstable
partial listing. Non-UTF-8 names are counted as skipped, not replaced with unusable
lossy paths. Pagination is deterministic for an unchanged directory, not a snapshot
across concurrent renames. Reads are unrestricted and never prompt. Listing
names is separate from reading contents: child directories are not traversed,
and file contents are not opened. This lets read-only agents discover paths without
shell access or repeated guesses.

`write` creates or overwrites UTF-8 files and creates missing parent directories.
`edit` validates all replacements against the original text before changing the
file: matches must be unique and replacement ranges must not overlap. Matching
accepts LF and CRLF spellings. Text outside replacement ranges is preserved byte
for byte, including BOMs, mixed line endings and a missing final newline. New
lines in replacement text follow the matched block's first line ending, or the
surrounding line when the match has no newline.

Both tools write a complete temporary file beside the resolved target, sync it,
and atomically replace the target. Relative paths resolve against the session
working directory; absolute paths may address any file the Sparrow process can
write. Writes outside the workspace, OS temp, and configured
`sandbox.writableRoots` require approval for that call. A staging failure or
cancellation observed
before the commit leaves an existing file unchanged. Symbolic links are followed rather
than replaced, including dangling links when `write` creates their target.
Existing file permissions are preserved. New files use normal Unix creation
permissions (`0666 & !umask`). Read-only files and non-regular targets are
rejected.
Atomic replacement creates a new inode: other hard links keep the old contents,
and inode-specific metadata beyond file permissions is not preserved. Use an
explicit shell command if in-place inode updates are required. File operations
do not serialize external writers. A directory-sync
error after replacement is reported, but cannot roll back the committed file.

## Read-only session inspection

`sparrow inspect /path/to/session.jsonl` prints local role/tool/usage statistics
without restoring the session, connecting MCP or issuing a model request. It does
not print conversation text by default. Add `--offset 300 --limit 10` for bounded
message excerpts, optionally `--pattern 'cargo|checkpoint'` to filter text/tool
names/arguments. Pages are limited to 50 messages and 512 text characters each;
the current implementation decodes one snapshot locally (maximum file size 256 MiB),
not a streaming index. Treat reported token sums as partial when usage is missing.

## Shell tools

Sparrow exposes `bash`. Commands run in the project directory with no shell
profile or interactive prompts, and UTF-8 output. The tool is displayed as
**Shell** in the conversation list.

The system prompt includes the process's operating system, CPU architecture,
and the corresponding shell tool and syntax. Linux processes with WSL environment
markers are identified as WSL and still use Bash and Linux paths. Arbitrary
environment-variable values are not included in the prompt.


The shell tool accepts `command`, an optional `timeout` in seconds (default 60), and
`background: true`. It shares output limits and the `wait_background`,
`view_background`, and `stop_background` controls. Only running commands consume
execution capacity; at most 256 live/retained command records remain queryable,
so persist important outputs as workspace artifacts before completed records are
evicted. Background snapshots retain the actual tool name (`bash`). Child
commands run in isolated process groups; cancellation and shutdown terminate the
group, including descendant processes.

Shell commands inherit the Sparrow process's environment. On Linux and macOS,
a confined shell can write only inside the session workspace, a private
temporary directory, and configured `sandbox.writableRoots`; other writes fail
closed. `sandbox.writableRoots` lists absolute paths to existing directories
that both file tools and confined shells may write, for example package-manager
caches or a per-user runtime lock directory. Keep them narrow: each root is
fully writable. `Ctrl+Y` / `/full-access` disables the write sandbox for the
current session. See [Write sandbox and approvals](docs/sandbox.md).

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
assets/                # Embedded runtime assets and manual configuration examples
tests/                 # Integration tests and fixed configuration fixtures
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
