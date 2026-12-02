# Terminal UI and CLI Usage

## Launching Sparrow

```bash
# Launch the terminal UI (new session by default)
sparrow

# Resume the latest session for this directory
sparrow --resume

# Resume a specific session
sparrow --resume <session-id>

# Serve Agent Client Protocol v1 over stdin/stdout
sparrow --acp

# Print read-only statistics for a saved session snapshot
sparrow inspect /path/to/session.jsonl
```

On exit, Sparrow prints `Resume this session with: sparrow --resume <session-id>` in the terminal, using the active session's ID. A new session with no sent messages does not print this hint.

For ACP mode details, capabilities, authentication, and T3 Code setup, see [ACP v1 Integration](acp.md).

## Terminal Title and Notifications

The terminal title follows the active session: `Sparrow - New session` after `/new`, then the first user message or the generated session title. Changes are sent immediately. Sparrow also reasserts the title when focus returns and every two seconds, so a missed or overwritten update does not leave a stale title. These refreshes do not push additional entries onto the terminal's title stack.

Windows Terminal (when running Sparrow under WSL) can override application titles with a manually renamed tab or `"suppressApplicationTitle": true`; clear the custom tab name and disable that setting in the WSL profile if you want session titles to appear.

Sparrow sends terminal-native notifications for completion and errors only while its tab is unfocused.

- **Windows Terminal (WSL):** Native OSC 777 notifications require Windows Terminal Preview 1.26.2734.0 or later with `"compatibility.allowOSC777": true` in the profile or `profiles.defaults`. Sparrow detects Windows Terminal via `WT_SESSION` or `TERM_PROGRAM=Windows_Terminal` and sends one OSC 777 notification through the originating TTY. Older Windows Terminal builds without OSC 777 support (including 1.24) are not supported; there is no BEL or desktop-helper fallback.
- **SSH and tmux:** Over SSH, terminal detection variables must be forwarded or set on the remote host. For tmux, enable both `allow-passthrough on` and `focus-events on` to pass notifications and focus changes through.

## Exiting the Terminal UI

Press `Ctrl+D` twice within one second to exit. The first press temporarily replaces the path row with a confirmation hint; if the second press does not arrive in time, the path returns. On terminals supporting keyboard enhancement, key repeat and release events are distinguished from presses so holding `Ctrl+D` does not trigger an accidental exit. Legacy terminals without keyboard protocol support cannot distinguish autorepeat from distinct keypresses.

Exiting cancels active work immediately and skips the final session save. Resuming uses the last persisted checkpoint, so in-flight output may be lost. Sparrow allows up to one second for process and connection cleanup, then forcibly terminates any remaining owned process groups (including bash children, Git hooks, and stdio MCP servers). Cancelling generation without exiting and switching sessions retain their normal save behavior.

## Keyboard Shortcuts and Selection

| Key | Action |
| --- | --- |
| `Enter` | Send message / queue while busy |
| `Alt+Enter` | Cancel current task and send now |
| `Ctrl+O` | Activity menu: queue / background shell |
| `Ctrl+↓` | Restore last queued message to input |
| `Ctrl+↑` | Cancel task and send first queued message |
| `Shift+Enter` / `Ctrl+J` | New line |
| `Ctrl+V` | Paste text or image |
| `Ctrl+C` | Copy and clear input |
| `↑` / `↓` | Input history |
| `Ctrl+P` | Switch model |
| `Shift+Tab` | Cycle thinking level |
| `Ctrl+R` | Session list |
| `` Ctrl+` `` | MCP servers panel |
| `Esc` | Close popup / cancel generation |
| `Esc Esc` | Rewind to an earlier message |
| `PageUp` / `PageDown` | Scroll messages |
| `Alt+↓` / `Alt+↑` | Jump to bottom / previous message |
| `Ctrl+D` | Press twice to exit |

Mouse drags copy the selected text, rejoining lines split by terminal wrapping. Original Markdown is preserved only for logical lines selected completely, including every wrapped row and the final text column. Partial selections copy only the visible selected text, without expanding to the rest of a paragraph.

## Slash Commands

Type `/` in the input box to open the command menu:

| Command | Description |
| --- | --- |
| `/help` | Show keyboard shortcut help |
| `/login` | Sign in to an OpenAI Codex subscription |
| `/rewind` | Rewind the conversation to an earlier message |
| `/compact` | Compact the current conversation |
| `/copy` | Copy the last completed agent reply |
| `/new` | Start a new session |
| `/resume` | Resume a previous session |
| `/reload` | Reload configuration, prompts, and model catalog |
| `/mcp` | Open the MCP servers panel |
| `/worktree` | Run changes in an isolated worktree |
| `/custom` | User-defined prompt template command |
| `/skill:name` | Load a skill's instructions, with arguments appended as a request |

`/copy` copies the final reply from the most recent successfully completed task in the current conversation, preserving its original Markdown. Thinking, tool output, and unfinished replies are excluded. While a new task is running, it copies the previous completed reply. Clipboard access uses the terminal's OSC 52 support, like selection copying.

## Background Shell UI

In the TUI, activity is summarized at the right above the input, for example `[+] 1 queued message | 2 background tasks` or `[+] 1 background task`. Only running background tasks count toward this summary. `Ctrl+O` (or `/tasks`) opens the shared **Queued messages / Background shell** picker over the input area.

- `Tab`/`Shift+Tab` or `Left`/`Right` switches tabs, `↑`/`↓` selects, `Ctrl+A` toggles inactive tasks, and `Del` cancels a shell task (removing it). `Esc` closes the popup, and `Ctrl+D` remains the double-press exit shortcut.
- `Enter` on a shell task opens its output in the transcript area (read-only), without changing or cancelling the main session. Closing the picker returns to the main conversation with its draft and scroll position intact. `PageUp`/`PageDown` and `Alt+↑`/`Alt+↓` scroll the inspected output as in the main conversation.
- Status text is cyan for Running, green for Completed, red for Failed, and yellow/amber for Cancelled.

See [Background Shell Tasks](background-tasks.md) for tool-level semantics (`bash`, `wait_background`, `view_background`, `stop_background`).

## Queued Input

While a task is running (including tool calls), `Enter` queues messages in FIFO order. After the entire task finishes, the first queued message starts automatically. `Alt+Enter` uses **Steer** instead: it cancels the current generation and tool calls, waits for their cleanup, then sends the input immediately while keeping other queued messages in order.

Cancelling manually with `Esc` or ending the turn with an error (including a failed submission) holds queued messages instead of starting the next turn automatically. Send one manually with `Ctrl+↑`, or type a new message to start a recovery turn directly; after that turn completes successfully, automatic sending resumes.

The queue is collapsed by default above the input (`[+] 2 queued messages`). `Ctrl+O` opens the activity picker, whose Queued messages tab shows up to eight numbered single-line previews with scrolling for longer queues. `Enter` edits a queued draft (`Enter` saves, `Esc` discards, `Alt+Enter` steers). `Ctrl+↓` removes the last message and restores its complete draft to the editor; `Ctrl+↑` removes and immediately steers with the first message.

The queue is local to the current TUI session and is cleared when switching sessions.
