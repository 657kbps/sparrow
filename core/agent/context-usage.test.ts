import assert from 'node:assert/strict';
import { it } from 'node:test';
import { setImmediate } from 'node:timers/promises';
import { AssistantMessageEventStream } from '@earendil-works/pi-ai/utils/event-stream';
import { agentOptions, waitIdle } from '../testing/agent';
import { assistant, MemoryStore, responseStream } from '../testing/support';
import { Agent } from './agent';

it('keeps reported context unchanged until a full response arrives and restores it on resume', {
  timeout: 5000,
}, async () => {
  const store = new MemoryStore();
  const streams: AssistantMessageEventStream[] = [];
  const agent = await Agent.create(
    agentOptions({
      store,
      stream: () => {
        const stream = new AssistantMessageEventStream();
        streams.push(stream);
        return stream;
      },
    }),
  );
  assert.equal(agent.state().contextTokens, 0);
  for (const [turn, previous, reported] of [
    [0, 0, 120],
    [1, 120, 300],
  ] as const) {
    agent.prompt('new input'.repeat(100));
    assert.equal(agent.state().contextTokens, previous);
    while (streams.length <= turn) await setImmediate();
    const stream = streams[turn];
    assert.ok(stream);
    const partial = assistant([{ type: 'text', text: 'streaming' }]);
    partial.usage.totalTokens = 999;
    stream.push({ type: 'start', partial });
    await setImmediate();
    assert.equal(agent.state().items.at(-1)?.text, 'streaming');
    assert.equal(agent.state().contextTokens, previous);
    const completed = assistant([{ type: 'text', text: 'done' }]);
    completed.usage.totalTokens = reported;
    stream.push({ type: 'done', reason: 'stop', message: completed });
    await waitIdle(agent);
    assert.equal(agent.state().contextTokens, reported);
  }
  const resumed = await Agent.create(agentOptions({ store, resume: true }));
  assert.equal(resumed.state().contextTokens, 300);
  const fresh = await Agent.create(agentOptions({ store }));
  assert.equal(fresh.state().contextTokens, 0);
});

it('keeps the previous usage when cancelling a streamed response', {
  timeout: 5000,
}, async () => {
  const store = new MemoryStore();
  const initial = await Agent.create(agentOptions({ store }));
  initial.prompt('first');
  await waitIdle(initial);
  let started = false;
  const agent = await Agent.create(
    agentOptions({
      store,
      resume: true,
      stream: (_connection, _context, request) => {
        const stream = new AssistantMessageEventStream();
        const partial = assistant([{ type: 'text', text: 'streaming' }]);
        partial.usage.totalTokens = 999;
        stream.push({ type: 'start', partial });
        request.signal?.addEventListener(
          'abort',
          () => {
            stream.push({
              type: 'error',
              reason: 'aborted',
              error: { ...partial, stopReason: 'aborted', errorMessage: 'cancelled' },
            });
          },
          { once: true },
        );
        started = true;
        return stream;
      },
    }),
  );
  agent.prompt('next');
  while (!started) await setImmediate();
  await setImmediate();
  assert.equal(agent.state().contextTokens, 120);
  await agent.cancel();
  assert.equal(agent.state().contextTokens, 120);
  const resumed = await Agent.create(agentOptions({ store, resume: true }));
  assert.equal(resumed.state().contextTokens, 120);
});

it('preserves the last reported usage after errors, cancellation or missing API usage', {
  timeout: 5000,
}, async () => {
  const store = new MemoryStore();
  const initial = await Agent.create(agentOptions({ store }));
  initial.prompt('first');
  await waitIdle(initial);
  for (const reason of ['error', 'aborted', 'stop'] as const) {
    const response = assistant([], reason);
    response.usage.totalTokens = reason === 'stop' ? 0 : 999;
    if (reason === 'stop') {
      response.usage.input = 0;
      response.usage.output = 0;
    }
    const agent = await Agent.create(
      agentOptions({ store, resume: true, stream: () => responseStream(response) }),
    );
    agent.prompt('next');
    await waitIdle(agent);
    assert.equal(agent.state().contextTokens, 120);
    const resumed = await Agent.create(agentOptions({ store, resume: true }));
    assert.equal(resumed.state().contextTokens, 120);
  }
});
