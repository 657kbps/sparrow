import assert from 'node:assert/strict';
import { getEventListeners } from 'node:events';
import { createServer } from 'node:http';
import { it } from 'node:test';
import { setImmediate } from 'node:timers/promises';
import { Server } from '@modelcontextprotocol/sdk/server/index.js';
import { SSEServerTransport } from '@modelcontextprotocol/sdk/server/sse.js';
import { StreamableHTTPServerTransport } from '@modelcontextprotocol/sdk/server/streamableHttp.js';
import type { Transport } from '@modelcontextprotocol/sdk/shared/transport.js';
import { CallToolRequestSchema, ListToolsRequestSchema } from '@modelcontextprotocol/sdk/types.js';
import { McpAdapter } from './adapter';
import { mcpConfigSchema } from './config';

function server(): Server {
  const server = new Server({ name: 'http-test', version: '1' }, { capabilities: { tools: {} } });
  server.setRequestHandler(ListToolsRequestSchema, async () => ({
    tools: [{ name: 'echo', description: 'Echo', inputSchema: { type: 'object', properties: {} } }],
  }));
  server.setRequestHandler(CallToolRequestSchema, async () => ({
    content: [{ type: 'text', text: 'remote works' }],
  }));
  return server;
}

it('cancels shared connection waiters without cancelling user discovery or dispatching tools', {
  timeout: 5000,
}, async (t) => {
  const listing = Promise.withResolvers<void>();
  const release = Promise.withResolvers<void>();
  const instance = server();
  let calls = 0;
  instance.setRequestHandler(ListToolsRequestSchema, async () => {
    listing.resolve();
    await release.promise;
    return {
      tools: [{ name: 'echo', inputSchema: { type: 'object', properties: {} } }],
    };
  });
  instance.setRequestHandler(CallToolRequestSchema, async () => {
    calls++;
    return { content: [{ type: 'text', text: 'remote works' }] };
  });
  let sse: SSEServerTransport | null = null;
  const http = createServer((req, res) => {
    void (async () => {
      if (req.method === 'GET') {
        sse = new SSEServerTransport('/messages', res);
        await instance.connect(sse);
      } else if (sse !== null) {
        await sse.handlePostMessage(req, res);
      } else {
        res.writeHead(404).end();
      }
    })().catch((error) => {
      if (!res.headersSent) res.writeHead(500);
      res.end(String(error));
    });
  });
  http.listen(0, '127.0.0.1');
  await new Promise<void>((resolve) => http.once('listening', resolve));
  t.after(async () => {
    release.resolve();
    await instance.close();
    http.closeAllConnections();
    await new Promise<void>((resolve, reject) =>
      http.close((error) => (error ? reject(error) : resolve())),
    );
  });
  const address = http.address();
  assert.ok(address && typeof address !== 'string');
  const adapter = new McpAdapter(
    mcpConfigSchema.parse({
      settings: { timeoutMs: 15_000, idleTimeoutMs: 0 },
      mcpServers: {
        remote: { type: 'sse', url: `http://127.0.0.1:${address.port}/mcp` },
      },
    }),
    process.cwd(),
  );
  t.after(() => adapter.close());
  adapter.discover('remote');
  await listing.promise;

  for (const input of [{ tool: 'remote:echo' }, { search: 'echo', server: 'remote' }]) {
    const controller = new AbortController();
    const pending = adapter.tool().execute('cancelled', input, {
      cwd: process.cwd(),
      signal: controller.signal,
      authorize: async () => {},
    });
    await setImmediate();
    assert.equal(getEventListeners(controller.signal, 'abort').length, 1);
    controller.abort();
    await assert.rejects(pending, /cancelled/);
    assert.equal(getEventListeners(controller.signal, 'abort').length, 0);
    assert.equal(adapter.snapshots()[0]?.status, 'connecting');
    assert.equal(calls, 0);
  }

  const controller = new AbortController();
  const pending = adapter.tool().execute(
    'success',
    { tool: 'remote:echo' },
    {
      cwd: process.cwd(),
      signal: controller.signal,
      authorize: async () => {},
    },
  );
  await setImmediate();
  assert.equal(getEventListeners(controller.signal, 'abort').length, 1);
  release.resolve();
  const result = await pending;
  assert.match(JSON.stringify(result.content), /remote works/);
  assert.equal(getEventListeners(controller.signal, 'abort').length, 0);
  assert.equal(adapter.snapshots()[0]?.status, 'connected');
  assert.equal(calls, 1);
});

for (const type of ['http', 'sse'] as const) {
  it(`connects using ${type} with static headers and cleans up remote connections`, {
    timeout: 10_000,
  }, async (t) => {
    const servers = new Set<Server>();
    let sse: SSEServerTransport | null = null;
    let authenticated = 0;
    const http = createServer((req, res) => {
      void (async () => {
        assert.equal(req.headers.authorization, 'Bearer test-token');
        authenticated++;
        if (type === 'http') {
          if (req.method !== 'POST') {
            res.writeHead(405).end();
            return;
          }
          const instance = server();
          servers.add(instance);
          const transport = new StreamableHTTPServerTransport({ enableJsonResponse: true });
          await instance.connect(transport as Transport);
          res.on('close', () => {
            void instance.close();
            servers.delete(instance);
          });
          await transport.handleRequest(req, res);
        } else if (req.method === 'GET') {
          const instance = server();
          servers.add(instance);
          sse = new SSEServerTransport('/messages', res);
          await instance.connect(sse);
          res.on('close', () => {
            void instance.close();
            servers.delete(instance);
          });
        } else if (sse !== null) {
          await sse.handlePostMessage(req, res);
        } else {
          res.writeHead(404).end();
        }
      })().catch((error) => {
        if (!res.headersSent) res.writeHead(500);
        res.end(String(error));
      });
    });
    http.listen(0, '127.0.0.1');
    await new Promise<void>((resolve) => http.once('listening', resolve));
    t.after(async () => {
      await Promise.all([...servers].map((instance) => instance.close()));
      http.closeAllConnections();
      await new Promise<void>((resolve, reject) =>
        http.close((error) => (error ? reject(error) : resolve())),
      );
    });
    const address = http.address();
    assert.ok(address && typeof address !== 'string');
    const adapter = new McpAdapter(
      mcpConfigSchema.parse({
        mcpServers: {
          remote: {
            type,
            url: `http://127.0.0.1:${address.port}/mcp`,
            headers: { Authorization: 'Bearer test-token' },
          },
        },
      }),
      process.cwd(),
    );
    t.after(() => adapter.close());
    const result = await adapter
      .tool()
      .execute(
        'call',
        { tool: 'remote:echo' },
        { cwd: process.cwd(), signal: new AbortController().signal, authorize: async () => {} },
      );
    assert.match(JSON.stringify(result.content), /remote works/);
    assert.ok(authenticated >= 3);
    await adapter.close();
  });
}
