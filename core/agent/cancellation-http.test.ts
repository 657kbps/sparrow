import assert from 'node:assert/strict';
import type { ServerResponse } from 'node:http';
import { createServer } from 'node:http';
import type { TestContext } from 'node:test';
import { it } from 'node:test';
import { setImmediate } from 'node:timers/promises';
import { streamModel } from '../models/provider';
import { agentOptions, waitIdle } from '../testing/agent';
import { exampleDeepseekConfig, MemoryStore, testDeepseekModels } from '../testing/support';
import { Agent } from './agent';

interface WireMessage {
  role: string;
  content: string | null;
  reasoning_content?: string;
}

function chunk(delta: object, finish: string | null = null): string {
  return `data: ${JSON.stringify({ id: 'mock', object: 'chat.completion.chunk', created: 1, model: 'deepseek-flash', choices: [{ index: 0, delta, finish_reason: finish }] })}\n\n`;
}

async function fixture(t: TestContext, interrupt: (response: ServerResponse) => void) {
  const requests: WireMessage[][] = [];
  const pending: { response: ServerResponse | null; headersReceived: boolean } = {
    response: null,
    headersReceived: false,
  };
  const server = createServer(async (request, response) => {
    let body = '';
    for await (const part of request) body += part;
    requests.push(JSON.parse(body).messages);
    if (requests.length === 2) {
      pending.response = response;
      interrupt(response);
      return;
    }
    response.writeHead(200, { 'Content-Type': 'text/event-stream' });
    response.end(
      chunk({
        role: 'assistant',
        reasoning_content: 'Completed reasoning',
        content: 'Completed reply',
      }) +
        chunk({}, 'stop') +
        'data: [DONE]\n\n',
    );
  });
  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(
    () =>
      new Promise<void>((resolve, reject) => {
        server.closeAllConnections();
        server.close((error) => (error ? reject(error) : resolve()));
      }),
  );
  const address = server.address();
  assert.ok(address && typeof address !== 'string');
  const models = testDeepseekModels();
  assert.ok(models.providers.custom);
  models.providers.custom.baseUrl = `http://127.0.0.1:${address.port}/v1`;
  const store = new MemoryStore();
  const config = {
    ...exampleDeepseekConfig,
    agent: { requestTimeoutMs: 250 },
    compaction: { ...exampleDeepseekConfig.compaction, enabled: false },
  };
  const options = agentOptions({
    models,
    config,
    store,
    stream: (connection, context, request) =>
      streamModel(connection, context, {
        ...request,
        onResponse: (response, model) => {
          if (requests.length === 2) pending.headersReceived = true;
          return request.onResponse?.(response, model);
        },
      }),
  });
  const agent = await Agent.create(options);
  t.after(() => agent.cancel());
  return { requests, pending, store, options, agent };
}

const phases = [
  { name: 'before headers', delta: null },
  { name: 'after headers but before content', delta: {} },
  { name: 'text', delta: { content: 'Unfinished reply' } },
  { name: 'thinking', delta: { reasoning_content: 'Unfinished reasoning' } },
  {
    name: 'thinking and text',
    delta: { reasoning_content: 'Unfinished reasoning', content: 'Unfinished reply' },
  },
];

for (const phase of phases.filter(
  (phase) => phase.delta !== null && Object.keys(phase.delta).length > 0,
)) {
  it(`continues and resumes after the output limit during ${phase.name}`, {
    timeout: 5000,
  }, async (t) => {
    const { requests, store, options, agent } = await fixture(t, (response) => {
      response.writeHead(200, { 'Content-Type': 'text/event-stream' });
      response.end(
        `${chunk({ role: 'assistant', ...phase.delta })}${chunk({}, 'length')}data: [DONE]\n\n`,
      );
    });
    agent.prompt('First request');
    await waitIdle(agent);
    agent.prompt('Truncated request');
    await waitIdle(agent);
    assert.match(agent.state().error ?? '', /output token limit/);
    const truncated = store.session?.messages.at(-1);
    assert.ok(truncated?.role === 'assistant');
    assert.equal(truncated.stopReason, 'length');
    const resumed = await Agent.create({ ...options, resume: true });
    t.after(() => resumed.cancel());
    for (const current of [agent, resumed]) {
      current.prompt('Continue');
      await waitIdle(current);
      assert.equal(current.state().error, null);
      const sent = requests.at(-1);
      if (phase.delta && 'content' in phase.delta) {
        assert.deepEqual(
          sent?.map((message) => message.role),
          ['system', 'user', 'assistant', 'user', 'assistant', 'user'],
        );
        assert.equal(sent?.[4]?.content, phase.delta.content);
        if ('reasoning_content' in phase.delta)
          assert.equal(sent?.[4]?.reasoning_content, phase.delta.reasoning_content);
      } else {
        // The adapter omits thinking-only replies: APIs require content or tool_calls.
        assert.deepEqual(
          sent?.map((message) => message.role),
          ['system', 'user', 'assistant', 'user', 'user'],
        );
        assert.doesNotMatch(JSON.stringify(sent), /Unfinished/);
      }
    }
  });
}

for (const phase of phases) {
  for (const interruption of ['cancel', 'disconnect', 'timeout'] as const) {
    // The initial deadline only applies before headers; test disconnects after content exists.
    if (interruption === 'timeout' && phase.delta !== null) continue;
    if (
      interruption === 'disconnect' &&
      !('content' in (phase.delta ?? {}) || 'reasoning_content' in (phase.delta ?? {}))
    )
      continue;
    it(`continues and resumes after ${interruption} during ${phase.name}`, {
      timeout: 5000,
    }, async (t) => {
      const { requests, pending, store, options, agent } = await fixture(t, (response) => {
        if (phase.delta === null) return;
        response.writeHead(200, { 'Content-Type': 'text/event-stream' });
        response.flushHeaders();
        response.write(chunk({ role: 'assistant', ...phase.delta }));
      });
      agent.prompt('First request');
      await waitIdle(agent);
      assert.equal(agent.state().error, null);
      agent.prompt('Interrupted request');
      while (
        pending.response === null ||
        (phase.delta !== null && !pending.headersReceived) ||
        ('content' in (phase.delta ?? {}) &&
          !agent.state().items.some((item) => item.text === 'Unfinished reply')) ||
        ('reasoning_content' in (phase.delta ?? {}) &&
          !agent.state().items.some((item) => item.text === 'Unfinished reasoning'))
      ) {
        assert.equal(agent.state().error, null);
        await setImmediate();
      }
      if (interruption === 'cancel') await agent.cancel();
      else {
        if (interruption === 'disconnect') pending.response.destroy();
        await waitIdle(agent);
      }
      assert.ok(agent.state().error);
      const failed = store.session?.messages.at(-1);
      assert.ok(failed?.role === 'assistant');
      assert.equal(failed.stopReason, interruption === 'disconnect' ? 'error' : 'aborted');
      if (interruption === 'timeout') assert.match(failed.errorMessage ?? '', /timed out/i);
      const interruptedHistory = structuredClone(store.session?.messages);

      // Resume the interrupted snapshot before the original agent continues.
      const resumed = await Agent.create({ ...options, resume: true });
      t.after(() => resumed.cancel());
      for (const current of [agent, resumed]) {
        current.prompt('Continue');
        await waitIdle(current);
        assert.equal(current.state().error, null);
        assert.equal(current.state().busy, false);
        assert.deepEqual(
          store.session?.messages.slice(0, interruptedHistory?.length),
          interruptedHistory,
        );
        const sent = requests.at(-1);
        assert.deepEqual(
          sent?.map((message) => message.role),
          ['system', 'user', 'assistant', 'user', 'user'],
        );
        assert.equal(sent?.[2]?.content, 'Completed reply');
        assert.equal(sent?.[2]?.reasoning_content, 'Completed reasoning');
        assert.doesNotMatch(JSON.stringify(sent), /Unfinished/);
      }
    });
  }
}
