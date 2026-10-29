# Windows terminal input

Multiline terminal paste must reach the UI as one `Event::Paste`, never as
characters interleaved with `KeyCode::Enter`. The editor normalizes CRLF and CR
line breaks and waits for a separate Enter before submitting. This applies to
both the conversation UI and first-run setup.

## Crossterm patch

Crossterm 0.29.0 from crates.io enables the terminal's bracketed paste protocol
but its Windows event source only translates native console records. It does
not parse the bracketed paste framing into `Event::Paste`. On Windows Terminal /
ConPTY, the resulting newline key events can submit each pasted line.

`Cargo.toml` therefore patches **all** Crossterm users (including Ratatui) to
`vendor/crossterm`, based on revision
`94ed7154e35d24a2f643c61760e1eb05b8ca9e63` of the official repository,
from [upstream PR #1030](https://github.com/crossterm-rs/crossterm/pull/1030).
The local addition preserves native key modifiers while parsing host-supplied
ANSI sequences; see [PATCHES.md](../vendor/crossterm/PATCHES.md).
Remove the override once a published Crossterm version includes equivalent
Windows VT input and modifier support, after running the regression tests below.

The patch pairs input mode ownership with `EnableBracketedPaste` /
`DisableBracketedPaste`. While active, it clears the VT input bit so conhost
retains native key modifiers, and parses host-supplied ANSI characters through
the shared parser. Native keys bypass the parser only between ANSI sequences;
paste payload stays opaque. It retains mouse capture and restores the prior
VT input bit on disable.
Sparrow already pairs these commands during normal setup/cleanup and
suspend/resume. Keyboard enhancement negotiation remains disabled on Windows.
The startup color probe must restore the mode it observes and replay unrelated
input before `EventStream` takes over.
The shared `ui::disable_bracketed_paste` cleanup also retries the paired command
against a sink after an output failure: the upstream WinAPI restore hook runs
after the ANSI write/flush, so a broken stdout must not strand the VT-input bit.
The original output error is preserved.

This avoids timing-based guesses about paste versus fast typing and does not
change the PowerShell execution or permission configuration. A terminal with
bracketed paste support is required; this does not add clipboard framing to
legacy consoles or hosts which do not send it.

## Images and newlines

Use **Ctrl+V** to paste text or an image.

In Windows Terminal (and other terminals with bracketed paste enabled), pressing
Ctrl+V when the clipboard holds an image emits an empty bracketed paste sequence
(`\x1b[200~\x1b[201~`) because the terminal cannot serialize bitmap data into
text. Sparrow detects this empty paste sequence and reads the system clipboard
directly, without requiring any custom keybindings or changes to Windows Terminal
settings. Terminals that forward raw `Ctrl+V` key events directly also trigger
the same clipboard read.

Encoded PNG/JPEG/GIF/WebP images retain their original bytes. If only native
Windows bitmap formats are offered (such as Win+Shift+S screenshots), Sparrow
uses its native DIB/DIBV5 reader and saves a PNG file in the temporary directory.
The resulting path is inserted into the draft and waits for explicit submission.

**Shift+Enter** inserts a newline using native VK_RETURN key metadata. The
local Crossterm patch keeps VT input off while reading native records because
conhost otherwise converts Shift+Enter to an unmodified CR before decoding.
It preserves Shift on press and release, without interpreting carriage returns
inside bracketed paste as keys.
**Ctrl+J** also inserts a newline. Hosts that discard key metadata and send
identical bytes for Enter and Shift+Enter require a Windows Terminal `sendInput`
binding to distinguish them:

```json
{ "command": { "action": "sendInput", "input": "\u001b[13;2u" }, "keys": "shift+enter" }
```

Add this entry to the terminal's `actions` array (or bind that action through its
keybindings editor). Sparrow accepts this CSI-u sequence on Windows as well.

## Regression checks

On every platform:

```bash
cargo test --locked multiline_paste_never_submits_until_a_separate_enter
cargo test --locked literal_pipelines_and_null_redirects_respect_stage_rules
```

On **native Windows**, also run:

```text
cargo test --locked native_console_paste_waits_for_explicit_enter_and_restores_mode
```

The Windows test launches an isolated child console and injects UTF-16 native
input records through `WriteConsoleInputW`. It exercises the actual Windows
`EventStream`, split paste batches (including shifted CR records), native and
CSI-u Shift+Enter, Unicode and mixed line endings, no submission until explicit
Enter, navigation/control keys, and console-mode restoration
(including write/flush failures during enable and cleanup).
It does not execute PowerShell, use the system clipboard, or inject input into
the developer's console. It cannot run in Linux/WSL builds.

Finally, run Sparrow natively under Windows Terminal / PowerShell 7 and paste a
three-line block with Ctrl+V, Ctrl+Shift+V and the context-menu paste action. The
block should remain in the editor until Enter is pressed separately. Check arrow
keys, Ctrl shortcuts, mouse selection/scrolling, and that the shell behaves
normally after exiting. The console test covers decoding and mode lifecycle,
not the terminal host's own generation of paste framing.
