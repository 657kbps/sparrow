# Terminal color probing and SSH

Sparrow queries the **local terminal emulator**, even when the process runs on a
remote host over SSH. The remote operating system does not determine the local
terminal's color support. SSH normally carries `TERM`, but may not carry
`COLORTERM`; a missing `COLORTERM` must not be treated as an input-protocol error
or as proof that RGB output is supported.

## Design reference

The implementation was compared against **pi-agent 1.2.0**:

- [Color queries and late replies (`tui.ts`)](https://github.com/earendil-works/pi/blob/v1.2.0/packages/tui/src/tui.ts)
- [Response framing (`stdin-buffer.ts`)](https://github.com/earendil-works/pi/blob/v1.2.0/packages/tui/src/stdin-buffer.ts)
- [Terminal capability hints (`terminal-image.ts`)](https://github.com/earendil-works/pi/blob/v1.2.0/packages/tui/src/terminal-image.ts)

The important principles are small queries, one input owner, and response
framing whose lifetime is independent of a startup/probe deadline. Merely
increasing a timeout does not prevent delayed replies from becoming editor text.

## Sparrow's implementation

- Query OSC 10/11 and OSC 4 indices **0–15**, not all 256 entries. The plain
  request is 148 bytes; the tmux passthrough form also fits comfortably below
  1024 bytes. Entries 16–255 keep the standard fallback cube/grayscale values.
- Write through the normal output writer. Do not open a nonblocking read/write
  `/dev/tty` and call `write_all`: a partial write followed by `WouldBlock` can
  abort probing after some queries have already been sent.
- Do not read the terminal separately during startup. Crossterm's `EventStream`
  is the sole reader, and the UI starts without waiting for color replies.
- Crossterm 0.29 does not expose raw OSC responses. Its key representation
  (`Alt+]`, characters, `Ctrl+G` for BEL, `Alt+\\` for ST) is reassembled in
  `terminal_responses.rs`, **before** application shortcuts and editor input.
  A separately delivered Escape introducer/terminator is supported too.
- Only recognizable OSC color headers stay buffered across arbitrarily delayed
  payloads. Ambiguous Escape/Alt input has bounded recovery, with a longer
  inter-byte header window over SSH. Memory is bounded even for an oversized
  or malformed response. Paste events remain opaque user content.
- Apply foreground/background replies immediately; commit the ANSI palette
  only when all 16 entries have valid replies. Late replies invalidate cached
  transcript styles. Duplicate replies do not repeatedly update the palette.
- Do not add pi's DA1 sentinel query: Crossterm does not expose a reliable raw
  DA1-response event here, and framing must work independently of sentinel
  ordering anyway. The collector needs neither a synchronous wait nor a DA1
  completion marker.
- On suspension, clear incomplete framing because input ownership passes to
  the shell. Completed palette data remains available on resume.

For limited palettes, derived neutral text stays neutral rather than mapping
middle gray to ANSI yellow. Panels retain the terminal's default background
when only ANSI colors are available. `COLORTERM=truecolor|24bit` and
`TERM=*-direct` are explicit RGB hints; `xterm-256color` by itself is not.
Do not force `COLORTERM=truecolor` unless the **entire** terminal/SSH/tmux path
supports RGB output.

## Regression coverage

Unit tests cover header recovery, delayed payloads, BEL/ST, cancellation,
interleaved shortcuts, bounded memory, duplicates and atomic ANSI collection.
Isolated subprocess/PTY tests exercise the real Crossterm reader and UI loop
with simulated SSH, no `COLORTERM`, 400 ms delays, split ST, normal typing,
bracketed paste, and late theme updates. These run on the test host and are not
a substitute for testing an actual macOS SSH connection and its local emulator.
