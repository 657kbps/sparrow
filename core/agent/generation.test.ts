import assert from 'node:assert/strict';
import { it } from 'node:test';
import { setImmediate, setTimeout } from 'node:timers/promises';
import { AssistantMessageEventStream } from '@earendil-works/pi-ai/utils/event-stream';
import { agentOptions, waitIdle } from '../testing/agent';
import { assistant, exampleConfig, MemoryStore, responseStream } from '../testing/support';
import { Agent } from './agent';

it('publishes streamed partials and cancels an active model request', async () => {
  let started = false;
  const agent = await Agent.create(
    agentOptions({
      stream: (_connection, _context, request) => {
        const stream = new AssistantMessageEventStream();
        const partial = assistant([{ type: 'text', text: 'partial response' }]);
        stream.push({ type: 'start', partial });
        request.signal?.addEventListener(
          'abort',
          () =>
            stream.push({
              type: 'error',
              reason: 'aborted',
              error: { ...partial, stopReason: 'aborted', errorMessage: 'cancelled' },
            }),
          { once: true },
        );
        started = true;
        return stream;
      },
    }),
  );
  agent.prompt('stream');
  while (!started) await setImmediate();
  await setImmediate();
  assert.equal(agent.state().items.at(-1)?.text, 'partial response');
  await agent.cancel();
  assert.equal(agent.state().busy, false);
  assert.match(agent.state().error ?? '', /cancelled/);
});
it('continues and resumes after cancelling before the first model request', async () => {
  const store = new MemoryStore();
  let calls = 0;
  const options = agentOptions({
    store,
    stream: (_connection, context) => {
      calls++;
      assert.deepEqual(
        context.messages.map((message) => message.role),
        ['user', 'user'],
      );
      return responseStream(assistant([{ type: 'text', text: 'Complete reply' }]));
    },
  });
  const agent = await Agent.create(options);
  agent.prompt('Interrupted before request');
  await agent.cancel();
  assert.equal(calls, 0);
  assert.match(agent.state().error ?? '', /cancelled/i);
  assert.equal(store.session?.messages.length, 1);
  const resumed = await Agent.create({ ...options, resume: true });
  for (const current of [agent, resumed]) {
    current.prompt('Continue');
    await waitIdle(current);
    assert.equal(current.state().error, null);
    assert.equal(current.state().busy, false);
  }
  assert.equal(calls, 2);
});

it('continues and resumes when a stream throws after publishing partial thinking and text', {
  timeout: 5000,
}, async () => {
  const store = new MemoryStore();
  const partial = assistant([
    { type: 'thinking', thinking: 'Partial reasoning', thinkingSignature: 'partial-signature' },
    { type: 'text', text: 'Partial reply' },
  ]);
  let fail = true;
  const options = agentOptions({
    store,
    stream: (_connection, context) => {
      if (!fail) {
        assert.deepEqual(
          context.messages.map((message) => message.role),
          ['user', 'user'],
        );
        assert.doesNotMatch(JSON.stringify(context), /Partial|partial-signature/);
        return responseStream(assistant([{ type: 'text', text: 'Complete reply' }]));
      }
      const stream = new AssistantMessageEventStream();
      stream[Symbol.asyncIterator] = async function* () {
        yield { type: 'start', partial };
        throw new Error('Stream connection lost');
      };
      return stream;
    },
  });
  const agent = await Agent.create(options);
  agent.prompt('Interrupted request');
  await waitIdle(agent);
  assert.match(agent.state().error ?? '', /Stream connection lost/);
  assert.equal(store.session?.messages.length, 1);
  assert.ok(
    !agent.state().items.some((item) => item.kind === 'thinking' || item.kind === 'assistant'),
  );
  fail = false;
  const resumed = await Agent.create({ ...options, resume: true });
  for (const current of [agent, resumed]) {
    current.prompt('Continue');
    await waitIdle(current);
    assert.equal(current.state().error, null);
  }
});

it('times out while waiting for the initial model response', async () => {
  const store = new MemoryStore();
  const config = { ...exampleConfig, agent: { ...exampleConfig.agent, requestTimeoutMs: 10 } };
  const agent = await Agent.create(
    agentOptions({
      config,
      store,
      stream: (_connection, _context, request) => {
        const stream = new AssistantMessageEventStream();
        const partial = assistant([{ type: 'text', text: 'pending' }]);
        request.signal?.addEventListener(
          'abort',
          () =>
            stream.push({
              type: 'error',
              reason: 'aborted',
              error: { ...partial, stopReason: 'aborted' },
            }),
          { once: true },
        );
        return stream;
      },
    }),
  );
  agent.prompt('go');
  await waitIdle(agent);
  assert.match(agent.state().error ?? '', /Model request timed out/);
  const failed = store.session?.messages.at(-1);
  assert.ok(failed?.role === 'assistant');
  assert.equal(failed.stopReason, 'aborted');
  assert.equal(failed.errorMessage, 'Model request timed out');
});
it('allows thinking and silent stream gaps beyond the initial response timeout', async () => {
  const stream = new AssistantMessageEventStream();
  const config = { ...exampleConfig, agent: { requestTimeoutMs: 15 } };
  const state: { signal: AbortSignal | null } = { signal: null };
  const agent = await Agent.create(
    agentOptions({
      config,
      stream: (_connection, _context, request) => {
        state.signal = request.signal ?? null;
        stream.push({
          type: 'start',
          partial: assistant([{ type: 'thinking', thinking: 'working' }]),
        });
        return stream;
      },
    }),
  );
  agent.prompt('Think for a while');
  while (state.signal === null) await setImmediate();
  await setTimeout(50);
  assert.equal(state.signal.aborted, false);
  assert.equal(agent.state().busy, true);
  stream.push({
    type: 'done',
    reason: 'stop',
    message: assistant([
      { type: 'thinking', thinking: 'working' },
      { type: 'text', text: 'done' },
    ]),
  });
  await waitIdle(agent);
  assert.equal(agent.state().error, null);
});
it('stops the initial deadline on response headers even before the first stream event', async () => {
  const stream = new AssistantMessageEventStream();
  const config = { ...exampleConfig, agent: { requestTimeoutMs: 15 } };
  const state: { signal: AbortSignal | null } = { signal: null };
  const agent = await Agent.create(
    agentOptions({
      config,
      stream: (connection, _context, request) => {
        state.signal = request.signal ?? null;
        void request.onResponse?.({ status: 200, headers: {} }, connection.model);
        return stream;
      },
    }),
  );
  agent.prompt('Wait for content');
  while (state.signal === null) await setImmediate();
  await setTimeout(50);
  assert.equal(state.signal.aborted, false);
  stream.push({
    type: 'done',
    reason: 'stop',
    message: assistant([{ type: 'text', text: 'done' }]),
  });
  await waitIdle(agent);
  assert.equal(agent.state().error, null);
});
it('finishes thinking when its block ends rather than when the entire reply ends, and persists timings', async () => {
  const stream = new AssistantMessageEventStream();
  const store = new MemoryStore();
  const agent = await Agent.create(agentOptions({ store, stream: () => stream }));
  const partial = assistant([{ type: 'thinking', thinking: 'working' }]);
  agent.prompt('Think');
  while (!store.session?.instructionsSent) await setImmediate();
  stream.push({ type: 'start', partial });
  await setImmediate();
  const live = agent.state().items.find((item) => item.kind === 'thinking');
  assert.equal(live?.status, 'running');
  assert.ok(live?.startedAt);
  stream.push({ type: 'thinking_end', contentIndex: 0, content: 'working', partial });
  await setImmediate();
  const completed = agent.state().items.find((item) => item.kind === 'thinking');
  assert.equal(completed?.status, 'success');
  assert.ok(completed?.finishedAt);
  assert.equal(agent.state().busy, true);
  stream.push({ type: 'done', reason: 'stop', message: partial });
  await waitIdle(agent);
  const resumed = await Agent.create(agentOptions({ store, resume: true }));
  assert.deepEqual(
    resumed.state().items.find((item) => item.kind === 'thinking'),
    completed,
  );
});
