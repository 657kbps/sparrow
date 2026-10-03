import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import path from 'node:path';
import { it } from 'node:test';
import { setTimeout } from 'node:timers/promises';
import { fileURLToPath } from 'node:url';
import type { McpServerState } from '../protocol/state';
import { temporaryDirectory } from '../testing/support';
import { McpAdapter } from './adapter';
import { mcpConfigSchema } from './config';

const fixture = fileURLToPath(new URL('./fixtures/server.mjs', import.meta.url));
async function wait(adapter: McpAdapter, predicate: (server: McpServerState) => boolean) {
  for (let attempt = 0; attempt < 300; attempt++) {
    const server = adapter.snapshots()[0];
    if (server && predicate(server)) return server;
    await setTimeout(5);
  }
  throw new Error('Timed out waiting for MCP status');
}

it('exposes status without connecting and lets explicit user discovery load tools without dispatch', async (t) => {
  const cwd = await temporaryDirectory(t);
  const log = path.join(cwd, 'server.log');
  const config = mcpConfigSchema.parse({
    settings: { idleTimeoutMs: 0 },
    mcpServers: {
      local: {
        command: process.execPath,
        args: [fixture],
        env: { SPARROW_MCP_TEST_LOG: log },
        disabled: true,
      },
    },
  });
  const adapter = new McpAdapter(config, cwd);
  t.after(() => adapter.close());
  const statuses: string[] = [];
  adapter.onChanged(() => {
    statuses.push(adapter.snapshots()[0]?.status ?? '');
  });
  assert.equal(adapter.snapshots()[0]?.status, 'disabled');
  assert.throws(() => adapter.discover('local'), /disabled/);
  await assert.rejects(readFile(log), { code: 'ENOENT' });
  adapter.setEnabled('local', true);
  assert.equal(adapter.snapshots()[0]?.status, 'not-connected');
  assert.equal(config.mcpServers.local?.disabled, true);
  adapter.discover('local');
  assert.equal(adapter.snapshots()[0]?.status, 'connecting');
  const connected = await wait(adapter, (server) => server.status === 'connected');
  assert.deepEqual(connected.tools, ['echo', 'fail', 'slow', 'large']);
  assert.equal(connected.toolsKnown, true);
  assert.doesNotMatch(await readFile(log, 'utf8'), /call:/);
  const pid = Number((await readFile(log, 'utf8')).match(/start:(\d+)/)?.[1]);
  adapter.setEnabled('local', false);
  assert.equal(adapter.snapshots()[0]?.enabled, false);
  assert.equal(adapter.snapshots()[0]?.status, 'disabled');
  for (let attempt = 0; attempt < 100; attempt++) {
    try {
      process.kill(pid, 0);
    } catch {
      break;
    }
    await setTimeout(5);
  }
  assert.throws(() => process.kill(pid, 0), { code: 'ESRCH' });
  await assert.rejects(
    adapter
      .tool()
      .execute(
        'call',
        { tool: 'local:echo' },
        { cwd, signal: new AbortController().signal, authorize: async () => {} },
      ),
    /disabled/,
  );
  adapter.setEnabled('local', true);
  adapter.discover('local');
  await wait(adapter, (server) => server.status === 'connected');
  assert.equal((await readFile(log, 'utf8')).match(/start:/g)?.length, 2);
  assert.ok(
    statuses.includes('connecting') &&
      statuses.includes('connected') &&
      statuses.includes('disabled'),
  );
  assert.throws(() => adapter.setEnabled('unknown', false), /Unknown MCP/);
});

it('aborts pending discovery on disable, handles immediate re-enable and closes pending connections', async (t) => {
  const cwd = await temporaryDirectory(t);
  const log = path.join(cwd, 'server.log');
  const adapter = new McpAdapter(
    mcpConfigSchema.parse({
      settings: { idleTimeoutMs: 0 },
      mcpServers: {
        local: { command: process.execPath, args: [fixture], env: { SPARROW_MCP_TEST_LOG: log } },
      },
    }),
    cwd,
  );
  t.after(() => adapter.close());
  adapter.discover('local');
  adapter.setEnabled('local', false);
  adapter.setEnabled('local', true);
  adapter.discover('local');
  await wait(adapter, (server) => server.status === 'connected');
  const started = (await readFile(log, 'utf8')).matchAll(/start:(\d+)/g);
  await adapter.close();
  for (const match of started)
    assert.throws(() => process.kill(Number(match[1]), 0), { code: 'ESRCH' });
  assert.throws(() => adapter.discover('local'), /closed/);
});

it('disabling an active MCP call cancels its wait without replaying the request', async (t) => {
  const cwd = await temporaryDirectory(t);
  const log = path.join(cwd, 'server.log');
  const adapter = new McpAdapter(
    mcpConfigSchema.parse({
      settings: { idleTimeoutMs: 0 },
      mcpServers: {
        local: { command: process.execPath, args: [fixture], env: { SPARROW_MCP_TEST_LOG: log } },
      },
    }),
    cwd,
  );
  t.after(() => adapter.close());
  adapter.discover('local');
  await wait(adapter, (server) => server.status === 'connected');
  const request = adapter
    .tool()
    .execute(
      'slow',
      { tool: 'local:slow' },
      { cwd, signal: new AbortController().signal, authorize: async () => {} },
    );
  for (
    let attempt = 0;
    attempt < 100 && !(await readFile(log, 'utf8')).includes('call:slow');
    attempt++
  )
    await setTimeout(5);
  adapter.setEnabled('local', false);
  await assert.rejects(request, /may have run/);
  assert.equal(adapter.snapshots()[0]?.status, 'disabled');
  assert.equal((await readFile(log, 'utf8')).match(/call:slow/g)?.length, 1);
});

it('reports connection failure without including credentials or raw transport errors', async (t) => {
  const cwd = await temporaryDirectory(t);
  const adapter = new McpAdapter(
    mcpConfigSchema.parse({
      mcpServers: {
        broken: { command: path.join(cwd, 'missing-command'), env: { SECRET_TOKEN: 'private' } },
      },
    }),
    cwd,
  );
  t.after(() => adapter.close());
  adapter.discover('broken');
  await wait(adapter, (server) => server.status === 'failed');
  assert.doesNotMatch(JSON.stringify(adapter.snapshots()), /private|missing-command|SECRET_TOKEN/);
});

it('cancels an in-flight tool call on disable without retrying or losing the disabled state', async (t) => {
  const cwd = await temporaryDirectory(t);
  const log = path.join(cwd, 'server.log');
  const adapter = new McpAdapter(
    mcpConfigSchema.parse({
      settings: { idleTimeoutMs: 0 },
      mcpServers: {
        local: { command: process.execPath, args: [fixture], env: { SPARROW_MCP_TEST_LOG: log } },
      },
    }),
    cwd,
  );
  t.after(() => adapter.close());
  adapter.discover('local');
  await wait(adapter, (server) => server.status === 'connected');
  const call = adapter
    .tool()
    .execute(
      'slow',
      { tool: 'local:slow' },
      { cwd, signal: new AbortController().signal, authorize: async () => {} },
    );
  for (
    let attempt = 0;
    attempt < 100 && !(await readFile(log, 'utf8')).includes('call:slow');
    attempt++
  )
    await setTimeout(5);
  adapter.setEnabled('local', false);
  await assert.rejects(call, /may have run/);
  assert.equal(adapter.snapshots()[0]?.status, 'disabled');
  assert.equal((await readFile(log, 'utf8')).match(/call:slow/g)?.length, 1);
});
