# Write sandbox and approvals

Sparrow runs file-changing tools in a **workspace-write sandbox** by default.
It limits where writes can land; it is not a read, confidentiality, or network
boundary. The same policy applies to foreground and background shell commands
and to live subagents.

## Writable locations

| Tool | Writable without approval |
| --- | --- |
| `write`, `edit` | The session working-directory subtree and the operating-system temp directory (on Unix, including `/tmp`). |
| `bash` / `pwsh`, `exec` | The session working-directory subtree, a session-private temporary directory, and the platform null device. General OS temp is not writable to a confined command. |

There is no implicit Git-root or parent-directory grant: a session started in a
subdirectory can write only below that subdirectory, not its repository root.
Relative paths resolve against the session working directory. The boundary is
checked on canonical paths; symlinks and `..` components do not grant a wider
boundary.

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

`write`, `edit`, `exec`, and the shell tool accept optional escalation arguments:

```json
{
  "sandbox_permissions": "danger-full-access",
  "justification": "Install the project's system dependency required for the requested build."
}
```

- `sandbox_permissions` must be `"danger-full-access"`.
- `justification` must be a non-empty, concise explanation of at most 4000
  characters describing why the call needs to run outside the sandbox. It is
  shown in the approval dialog.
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
The switch is shared live with subagents and controls newly launched foreground
and background shell jobs. Already-running shells retain their launch-time
kernel restrictions (or their approved unrestricted access); toggling cannot
retroactively grant or revoke their OS token/ruleset.

Full Access turns off the write sandbox for file tools and shell commands, so
writes anywhere the Sparrow process can write no longer prompt. It does not
change what the process can read, what the network allows, or how MCP servers
run.

The toggle is not persisted. A new or resumed session starts with the sandbox
enabled again. `/reload` keeps the current in-process toggle, but restarting
Sparrow resets it. The obsolete `permission` field in `config.json` is silently
ignored on load and reload; no migration or file rewrite is required.
`permissionTimeoutMs` remains in the configuration and controls how long
approval prompts wait.

## Platform enforcement and limits

- **Linux:** confined shell commands run under Landlock. Kernel Landlock ABI 3
  or newer is required. If the kernel cannot enforce the sandbox, the shell
  fails closed instead of silently running unconfined; enable Full Access to
  run it deliberately. Landlock here covers filesystem writes only. It does not
  mediate every metadata operation: `chmod`, extended-attribute changes, and
  timestamp changes are outside its write rules, and writing through a hard
  link can affect an inode that is also reachable elsewhere. Treat this as
  accident prevention, not a hostile-code boundary.
- **Windows:** confined shell commands run with a write-restricted, Low
  integrity token and inheritable capability ACLs/Low labels on the writable
  roots. The restricting SIDs are the workspace, private-temp and NUL
  capabilities, the interactive logon SID needed by the inherited window
  station, and Everyone, which ordinary system DLLs (for example BCrypt)
  require to initialize. Because Everyone is admitted, the DACL alone does not
  fence writes: the Low integrity mandatory label denies write-up to normal
  user files. Locations that grant Everyone write *and* do not enforce a
  Medium-or-higher integrity label (notably non-NTFS or network volumes) are
  outside the boundary. Local NTFS or ReFS is required for the writable roots;
  unsupported filesystems, UNC paths and network drives fail closed. Workspace
  capability ACEs are stable per root; the temporary-directory capability is
  private to that session. While a confined child runs, Sparrow holds a
  workspace ACL lease under `~/.local/state/sparrow/acl/`: before applying the
  workspace capability ACE, `Everyone` delete-child deny, and Low mandatory
  label in one atomic `SetSecurityInfo` call, the helper records the
  directory's file identity (`VolumeSerialNumber:FileIndex`) and canonical
  pre-sandbox security descriptor under an exclusive `.ctl.lock` file and holds
  a shared `.active.lock` handle for the child's lifetime. A root-coordination
  lock rejects overlapping parent/child workspace leases until the other root's
  live helpers and pending recovery journal are cleared; identical roots can
  share a lease. When the last concurrent helper for that workspace exits,
  Sparrow verifies that the current
  descriptor still matches its committed sandbox image, restores the
  pre-sandbox DACL and mandatory label (propagating inheritance cleanup to
  unprotected descendants while preserving protected child DACLs), and retires
  the journal. If a helper crashes or is terminated, the kernel drops its
  `.active.lock` handle and the next sandbox run for that workspace recovers
  automatically; if an external user or administrator changed the workspace ACL
  outside the lease, recovery fails closed and retains the journal rather than
  overwriting those permissions. Releases through 0.11.1 did not journal or
  restore these workspace changes. A complete unjournaled legacy root policy is
  rejected before setup, rather than saved as the new baseline. After stopping
  older instances, `sparrow repair-windows-sandbox <workspace>` backs up the
  observed root descriptor and removes the exact workspace capability grant,
  delete-child deny and Low label, propagating cleanup to unprotected children.
  The repair uses the same root coordination and compare-before-restore journal;
  custom access rules are retained. A mandatory label overwritten by an old
  release cannot be reconstructed without a pre-sandbox backup. This remains
  partial file-effect enforcement, not complete process isolation: hard links, filesystem metadata, custom
  explicit rules added to newly created files during the run, and
  world-writable Low-integrity locations can have effects beyond a pathname. A
  private desktop, a kill-on-close Job Object, and a debug-object
  kill-on-debugger-exit fence own the process lifetime (the latter closes the
  startup cancellation window, including for Store-installed PowerShell).
  Shells can observe that they are being debugged; application exceptions are
  still passed to their normal handlers. If confinement setup or ACL lease
  verification fails, the command is refused rather than run without it; see
  `src/core/sandbox/windows/validation_tests.rs` for native regression coverage.
- **Other platforms:** kernel-backed shell confinement is not supported. Shell
  commands fail closed unless Full Access is enabled, and `write`/`edit` still
  use the in-process path boundary and approvals described above.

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
