# Built-in Tools, Skills, and Inspection

## Shell Tool (`bash`)

Sparrow exposes `bash` as its file and shell primitive. Commands run in the project directory with no shell profile or interactive prompts, and UTF-8 output. The tool is displayed as **Shell** in the conversation list.

The system prompt includes the process's operating system, CPU architecture, and the corresponding shell tool and syntax. Linux processes with WSL environment markers are identified as WSL and still use Bash and Linux paths. Arbitrary environment-variable values are not included in the prompt.

`bash` accepts `command`, an optional `timeout` in seconds (default `60`), and optional escalation arguments (`sandbox_permissions: "danger-full-access"` with a `justification`) described in [Write sandbox and approvals](sandbox.md). Truncated shell output retains its tail (last 500 lines / 16 KiB) and saves the complete output to a private log whose path is reported in the result. Child commands run in isolated process groups. A normally completed command releases its group, so background descendants (for example `nohup ... &` with redirected output) keep running for the rest of the session; a quiet inherited stdout/stderr pipe from a background process does not keep the tool waiting. Switching sessions (`/new`, `/resume`) or exiting Sparrow terminates released background groups. Cancellation, timeout, and shutdown terminate active tool process groups, including descendant processes.

Shell commands inherit the Sparrow process's environment. On Linux and macOS, a confined shell can write only inside the session workspace, its Git metadata directories, `/tmp`, and configured `sandbox.writableRoots`; other writes fail closed. `sandbox.writableRoots` lists absolute paths to existing directories that confined shells may write. `Ctrl+Y` / `/full-access` disables the write sandbox for the current session.

## Web Search and Page Fetching (`web_search`, `web_fetch`)

Configure `search` in `~/.config/sparrow/config.json` to enable the two native web tools. No MCP server or external helper process is required. SearXNG and Tavily are supported as search providers, and multiple providers can be listed in priority order:

```json
{
  "search": [
    {
      "type": "tavily",
      "apiKeys": ["$TAVILY_API_KEY_1", "$TAVILY_API_KEY_2"]
    },
    {
      "type": "searxng",
      "baseUrl": "https://example.com/searxng",
      "apiKey": "$SEARXNG_API_KEY"
    }
  ]
}
```

`search` is an ordered array of providers: the first provider that returns results answers the call, and later entries act as fallbacks when a provider fails. If every provider fails, the tool reports an error naming each provider without echoing response bodies or credentials.

`baseUrl` accepts an HTTP(S) instance URL, an installation prefix (for example `https://example.com/searxng`), or the full `/search` endpoint. Remove `apiKey` if the SearXNG instance is keyless. When supplied, it is sent as `Authorization: Bearer ...` only to that SearXNG service. Tavily defaults to `https://api.tavily.com`; set `baseUrl` to use a compatible proxy. Literal keys and `$ENV_VAR` / `${ENV_VAR}` references use the same credential resolution as model providers.

Tavily accepts one or more keys in `apiKeys`. Calls rotate through the keys round-robin; when a key hits an authentication, rate-limit, usage-limit, or server error, the next key is tried for that call. If all keys fail, the next configured provider is used. Keys are sent only as `Authorization: Bearer ...` to the Tavily service. Cross-origin SearXNG redirects are rejected and Tavily redirects are refused so credentials cannot be forwarded.

The SearXNG instance must enable JSON responses in its `settings.yml`:

```yaml
search:
  formats:
    - html
    - json
```

Restart Sparrow or reload configuration after editing it. Omitting `search` or setting it to `null` disables both tools and removes them from the model's tool catalog.

- **`web_search`**: `query` is required. Optional `maxResults` (1–20, default 5), `language`, and `timeRange` (`day`, `month`, `year`) control the search. Results contain titles, source URLs, snippets, and available answers.
- **`web_fetch`**: `url` is required. Fetches directly from the target, independently of the configured search providers. HTML becomes readable Markdown; UTF-8 JSON and text are also supported. No search credentials are sent to pages. It does not execute JavaScript or handle PDFs, images, or other binary files. `offset` is a zero-based Unicode-character offset; `limit` defaults to 20,000 characters (maximum 50,000), subject to the 50 KiB tool-output budget. Use the returned `nextOffset` to continue reading. Each call fetches the page again.

Both tools have a 30-second deadline and support cancellation. Search responses are limited to 2 MiB, fetched bodies to 4 MiB, and formatted JSON to 8 MiB. HTML is conservatively checked before parsing: tags (including tag-like strings in comments or scripts) exceeding 64 KiB or 128 attributes, excessive scan work, and deeply nested or oversized DOM trees are rejected. `web_fetch` supports public, private-network, and localhost HTTP(S) URLs, including redirects to local services, using normal DNS resolution and Reqwest's environment-proxy handling (`HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY`). Only HTTP(S) URLs without embedded credentials are accepted, including on redirects; HTTPS-to-HTTP redirect downgrades remain rejected. Web results and page contents are untrusted data, not agent instructions.

## Skills

A skill is a directory containing `SKILL.md` with frontmatter and instructions, plus optional bundled scripts, references, and assets:

```text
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

Sparrow scans `~/.config/sparrow/skills/` and `~/.agents/skills/`, plus `.sparrow/skills/` in the working directory and `.agents/skills/` there and in its ancestors up to the git root. Directories holding `SKILL.md` are discovered recursively. Most frontmatter violations only produce warnings; skills without a description are skipped and name collisions keep the first skill found.

Each skill's name, description, and `SKILL.md` location are advertised in the system prompt. The model reads the file with `bash` when a task matches its description, so full instructions stay out of context until needed. `/skill:name` loads a skill explicitly, appending trailing arguments as a user request. Set `disable-model-invocation: true` to keep a skill out of the system prompt while leaving its command available. `/reload` picks up skill changes during a session.

## Read-Only Session Inspection

`sparrow inspect /path/to/session.jsonl` prints local role/tool/usage statistics without restoring the session, connecting MCP, or issuing a model request. It does not print conversation text by default. Add `--offset 300 --limit 10` for bounded message excerpts, optionally `--pattern 'cargo|checkpoint'` to filter text/tool names/arguments. Pages are limited to 50 messages and 512 text characters each; the current implementation decodes one snapshot locally (maximum file size 256 MiB), not a streaming index. Treat reported token sums as partial when usage is missing.
