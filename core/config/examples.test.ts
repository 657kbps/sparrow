import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { it } from 'node:test';
import { mcpConfigSchema, mcpServerSchema } from '../mcp/config';
import { configSchema } from './schema';

async function example(name: string): Promise<Record<string, unknown>> {
  return JSON.parse(await readFile(new URL(`../../docs/${name}`, import.meta.url), 'utf8'));
}

async function inlineExample(name: string): Promise<Record<string, unknown>> {
  const source = await readFile(new URL(`../../docs/${name}`, import.meta.url), 'utf8');
  const json = source.match(/```json\n([\s\S]*?)\n```/)?.[1];
  assert.ok(json, `${name} must include its complete JSON example`);
  return JSON.parse(json);
}

it('keeps the complete application and permission examples valid and synchronized', async () => {
  const raw = await example('config.example.json');
  const config = configSchema.parse(raw);
  assert.deepEqual(config, raw);
  assert.deepEqual(Object.keys(raw).sort(), Object.keys(configSchema.shape).sort());
  assert.deepEqual(
    Object.keys(config.permission).sort(),
    [
      '*',
      'read',
      'write',
      'edit',
      'bash',
      'mcp',
      'path',
      'path_read',
      'path_write',
      'external_directory',
      'external_directory_read',
      'external_directory_write',
    ].sort(),
  );
  assert.deepEqual((await inlineExample('permissions.md')).permission, config.permission);
});

it('covers all MCP configuration fields and transports without irrelevant per-transport fields', async () => {
  const raw = await example('mcp.example.json');
  const config = mcpConfigSchema.parse(raw);
  assert.deepEqual(Object.keys(raw).sort(), Object.keys(mcpConfigSchema.shape).sort());
  assert.deepEqual(Object.keys(raw.settings as object).sort(), Object.keys(config.settings).sort());
  const servers = Object.values(raw.mcpServers as Record<string, Record<string, unknown>>);
  const fields = [...new Set(servers.flatMap((server) => Object.keys(server)))].sort();
  assert.deepEqual(fields, Object.keys(mcpServerSchema.shape).sort());
  assert.deepEqual(servers.map((server) => server.type).sort(), ['http', 'sse', 'stdio']);
  for (const server of servers) {
    assert.equal(server.type === 'stdio', Object.hasOwn(server, 'command'));
    assert.equal(server.type !== 'stdio', Object.hasOwn(server, 'url'));
    assert.equal(server.type !== 'stdio', Object.hasOwn(server, 'headers'));
  }
  assert.deepEqual(await inlineExample('mcp.md'), raw);
});
