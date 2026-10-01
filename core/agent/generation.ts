import type { AssistantMessage, Context } from '@earendil-works/pi-ai';
import type { Config } from '../config/schema';
import type { ModelStream } from '../models/provider';
import type { ModelConnection } from '../models/resolver';
import { withInitialTimeout } from './request';

export interface ThinkingTime {
  startedAt: number;
  finishedAt?: number;
}
export type TimedAssistant = AssistantMessage & { sparrowThinking?: Record<string, ThinkingTime> };

/** Presentation metadata stays on the snapshot; adapters ignore it as provider input. */
export async function generate(
  streamModel: ModelStream,
  connection: ModelConnection,
  context: Context,
  config: Config,
  signal: AbortSignal,
  publish: (message: AssistantMessage) => void,
): Promise<AssistantMessage> {
  return withInitialTimeout(signal, config.agent.requestTimeoutMs, async (request) => {
    const stream = streamModel(connection, context, {
      signal: request.signal,
      onResponse: request.responded,
      maxTokens: connection.model.maxTokens,
      timeoutMs: config.agent.requestTimeoutMs,
      maxRetries: 0,
      ...(connection.thinkingLevel === 'off' ? {} : { reasoning: connection.thinkingLevel }),
    });
    const times: Record<string, ThinkingTime> = {};
    const update = (message: AssistantMessage, complete: boolean) => {
      const now = Date.now();
      message.content.forEach((part, index) => {
        if (part.type !== 'thinking') return;
        const timing = times[index] ?? { startedAt: now };
        if (complete || message.content.slice(index + 1).some((next) => next.type !== 'thinking')) {
          timing.finishedAt ??= now;
        }
        times[index] = timing;
      });
      (message as TimedAssistant).sparrowThinking = structuredClone(times);
      return message;
    };
    for await (const event of stream) {
      request.responded();
      if (event.type === 'thinking_end') {
        const time = times[event.contentIndex];
        if (time) time.finishedAt ??= Date.now();
      }
      if ('partial' in event) publish(update(event.partial, false));
      else if (event.type === 'done') publish(update(event.message, true));
      else if (event.type === 'error') publish(update(event.error, true));
    }
    const response = update(await stream.result(), true);
    response.thinkingLevel = connection.thinkingLevel;
    if (request.timedOut && !signal.aborted) {
      response.stopReason = 'aborted';
      response.errorMessage = 'Model request timed out';
    }
    return response;
  });
}
