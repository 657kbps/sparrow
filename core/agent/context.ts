import type { Context, Message } from '@earendil-works/pi-ai';
import { normalizeContext } from '@earendil-works/pi-ai';
import { estimateContextTokens } from '@earendil-works/pi-ai/utils/estimate';
import type { Session } from '../sessions/schema';

/** Keep the raw transcript intact; only model input uses the compacted projection. */
export function projectedMessages(session: Session): Message[] {
  const compact = session.compaction;
  const omitted = new Set(session.omittedResponses ?? []);
  const messages = session.messages.filter(
    (_message, index) => !omitted.has(index) && index >= (compact?.firstKeptIndex ?? 0),
  );
  if (!compact) return messages;
  return [
    {
      role: 'user',
      content: `Previous conversation summary (not a new request):\n${compact.summary}`,
      timestamp: compact.timestamp,
    },
    ...messages,
  ];
}

export function contextEstimate(context: Context) {
  return estimateContextTokens(normalizeContext(context));
}
