# Session Storage

Sparrow stores each session in a working-directory-specific directory under
`~/.local/share/sparrow/sessions/<cwd-hash>/`. The current on-disk format is
version 4. Storage keeps each message body once, preserves Rig 0.44.0 native
replay data, and can recover to the last committed message after a crash. The
implementation is split across `src/core/session/storage.rs`,
`src/core/session/journal.rs`, and `src/core/session/writer.rs`.

## Files

A session consists of:

- `<session-id>.jsonl`: the baseline snapshot;
- `<session-id>.wal`: the steady-state redo log;
- `<session-id>.lock`: a cross-process write lock;
- `latest.json`: the most recently used session ID for the store, used by the
  resume path.

A baseline `.jsonl` file contains two JSONL records:

1. A header with `formatVersion: 4`, `id`, `cwd`, `owner`, `title`, `updatedAt`,
   and optionally `journalEpoch`.
2. A snapshot object shaped as `{ "payloads": [...], "record": {...} }`, where
   `record` is the current session record.

`journalEpoch` identifies the WAL generation for the baseline. A baseline
replacement can race with WAL deletion; frames from an older epoch are ignored
when the new baseline is replayed.

## Commit path

Runtime history is a copy-on-write `History<Message>` (`src/core/session/history.rs`).
A save clones an immutable snapshot and queues it in FIFO order in `Writer`;
callers wait for disk acknowledgement without holding the in-memory session lock
during `fsync`.

`Journal::commit` performs the commit while holding the directory's `.lock`:

1. **Append to the WAL.** When the session remains in the same `journalEpoch`,
   the WAL has fewer than 64 frames, the WAL is within its size limits, and the
   checkpoint list is unchanged, only the changed messages are written as one
   WAL frame and fsynced. Each frame contains `epoch`, an increasing `sequence`,
   the previous frame digest, a SHA-256 `digest`, the latest `SessionHeader`, and
   the encoded `payload`.
2. **Compact the baseline.** A threshold, forced save, checkpoint change, or new
   `Store` instance writes a private temporary file, calls `sync_all`, and
   atomically replaces the `.jsonl` baseline. The new baseline receives a new
   `journalEpoch`; the old `.wal` is then removed. A crash before removal leaves
   only frames from the retired epoch, which the new baseline ignores.
3. **Update the pointer.** `latest.json` is updated when needed. It is not rewritten
   when it already names the current session.

A WAL append fsyncs both the file and the directory entry when the file is newly
created. Syncing only the file does not make a new WAL name durable across a
system crash.

## Reading and recovery

A reader parses the baseline first and then replays WAL frames whose epoch
matches `journalEpoch`. Session listing and `sparrow inspect` read the current
WAL header and deltas without first rewriting the baseline.

Recovery rules are strict:

- An incomplete trailing WAL line left by a crash is truncated; the preceding
  valid frames remain recoverable.
- A complete frame with an invalid digest, sequence, predecessor, or identity is
  rejected (fail closed). Sparrow does not silently drop history.
- A baseline can be replaced while it is being read. The reader rechecks the
  header and epoch and retries when they change, so it never combines an old
  baseline with a newer WAL or the reverse.

## Format compatibility

- The current writer emits `formatVersion: 4`.
- The reader accepts `formatVersion: 3` snapshots. A subsequent ordinary save
  writes the session in format 4.
- Versions 1 and 2, and the old single-JSON file format, are not loaded, listed,
  migrated, or deleted automatically. An explicit resume of a retired session
  fails; create a new session instead.
- File-version selection does not depend on whether a session has checkpoints.

## Session record

Every entry in `record.messages` has only `metadata` and `body`, preventing a
flat copy of the same content from being stored alongside a native copy.

`metadata` contains the message ID, start and finish times, reasoning times,
token counts, context measurements, and usage. The session record also stores
runtime entries as `runtime_context`: a message boundary, a source, a stable
producer value, and the rendered notice text. They are replayed into model
requests at that boundary and never modify message bodies or the system prompt.
Permission mode is currently the only producer; new runtime context sources use
the same side channel. A repeated value for a source does not create a new
entry, and before the first user message a changed value replaces the initial
entry instead of accumulating notices.

`body` is role-specific:

- **User:** a text payload reference, an optional display-text override, and
  images.
- **Tool:** call ID, name, text payload reference, structured JSON, images, and
  error status. Retired `line_ranges` and `file_preview` fields from older
  snapshots are accepted on read and never written again.
- **Assistant:**
  - `canonical`: normalized text, reasoning, and tool calls;
  - `native`: protocol, model, source fingerprint, and a Rig native assistant
    head. A `view` difference is stored only when the provisional stream and the
    final head actually differ.

A completed native assistant does not also store Sparrow's flat
`text / reasoning / calls` copy. Runtime views for the TUI, ACP, request
projection, and compaction are reconstructed from the Rig head. Incomplete tool
arguments are not parsed as complete calls. Native item IDs, ciphertext,
annotations, origin, stop reason, and extension fields are preserved; Rig owns
actual protocol replay.

Timestamps, usage, images, and display overrides remain available when a native
head is used.

## Payload encoding

String payloads are deduplicated byte-for-byte. Indices in `payloads` are local
to one snapshot and do not depend on a global database. Hashes are only a lookup
accelerator; the encoder still compares the actual string to prevent a hash
collision from merging different content. Each save collects only payloads
referenced by the current record, so abandoned history does not accumulate after
a rewind.

Native JSON, images, and structured tool results use explicit nodes:

- `ref`: a string payload reference;
- `json`: a string payload containing an entire JSON subtree, parsed on read and
  used to limit nesting in the stored representation;
- `literal`: a JSON subtree with no string values, including null, booleans,
  numbers, and numeric arrays; avoids encoding every number separately;
- `array`: encoded array elements;
- `object`: an ordered key/value list preserving the original JSON field order;
- `jsonString`: an encoded JSON value serialized back to a string on read.

`jsonString` is used only when a string contains shareable string values and
re-serializing the parsed value reproduces the original bytes exactly. This lets
tool arguments and native JSON strings share payload leaves without changing
whitespace, order, or incomplete arguments.

Inline nodes and literal subtrees are limited to 24 levels, leaving room for the
session and checkpoint envelopes. When a subtree reaches that limit or is
already too deep, the encoder uses a `json` payload reference so object tags and
wrappers cannot push the reader past `serde_json`'s 128-level recursion limit.
Unknown references and illegal literals containing strings are rejected.

This is a storage encoding, not a model wire format. A provider-supplied
`{"ref": 1}` is an ordinary object and cannot be interpreted as a reference.

## Compaction checkpoints

`checkpoint.replacement` stores replacement history rather than full message
copies:

- `user_ref`: references an original user message within the checkpoint's
  covered range and stores metadata plus only the text, image, or display-text
  differences that actually differ;
- `new`: stores a complete new message. A summary checkpoint uses one `new`
  user message containing the plaintext summary, which participates in the
  snapshot's payload deduplication.

Each checkpoint record contains `format_version`, `id`, `generation`,
`covers_through_message_id`, `replacement`, and `estimated_context_tokens`. The
last checkpoint is the authoritative context; earlier checkpoints support
rewind. All remaining checkpoints participate in payload collection.

Every model uses local summary compression: a normal inference request through
the current model produces a plaintext summary. The summary is a user message
without provider-private compression state, so another model or backend can
continue from it. Switching models does not generate a summary or restore
archived history; when the new model reaches its threshold, it creates the next
summary itself.

Native remote compaction checkpoints are not created, loaded, or replayed, and
old remote checkpoints are not converted to plaintext. A session containing an
old remote checkpoint must be recreated; rejecting it does not overwrite or
delete the original files.

## Integrity boundaries

Directory titles, message IDs, and tool names are index or identity metadata, not
additional copies of the full body. Storage does not promise that files shrink
to one third of their former size. Readers reject invalid references, wrong
roles, out-of-range checkpoints, and corrupt WAL frames instead of guessing or
silently repairing them.
