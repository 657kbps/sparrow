# Local Crossterm patch

Baseline: crossterm-rs/crossterm commit
`94ed7154e35d24a2f643c61760e1eb05b8ca9e63` (upstream PR #1030).
Source, examples, tests, manifest, README and MIT license are copied without
build artifacts or repository metadata.

Sparrow needs Windows bracketed paste parsing alongside native key modifiers.
The local changes are:

- `src/event/sys/windows.rs`: bracketed-paste enable saves the previous VT input
  bit and clears it while active. `ReadConsoleInputW` then receives native key
  metadata. Disable restores the saved bit, including after output failure.
  Expose whether bracketed paste parsing is active independently of that bit.
- `src/event/sys/parse.rs`: expose whether the ANSI parser has pending bytes.
- `src/event/sys/windows/parse.rs`: preserve press/release kind when completing
  native UTF-16 surrogate pairs.
- `src/event/source/windows.rs`: activate the hybrid parser while bracketed
  paste is enabled, even with VT input off. Between ANSI sequences route native
  virtual-key records through the native decoder, retaining modifiers on press
  and release. Keep separate press/release surrogate buffers for interleaved
  native Unicode records. ESC and pending ANSI/paste payload continue through
  the parser.

With VT input enabled, conhost converts VK_RETURN+Shift to a bare CR before
ReadConsoleInputW returns it. Retaining modifiers only in the event decoder
cannot fix that loss. This is demonstrated by Sparrow's isolated console test.

The native regression in `src/ui/terminal_windows_input_test.rs` exercises the
actual EventStream, native shifted press/release, CSI-u Shift+Enter, split paste
containing a shifted CR, ordinary input, and mode restoration:

```text
cargo test --locked native_console_paste_waits_for_explicit_enter_and_restores_mode
```

The original upstream tests which assert VT input is enabled while bracketed
paste is active describe the upstream implementation, not this changed mode
ownership. Sparrow's integration test verifies the local contract.

Remove this local patch when an upstream release supports Windows bracketed
paste and native key modifiers together, after running the regression tests.
