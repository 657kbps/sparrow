import assert from 'node:assert/strict';
import { it } from 'node:test';
import { CallToolRequestSchema, ListToolsRequestSchema } from '@modelcontextprotocol/sdk/types.js';
import { PermissionManager } from '../permissions/manager';
import { startMcpServer } from '../testing/mcp';
import type { ToolContext } from '../tools/registry';
import { McpAdapter } from './adapter';
import { mcpConfigSchema } from './config';

const context: ToolContext = {
  cwd: process.cwd(),
  signal: new AbortController().signal,
  authorize: async () => {},
};

function declaration(name: string) {
  return { name, description: `Tool ${name}`, inputSchema: { type: 'object' as const } };
}

it('loads all catalog pages before searching, describing or dispatching later-page tools', {
  timeout: 5000,
}, async (t) => {
  const cursors: Array<string | undefined> = [];
  const calls: string[] = [];
  const url = await startMcpServer(t, (server) => {
    server.setRequestHandler(ListToolsRequestSchema, async (request) => {
      cursors.push(request.params?.cursor);
      return request.params?.cursor === undefined
        ? { tools: [declaration('first')], nextCursor: 'second-page' }
        : { tools: [declaration('last')] };
    });
    server.setRequestHandler(CallToolRequestSchema, async (request) => {
      calls.push(request.params.name);
      return { content: [{ type: 'text', text: 'last page reached' }] };
    });
  });
  const adapter = new McpAdapter(
    mcpConfigSchema.parse({ mcpServers: { catalog: { url } } }),
    context.cwd,
  );
  t.after(() => adapter.close());
  const result = await adapter.tool().execute('search', { search: 'tool', limit: 1 }, context);
  assert.equal(result.content[0]?.type, 'text');
  if (result.content[0]?.type !== 'text') throw new Error('Expected catalog text');
  const catalog = JSON.parse(result.content[0].text);
  assert.equal(catalog.total, 2);
  assert.deepEqual(
    catalog.tools.map((tool: { name: string }) => tool.name),
    ['catalog:first'],
  );
  assert.deepEqual(cursors, [undefined, 'second-page']);
  assert.deepEqual(adapter.snapshots()[0]?.tools, ['first', 'last']);
  const described = await adapter.tool().execute('describe', { describe: 'catalog:last' }, context);
  assert.match(JSON.stringify(described.content), /nameOnServer.*last/);
  const called = await adapter.tool().execute('call', { tool: 'catalog:last' }, context);
  assert.match(JSON.stringify(called.content), /last page reached/);
  assert.deepEqual(calls, ['last']);
  assert.deepEqual(cursors, [undefined, 'second-page'], 'reuse the completed catalog');
});

for (const scenario of ['repeated cursor', 'too many pages', 'too many tools'] as const) {
  it(`rejects ${scenario} without publishing a partial catalog or retrying discovery`, {
    timeout: 10_000,
  }, async (t) => {
    let pages = 0;
    const url = await startMcpServer(t, (server) => {
      server.setRequestHandler(ListToolsRequestSchema, async () => {
        pages++;
        if (scenario === 'too many tools') {
          return {
            tools: Array.from({ length: 10_001 }, (_, index) => declaration(`tool_${index}`)),
          };
        }
        return {
          tools: [declaration(`tool_${pages}`)],
          nextCursor: scenario === 'repeated cursor' ? 'same' : String(pages),
        };
      });
    });
    const adapter = new McpAdapter(
      mcpConfigSchema.parse({ mcpServers: { catalog: { url } } }),
      context.cwd,
    );
    t.after(() => adapter.close());
    const result = await adapter.tool().execute('search', { server: 'catalog' }, context);
    assert.equal(result.isError, true);
    assert.match(JSON.stringify(result.content), /failedServers.*catalog/);
    assert.equal(
      pages,
      scenario === 'repeated cursor' ? 2 : scenario === 'too many pages' ? 101 : 1,
    );
    const snapshot = adapter.snapshots()[0];
    assert.equal(snapshot?.status, 'failed');
    assert.equal(snapshot?.toolsKnown, false);
    assert.deepEqual(snapshot?.tools, []);
  });
}

it('accepts a catalog at the tool-count limit', { timeout: 5000 }, async (t) => {
  const url = await startMcpServer(t, (server) => {
    server.setRequestHandler(ListToolsRequestSchema, async () => ({
      tools: Array.from({ length: 10_000 }, (_, index) => declaration(`tool_${index}`)),
    }));
  });
  const adapter = new McpAdapter(
    mcpConfigSchema.parse({ mcpServers: { catalog: { url } } }),
    context.cwd,
  );
  t.after(() => adapter.close());
  const result = await adapter.tool().execute('list', { server: 'catalog', limit: 1 }, context);
  assert.equal(result.isError, false);
  assert.equal(adapter.snapshots()[0]?.tools.length, 10_000);
});

it('rejects unknown and ambiguous bare tool names without dispatch, but accepts explicit targets', {
  timeout: 5000,
}, async (t) => {
  const calls: string[] = [];
  const servers: Record<string, { url: string }> = {};
  for (const name of ['files', 'files_extra']) {
    servers[name] = {
      url: await startMcpServer(t, (server) => {
        server.setRequestHandler(CallToolRequestSchema, async () => {
          calls.push(name);
          return { content: [{ type: 'text', text: name }] };
        });
      }),
    };
  }
  const adapter = new McpAdapter(mcpConfigSchema.parse({ mcpServers: servers }), context.cwd);
  t.after(() => adapter.close());
  await adapter.tool().execute('discover', { search: 'echo' }, context);
  for (const tool of ['echo', 'unknown']) {
    await assert.rejects(
      adapter.tool().execute('ambiguous', { tool }, context),
      /unknown or ambiguous/,
    );
  }
  assert.deepEqual(calls, []);
  for (const input of [
    { tool: 'files_extra_echo' },
    { tool: 'files_extra:echo' },
    { server: 'files', tool: 'echo' },
  ]) {
    await adapter.tool().execute('explicit', input, context);
  }
  assert.deepEqual(calls, ['files_extra', 'files_extra', 'files']);
  adapter.setEnabled('files', false);
  await adapter.tool().execute('unique', { tool: 'echo' }, context);
  assert.deepEqual(calls, ['files_extra', 'files_extra', 'files', 'files_extra']);
});

it('checks the real target of all aliases before connecting servers with overlapping names', {
  timeout: 5000,
}, async (t) => {
  let requests = 0;
  const url = await startMcpServer(t, () => {
    requests++;
  });
  const adapter = new McpAdapter(
    mcpConfigSchema.parse({
      mcpServers: { files: { url }, files_extra: { url } },
    }),
    context.cwd,
  );
  t.after(() => adapter.close());
  const manager = new PermissionManager(
    { '*': 'allow', mcp: { 'files_extra:echo': 'deny' } },
    () => {},
  );
  const guarded: ToolContext = {
    ...context,
    authorize: (tool, args, targets) => manager.authorize(tool, args, guarded, targets),
  };
  for (const input of [
    { tool: 'files_extra_echo' },
    { tool: 'files_extra:echo' },
    { server: 'files_extra', tool: 'echo' },
  ]) {
    await assert.rejects(adapter.tool().execute('denied', input, guarded), /Permission denied/);
  }
  assert.equal(requests, 0);
  assert.equal(manager.request(), null);
});
