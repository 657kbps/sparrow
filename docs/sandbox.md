# Write sandbox and approvals

Sparrow runs shell commands in a **workspace-write sandbox** by default.
It limits where writes can land; it is not a read, confidentiality, or network
boundary. The shell tool (`bash`) is the single file-writing primitive.

## Permission modes

Sparrow has two session permission modes:

| Mode | Policy |
| --- | --- |
| `workspace_write` | The default. Shell commands are confined to the workspace, its Git metadata directories, a private temporary directory, and configured `sandbox.writableRoots`. Writes outside those roots fail, and explicit escalation may require approval. |
| `full_access` | The write sandbox is disabled and shell commands execute without permission prompts. |

The system prompt lists every mode and its restrictions but never states which
mode is active. Instead, a bounded `[runtime permission notice]` is injected
into the model conversation before the first user message and appended whenever
the mode changes. Changes take effect immediately, including while a turn is
running: tool authorization reads the current mode, and a tool-call boundary is
used to append a pending notice without splitting an assistant tool-call group
from its results. Later notices are appended after the existing conversation,
so mode changes do not rewrite earlier context or the system prompt. The latest
notice is authoritative.

The session's private temporary directory is announced the same way: one
`[runtime sandbox notice]` before the first user message carries its absolute
path, and a replacement sandbox (for example after switching sessions) appends
`changed from ... to ...` at the next message boundary, so the model neither
guesses a scratch path nor keeps using a removed one. The path never enters the
system prompt, whose sandbox section only describes the policy and points at
`$TMPDIR`.

## Writable locations

A confined `bash` command may write to:

- the session working-directory subtree;
- the enclosing repository's Git metadata directories (`--git-dir` and
  `--git-common-dir` when inside a linked worktree or repository subdirectory);
- a session-private temporary directory (`$TMPDIR`, `$TMP`, `$TEMP`);
- configured `sandbox.writableRoots`; and
- the platform null device.

General OS temp is not writable to a confined command.

There is no implicit working-tree parent grant: a session started in a
subdirectory or an external Git worktree (such as `~/.t3/worktrees/...` or
`~/.local/share/sparrow/worktrees/...`) can modify working-tree files only below
its session working directory, never the main checkout's working tree or sibling
worktrees. When the session directory belongs to a valid Git repository or
linked worktree, Sparrow automatically derives the repository's Git metadata
directories (`gitdir` and `commondir`) so `git status`, `git add`, `git commit`,
`git rebase`, and `git stash` work inside the sandbox without manual
`writableRoots` configuration. Switching to a newly created worktree with
`/worktree` updates the sandbox workspace and derived Git roots together.

Relative paths resolve against the session working directory. The boundary is
checked on canonical paths; symlinks and `..` components do not grant a wider
boundary. Configured `sandbox.writableRoots` are explicit grants; they are the
only outside working-tree roots that do not prompt.

### Additional writable roots

`sandbox.writableRoots` in `config.json` adds explicit directories that confined
shell commands may write without approval:

```json
{
  "sandbox": {
    "writableRoots": ["/home/me/.cache/go-build", "/home/me/.cache/pnpm"]
  }
}
```

Entries must be absolute paths whose deepest existing ancestor is a directory.
Sparrow resolves them through symlinks, deduplicates them, and validates them at
session start and on `/reload`; an existing non-directory path (such as a
regular file) fails the session or reload instead of silently granting nothing,
while a directory that has not been created yet is accepted and takes effect for
shell confinement as soon as it exists on disk. Keep roots narrow and prefer a
project-local cache directory when one is sufficient.

Package managers often need a lock or cache outside the checkout. For pnpm 12
on Linux, the store-operation lock defaults to `$XDG_RUNTIME_DIR`; prefer
setting `XDG_RUNTIME_DIR` to a dedicated subdirectory or a directory inside the
workspace for that command rather than adding all of `/run/user/<uid>` to
`writableRoots` (see below). Caches under `XDG_CACHE_HOME`, `XDG_STATE_HOME`,
and `XDG_DATA_HOME` are not granted implicitly.

Writes to any other location are outside the sandbox:

- A confined shell cannot write outside its roots. The command may fail with a
  permission error after partial work or other side effects. Sparrow never
  automatically reruns a failed command outside the sandbox; retrying is an
  explicit decision by the model and the user.
- The sandbox boundary is enforced per command before execution. It does not
  inspect the command. The model can request one-call escalation explicitly, as
  described below; that is the only way a shell command runs outside the roots
  in `workspace_write` mode.

## Requesting one-call escalation

`bash` accepts optional escalation arguments:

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
- Approval applies to that call: choosing **Allow once** runs the command
  unconfined once. Denial leaves the sandbox in place.
- Escalated execution is a new execution, not a replay of an earlier confined
  attempt. If an earlier attempt failed or was interrupted, it may have already
  changed remote state, made network requests, or partially written files.
  Inspect those side effects before retrying.

## Session Full Access

`Ctrl+Y` or `/full-access` toggles **Full Access** for the current session. A
warning is shown at the right of the path footer while it is active. Approval
dialogs for explicit shell escalation (`sandbox_permissions:
"danger-full-access"`) also offer a session-wide allow choice, which enables
Full Access; allowing only once keeps the sandbox in place for later calls.

Full Access turns off the write sandbox for shell commands, so writes anywhere
the Sparrow process can write no longer fail on the fence or prompt. It does not
change what the process can read, what the network allows, or how MCP servers
run.

Switching to Full Access also releases an outstanding TUI approval as an
allow-once reply. The waiting tool was asking for permission to cross the
sandbox boundary, which Full Access already grants; leaving the dialog open
would block the tool on a decision that can no longer change the outcome. The
reply is scoped to that call, not recorded as a new session-wide choice, and the
mode change itself is announced by the next runtime notice. Switching back to
`workspace_write` re-enables the sandbox for later calls.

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
  and networking, but restricts file writes to the workspace, derived Git
  metadata directories, the private temporary directory, configured writable
  roots, and the null device, while explicitly denying writes to protected Git
  paths (`.git/hooks`, `.git/config`, `config.worktree`, and worktree `.git`
  pointer files). Initialization happens in the child before `exec`, so the
  shell and its descendants inherit the restriction. Seatbelt is a
  system-provided mechanism; if it cannot be initialized, the command fails
  closed.

### Differences from Codex and Landlock union-only limits

Sparrow's `writableRoots` shares its configuration name with Codex, but the
underlying Linux enforcement differs in a critical way:

- **Landlock is purely additive (union-only):** On Linux, Sparrow runs as a
  single binary and confines child shells directly with Landlock
  `LANDLOCK_RULE_PATH_BENEATH` rules rather than spawning an external mount
  namespace wrapper such as `bubblewrap` (`bwrap`). In the Linux kernel's
  Landlock evaluation (`walk_to_root`), any write permission granted on a parent
  directory is inherited by every descendant beneath it; Landlock has no deny
  rule and cannot carve out a read-only subtree inside a writable directory.
- **Consequences for `.git` on Linux:** Codex switches to `bwrap` on Linux so it
  can bind-mount `.git` read-only inside a writable workspace. Because Sparrow
  uses Landlock without mount namespaces on Linux, a writable workspace or
  derived Git metadata root in a Linux shell (`bash`) also permits writes to
  `.git/hooks` and `.git/config` inside that `.git` directory, whereas the macOS
  Seatbelt profile denies those protected paths. Treat Linux shell confinement
  as accident prevention rather than protection against a command that
  deliberately modifies Git hooks or repository configuration.
- **Avoid broad runtime roots such as `/run/user/<uid>`:** Because Landlock
  write rules include `REMOVE_FILE` and `MAKE_SOCK` across the entire granted
  subtree, adding a shared runtime root like `/run/user/1000` (`$XDG_RUNTIME_DIR`)
  to `sandbox.writableRoots` allows confined shell commands to unlink and
  replace live IPC sockets (Wayland, PipeWire, D-Bus, `ssh-agent`, `gpg-agent`)
  under that directory. Always scope `writableRoots` to a tool-specific cache or
  subdirectory.

## Reads, network, and MCP are not confined

The sandbox limits writes only:

- Shell commands can read anything the Sparrow process can read. Reads never
  prompt.
- Shell commands, `web_search`, `web_fetch`, and MCP servers have unrestricted
  network access. There is no network sandbox, DNS filtering, or proxy policy
  imposed by Sparrow.
- MCP servers and their tools run outside this sandbox. Their commands, file
  access, credentials, and network calls are governed by their own
  configuration and runtime behavior, not by the workspace-write boundary.
  Sparrow therefore never asks for approval before an MCP tool call, in the
  terminal UI or over ACP; review the server itself.
- Shell commands inherit the process environment. The sandbox does not hide
  secrets from readable files or environment variables.

Because reads and network access remain available, the sandbox is not a
confidentiality boundary and does not stop deliberate exfiltration by code the
user chooses to run. Review shell commands, MCP servers, and escalation
justifications accordingly.
