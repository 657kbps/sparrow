import type { Context, Message } from '@earendil-works/pi-ai';
import { estimateMessageTokens } from '@earendil-works/pi-ai/utils/estimate';
import type { Config } from '../config/schema';
import type { ModelStream } from '../models/provider';
import type { ModelConnection } from '../models/resolver';
import type { Session } from '../sessions/schema';
import { contextEstimate } from './context';
import { summarize, summaryContext } from './summary';

export function compactionBudget(config: Config, window: number) {
  return {
    reserve: Math.min(config.compaction.reserveTokens, Math.floor(window / 4)),
    recent: Math.min(config.compaction.keepRecentTokens, Math.floor(window / 3)),
  };
}

/** A kept boundary never starts at a result, so calls and their results stay together. */
export function findCut(
  messages: Message[],
  start: number,
  recent: number,
  omitted: ReadonlySet<number> = new Set(),
): number | null {
  let tokens = 0;
  let cut = messages.length;
  for (let index = messages.length - 1; index >= start; index--) {
    const message = messages[index];
    if (!message || omitted.has(index)) continue;
    tokens += estimateMessageTokens(message);
    if (message.role === 'user' || message.role === 'assistant') cut = index;
    if (tokens >= recent && cut < messages.length) break;
  }
  if (cut <= start || cut >= messages.length) return null;
  // Prefer complete user spans when the recent budget allows it.
  for (let index = cut; index >= start; index--) {
    if (messages[index]?.role === 'user') return index > start ? index : cut;
  }
  return cut;
}

/** Summarize before committing a new projection. Failures leave the previous projection untouched. */
export async function compact(
  session: Session,
  context: Context,
  config: Config,
  connection: ModelConnection,
  streamModel: ModelStream,
  signal: AbortSignal,
  force = false,
  started: () => void | Promise<void> = () => {},
): Promise<boolean> {
  if (!config.compaction.enabled) return false;
  const before = contextEstimate(context).tokens;
  const budget = compactionBudget(config, connection.model.contextWindow);
  if (!force && before <= connection.model.contextWindow - budget.reserve) return false;
  const start = session.compaction?.firstKeptIndex ?? 0;
  const omitted = new Set(session.omittedResponses ?? []);
  const cut = findCut(session.messages, start, force ? 0 : budget.recent, omitted);
  if (cut === null) return false;
  const messages = session.messages
    .slice(start, cut)
    .filter((_message, offset) => !omitted.has(start + offset));
  const input = summaryContext(
    session.instructions ?? '',
    session.compaction?.summary ?? '',
    messages,
  );

  await started();
  const { summary, usage } = await summarize(input, config, connection, streamModel, signal);
  const timestamp = session.messages.reduce(
    (latest, message) => Math.max(latest, message.timestamp + 1),
    Date.now(),
  );
  session.compaction = { summary, firstKeptIndex: cut, timestamp, tokensBefore: before, usage };
  return true;
}
