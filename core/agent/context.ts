import type { Context, Message } from '@earendil-works/pi-ai';
import { normalizeContext } from '@earendil-works/pi-ai';
import {
  calculateContextTokens,
  estimateContextTokens,
} from '@earendil-works/pi-ai/utils/estimate';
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

/** Only completed API usage updates the display; newer messages and compaction do not. */
export function reportedContextTokens(messages: Message[]): number {
  for (let index = messages.length - 1; index >= 0; index--) {
    const message = messages[index];
    if (
      message?.role !== 'assistant' ||
      message.stopReason === 'error' ||
      message.stopReason === 'aborted'
    )
      continue;
    const tokens = calculateContextTokens(message.usage);
    if (tokens > 0) return tokens;
  }
  return 0;
}

export function contextEstimate(context: Context) {
  return estimateContextTokens(normalizeContext(context));
}
