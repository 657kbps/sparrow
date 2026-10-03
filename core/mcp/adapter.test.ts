import assert from 'node:assert/strict';
import { mkdir, readFile, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { it } from 'node:test';
import { setTimeout } from 'node:timers/promises';
import { fileURLToPath } from 'node:url';
import { PermissionManager } from '../permissions/manager';
import { temporaryDirectory } from '../testing/support';
import type { ToolContext } from '../tools/registry';
import { McpAdapter } from './adapter';
import { loadMcpConfig, mcpConfigSchema } from './config';

const fixture = fileURLToPath(new URL('./fixtures/server.mjs', import.meta.url));

it('reads only Sparrow MCP config, validates transports, and treats a missing file as no servers', async (t) => {
  const home = await temporaryDirectory(t);
  assert.deepEqual((await loadMcpConfig(home)).mcpServers, {});
  await mkdir(path.join(home, '.config/sparrow'), { recursive: true });
  const file = path.join(home, '.config/sparrow/mcp.json');
  for (const value of [
    { mcpServers: { a: {} } },
    { mcpServers: { a: { command: 'node', url: 'http://localhost' } } },
    { mcpServers: { a: { url: 'file:///tmp' } } },
    { mcpServers: { a: { command: 'node', type: 'sse' } } },
    { settings: { scriptMode: true } },
  ]) {
    await writeFile(file, JSON.stringify(value));
    await assert.rejects(loadMcpConfig(home), /Invalid MCP configuration/);
  }
  await writeFile(
    file,
    JSON.stringify({
      mcpServers: {
        docs: { url: 'https://example.com/mcp', headers: { Authorization: 'Bearer test' } },
      },
    }),
  );
  assert.ok((await loadMcpConfig(home)).mcpServers.docs);
});

it('starts stdio lazily, discovers tools, enforces real targets, keeps server errors, bounds output and closes', async (t) => {
  const cwd = await temporaryDirectory(t);
  const log = path.join(cwd, 'server.log');
  const adapter = new McpAdapter(
    mcpConfigSchema.parse({
      mcpServers: {
        test: {
          command: process.execPath,
          args: [fixture],
          env: { SPARROW_MCP_TEST_LOG: log, SPARROW_MCP_TEST_ENV: 'configured' },
        },
      },
    }),
    cwd,
  );
  t.after(() => adapter.close());
  const permissions = new PermissionManager(
    { '*': 'allow', mcp: { '*': 'allow', 'test:fail': 'deny' } },
    () => {},
  );
  const context: ToolContext = { cwd, signal: new AbortController().signal };
  context.authorize = (tool, args, targets) => permissions.authorize(tool, args, context, targets);
  const tool = adapter.tool();
  assert.match(
    JSON.stringify((await tool.execute('status', {}, context)).content),
    /not-connected/,
  );
  await assert.rejects(readFile(log), { code: 'ENOENT' });
  await assert.rejects(tool.execute('denied', { tool: 'test:fail' }, context), /Permission denied/);
  await assert.rejects(readFile(log), { code: 'ENOENT' });
  const search = await tool.execute('search', { search: 'echo' }, context);
  assert.match(JSON.stringify(search.content), /test:echo/);
  const described = await tool.execute('describe', { describe: 'test:echo' }, context);
  assert.match(JSON.stringify(described.content), /inputSchema/);
  assert.match(JSON.stringify(described.content), /test:echo/);
  assert.match(
    JSON.stringify((await tool.execute('echo', { tool: 'test_echo' }, context)).content),
    /configured/,
  );
  assert.match(
    JSON.stringify(
      (
        await tool.execute(
          'echo2',
          { server: 'test', tool: 'echo', args: { text: 'hello' } },
          context,
        )
      ).content,
    ),
    /hello/,
  );
  const large = await tool.execute('large', { tool: 'test:large' }, context);
  assert.ok(JSON.stringify(large.content).length < 60_000);
  assert.match(JSON.stringify(large.content), /truncated/);
  const permissive: ToolContext = { ...context, authorize: async () => {} };
  assert.equal((await tool.execute('fail', { tool: 'test:fail' }, permissive)).isError, true);
  await adapter.close();
  const pid = Number((await readFile(log, 'utf8')).match(/start:(\d+)/)?.[1]);
  assert.throws(() => process.kill(pid, 0), { code: 'ESRCH' });
  await assert.rejects(tool.execute('closed', { tool: 'test:echo' }, context), /closed/);
  await adapter.close();
});

it('rejects multi-server discovery before starting any server when one target is denied', {
  timeout: 5000,
}, async (t) => {
  const cwd = await temporaryDirectory(t);
  const blockedLog = path.join(cwd, 'blocked.log');
  const allowedLog = path.join(cwd, 'allowed.log');
  const adapter = new McpAdapter(
    mcpConfigSchema.parse({
      mcpServers: {
        blocked: {
          command: process.execPath,
          args: [fixture],
          env: { SPARROW_MCP_TEST_LOG: blockedLog },
        },
        allowed: {
          command: process.execPath,
          args: [fixture],
          env: { SPARROW_MCP_TEST_LOG: allowedLog },
        },
      },
    }),
    cwd,
  );
  t.after(() => adapter.close());
  const manager = new PermissionManager(
    { '*': 'ask', mcp: { '*': 'ask', blocked: 'deny', allowed: 'allow' } },
    () => {},
  );
  const context: ToolContext = { cwd, signal: new AbortController().signal };
  context.authorize = (tool, args, targets) => manager.authorize(tool, args, context, targets);
  await assert.rejects(
    adapter.tool().execute('all', { search: 'echo' }, context),
    /Permission denied \(mcp: blocked\)/,
  );
  assert.equal(manager.request(), null);
  for (const log of [blockedLog, allowedLog])
    await assert.rejects(readFile(log), { code: 'ENOENT' });

  const result = await adapter
    .tool()
    .execute('allowed', { search: 'echo', server: 'allowed' }, context);
  assert.match(JSON.stringify(result.content), /allowed:echo/);
  await assert.rejects(readFile(blockedLog), { code: 'ENOENT' });
});

it('checks discovery permissions even when no servers are configured', async () => {
  const adapter = new McpAdapter(mcpConfigSchema.parse({}), process.cwd());
  const manager = new PermissionManager({ '*': 'allow', mcp: { mcp_search: 'deny' } }, () => {});
  const context: ToolContext = { cwd: process.cwd(), signal: new AbortController().signal };
  context.authorize = (tool, args, targets) => manager.authorize(tool, args, context, targets);
  await assert.rejects(
    adapter.tool().execute('empty', { search: 'echo' }, context),
    /Permission denied/,
  );
  await adapter.close();
});

it('requires confirmation before starting a server and supports idle disconnect/reconnect', async (t) => {
  const cwd = await temporaryDirectory(t);
  const log = path.join(cwd, 'server.log');
  const adapter = new McpAdapter(
    mcpConfigSchema.parse({
      settings: { idleTimeoutMs: 20 },
      mcpServers: {
        test: { command: process.execPath, args: [fixture], env: { SPARROW_MCP_TEST_LOG: log } },
      },
    }),
    cwd,
  );
  t.after(() => adapter.close());
  const manager = new PermissionManager({ '*': 'ask' }, () => {});
  const context: ToolContext = { cwd, signal: new AbortController().signal };
  context.authorize = (tool, args, targets) => manager.authorize(tool, args, context, targets);
  const pending = adapter
    .tool()
    .execute('call', { tool: 'test:echo', args: { text: 'once' } }, context);
  await setTimeout(5);
  const request = manager.request();
  assert.ok(request);
  assert.match(request.input, /test/);
  await assert.rejects(readFile(log), { code: 'ENOENT' });
  manager.respond(request.id, 'allow_session');
  await pending;
  await setTimeout(80);
  await adapter.tool().execute('again', { tool: 'test:echo', args: { text: 'once' } }, context);
  assert.equal((await readFile(log, 'utf8')).match(/start:/g)?.length, 2);
});

it('requires an authorizer and rejects invalid or already-cancelled requests before starting a server', {
  timeout: 5000,
}, async (t) => {
  const cwd = await temporaryDirectory(t);
  const log = path.join(cwd, 'server.log');
  const adapter = new McpAdapter(
    mcpConfigSchema.parse({
      mcpServers: {
        test: { command: process.execPath, args: [fixture], env: { SPARROW_MCP_TEST_LOG: log } },
      },
    }),
    cwd,
  );
  t.after(() => adapter.close());
  const context: ToolContext = { cwd, signal: new AbortController().signal };
  for (const input of [{}, { connect: 'test' }, { tool: 'test:echo' }]) {
    await assert.rejects(
      adapter.tool().execute('unauthorized', input, context),
      /requires a permission authorizer/,
    );
  }
  let authorized = 0;
  context.authorize = async () => {
    authorized++;
  };
  for (const input of [
    { connect: 'test', tool: 'test:echo' },
    { search: 'echo', limit: 101 },
    { tool: 'test:echo', args: 'invalid' },
    { server: 'test', unknown: true },
  ]) {
    await assert.rejects(adapter.tool().execute('invalid', input, context));
  }
  await assert.rejects(
    adapter.tool().execute(
      'cancelled',
      { connect: 'test' },
      {
        ...context,
        signal: AbortSignal.abort(),
      },
    ),
    /cancelled/,
  );
  assert.equal(authorized, 0);
  await assert.rejects(readFile(log), { code: 'ENOENT' });
});

it('cancels MCP requests without automatically retrying dispatch', async (t) => {
  const cwd = await temporaryDirectory(t);
  const log = path.join(cwd, 'server.log');
  const adapter = new McpAdapter(
    mcpConfigSchema.parse({
      mcpServers: {
        test: { command: process.execPath, args: [fixture], env: { SPARROW_MCP_TEST_LOG: log } },
      },
    }),
    cwd,
  );
  t.after(() => adapter.close());
  const controller = new AbortController();
  const context = { cwd, signal: controller.signal, authorize: async () => {} };
  const tool = adapter.tool();
  await tool.execute('connect', { connect: 'test' }, context);
  const pending = tool.execute('slow', { tool: 'test:slow' }, context);
  for (
    let attempt = 0;
    attempt < 100 && !(await readFile(log, 'utf8')).includes('call:slow');
    attempt++
  )
    await setTimeout(5);
  controller.abort();
  await assert.rejects(pending, /may have run/);
  assert.equal((await readFile(log, 'utf8')).match(/call:slow/g)?.length, 1);
});
