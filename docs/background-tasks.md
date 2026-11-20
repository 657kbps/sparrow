# Background Shell Tasks

Background shell tasks are started by the `bash` tool with `background: true`.
They belong to the current session and continue running after the foreground
turn finishes. They are suitable for tests, builds, development servers, and
other long-running commands.

## Starting a task

```json
{"command":"cargo test --locked","background":true,"timeout":600}
```

`timeout` is in seconds and defaults to 60; reaching the limit terminates the
command and records a failure. The tool returns a standard UUID `id` immediately.
The session state exposes a `backgroundTasks` snapshot.

The limits are:

- At most 64 background commands may run concurrently in one session. Only
  running commands consume execution capacity.
- At most 256 command records are retained. Completed records may be evicted;
  important results should be written to workspace files.
- Background commands use the same sandbox and working directory as foreground
  commands, and still pass through tool permission checks at launch.

## `wait_background`

```json
{"ids":["<id-1>","<id-2>"],"mode":"all","timeout_ms":10000}
```

- Accept one `id` or up to 64 UUIDs in `ids`, but not both.
- `mode` is `any` (default; return when any selected command ends) or `all`
  (return when every selected command ends). Failed and cancelled commands count
  as ended; a returned result does not imply success.
- `timeout_ms` defaults to 10,000 and has a maximum of 86,400,000 (24 hours).
- `until_done: true` waits without a deadline. A timeout or cancelled wait stops
  only the wait; it does not cancel the underlying command.
- The response contains `backgrounds` snapshots and `timed_out`.
- While waiting, Sparrow refreshes the state revision once per second. The model
  receives only the final tool result, not intermediate streaming results.

Prefer one `wait_background` call over short polling. Continue independent work
before waiting when no result is needed yet.

## `view_background`

`view_background` reads immediately and accepts no wait parameters such as
`wait_ms`, `until_done`, or `mode`.

A summary request uses the default `view: "summary"`:

```json
{"offset":0}
```

The response contains `backgrounds`, `offset`, `total_count`, and `next_offset`.
A page holds at most 64 entries. An optional `id` or `ids` selects one or more
commands. `limit` does not control summary length. The list is a live snapshot;
adding or removing commands can change entry offsets.

To read one command's retained output:

```json
{"id":"<command-id>","view":"output","offset":0,"limit":4096}
```

Output pages require exactly one `id`. `offset` and `limit` count Unicode
characters; `offset` starts at zero and `limit` defaults to and is capped at
4096. `page.output` is the current page, and `page.next_offset` points to the
next page or is `null` when complete. Output becomes available when the command
finishes; a running command may have no readable output yet. Paging has no
version lock, so output may change while a command is running.

## `stop_background`

```json
{"id":"<command-id>"}
```

`stop_background` terminates the command's process group, waits for cleanup, and
removes it from the background list. Concurrent calls to stop the same command
all wait for the shared cleanup result; one caller cannot cause another to report
completion early. Unknown IDs return an error.

## Output retention

Foreground and background shell commands share the output policy: normally the
last 500 lines and at most 16 KiB are retained. In a background summary,
`output` is a short preview, `output_chars` is the character count of retained
text, and `output_truncated` reports whether the preview was truncated. When the
retained output exceeds its limit, the result text includes
`[Output truncated. Full output: <path>]`, and `full_output_path` names a private
complete log.

Use `read` to page through the complete log. The log contains only output
captured by this command; it does not restore content already discarded by
another tool. Review logs for sensitive information before sharing them.

The TUI shell viewer displays the complete retained output rather than the short
background preview. Important results should still be written to workspace files
rather than relying on command records that can be evicted.

## Lifecycle

- Foreground completion, foreground cancellation, `steer`, Escape, and ACP
  `session/cancel` do not stop a background command.
- `stop_background` stops only the selected command and does not undo file
  changes or remote side effects that already occurred.
- Session replacement or resume, reload, rewind, workspace switching, ACP
  `session/close`, and process exit stop running background commands and clear
  the active registry.
- IDs are valid only in the live session. A restart or resume cannot reconnect
  to or automatically restart an old command.
- Commands run in separate process groups. Stop and exit cleanup include
  descendant processes.

## TUI and ACP

The input-area summary counts queued user messages and running background
commands, for example:

```text
[+] 1 queued message | 2 background tasks
```

- `Ctrl+O` or `/tasks` opens the **Queued messages / Shell** window.
- `Tab`/`Shift+Tab` or `Left`/`Right` switch tabs; `Up`/`Down` select entries;
  `Ctrl+A` toggles inactive tasks.
- `Enter` opens read-only shell output; `PageUp`/`PageDown` scroll it. `Esc`
  closes the viewer and returns to the main session with its draft and scroll
  position preserved.
- `Del` stops the selected shell command and removes it from the list. `Ctrl+D`
  still requires two presses within one second to exit Sparrow.

ACP clients read `backgroundTasks` through the `_sparrow/session` `state`
action and stop one command with the same extension's `stop_background` action.
Both are available during a turn. See [ACP v1 Integration](acp.md).
