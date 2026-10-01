import assert from 'node:assert/strict';
import { it } from 'node:test';
import { setImmediate, setTimeout } from 'node:timers/promises';
import { AssistantMessageEventStream } from '@earendil-works/pi-ai/utils/event-stream';
import { agentOptions, waitIdle } from '../testing/agent';
import {
  assistant,
  exampleConfig,
  MemoryStore,
  responseStream,
  testModels,
} from '../testing/support';
import { Agent } from './agent';

for (const respond of [true, false]) {
  it(
    respond
      ? 'allows summary generation past the initial timeout after streaming starts'
      : 'times out a summary that never receives an initial response',
    async () => {
      const models = testModels();
      const model = models.providers.openai?.models[0];
      assert.ok(model);
      model.contextWindow = 6000;
      const config = {
        ...exampleConfig,
        agent: { requestTimeoutMs: 20 },
        compaction: { enabled: true, reserveTokens: 1500, keepRecentTokens: 0 },
      };
      const store = new MemoryStore();
      const pending = new AssistantMessageEventStream();
      const state: { signal: AbortSignal | null } = { signal: null };
      let normal = 0;
      const agent = await Agent.create(
        agentOptions({
          models,
          config,
          store,
          stream: (_connection, context, request) => {
            if (context.systemPrompt?.startsWith('Summarize')) {
              state.signal = request.signal ?? null;
              request.signal?.addEventListener(
                'abort',
                () =>
                  pending.push({
                    type: 'error',
                    reason: 'aborted',
                    error: assistant([], 'aborted'),
                  }),
                { once: true },
              );
              if (respond) pending.push({ type: 'start', partial: assistant([]) });
              return pending;
            }
            const response = assistant([{ type: 'text', text: 'done' }]);
            response.usage.totalTokens = ++normal === 1 ? 5000 : 120;
            return responseStream(response);
          },
        }),
      );
      agent.prompt('First');
      await waitIdle(agent);
      agent.prompt('Second');
      while (state.signal === null) await setImmediate();
      if (respond) {
        await setTimeout(60);
        assert.equal(state.signal.aborted, false);
        pending.push({
          type: 'done',
          reason: 'stop',
          message: assistant([{ type: 'text', text: 'Summary' }]),
        });
        await waitIdle(agent);
        assert.equal(agent.state().error, null);
        assert.ok(store.session?.compaction);
      } else {
        await waitIdle(agent);
        assert.match(agent.state().error ?? '', /Compaction request timed out/);
        assert.equal(store.session?.compaction, undefined);
      }
    },
  );
}
