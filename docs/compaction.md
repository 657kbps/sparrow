# Context Compaction

Sparrow compacts context by running a separate summarization request through the
currently selected Rig model. The result is a portable plaintext user message;
the implementation does not use provider-specific remote-compaction endpoints or
persist opaque provider state as a checkpoint. The behavior is implemented in
`src/core/model/summary.rs` and `src/core/service/compaction.rs`.

## Triggering

Before each model request, Sparrow recalculates context usage from the latest
compatible server-reported total (input plus output, including reasoning) plus
only the user messages and tool results added after that measurement. Without a
compatible measurement, it estimates model-visible content locally.

Automatic compaction follows these rules:

- `compaction.autoCompactTokenLimit` overrides the model's
  `autoCompactTokenLimit`. The model default is 90% of its context window.
- The effective context window is `contextWindow × effectiveContextWindowPercent`.
  The default percentage is 90%. Reaching the usable effective window (which also
  reserves a minimum 4,096-token output floor inside `contextWindow`, bounded by
  `maxTokens` and 10% of `contextWindow`) triggers compaction even when the
  automatic token limit has not been reached.
- Foreground requests budget `max_output_tokens` against the remaining physical
  `contextWindow` (capped by `maxTokens`). If a foreground response still reaches
  the output token limit while its output budget was constrained by uncompacted
  history, Sparrow automatically compacts the active history and retries the turn
  once.
- A measurement equal to a threshold triggers compaction; comparisons use `>=`.
- Changing to a model with a smaller effective window rechecks the old context
  against the new window.
- `/compact` bypasses `compaction.enabled` and the automatic thresholds. An empty
  conversation has nothing to compact and reports an error.

Compaction is rejected when the current context contains native items that cannot
be estimated reliably. Sparrow does not install a checkpoint built from an
incomplete estimate.

## Configuration

| Field | Default | Behavior |
| --- | --- | --- |
| `enabled` | `true` | Enables automatic compaction. `/compact` ignores this field. |
| `autoCompactTokenLimit` | `null` | Automatic trigger threshold. Takes precedence over the model value. |
| `keepRecentTokens` | `20000` | Approximate budget for the raw recent tail. Zero summarizes the entire active history. |
| `summaryMaxTokens` | `8192` | Initial output target for each summary request. This is not a context-window limit. |

## Summary request

The summarizer uses a dedicated text-only prompt. It does not replay the coding
agent's system instructions, tool catalog, or native protocol state:

- `assets/compact-system-prompt.md` is the system prompt.
- `assets/compact-prompt.md` is the fixed summary instruction appended to each
  batch.
- The canonical conversation projection supplies only the history before the
  cut point, serialized as inert text.

The request preserves user text, visible assistant conclusions, tool call IDs,
names, arguments, tool results, and error status. Historical reasoning,
reasoning signatures, encrypted state, and image, audio, or document payloads
are omitted; media is represented by an omission marker and the original session
is unchanged. Tool result text and structured JSON share a 512-token (2048-byte)
content budget, with head and tail retained and truncation marked. Tool arguments
and user text are not truncated by that budget.

Workspace directory, branch, and baseline workspace-switch metadata are included
as read-only metadata at the corresponding history boundary. Metadata is sent
with the next observation so it does not consume a separate summary call when a
batch is split.

The summary request does not change the selected model or thinking level. Its
usage is not recorded as the main session's measured usage.

## Batching and recovery

Summarization starts with `compaction.summaryMaxTokens` as its output target and
uses the selected model's actual output limit as a hard upper bound. Each batch
recalculates available output capacity from the summary request itself:

1. Check the capacity of a request containing only the system prompt, previous
   summary, and summary instruction. If the target reaches or exceeds that
   capacity, reserve at most half of it for new history instead of repeatedly
   splitting an unreachable target.
2. Generate a complete, non-empty summary for the current batch. On success, use
   the summary as `<previous-summary>` for the next batch and retain the output
   budget that actually succeeded.
3. Process history strictly in order. A suffix that does not fit is moved to the
   pending queue; it is never discarded to make room.
4. Split an oversized transcript entry at a UTF-8 boundary and mark the suffix as
   a continuation of the same entry. Splitting operates on inert text, never on
   an executable tool call.
5. If the provider reports an output token limit, increase the output budget
   within the current request capacity. If output still does not fit, split the
   batch. A truncated response is never used as a summary.
6. If the provider reports an input context limit, apply the same split
   mechanism. One attempt permits at most eight input-limit recoveries and 64
   model calls.
7. If the smallest fragment cannot fit, the real output limit is insufficient,
   or any batch fails or is cancelled, the attempt fails. Intermediate summaries
   remain in memory and cannot become a checkpoint.

A complete compaction attempt has a 600-second deadline covering transport
retries and input/output recovery. A total timeout restarts once from the same
snapshot with a fresh deadline, for at most two attempts (1,200 seconds total).
Cancellation stops the attempt immediately; other errors do not trigger the
additional attempt.

## Recent tail and checkpoint installation

The service first clones an immutable session snapshot and performs
summarization without holding the session lock. Before installing a checkpoint,
it verifies that the current model, provider, and context source have not
changed, that the content revision and last message still match the snapshot, and
that the summary is non-empty and does not split a tool-call group.

A checkpoint is installed only after validation and a successful durable save.
Any failure preserves the previous authoritative checkpoint.

The checkpoint replacement contains one summary user message. Its
`covers_through_message_id` identifies the cut point; `first_kept` points to the
same boundary. User, assistant, and tool messages after the cut remain in the
transcript as raw history, so tool-call groups remain intact and rewind continues
to operate on original messages.

The recent tail is bounded by `compaction.keepRecentTokens` and by one third of
the effective context window:

- The default is 20,000 tokens.
- Zero summarizes all active history.
- If the entire active history fits the tail budget, the summary covers all of
  it, avoiding a duplicate summary-plus-original context.

The original session, full transcript, and attachments remain stored. Compaction
is lossy: batching guarantees that history is processed, not that every semantic
detail is preserved verbatim. Tool output is also deliberately budgeted. Use the
original session or source files for exact logs and large artifacts.
