import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import { it } from 'node:test';
import { setImmediate, setTimeout } from 'node:timers/promises';
import { streamModel } from '../models/provider';
import { agentOptions, waitIdle } from '../testing/agent';
import { exampleConfig, MemoryStore, testModels } from '../testing/support';
import { bashDeclaration } from '../tools/bash';
import { ToolRegistry } from '../tools/registry';
import { Agent } from './agent';

it('sends valid HTTP tool history after cancelling a partial call, including on resume', {
  timeout: 5000,
}, async (t) => {
  interface WireMessage {
    role: string;
    tool_call_id?: string;
    tool_calls?: { id: string }[];
  }
  const requests: WireMessage[][] = [];
  const server = createServer(async (request, response) => {
    let body = '';
    for await (const chunk of request) body += chunk;
    requests.push(JSON.parse(body).messages);
    response.writeHead(200, { 'Content-Type': 'text/event-stream' });
    const chunk = (delta: object, finish: string | null) =>
      `data: ${JSON.stringify({ id: 'mock', object: 'chat.completion.chunk', created: 1, model: 'deepseek-flash', choices: [{ index: 0, delta, finish_reason: finish }] })}\n\n`;
    if (requests.length <= 2) {
      const completed = requests.length === 1;
      response.write(
        chunk(
          {
            role: 'assistant',
            tool_calls: [
              {
                index: 0,
                id: completed ? 'completed' : 'interrupted',
                type: 'function',
                function: {
                  name: 'bash',
                  arguments: completed ? '{"command":"pwd"}' : '{"command":',
                },
              },
            ],
          },
          null,
        ),
      );
      if (completed) response.end(`${chunk({}, 'tool_calls')}data: [DONE]\n\n`);
      // The second request remains streaming until the client cancels it.
    } else {
      response.end(
        chunk({ role: 'assistant', content: 'Continued reply' }, null) +
          chunk({}, 'stop') +
          'data: [DONE]\n\n',
      );
    }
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
  const models = testModels();
  assert.ok(models.providers.deepseek);
  models.providers.deepseek.baseUrl = `http://127.0.0.1:${address.port}/v1`;
  const store = new MemoryStore();
  const executed: string[] = [];
  const tools = new ToolRegistry([
    {
      declaration: bashDeclaration,
      async execute(id) {
        executed.push(id);
        return {
          role: 'toolResult',
          toolCallId: id,
          toolName: 'bash',
          content: [{ type: 'text', text: '/test' }],
          isError: false,
          timestamp: Date.now(),
        };
      },
    },
  ]);
  const options = agentOptions({ models, store, tools, stream: streamModel });
  const agent = await Agent.create(options);
  t.after(() => agent.cancel());
  agent.prompt('Inspect the project');
  while (
    requests.length < 2 ||
    !agent.state().items.some((item) => item.kind === 'toolCall' && item.status === 'pending')
  ) {
    assert.equal(agent.state().error, null);
    await setImmediate();
  }
  await agent.cancel();
  assert.deepEqual(executed, ['completed']);
  const failed = store.session?.messages.at(-2);
  assert.ok(failed?.role === 'assistant');
  assert.equal(failed.stopReason, 'aborted');
  assert.equal(store.session?.messages.at(-1)?.role, 'toolResult');

  agent.prompt('Continue');
  await waitIdle(agent);
  assert.equal(agent.state().error, null);
  assert.deepEqual(
    requests[2]?.map((message) => message.role),
    ['system', 'user', 'assistant', 'tool', 'user'],
  );
  assert.equal(requests[2]?.[2]?.tool_calls?.[0]?.id, 'completed');
  assert.equal(requests[2]?.[3]?.tool_call_id, 'completed');
  assert.match(JSON.stringify(store.session), /Execution interrupted/);

  const resumed = await Agent.create({ ...options, resume: true });
  t.after(() => resumed.cancel());
  resumed.prompt('Continue after resume');
  await waitIdle(resumed);
  assert.equal(resumed.state().error, null);
  assert.deepEqual(
    requests[3]?.map((message) => message.role),
    ['system', 'user', 'assistant', 'tool', 'user', 'assistant', 'user'],
  );
  assert.doesNotMatch(JSON.stringify(requests.slice(2)), /interrupted/);
});

for (const headersImmediately of [true, false]) {
  it(headersImmediately
    ? 'keeps real HTTP streaming alive after headers despite delayed content'
    : 'times out real HTTP requests whose headers are delayed', { timeout: 5000 }, async (t) => {
    const server = createServer(async (request, response) => {
      request.resume();
      if (!headersImmediately) await setTimeout(500);
      if (response.destroyed) return;
      response.writeHead(200, { 'Content-Type': 'text/event-stream' });
      response.flushHeaders();
      if (headersImmediately) await setTimeout(500);
      if (response.destroyed) return;
      const chunk = (delta: object, finish: string | null) =>
        `data: ${JSON.stringify({ id: 'mock', object: 'chat.completion.chunk', created: 1, model: 'deepseek-flash', choices: [{ index: 0, delta, finish_reason: finish }] })}\n\n`;
      response.end(
        chunk({ role: 'assistant', content: 'Delayed reply' }, null) +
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
    const models = testModels();
    assert.ok(models.providers.deepseek);
    models.providers.deepseek.baseUrl = `http://127.0.0.1:${address.port}/v1`;
    const config = { ...exampleConfig, agent: { requestTimeoutMs: 250 } };
    const agent = await Agent.create(agentOptions({ models, config, stream: streamModel }));
    agent.prompt('Delayed response');
    await waitIdle(agent);
    if (headersImmediately) {
      assert.equal(agent.state().error, null);
      assert.equal(agent.state().items.at(-1)?.text, 'Delayed reply');
    } else assert.match(agent.state().error ?? '', /timed out/i);
  });
}
