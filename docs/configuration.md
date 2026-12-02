# Configuration

Configuration, sessions, default logs, user themes, and UI home-path abbreviations all use the system home directory (explicit log-directory overrides still apply). Configuration files live under `~/.config/sparrow/`:

- **`config.json`** — Default model (`provider/model[/thinkingLevel]`), timeouts, sandbox writable roots, and other global settings.
- **`models.json`** — Model providers, API endpoints, keys, and model definitions.
- **`theme.json`** — Optional TUI color overrides.
- **`mcp.json`** — Optional MCP server definitions (see [MCP servers](mcp.md)).

The files `assets/config.example.json` and `assets/models.example.json` are **manual examples only**: they are not embedded or installed as runtime defaults. Tests use separate fixed inputs in `tests/fixtures/`.

## First-Run Setup Wizard

On first interactive run (when `models.json` is missing), Sparrow opens a setup wizard before creating a session. Headless `--acp` never starts the wizard: complete interactive setup or create `models.json` before using it.

The wizard has two steps; model discovery runs automatically between them:

1. **Configure a provider.** Choose a Rig provider preset or `custom` for an OpenAI-compatible service. Presets fill `rigProvider`, Base URL, API type, and the provider's API-key environment variable name. Use `↑`/`↓` or the mouse wheel to scroll, `PgUp`/`PgDn` to page, and `Home`/`End` to jump through the provider list. The list shows provider names only; unsupported native Anthropic/Gemini formats are omitted. Review the provider name, URL, API type, and optional key; include any reverse-proxy prefix in the URL. The wizard accepts a full `/models` URL and saves the service base required by the selected Rig dialect, removing the discovery suffix and any version already included in SDK paths. `rigProvider` stays internal to the preset rather than appearing as a form field. `Ctrl+P` reopens the provider list. Keys are masked; `$ENV_VAR` and `${ENV_VAR}` references are supported. The wizard shows the concrete variable name (for example `OPENAI_API_KEY`), and preselects its reference if set. `Ctrl+U` clears a field. Literal keys are saved in `models.json`; prefer environment references to avoid storing secrets.
2. **Enable models, or finish manually.** After automatic discovery, all returned models are selected initially. Use `↑`/`↓`, `PgUp`/`PgDn`, `Space` to toggle, and `A` to select/deselect all. At least one model must remain enabled. `Enter` saves and starts a **new session**, with the first enabled model as the default. If discovery fails or returns no models, the wizard instead explains how to complete `providers["<name>"].models` in `models.json`. Press `B` to correct the provider and retry, or `Enter` to save an incomplete provider and exit. In that case no session starts: add model definitions and restart Sparrow. Startup rejects an incomplete setup rather than silently choosing a built-in model.

`Esc` or `Ctrl+C` cancels setup without saving.

Existing model configuration is not replaced and skips the wizard. Discovery lists model IDs, not guaranteed capabilities: models without metadata use conservative text-only, non-reasoning settings (`32,768` context tokens and `4,096` output tokens). Review `models.json` for provider-specific context limits, vision, and reasoning support. Providers without an OpenAI-compatible `/models` endpoint can be configured manually using `assets/`.

Both initial loading and `/reload` require an existing `models.json`; if it is missing, Sparrow reports that setup is required instead of creating a provider. If only `config.json` is missing, normal loading creates global settings using a default model resolved from the existing catalog; reload uses those settings in memory without creating files. Existing configuration files are not rewritten.

## Model References and Thinking Levels

Model references in `defaultModel` and `auxiliaryModel` use strict `provider/model[/thinkingLevel]` (bare model IDs are not accepted; the thinking suffix can be omitted). Wrap provider names or model IDs containing slashes in angle brackets, for example `custom-provider/<deepseek/deepseek-flash>/high`, `<custom/provider>/model/low`, or `<custom/provider>/<namespace/model>/high`. Literal `%` sequences are not decoded in these configuration references; ACP model option values retain their existing percent-encoding rules. The old `defaultProvider` and `defaultThinkingLevel` fields are no longer used.

Model identities in `defaultThinkingLevels` mapping keys and `enabledModels` share the same component parser and bracketed syntax: `<provider/name>/<org/model>` or `magpie/<org/model>`. `enabledModels` also accepts bare `<org/model>` where unambiguous. Legacy unbracketed namespaced model IDs remain supported in identity contexts.

Thinking settings use built-in values: `off`, `minimal`, `low`, `medium`, `high`, `xhigh`, or `max`. In `defaultThinkingLevels`, keys accept bracketed model identities the same as other references, while the thinking level remains the mapping value. Keys must include a provider and must not include a thinking suffix; malformed references reject loading/reloading rather than silently ignoring the override:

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

In a model definition in `models.json`, `thinkingLevelMap` maps those built-in keys to display labels, e.g. `{"off": "Thinking off", "high": "Thinking on"}`. A nonempty map lists the supported levels; `null` disables a key. Display labels appear in the UI and ACP option names, but configuration values, stored selections, ACP option values, and provider requests always use the built-in values.

Unknown fields in these files, including nested settings, are silently ignored. Known fields still undergo type and value validation, and loading does not rewrite existing files. The same unknown-field tolerance applies to `mcp.json`. In `theme.json`, unknown roles and root fields are ignored, but color recipe fields are validated.

Legacy `compat` model/provider fields and `toolGrammars` settings are rejected; remove them explicitly when adopting the new configuration. Existing files are not automatically rewritten. Sessions with old provider replay state are rejected rather than silently losing encrypted reasoning.

## Providers (`models.json`)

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

`rigProvider` chooses the Rig dialect independently of the catalog label. All OpenAI-format dialects in the bundled Rig registry are accepted, including `openai`, `deepseek`, `xiaomimimo`, `groq`, `openrouter`, `ollama`, and `chatgpt`; canonical names such as `deepseek/openai` are also accepted. Native Anthropic and Gemini formats are not supported. `api` selects a compatible route (ChatGPT requires `openai-codex-responses`). Copilot's completions preset preserves Rig's model-based routing (Codex models use Responses); it requires an exchanged Copilot session token, not a GitHub OAuth token. API keys can be written directly or referenced from environment variables with `$ENV_VAR`.

## OpenAI Codex Subscription Login and Catalog

Run `/login` and confirm **ChatGPT subscription — Device code**. Rig 0.44.0 owns device authorization, credential decoding, and refresh. Browser/PKCE login is no longer supported. `Esc` cancels login independently of agent work.

The default cache is `~/.config/sparrow/chatgpt-auth.json`. A provider can set an absolute `oauthCachePath` in `models.json`. Sparrow wraps Rig's cache writes in private staging files, atomic replacement, and a cross-process `.lock` file. Unix caches must have mode `0600`; symlink caches are rejected. Ordinary generation never starts interactive login, even if refresh fails.

`openai-codex-responses` selects Rig's ChatGPT subscription provider at `https://chatgpt.com/backend-api/codex`. With no `apiKey`, it uses the OAuth cache. An explicitly configured `apiKey: "$CHATGPT_ACCESS_TOKEN"` instead supplies an access token (not an OpenAI API key) and is not refreshed by Sparrow. Public OpenAI API keys use `openai-completions` or `openai-responses` at `https://api.openai.com/v1`; the two credential types are not interchangeable.

After login, `Ctrl+P` selects a bundled Codex model. Login does not synchronize the model catalog. Old `auth.json` is neither imported nor deleted: sign in again with Rig, leaving the original credential file intact.

Sparrow loads a bundled Codex catalog at startup and overlays any user overrides from `models.json`. Catalog presence is **not** a guarantee that your subscription has access to a model; Codex models become selectable only after local login. Models for explicitly keyless local/custom providers remain selectable without login.

Existing `models.json` is never rewritten. Its provider settings and per-model fields take priority over bundled data; Codex model entries merge by ID. For example, this overrides one model's token limit without maintaining the catalog:

```json
{
  "providers": {
    "openai-codex": {
      "models": [{ "id": "gpt-5.5", "maxTokens": 32768 }]
    }
  }
}
```

Provider encoding, streaming, and provider-native reasoning replay come from Rig Core 0.44.0. Sparrow uses HTTP/SSE only, JSON-schema function tools, and complete request snapshots.

## Limit Model Cycling (`enabledModels`)

Set `enabledModels` in `~/.config/sparrow/config.json` to keep startup selection and `Ctrl+P` cycling focused without editing the model catalog:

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

- Provider/model identities such as `magpie/<org/model>`, `<provider/name>/<org/model>`, or bare `<org/model>`.
- Bracketed globs such as `<provider/name>/<org/**>` alongside standard `*`, `?`, `[]`, and `**`. Brackets do not change glob semantics: `**`, not `*`, spans slashes.
- Existing raw patterns: case-insensitive `provider/modelId`, bare model IDs, and partial IDs/names (one preferred alias or latest dated model).

`enabledModels` only filters model identities; it does not set thinking levels. Use `defaultThinkingLevels` for each model's default effort, with the usual `defaultModel` thinking fallback when no per-model value is configured. No `:high` or `/high` thinking suffix is interpreted here. Colons in model IDs are literal, so a pattern such as `provider/model:high` matches that ID, not `model` with a thinking override. Bracketed identities followed by a suffix are invalid.

Patterns retain configuration order, and duplicates are included only once. Use `openai-codex/gpt-5.*` or `<provider/name>/<org/**>` to select multiple models. Literal `%` sequences are not decoded.

An omitted/empty array means all available models. Unmatched patterns produce log warnings; if no pattern matches, cycling remains unrestricted. Invalid glob syntax rejects configuration loading/reloading. Cycling still checks provider credentials. New sessions keep the configured default if it is in scope, otherwise choose the first scoped model. Existing/resumed conversations retain their current model, even outside the scope; the next `Ctrl+P` enters the scope. Auxiliary models are unaffected. Apply manual edits with `/reload`.

## TUI Theme (`theme.json`)

An optional `~/.config/sparrow/theme.json` customizes TUI colors. It is loaded once at TUI startup and is never created automatically; edit the file and restart Sparrow to apply changes (no hot reload). Values merge recursively and partially over the built-in defaults in `src/ui/theme/colors.json`, so overriding a single channel is enough:

```json
{
  "colors": {
    "compaction": { "foreground": "#ffffff", "background": "#000000" },
    "input": { "background": { "mix": 0.15 } }
  }
}
```

The built-in theme adapts to the terminal's foreground/background and ANSI palette rather than assuming a dark background. Tool names/markers, thinking headings/content, and expanded thinking/tool borders share `toolName`. This role, tool output (`tool`), and unclassified code text (`code`) use `terminal.foreground`, matching ordinary message text. Secondary text, including title paths/commands (`toolCommand`) and code comments, blends toward its local background; panels blend the terminal background toward the foreground.

Each channel accepts an exact `#RRGGBB` string, or a recipe object:

- `base` — `terminal.foreground`, `terminal.background`, `inherit`, or `ansi.0`–`ansi.255`.
- `mix` — blend amount from `0` to `1` (default `0`). Text blends toward its resolved region background; backgrounds blend toward the terminal foreground. Mixing interpolates sRGB channels, so a small amount remains visible on both black and white backgrounds.
- `contrast` — minimum foreground contrast ratio, `1`–`21`; `0` disables correction (default `0`). Built-in secondary/semantic text uses `4.5`. Correction adjusts Oklab lightness, retaining chromatic axes where the sRGB gamut allows. Limited palettes choose readable candidates before matching color distance. This is a readability target, not an accessibility guarantee.

Recipe objects merge partially: setting only `mix` keeps the default `base`. Explicit hex colors bypass mixing, correction, and palette quantization. Inherited foreground recipes are resolved against the child's background. Inline styles keep inherited backgrounds transparent.

The root `mode` is `auto` by default: until terminal color replies arrive, Sparrow keeps default foreground/backgrounds, leaves ANSI semantic colors to the terminal, and uses reverse video for selection. `"mode": "light"` or `"mode": "dark"` opts into fallback terminal colors and the standard ANSI palette when probing is unavailable; actual replies supersede them. On 8/16-color terminals, panels keep the default background and selections use reverse video. If no palette candidate meets a requested contrast ratio, text falls back to the terminal foreground. Terminal colors are re-queried on focus gain and resume; changed replies invalidate cached transcript styles. See [Terminal color probing and SSH](terminal-colors.md).

The algorithm identifier is `terminal-relative-v1`. The old `lightness` recipes are not supported. Configurable UI and extended Markdown roles include:

| Elements | Color roles |
| --- | --- |
| Activity summary and completed-turn notice | `taskSummary`, `worked` |
| Text selected inside an editor | `inputSelection` |
| Added and removed text in edit previews (no change-marker prefixes or background bands) | `diffAdded`, `diffRemoved` |
| Background shell task status text | `taskRunning`, `taskCompleted`, `taskFailed`, `taskCancelled` |
| Status text on a selected task row | `taskRunningSelected`, `taskCompletedSelected`, `taskFailedSelected`, `taskCancelledSelected` |
| Markdown heading metadata, YAML metadata, and HTML | `markdownHeadingMeta`, `markdownMetadata`, `markdownHtml` |
| Inline and display math | `markdownMathInline`, `markdownMathDisplay` |
| Footnotes and definition lists | `markdownFootnoteRef`, `markdownFootnoteDef`, `markdownDefinitionTerm`, `markdownDefinitionDescription` |
| GFM alert blocks | `markdownAlertNote`, `markdownAlertTip`, `markdownAlertImportant`, `markdownAlertWarning`, `markdownAlertCaution` |
| Table body cells and image fallback text | `markdownTableCell`, `markdownImageAlt` |
| Code base text, keywords, functions, and types | `code`, `keyword`, `function`, `type` |
| Strings, numeric literals, constants, and comments | `string`, `number`, `constant`, `comment` |
| Variables, properties / mapping keys, operators, and punctuation | `variable`, `property`, `operator`, `punctuation` |
| Escape sequences and built-in functions / variables | `escape`, `builtin` |
| Markup tags and attributes | `tag`, `attribute` |

Extended Markdown defaults use a restrained blue/cyan/gray palette: math, footnote references, and note alerts share cyan; definition terms and important alerts share heading blue; metadata and supporting annotations use gray. Tip, warning, and caution alerts retain green, yellow, and red respectively.

Code highlighting distinguishes numeric literals and other constants from plain text (bright yellow), properties and built-ins (cyan), and variables, operators, and punctuation (terminal foreground). Each category is independently configurable, including backgrounds. Syntax roles inherit from `code` when `base` is `inherit`; inherited backgrounds stay transparent. Fenced code blocks and shell command previews use the same syntax color roles.

Task status roles and inline Markdown roles keep inherited channels transparent, so they preserve the enclosing row or text region unless explicitly overridden. Selected task status roles are separate from their unselected counterparts; when changing the `selected` background, adjust their foregrounds for contrast. `inputSelection` keeps the editor foreground by default and uses a light-blue background. These roles customize colors; semantic bold, italic, dim, and underline modifiers remain unchanged.

`surface` is the root role, so its channels cannot use `inherit`. A missing file simply uses the built-in defaults. An invalid or unreadable file logs a warning and falls back to those defaults.

## Context Usage, Compaction, and Request Controls

The context percentage shows the latest completed model request's total token usage. Before each model call, automatic compaction follows Codex CLI's accounting: it starts with the latest compatible server total (input plus output, including reasoning), then estimates only subsequently added user messages and tool results. Local text uses a coarse four-bytes-per-token estimate; supported images have a separate bounded estimate. Encrypted reasoning and provider replay metadata are not charged again on top of measured usage. See [Context Compaction](compaction.md) and [Session Storage](session-storage.md) for full details.

After cache activity, the input status shows the latest usable assistant request's cache hit rate next to its context usage, for example `0.0%/272K · 92.1%`. The rate is cached input tokens divided by **all input tokens** (which already include cached tokens). Before cache activity, the extra label is hidden; after cache activity, a measured miss displays `0.0%`. Resumed sessions restore the rate from saved usage.

For `openai-codex-responses`, Sparrow pins the outbound `session-id` and `x-client-request-id` headers to its session UUID and the body's `prompt_cache_key` (retaining Rig's `session_id` header with the same value). The key survives session resume; a new conversation gets a new key. Consistent identity headers do not guarantee a hit: cache availability and prefix eligibility still depend on the backend.

Rig content telemetry is disabled. Provider failures show their upstream error body verbatim to the user, without redaction or truncation, together with the error classification and available HTTP status; general file logging retains its redaction policy. Usage is committed only after the response has completed successfully.

- `agent.requestTimeoutMs` separately bounds credential resolution and waiting for model response headers.
- `agent.streamIdleTimeoutMs` measures raw response bytes, so SSE comments and lifecycle frames count as activity; `0` disables the body idle timeout without disabling cancellation.
- Interrupted streams retry the identical request up to three times with backoff, discarding provisional output. HTTP 429 is never automatically retried. No tool runs until the response has ended normally, arguments are complete, Rig validates the advertised tool names, and Sparrow has saved all intentions. Truncation, filtering, unknown finish reasons, and malformed arguments fail closed.
