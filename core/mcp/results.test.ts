import assert from 'node:assert/strict';
import { it } from 'node:test';
import { CallToolRequestSchema } from '@modelcontextprotocol/sdk/types.js';
import { resolveModel } from '../models/resolver';
import { startMcpServer } from '../testing/mcp';
import { exampleConfig, testModels } from '../testing/support';
import type { ToolContext } from '../tools/registry';
import { McpAdapter } from './adapter';
import { mcpConfigSchema } from './config';

for (const imagesSupported of [true, false]) {
  it(`preserves structured results and ${imagesSupported ? 'attaches' : 'omits'} images for the selected model`, {
    timeout: 5000,
  }, async (t) => {
    const image = { type: 'image' as const, data: 'AA==', mimeType: 'image/png' };
    const url = await startMcpServer(t, (server) => {
      server.setRequestHandler(CallToolRequestSchema, async () => ({
        content: [
          { type: 'text', text: 'remote text' },
          image,
          {
            type: 'resource',
            resource: { uri: 'file:///example.txt', mimeType: 'text/plain', text: 'resource text' },
          },
        ],
        structuredContent: { answer: 42 },
        isError: true,
      }));
    });
    const adapter = new McpAdapter(
      mcpConfigSchema.parse({ mcpServers: { remote: { url } } }),
      process.cwd(),
    );
    t.after(() => adapter.close());
    const model = resolveModel(exampleConfig, testModels()).model;
    const context: ToolContext = {
      cwd: process.cwd(),
      signal: new AbortController().signal,
      model: { ...model, input: imagesSupported ? ['text', 'image'] : ['text'] },
      authorize: async () => {},
    };
    const result = await adapter.tool().execute('result-id', { tool: 'remote:echo' }, context);
    assert.equal(result.role, 'toolResult');
    assert.equal(result.toolName, 'mcp');
    assert.equal(result.toolCallId, 'result-id');
    assert.equal(result.isError, true);
    const text = result.content[0];
    assert.equal(text?.type, 'text');
    if (text?.type !== 'text') throw new Error('Expected result text');
    assert.match(text.text, /remote text/);
    assert.match(text.text, /resource text/);
    assert.match(text.text, /"answer":42/);
    assert.doesNotMatch(text.text, /AA==/);
    assert.deepEqual(
      result.content.filter((part) => part.type === 'image'),
      imagesSupported ? [image] : [],
    );
    if (!imagesSupported) assert.match(text.text, /MCP image omitted/);
  });
}

it('returns empty text for an empty result and serializes structured-only results', {
  timeout: 5000,
}, async (t) => {
  const url = await startMcpServer(t, (server) => {
    server.setRequestHandler(CallToolRequestSchema, async (request) => ({
      content: [],
      ...(request.params.arguments?.structured === true ? { structuredContent: { ok: true } } : {}),
    }));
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
  const empty = await adapter.tool().execute('empty', { tool: 'remote:echo' }, context);
  assert.deepEqual(empty.content, [{ type: 'text', text: '' }]);
  assert.equal(empty.isError, false);
  const structured = await adapter.tool().execute(
    'structured',
    {
      tool: 'remote:echo',
      args: { structured: true },
    },
    context,
  );
  assert.deepEqual(structured.content, [{ type: 'text', text: '{"ok":true}' }]);
});

it('omits oversized images while retaining following text and structured content', {
  timeout: 5000,
}, async (t) => {
  const url = await startMcpServer(t, (server) => {
    server.setRequestHandler(CallToolRequestSchema, async () => ({
      content: [
        { type: 'image', data: 'A'.repeat(14_000_004), mimeType: 'image/png' },
        { type: 'text', text: 'following text' },
      ],
      structuredContent: { complete: true },
    }));
  });
  const adapter = new McpAdapter(
    mcpConfigSchema.parse({ mcpServers: { remote: { url } } }),
    process.cwd(),
  );
  t.after(() => adapter.close());
  const model = resolveModel(exampleConfig, testModels()).model;
  const result = await adapter.tool().execute(
    'oversized',
    { tool: 'remote:echo' },
    {
      cwd: process.cwd(),
      signal: new AbortController().signal,
      model: { ...model, input: ['text', 'image'] },
      authorize: async () => {},
    },
  );
  assert.equal(result.isError, false);
  assert.equal(result.content.length, 1);
  const text = result.content[0];
  assert.ok(text?.type === 'text');
  assert.match(text.text, /MCP image omitted/);
  assert.match(text.text, /following text/);
  assert.match(text.text, /"complete":true/);
  assert.ok(text.text.length < 200);
});

it('sanitizes malformed remote results without automatically replaying the call', {
  timeout: 5000,
}, async (t) => {
  let calls = 0;
  const url = await startMcpServer(t, (server) => {
    server.setRequestHandler(CallToolRequestSchema, async () => {
      calls++;
      return { content: [{ type: 'invalid', text: 'REMOTE_SECRET_VALUE' }] };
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
  await assert.rejects(
    adapter.tool().execute('malformed', { tool: 'remote:echo' }, context),
    (error: unknown) => {
      assert.ok(error instanceof Error);
      assert.match(error.message, /may have run.*Do not automatically retry/);
      assert.doesNotMatch(error.message, /REMOTE_SECRET_VALUE/);
      return true;
    },
  );
  assert.equal(calls, 1);
});
