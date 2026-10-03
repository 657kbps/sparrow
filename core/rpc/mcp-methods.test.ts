import assert from 'node:assert/strict';
import { readFile, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { it } from 'node:test';
import { setTimeout } from 'node:timers/promises';
import { fileURLToPath } from 'node:url';
import { AgentService } from '../agent/service';
import type { AgentState } from '../protocol/state';
import { PROTOCOL_VERSION } from '../protocol/state';
import { createAgent, initializationLoader } from '../runtime/agent-factory';
import { exampleConfig, temporaryDirectory, writeSettings } from '../testing/support';
import { registerAgentRPC } from './agent-methods';
import { createRPCServer } from './server';

it('manages MCP through RPC without model turns, config writes, or persistent enable overrides', async (t) => {
  const home = await temporaryDirectory(t);
  await writeSettings(home, { ...exampleConfig, permission: { '*': 'ask' } });
  const fixture = fileURLToPath(new URL('../mcp/fixtures/server.mjs', import.meta.url));
  const log = path.join(home, 'server.log');
  const file = path.join(home, '.config/sparrow/mcp.json');
  const raw = JSON.stringify({
    mcpServers: {
      local: {
        command: process.execPath,
        args: [fixture],
        env: { SPARROW_MCP_TEST_LOG: log },
        disabled: true,
      },
    },
  });
  await writeFile(file, raw);
  const service = new AgentService(createAgent, initializationLoader(home, home));
  const rpc = createRPCServer({ authToken: 'test-token' });
  registerAgentRPC(rpc, service);
  t.after(async () => {
    await service.close();
    await rpc.close();
  });
  const http = await rpc.start();
  const address = http.address();
  assert.ok(address && typeof address !== 'string');
  let id = 0;
  const call = async (method: string, params: unknown = {}): Promise<AgentState> => {
    const response = await fetch(`http://127.0.0.1:${address.port}/rpc`, {
      method: 'POST',
      headers: { 'content-type': 'application/json', authorization: 'Bearer test-token' },
      body: JSON.stringify({ jsonrpc: '2.0', id: ++id, method, params }),
    });
    const result = await response.json();
    if (result.error) throw new Error(result.error.message);
    return result.result;
  };
  const initial = await call('agent.initialize', { protocolVersion: PROTOCOL_VERSION });
  assert.equal(initial.mcpServers?.[0]?.status, 'disabled');
  await assert.rejects(
    call('mcp.setEnabled', { server: 'local', enabled: 'true' }),
    /Invalid params/,
  );
  await assert.rejects(call('mcp.discover', { server: 'local', unknown: true }), /Invalid params/);
  await assert.rejects(call('mcp.discover', { server: 'local' }), /disabled/);
  await assert.rejects(call('mcp.setEnabled', { server: 'missing', enabled: true }), /Unknown MCP/);
  const enabled = await call('mcp.setEnabled', { server: 'local', enabled: true });
  assert.ok(enabled.revision > initial.revision);
  await call('mcp.discover', { server: 'local' });
  let current = await call('agent.state');
  for (
    let attempt = 0;
    current.mcpServers?.[0]?.status !== 'connected' && attempt < 300;
    attempt++
  ) {
    await setTimeout(5);
    current = await call('agent.state');
  }
  assert.equal(current.mcpServers?.[0]?.status, 'connected');
  assert.deepEqual(current.mcpServers?.[0]?.tools, ['echo', 'fail', 'slow', 'large']);
  assert.ok(current.revision > enabled.revision);
  assert.equal(current.busy, false);
  assert.deepEqual(current.items, []);
  assert.equal(current.permissionRequest, null);
  assert.doesNotMatch(JSON.stringify(current), /test-key|SPARROW_MCP_TEST_LOG/);
  assert.doesNotMatch(await readFile(log, 'utf8'), /call:/);
  assert.equal(await readFile(file, 'utf8'), raw);
  const next = await call('session.new');
  assert.notEqual(next.sessionId, initial.sessionId);
  assert.equal(next.mcpServers?.[0]?.status, 'disabled');
  const pid = Number((await readFile(log, 'utf8')).match(/start:(\d+)/)?.[1]);
  assert.throws(() => process.kill(pid, 0), { code: 'ESRCH' });
});
