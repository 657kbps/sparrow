import { setImmediate } from 'node:timers/promises';
import type { AssistantMessage, Context, ToolCall } from '@earendil-works/pi-ai';
import { isContextOverflow } from '@earendil-works/pi-ai/utils/overflow';
import type { Config } from '../config/schema';
import { log } from '../logging/logger';
import type { ModelStream } from '../models/provider';
import { requestApiKey } from '../models/provider';
import type { ModelConnection } from '../models/resolver';
import { recoverSession } from '../sessions/recovery';
import type { CompactionNotice, Session, SessionRepository } from '../sessions/schema';
import type { ToolContext, ToolRegistry } from '../tools/registry';
import { compact } from './compaction';
import { contextEstimate } from './context';
import { generate } from './generation';

export interface RunOptions {
  session: Session;
  store: SessionRepository;
  config: Config;
  connection: ModelConnection;
  stream: ModelStream;
  tools: ToolRegistry;
  authorize?(
    tool: string,
    args: unknown,
    context: ToolContext,
    targets?: string[][],
  ): Promise<void>;
  signal: AbortSignal;
  runningTools: Map<string, number>;
  context(): Context;
  publish(message: AssistantMessage | null): void;
  compacting(active: boolean): void;
  changed(): void;
}

function finishCompactionNotice(
  notice: CompactionNotice | null,
  status: 'compacted' | 'compactionError',
  text: string,
): void {
  if (notice === null) return;
  notice.status = status;
  notice.text = text;
  notice.finishedAt = Date.now();
}

async function compactAndSave(options: RunOptions, force = false): Promise<boolean> {
  const previous = options.session.compaction;
  let notice: CompactionNotice | null = null;
  try {
    const changed = await compact(
      options.session,
      options.context(),
      options.config,
      options.connection,
      options.stream,
      options.signal,
      force,
      async () => {
        notice = {
          messageIndex: options.session.messages.length,
          status: 'compacting',
          text: 'Compacting context',
          startedAt: Date.now(),
        };
        options.session.compactionNotices ??= [];
        options.session.compactionNotices.push(notice);
        options.compacting(true);
        await options.store.save(options.session);
      },
    );
    if (changed) {
      finishCompactionNotice(notice, 'compacted', 'Context compacted');
      await options.store.save(options.session);
      options.changed();
      log('info', 'Context compacted', {
        sessionId: options.session.id,
        firstKeptIndex: options.session.compaction?.firstKeptIndex,
      });
    }
    return changed;
  } catch (error) {
    finishCompactionNotice(
      notice,
      'compactionError',
      options.signal.aborted ? 'Context compaction cancelled' : 'Context compaction failed',
    );
    if (previous === undefined) delete options.session.compaction;
    else options.session.compaction = previous;
    throw error;
  } finally {
    options.compacting(false);
  }
}

async function requestAndSave(options: RunOptions, turn: number): Promise<AssistantMessage> {
  const { session, store, signal, connection, config } = options;
  const context = options.context();
  if (contextEstimate(context).tokens >= connection.model.contextWindow) {
    throw new Error('Context window is nearly full. Start a new session with /new.');
  }

  // A local credential failure must not consume the first-request instructions.
  requestApiKey(connection);
  // Instructions belong only to the first model request, including on session resume.
  session.instructionsSent = true;
  await store.save(session);
  log('info', 'Model request started', {
    sessionId: session.id,
    turn,
    provider: connection.model.provider,
    model: connection.model.id,
  });

  const response = await generate(
    options.stream,
    connection,
    context,
    config,
    signal,
    options.publish,
  );
  response.timestamp = Math.max(response.timestamp, session.compaction?.timestamp ?? 0, Date.now());
  options.publish(null);
  session.messages.push(response);
  // Persist tool intentions before any executor can run.
  await store.save(session);
  log('info', 'Model request completed', {
    sessionId: session.id,
    stopReason: response.stopReason,
    inputTokens: response.usage.input,
    outputTokens: response.usage.output,
  });
  return response;
}

export function completedToolCalls(response: AssistantMessage): ToolCall[] {
  if (response.stopReason === 'error' || response.stopReason === 'aborted') {
    throw new Error(response.errorMessage ?? 'Model request failed or was cancelled');
  }

  const calls = response.content.filter((part) => part.type === 'toolCall');
  if (response.stopReason === 'length') {
    throw new Error(
      calls.length
        ? 'Response was truncated; incomplete tool calls were not executed.'
        : 'Response reached the output token limit.',
    );
  }
  return calls;
}

async function recoverOverflow(options: RunOptions, response: AssistantMessage): Promise<boolean> {
  if (
    !options.config.compaction.enabled ||
    response.content.some((part) => part.type === 'toolCall') ||
    !isContextOverflow(response, options.connection.model.contextWindow)
  )
    return false;

  const { session } = options;
  session.omittedResponses = [...(session.omittedResponses ?? []), session.messages.length - 1];
  await options.store.save(session);
  return compactAndSave(options, true);
}

async function executeTools(options: RunOptions, calls: ToolCall[]): Promise<void> {
  for (const call of calls) {
    options.runningTools.set(call.id, Date.now());
    options.changed();
    try {
      const context: ToolContext = {
        cwd: options.session.cwd,
        signal: options.signal,
        model: options.connection.model,
      };
      if (options.authorize)
        context.authorize = (tool, args, targets) =>
          options.authorize?.(tool, args, context, targets) ?? Promise.resolve();
      const result = await options.tools.execute(call.name, call.id, call.arguments, context);
      options.session.messages.push(result);
      options.changed();
      await options.store.save(options.session);
    } finally {
      options.runningTools.delete(call.id);
    }
  }
}

/** Orchestration only: request, overflow recovery and sequential tools have separate boundaries. */
export async function runAgent(options: RunOptions): Promise<void> {
  let recoveredOverflow = false;
  try {
    await options.store.save(options.session);
    for (let turn = 1; ; turn++) {
      // Immediately completed adapters must still yield to cancellation and RPC.
      await setImmediate();
      if (options.signal.aborted) throw new Error('Generation cancelled');

      await compactAndSave(options);
      const response = await requestAndSave(options, turn);
      if (!recoveredOverflow && (await recoverOverflow(options, response))) {
        recoveredOverflow = true;
        turn--;
        continue;
      }

      const calls = completedToolCalls(response);
      if (!calls.length) return;
      await executeTools(options, calls);
    }
  } finally {
    options.runningTools.clear();
    recoverSession(options.session);
    await options.store.save(options.session);
  }
}
