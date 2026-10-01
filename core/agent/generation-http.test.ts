import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import { it } from 'node:test';
import { setTimeout } from 'node:timers/promises';
import { streamModel } from '../models/provider';
import { agentOptions, waitIdle } from '../testing/agent';
import { exampleConfig, testModels } from '../testing/support';
import { Agent } from './agent';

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
        `data: ${JSON.stringify({ id: 'mock', object: 'chat.completion.chunk', created: 1, model: 'gpt-4.1', choices: [{ index: 0, delta, finish_reason: finish }] })}\n\n`;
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
    assert.ok(models.providers.openai);
    models.providers.openai.baseUrl = `http://127.0.0.1:${address.port}/v1`;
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
