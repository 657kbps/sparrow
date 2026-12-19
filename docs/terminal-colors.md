# Terminal color probing and SSH

Sparrow queries the **local terminal emulator**, even when the process runs on a
remote host over SSH. The remote operating system does not determine the local
terminal's color support. SSH normally carries `TERM`, but may not carry
`COLORTERM`; a missing `COLORTERM` must not be treated as an input-protocol error
or as proof that RGB output is supported.

## Design principles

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
  transcript styles. Identical replies do not repeatedly invalidate styles;
  changed foreground/background replies are accepted even for previously seen
  keys. Each complete ANSI batch is committed atomically and clears the batch
  collector for the next query.
- Do not use a DA1 sentinel query: Crossterm does not expose a reliable raw
  DA1-response event here, and framing must work independently of sentinel
  ordering anyway. The collector needs neither a synchronous wait nor a DA1
  completion marker.
- On suspension, clear incomplete framing because input ownership passes to
  the shell. Completed palette data remains available on resume. Re-query on
  resume and focus gain, without blocking the UI or adding another input reader.

## Relative color resolution

`terminal-relative-v1` blends secondary foregrounds toward their resolved region
background, and panel backgrounds toward the terminal foreground. sRGB channel
interpolation avoids both “darken black text” and “lighten white panels”. There
is no light/dark branch for these recipes. Ordinary text and the code base keep
the terminal default foreground; Markdown annotations do not add terminal DIM,
whose effect would bypass contrast calculations.

Semantic colors preserve ANSI entries when readable. When the actual palette
and region background are known, minimum contrast uses linear-sRGB relative
luminance; correction searches Oklab lightness in both directions and tests the
rounded RGB result. On indexed output, filter by contrast before choosing the
nearest Oklab color. Prefer neutral entries for derived neutral text. A palette
with no qualifying candidate falls back to the terminal foreground. Explicit
user hex colors remain exact RGB, without automatic correction or quantization.

Foreground/background guesses are not treated as probe results. In `auto` mode,
unanswered queries leave panels unpainted and selections use reversed terminal
defaults. The `light`/`dark` modes opt into standard fallback palettes; replies
still take precedence. ANSI entries are not used for RGB derivation until a
complete batch is known (or a mode explicitly enables the fallback). Entries
16–255 use the standard cube/grayscale values. On 8/16-color terminals, panels
keep the terminal background and selection uses reverse video rather than a
coarsely quantized panel color.

`COLORTERM=truecolor|24bit` and `TERM=*-direct` are explicit RGB hints;
`xterm-256color` by itself is not. When neither explicit RGB hint is set,
Sparrow also reads the active compiled `term(5)` terminfo file directly (no
external command) for `max_colors`, `Tc`/`RGB`, or `setrgbf`+`setrgbb`, so SSH sessions whose `TERM`
omits `256`/`-direct` (such as `xterm-ghostty` with its terminfo installed)
still preserve their declared palette depth and RGB support when `sshd` drops
`COLORTERM`. Do not force `COLORTERM=truecolor` unless the **entire**
terminal/SSH/tmux path supports RGB output. Color queries currently run on Unix;
elsewhere, or when OSC replies are unavailable, the same unprobed behavior and
explicit modes apply.

Half-block panel and toast edges paired with the terminal's default background
(`49m`) flip `▄`/`▀` and set `Modifier::REVERSED` (`half_block` in
`src/ui/input.rs`) so the visible color paints via the background channel while
the empty half stays the true default background. This avoids macOS
`Terminal.app`'s foreground brightening on `49m` without non-standard escape
sequences or terminal-specific output filtering, including over SSH and tmux.

## Regression coverage

Unit tests cover relative mixing, light/dark/warm backgrounds, custom ANSI
palettes, selected-row and local-region contrast, truecolor and 8/16/256-color
output, exact hex overrides, missing/changed replies and atomic ANSI collection.
Input tests cover header recovery, delayed payloads, BEL/ST, cancellation,
interleaved shortcuts, bounded memory and duplicates.
Isolated subprocess/PTY tests exercise the real Crossterm reader and UI loop
with simulated SSH, no `COLORTERM`, 400 ms delays, split ST, normal typing,
bracketed paste, and late theme updates. These run on the test host and are not
a substitute for testing an actual macOS SSH connection and its local emulator.
