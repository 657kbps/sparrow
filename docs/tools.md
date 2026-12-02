# Built-in Tools, Skills, and Inspection

## File Tools (`read`, `write`, `edit`)

`read` accepts text files, supported images, and directories. File reads use 500-line / 16 KiB budgets by default to avoid flooding model context; a read that completes an explicit `offset`/`limit` page does not report truncation just because later lines exist, while truncated reads identify the limit and give a continuation offset.

Directory reads list one level only, sorted by name, with `offset`/`limit` counting **entries**, not lines (1-based, up to 500 entries / 16 KiB per page). The result is JSON containing entry names, paths, and types; use `nextOffset` to continue. Child symlinks are listed as symlinks, never traversed, and file contents are not opened. Directory names are untrusted data, not instructions. At most 10,000 entries / 4 MiB of names are scanned; larger directories fail explicitly rather than returning an unstable partial listing. Non-UTF-8 names are counted as skipped, not replaced with unusable lossy paths. Pagination is deterministic for an unchanged directory, not a snapshot across concurrent renames. Reads are unrestricted and never prompt.

`write` creates or overwrites UTF-8 files and creates missing parent directories. `edit` validates all replacements against the original text before changing the file: matches must be unique and replacement ranges must not overlap. Matching accepts LF and CRLF spellings. Text outside replacement ranges is preserved byte for byte, including BOMs, mixed line endings, and a missing final newline. New lines in replacement text follow the matched block's first line ending, or the surrounding line when the match has no newline.

Both tools write a complete temporary file beside the resolved target, sync it, and atomically replace the target. Relative paths resolve against the session working directory; absolute paths may address any file the Sparrow process can write. Writes outside the workspace, OS temp, and configured `sandbox.writableRoots` require approval for that call. A staging failure or cancellation observed before the commit leaves an existing file unchanged. Symbolic links are followed rather than replaced, including dangling links when `write` creates their target. Existing file permissions are preserved; new files use normal Unix creation permissions (`0666 & !umask`). Read-only files and non-regular targets are rejected. Atomic replacement creates a new inode, and file operations do not serialize external writers.

## Shell Tool (`bash`)

Sparrow exposes `bash`. Commands run in the project directory with no shell profile or interactive prompts, and UTF-8 output. The tool is displayed as **Shell** in the conversation list.

The system prompt includes the process's operating system, CPU architecture, and the corresponding shell tool and syntax. Linux processes with WSL environment markers are identified as WSL and still use Bash and Linux paths. Arbitrary environment-variable values are not included in the prompt.

`bash` accepts `command`, an optional `timeout` in seconds (default `60`), and `background: true`. Truncated shell output retains its tail and saves the complete output to a private log that can be read in pages. Only running commands consume execution capacity; at most 256 live/retained command records remain queryable, so persist important outputs as workspace artifacts before completed records are evicted. Background snapshots retain the actual tool name (`bash`). Child commands run in isolated process groups; cancellation and shutdown terminate the group, including descendant processes.

Shell commands inherit the Sparrow process's environment. On Linux and macOS, a confined shell can write only inside the session workspace, a private temporary directory, and configured `sandbox.writableRoots`; other writes fail closed. `sandbox.writableRoots` lists absolute paths to existing directories that both file tools and confined shells may write. `Ctrl+Y` / `/full-access` disables the write sandbox for the current session. See [Write sandbox and approvals](sandbox.md) and [Background Shell Tasks](background-tasks.md).

## Web Search and Page Fetching (`web_search`, `web_fetch`)

Configure `search` in `~/.config/sparrow/config.json` to enable the two native web tools. No MCP server or external helper process is required. SearXNG is the only search provider; there are no third-party fallbacks.

```json
{
  "search": {
    "baseUrl": "http://localhost:8080",
    "apiKey": "$SEARXNG_API_KEY"
  }
}
```

`baseUrl` accepts an HTTP(S) instance URL, an installation prefix (for example `https://example.com/searxng`), or the full `/search` endpoint. Remove `apiKey` if the instance is keyless. When supplied, it is sent as `Authorization: Bearer ...` only to SearXNG; literal keys and `$ENV_VAR` / `${ENV_VAR}` references use the same credential resolution as model providers. Cross-origin search redirects are rejected so credentials cannot be forwarded to another service.

The SearXNG instance must enable JSON responses in its `settings.yml`:

```yaml
search:
  formats:
    - html
    - json
```

Restart Sparrow or reload configuration after editing it. Omitting `search` or setting it to `null` disables both tools and removes them from the model's tool catalog.

- **`web_search`**: `query` is required. Optional `numResults` (1–20, default 5), `language`, `timeRange` (`day`, `month`, `year`), and `pageno` control SearXNG search. Results contain titles, source URLs, snippets, and available answers.
- **`web_fetch`**: `url` is required. Fetches directly from the target, because SearXNG does not provide a page-extraction API. HTML becomes readable Markdown; UTF-8 JSON and text are also supported. No search credentials are sent to pages. It does not execute JavaScript or handle PDFs, images, or other binary files. `offset` is a zero-based Unicode-character offset; `limit` defaults to 20,000 characters (maximum 50,000), subject to the 50 KiB tool-output budget. Use the returned `nextOffset` to continue reading. Each call fetches the page again.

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

Each skill's name, description, and `SKILL.md` location are advertised in the system prompt. The model reads the file when a task matches its description, so full instructions stay out of context until needed. `/skill:name` loads a skill explicitly, appending trailing arguments as a user request. Set `disable-model-invocation: true` to keep a skill out of the system prompt while leaving its command available. `/reload` picks up skill changes during a session.

## Read-Only Session Inspection

`sparrow inspect /path/to/session.jsonl` prints local role/tool/usage statistics without restoring the session, connecting MCP, or issuing a model request. It does not print conversation text by default. Add `--offset 300 --limit 10` for bounded message excerpts, optionally `--pattern 'cargo|checkpoint'` to filter text/tool names/arguments. Pages are limited to 50 messages and 512 text characters each; the current implementation decodes one snapshot locally (maximum file size 256 MiB), not a streaming index. Treat reported token sums as partial when usage is missing.
