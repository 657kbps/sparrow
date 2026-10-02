import assert from 'node:assert/strict';
import type { TestContext } from 'node:test';
import { it } from 'node:test';
import { Agent } from '../agent/agent';
import { AgentService } from '../agent/service';
import { configSchema } from '../config/schema';
import { PROTOCOL_VERSION } from '../protocol/state';
import { agentOptions } from '../testing/agent';
import { exampleConfig, testModels } from '../testing/support';
import { registerAgentRPC } from './agent-methods';
import { createRPCServer } from './server';

function fixture(t: TestContext, invalidSettings = false) {
  const rpc = createRPCServer();
  const service = new AgentService(
    async () => Agent.create(agentOptions()),
    async (resume) => ({
      config: invalidSettings ? configSchema.parse({ version: 2 }) : exampleConfig,
      models: testModels(),
      cwd: process.cwd(),
      sessionDir: '/test',
      resume,
    }),
  );
  registerAgentRPC(rpc, service);
  t.after(async () => {
    await service.close();
    await rpc.close();
  });
  return async (method: string, params?: unknown) => {
    const response = await rpc.app.request('/rpc', {
      method: 'POST',
      body: JSON.stringify({
        jsonrpc: '2.0',
        id: 1,
        method,
        ...(params === undefined ? {} : { params }),
      }),
    });
    return response.json();
  };
}

it('rejects unexpected parameters on every application RPC boundary', async (t) => {
  const call = fixture(t);
  for (const method of [
    'agent.state',
    'agent.cancel',
    'session.new',
    'session.list',
    'model.cycle',
    'thinking.cycle',
  ]) {
    const response = await call(method, { unexpected: true });
    assert.equal(response.error.code, -32602, method);
  }
  const prompt = await call('agent.prompt', { text: 'hello', unexpected: true });
  assert.equal(prompt.error.code, -32602);
  assert.equal(
    (await call('agent.initialize', { protocolVersion: PROTOCOL_VERSION })).error,
    undefined,
  );
  assert.equal((await call('agent.state')).error, undefined);
});

it('maps core-owned configuration validation errors to operation errors, not invalid RPC parameters', async (t) => {
  const call = fixture(t, true);
  const response = await call('agent.initialize', { protocolVersion: PROTOCOL_VERSION });
  assert.equal(response.error.code, -32000);
});
