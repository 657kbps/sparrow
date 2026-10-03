import assert from 'node:assert/strict';
import { getEventListeners } from 'node:events';
import { it } from 'node:test';
import { setImmediate } from 'node:timers/promises';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { CallToolRequestSchema, ListToolsRequestSchema } from '@modelcontextprotocol/sdk/types.js';
import { Agent } from '../agent/agent';
import { agentOptions } from '../testing/agent';
import { startMcpServer } from '../testing/mcp';
import { assistant, MemoryStore, responseStream } from '../testing/support';
import { ToolRegistry } from '../tools/registry';
import { McpAdapter } from './adapter';
import { mcpConfigSchema } from './config';

it('releases shared connection listeners on failure and reconnects only on an explicit request', {
  timeout: 5000,
}, async (t) => {
  const listing = Promise.withResolvers<void>();
  const release = Promise.withResolvers<void>();
  t.after(() => release.resolve());
  let failed = true;
  let lists = 0;
  let calls = 0;
  const url = await startMcpServer(t, (server) => {
    server.setRequestHandler(ListToolsRequestSchema, async () => {
      lists++;
      listing.resolve();
      await release.promise;
      if (failed) throw new Error('REMOTE_SECRET_VALUE');
      return { tools: [{ name: 'echo', inputSchema: { type: 'object' } }] };
    });
    server.setRequestHandler(CallToolRequestSchema, async () => {
      calls++;
      return { content: [{ type: 'text', text: 'reconnected' }] };
    });
  });
  const adapter = new McpAdapter(
    mcpConfigSchema.parse({ mcpServers: { remote: { url } } }),
    process.cwd(),
  );
  t.after(() => adapter.close());
  adapter.discover('remote');
  await listing.promise;
  const controller = new AbortController();
  const context = { cwd: process.cwd(), signal: controller.signal, authorize: async () => {} };
  const pending = adapter.tool().execute('failed', { tool: 'remote:echo' }, context);
  await setImmediate();
  assert.equal(getEventListeners(controller.signal, 'abort').length, 1);
  const rejected = assert.rejects(pending, (error: unknown) => {
    assert.ok(error instanceof Error);
    assert.match(error.message, /may have run/);
    assert.doesNotMatch(error.message, /REMOTE_SECRET_VALUE/);
    return true;
  });
  release.resolve();
  await rejected;
  assert.equal(getEventListeners(controller.signal, 'abort').length, 0);
  assert.equal(adapter.snapshots()[0]?.status, 'failed');
  assert.equal(lists, 1);
  assert.equal(calls, 0);
  failed = false;
  const result = await adapter.tool().execute('retry', { tool: 'remote:echo' }, context);
  assert.match(JSON.stringify(result.content), /reconnected/);
  assert.equal(lists, 2);
  assert.equal(calls, 1);
});

it('cancels a waiter during disconnect without starting a replacement connection', {
  timeout: 5000,
}, async (t) => {
  const closing = Promise.withResolvers<void>();
  const release = Promise.withResolvers<void>();
  t.after(() => release.resolve());
  let lists = 0;
  const url = await startMcpServer(t, (server) => {
    server.setRequestHandler(ListToolsRequestSchema, async () => {
      lists++;
      return { tools: [{ name: 'echo', inputSchema: { type: 'object' } }] };
    });
  });
  const adapter = new McpAdapter(
    mcpConfigSchema.parse({ mcpServers: { remote: { url } } }),
    process.cwd(),
  );
  t.after(() => adapter.close());
  const context = {
    cwd: process.cwd(),
    signal: new AbortController().signal,
    authorize: async () => {},
  };
  await adapter.tool().execute('connect', { connect: 'remote' }, context);
  const originalClose = Client.prototype.close;
  const close = t.mock.method(Client.prototype, 'close', async function (this: Client) {
    closing.resolve();
    await release.promise;
    await originalClose.call(this);
  });
  adapter.setEnabled('remote', false);
  await closing.promise;
  adapter.setEnabled('remote', true);
  const controller = new AbortController();
  const pending = adapter.tool().execute(
    'wait',
    { connect: 'remote' },
    {
      ...context,
      signal: controller.signal,
    },
  );
  await setImmediate();
  assert.equal(getEventListeners(controller.signal, 'abort').length, 1);
  controller.abort();
  await assert.rejects(pending, /cancelled/);
  assert.equal(getEventListeners(controller.signal, 'abort').length, 0);
  assert.equal(lists, 1);
  release.resolve();
  close.mock.restore();
  const reconnected = await adapter.tool().execute('reconnect', { connect: 'remote' }, context);
  assert.equal(reconnected.isError, false);
  assert.equal(lists, 2);
});

for (const action of ['cancel', 'close'] as const) {
  it(`Agent.${action} finishes while a model tool waits for user-started MCP discovery`, {
    timeout: 5000,
  }, async (t) => {
    const listing = Promise.withResolvers<void>();
    const release = Promise.withResolvers<void>();
    const toolStarted = Promise.withResolvers<AbortSignal>();
    t.after(() => release.resolve());
    let calls = 0;
    const url = await startMcpServer(t, (server) => {
      server.setRequestHandler(ListToolsRequestSchema, async () => {
        listing.resolve();
        await release.promise;
        return { tools: [{ name: 'echo', inputSchema: { type: 'object' } }] };
      });
      server.setRequestHandler(CallToolRequestSchema, async () => {
        calls++;
        return { content: [{ type: 'text', text: 'should not execute' }] };
      });
    });
    const adapter = new McpAdapter(
      mcpConfigSchema.parse({ mcpServers: { remote: { url } } }),
      process.cwd(),
    );
    const tool = adapter.tool();
    const store = new MemoryStore();
    const agent = await Agent.create(
      agentOptions({
        mcp: adapter,
        store,
        tools: new ToolRegistry([
          {
            ...tool,
            execute: (id, args, context) => {
              toolStarted.resolve(context.signal);
              return tool.execute(id, args, context);
            },
          },
        ]),
        stream: () =>
          responseStream(
            assistant([
              {
                type: 'toolCall',
                id: 'waiting-call',
                name: 'mcp',
                arguments: { tool: 'remote:echo' },
              },
            ]),
          ),
      }),
    );
    t.after(() => agent.close());
    agent.discoverMcp('remote');
    await listing.promise;
    agent.prompt('call echo');
    const signal = await toolStarted.promise;
    await setImmediate();
    assert.equal(getEventListeners(signal, 'abort').length, 1);
    assert.equal(agent.state().busy, true);
    await agent[action]();
    assert.equal(agent.state().busy, false);
    assert.equal(agent.state().permissionRequest, null);
    assert.equal(getEventListeners(signal, 'abort').length, 0);
    assert.equal(calls, 0);
    const result = store.session?.messages.find((message) => message.role === 'toolResult');
    assert.ok(result?.role === 'toolResult');
    assert.equal(result.toolCallId, 'waiting-call');
    assert.equal(result.isError, true);
    assert.match(JSON.stringify(result.content), /cancelled/);
    if (action === 'cancel') {
      assert.equal(adapter.snapshots()[0]?.status, 'connecting');
      release.resolve();
      await adapter.tool().execute(
        'complete',
        { connect: 'remote' },
        {
          cwd: process.cwd(),
          signal: new AbortController().signal,
          authorize: async () => {},
        },
      );
      assert.equal(adapter.snapshots()[0]?.status, 'connected');
    } else {
      await assert.rejects(
        adapter.tool().execute(
          'closed',
          {},
          {
            cwd: process.cwd(),
            signal: new AbortController().signal,
            authorize: async () => {},
          },
        ),
        /closed/,
      );
    }
  });
}
