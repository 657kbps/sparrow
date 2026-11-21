# Write sandbox and approvals

Sparrow runs file-changing tools in a **workspace-write sandbox** by default.
It limits where writes can land; it is not a read, confidentiality, or network
boundary. The same policy applies to foreground and background shell commands.

## Permission modes

Sparrow has three session permission modes:

| Mode | Policy |
| --- | --- |
| `read_only` | Only read and search tools are allowed. `write`, `edit`, shell, MCP, and other non-read tools are denied without a permission prompt; a session-wide allow cannot lift the mode. |
| `workspace_write` | The default. Writes and shell commands are confined to the workspace, a private temporary directory, and configured `sandbox.writableRoots`. Outside-workspace writes, explicit shell escalation, and other non-read tools may require approval. |
| `full_access` | The write sandbox is disabled and non-read tools execute without permission prompts. |

The system prompt lists every mode and its restrictions but never states which
mode is active. Instead, a bounded `[runtime permission notice]` is injected
into the model conversation before the first user message and appended whenever
the mode changes. Changes take effect immediately, including while a turn is
running: tool authorization reads the current mode, and a tool-call boundary is
used to append a pending notice without splitting an assistant tool-call group
from its results. Later notices are appended after the existing conversation,
so mode changes do not rewrite earlier context or the system prompt. The latest
notice is authoritative.

## Writable locations

| Tool | Writable without approval |
| --- | --- |
| `write`, `edit` | The session working-directory subtree, the operating-system temp directory (on Unix, including `/tmp`), and configured `sandbox.writableRoots`. |
| `bash` | The session working-directory subtree, a session-private temporary directory, configured `sandbox.writableRoots`, and the platform null device. General OS temp is not writable to a confined command. |

There is no implicit Git-root or parent-directory grant: a session started in a
subdirectory can write only below that subdirectory, not its repository root.
Relative paths resolve against the session working directory. The boundary is
checked on canonical paths; symlinks and `..` components do not grant a wider
boundary. Configured `sandbox.writableRoots` are explicit grants; they are the
only outside roots that do not prompt.

### Additional writable roots

`sandbox.writableRoots` in `config.json` adds explicit directories that file
tools and confined shell commands may write without approval:

```json
{
  "sandbox": {
    "writableRoots": ["/run/user/1000", "/home/me/.cache/pnpm"]
  }
}
```

Entries must be absolute paths to existing directories. Sparrow resolves them
through symlinks, deduplicates them, and validates them at session start and on
`/reload`; an invalid list fails the session or reload instead of silently
granting nothing. The roots apply to `write`, `edit`, and foreground and
background shell commands. They are an explicit widening of the write fence:
each root is fully writable, including any repository metadata such as `.git`
inside it. Keep roots narrow and prefer a project-local cache directory when
one is sufficient.

Package managers often need a lock or cache outside the checkout. For pnpm 12
on Linux, the store-operation lock is under `$XDG_RUNTIME_DIR`; adding that
directory here, or setting `XDG_RUNTIME_DIR` to a directory inside the workspace
for that command, avoids an escalation prompt. Caches under `XDG_CACHE_HOME`,
`XDG_STATE_HOME`, and `XDG_DATA_HOME` are not granted implicitly.

Writes to any other location are outside the sandbox:

- `write` and `edit` automatically show an approval dialog for one call. No
  special tool argument is needed. The canonical target is captured for the
  prompt and checked again before the write. Changed targets are rejected. This
  trusted-code check narrows but does not eliminate filesystem TOCTOU races;
  file tools are an in-process fence, not a kernel security boundary.
- A confined shell cannot write outside its roots. The command may fail with a
  permission error after partial work or other side effects. Sparrow never
  automatically reruns a failed command outside the sandbox; retrying is an
  explicit decision by the model and the user.

## Requesting one-call escalation

`write`, `edit`, and the shell tool accept optional escalation arguments:

```json
{
  "sandbox_permissions": "danger-full-access",
  "justification": "Install the project's system dependency required for the requested build."
}
```

- `sandbox_permissions` must be `"danger-full-access"`.
- `justification` must be a non-empty, concise explanation of at most 4000
  characters describing why the call needs to run outside the sandbox. It is
  shown in the approval request.
- Approval applies to that tool call only. Denial leaves the sandbox in place.
- For a shell command, escalation reruns the command unconfined. This is a new
  execution, not a replay of the confined attempt: the earlier attempt may have
  already changed remote state, made network requests, or partially written
  files. Request escalation explicitly rather than assuming a sandbox failure
  is safe to retry.

## Session Full Access

`Ctrl+Y` or `/full-access` toggles **Full Access** for the current session. A
warning is shown at the right of the path footer while it is active. Approval
dialogs also offer a session-wide allow choice, which enables Full Access.

Full Access turns off the write sandbox for file tools and shell commands, so
writes anywhere the Sparrow process can write no longer prompt. It does not
change what the process can read, what the network allows, or how MCP servers
run.

Switching to Full Access also releases an outstanding TUI approval as an
allow-once reply. The waiting tool was asking for permission to cross the
sandbox boundary, which Full Access already grants; leaving the dialog open
would block the tool on a decision that can no longer change the outcome. The
reply is scoped to that call, not recorded as a new session-wide choice, and the
mode change itself is announced by the next runtime notice. Switching to
`read_only` does the opposite: a pending non-read approval is denied so the old
dialog cannot authorize an operation the new mode forbids.

The switch is not persisted. A new or resumed session starts in
`workspace_write` with the sandbox enabled again, and receives a new runtime
notice for that mode. `/reload` keeps the current in-process toggle, but
restarting Sparrow resets it.

`permissionTimeoutMs` (180000 by default, and it must be greater than 0)
bounds only the terminal UI's approval dialog: an unanswered dialog is
withdrawn and the waiting tool call fails as automatically denied. ACP clients
are asked through `session/request_permission` instead and answer on their own
schedule; Sparrow keeps waiting until the turn ends or the connection closes,
either of which resolves the request as denied.

## Platform enforcement and limits

- **Linux:** confined shell commands run under Landlock. Kernel Landlock ABI 3
  or newer is required. If the kernel cannot enforce the sandbox, the shell
  fails closed instead of silently running unconfined; enable Full Access to
  run it deliberately. Landlock here covers filesystem writes only. It does not
  mediate every metadata operation: `chmod`, extended-attribute changes, and
  timestamp changes are outside its write rules, and writing through a hard
  link can affect an inode that is also reachable elsewhere. Landlock also
  receives a path-beneath rule for each configured writable root. Treat this
  as accident prevention, not a hostile-code boundary.
- **macOS:** confined shell commands use the Seatbelt sandbox through the
  system `sandbox_init` entry point. The profile allows reads, process creation,
  and networking, but restricts file writes to the workspace, the private
  temporary directory, configured writable roots, and the null device.
  Initialization happens in the child before `exec`, so the shell and its
  descendants inherit the restriction.
  Seatbelt is a system-provided mechanism; if it cannot be initialized, the
  command fails closed.

## Reads, network, and MCP are not confined

The sandbox limits writes only:

- `read` and file inspection performed by shell commands can access anything the
  Sparrow process can read. Reads never prompt.
- Shell commands, `web_search`, `web_fetch`, and MCP servers have unrestricted
  network access. There is no network sandbox, DNS filtering, or proxy policy
  imposed by Sparrow.
- MCP servers and their tools run outside this sandbox. Their commands, file
  access, credentials, and network calls are governed by their own
  configuration and runtime behavior, not by the workspace-write boundary.
- Shell commands inherit the process environment. The sandbox does not hide
  secrets from readable files or environment variables.

Because reads and network access remain available, the sandbox is not a
confidentiality boundary and does not stop deliberate exfiltration by code the
user chooses to run. Review shell commands, MCP servers, and escalation
justifications accordingly.
