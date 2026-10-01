import { setImmediate } from 'node:timers/promises';
import type { AssistantMessage, Context } from '@earendil-works/pi-ai';
import { isContextOverflow } from '@earendil-works/pi-ai/utils/overflow';
import type { Config } from '../config/schema';
import { log } from '../logging/logger';
import type { ModelStream } from '../models/provider';
import type { ModelConnection } from '../models/resolver';
import { recoverInterruptedTools } from '../sessions/recovery';
import type { Session, SessionRepository } from '../sessions/schema';
import type { ToolRegistry } from '../tools/registry';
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
  signal: AbortSignal;
  runningTools: Map<string, number>;
  context(): Context;
  publish(message: AssistantMessage | null): void;
  compacting(active: boolean): void;
  changed(): void;
}

async function compactAndSave(options: RunOptions, force = false): Promise<boolean> {
  const previous = options.session.compaction;
  try {
    const changed = await compact(
      options.session,
      options.context(),
      options.config,
      options.connection,
      options.stream,
      options.signal,
      force,
      () => options.compacting(true),
    );
    if (changed) {
      await options.store.save(options.session);
      options.changed();
      log('info', 'Context compacted', {
        sessionId: options.session.id,
        firstKeptIndex: options.session.compaction?.firstKeptIndex,
      });
    }
    return changed;
  } catch (error) {
    if (previous === undefined) delete options.session.compaction;
    else options.session.compaction = previous;
    throw error;
  } finally {
    options.compacting(false);
  }
}

export async function runAgent(options: RunOptions): Promise<void> {
  const { session, store, signal, connection, config } = options;
  let recoveredOverflow = false;
  try {
    await store.save(session);
    for (let turn = 0; ; turn++) {
      // Keep cancellation and RPC responsive even for immediately completed tool/model adapters.
      await setImmediate();
      if (signal.aborted) throw new Error('Generation cancelled');
      await compactAndSave(options);
      const context = options.context();
      if (contextEstimate(context).tokens >= connection.model.contextWindow)
        throw new Error('Context window is nearly full. Start a new session with /new.');
      // Instructions belong only to the first model request, including on session resume.
      session.instructionsSent = true;
      await store.save(session);
      log('info', 'Model request started', {
        sessionId: session.id,
        turn: turn + 1,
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
      response.timestamp = Math.max(
        response.timestamp,
        session.compaction?.timestamp ?? 0,
        Date.now(),
      );
      options.publish(null);
      session.messages.push(response);
      await store.save(session);
      log('info', 'Model request completed', {
        sessionId: session.id,
        stopReason: response.stopReason,
        inputTokens: response.usage.input,
        outputTokens: response.usage.output,
      });
      const calls = response.content.filter((part) => part.type === 'toolCall');
      if (
        !recoveredOverflow &&
        calls.length === 0 &&
        isContextOverflow(response, connection.model.contextWindow) &&
        config.compaction.enabled
      ) {
        recoveredOverflow = true;
        session.omittedResponses = [
          ...(session.omittedResponses ?? []),
          session.messages.length - 1,
        ];
        await store.save(session);
        if (await compactAndSave(options, true)) {
          turn--;
          continue;
        }
      }
      if (response.stopReason === 'error' || response.stopReason === 'aborted')
        throw new Error(response.errorMessage ?? 'Model request failed or was cancelled');
      if (response.stopReason === 'length') {
        if (calls.length)
          throw new Error('Response was truncated; incomplete tool calls were not executed.');
        throw new Error('Response reached the output token limit.');
      }
      if (!calls.length) return;
      for (const call of calls) {
        options.runningTools.set(call.id, Date.now());
        options.changed();
        const result = await options.tools.execute(call.name, call.id, call.arguments, {
          cwd: session.cwd,
          signal,
        });
        options.runningTools.delete(call.id);
        session.messages.push(result);
        options.changed();
        await store.save(session);
      }
    }
  } finally {
    options.runningTools.clear();
    recoverInterruptedTools(session.messages);
    await store.save(session);
  }
}
