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
revision `94ed7154e35d24a2f643c61760e1eb05b8ca9e63` of the official repository,
from [upstream PR #1030](https://github.com/crossterm-rs/crossterm/pull/1030).
The patch is pinned, not a moving branch. Cargo.lock records the source; an
initial source build needs access to that Git repository as well as crates.io.
Remove the override once a published Crossterm version includes equivalent
Windows VT input support, after running the regression tests below.

The patch pairs VT input mode ownership with `EnableBracketedPaste` /
`DisableBracketedPaste`, feeds VT characters through the shared ANSI parser,
and retains native handling for non-VT records. It also bridges mouse capture
between the two transports and restores the prior VT input bit on disable.
Sparrow already pairs these commands during normal setup/cleanup and
suspend/resume. Keyboard enhancement negotiation remains disabled on Windows.
The startup color probe must restore the mode it observes (which may now already
include VT input) and replay unrelated input before `EventStream` takes over.
The shared `ui::disable_bracketed_paste` cleanup also retries the paired command
against a sink after an output failure: the upstream WinAPI restore hook runs
after the ANSI write/flush, so a broken stdout must not strand the VT-input bit.
The original output error is preserved.

This avoids timing-based guesses about paste versus fast typing and does not
change the PowerShell execution or permission configuration. A terminal with
bracketed paste support is required; this does not add clipboard framing to
legacy consoles or hosts which do not send it.

## Regression checks

On every platform:

```bash
cargo test --locked multiline_paste_never_submits_until_a_separate_enter
cargo test --locked readonly_pipelines_and_null_redirects_need_exact_approval
```

On **native Windows**, also run:

```text
cargo test --locked native_console_paste_waits_for_explicit_enter_and_restores_mode
```

The Windows test launches an isolated child console and injects UTF-16 native
input records through `WriteConsoleInputW`. It exercises the actual Windows
`EventStream`, split paste batches, Unicode and mixed line endings, no submission
until explicit Enter, navigation/control keys, and console-mode restoration
(including write/flush failures during enable and cleanup).
It does not execute PowerShell, use the system clipboard, or inject input into
the developer's console. It cannot run in Linux/WSL builds.

Finally, run Sparrow natively under Windows Terminal / PowerShell 7 and paste a
three-line block with Ctrl+V, Ctrl+Shift+V and the context-menu paste action. The
block should remain in the editor until Enter is pressed separately. Check arrow
keys, Ctrl shortcuts, mouse selection/scrolling, and that the shell behaves
normally after exiting. The console test covers decoding and mode lifecycle,
not the terminal host's own generation of paste framing.
