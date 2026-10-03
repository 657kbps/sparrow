import assert from 'node:assert/strict';
import path from 'node:path';
import { it } from 'node:test';
import { setTimeout } from 'node:timers/promises';
import { configSchema } from '../config/schema';
import { agentOptions, waitIdle } from '../testing/agent';
import { assistant, responseStream, temporaryDirectory } from '../testing/support';
import { ToolRegistry } from '../tools/registry';
import { toolResult } from '../tools/result';
import { Agent } from './agent';

it('publishes permission requests before execution, hides denied tools, and resumes after confirmation', async () => {
  let executions = 0;
  let round = 0;
  const tools = new ToolRegistry(
    ['custom', 'blocked'].map((name) => ({
      declaration: { name, description: name, parameters: { type: 'object', properties: {} } },
      execute: async (id) => {
        executions++;
        return toolResult(name, id, 'done');
      },
    })),
  );
  const agent = await Agent.create(
    agentOptions({
      config: configSchema.parse({ permission: { '*': 'ask', blocked: 'deny' } }),
      tools,
      stream: (_model, context) => {
        assert.deepEqual(
          context.tools?.map((tool) => tool.name),
          ['custom'],
        );
        return responseStream(
          assistant(
            round++ === 0
              ? [{ type: 'toolCall', id: 'call', name: 'custom', arguments: {} }]
              : [{ type: 'text', text: 'done' }],
          ),
        );
      },
    }),
  );
  agent.prompt('run it');
  for (let attempt = 0; attempt < 100 && agent.state().permissionRequest == null; attempt++)
    await setTimeout(2);
  const request = agent.state().permissionRequest;
  assert.ok(request);
  assert.equal(agent.state().busy, true);
  assert.equal(executions, 0);
  agent.respondPermission(request.id, 'allow_once');
  await waitIdle(agent);
  assert.equal(executions, 1);
  assert.equal(agent.state().permissionRequest, null);
});

it('cancels a waiting permission request without running the tool', async () => {
  let executed = false;
  const agent = await Agent.create(
    agentOptions({
      config: configSchema.parse({}),
      tools: new ToolRegistry([
        {
          declaration: {
            name: 'custom',
            description: 'custom',
            parameters: { type: 'object', properties: {} },
          },
          execute: async (id) => {
            executed = true;
            return toolResult('custom', id, 'done');
          },
        },
      ]),
      stream: () =>
        responseStream(
          assistant([{ type: 'toolCall', id: 'call', name: 'custom', arguments: {} }]),
        ),
    }),
  );
  agent.prompt('run it');
  for (let attempt = 0; attempt < 100 && agent.state().permissionRequest == null; attempt++)
    await setTimeout(2);
  assert.ok(agent.state().permissionRequest);
  await agent.cancel();
  assert.equal(executed, false);
  assert.equal(agent.state().permissionRequest, null);
  assert.equal(agent.state().busy, false);
});

it('closing the agent releases pending permission confirmation and closes tools without executing them', {
  timeout: 5000,
}, async (t) => {
  let executed = false;
  let closed = 0;
  const agent = await Agent.create(
    agentOptions({
      config: configSchema.parse({}),
      tools: new ToolRegistry([
        {
          declaration: { name: 'custom', description: 'custom', parameters: { type: 'object' } },
          execute: async (id) => {
            executed = true;
            return toolResult('custom', id, 'unexpected execution');
          },
          close: async () => {
            closed++;
          },
        },
      ]),
      stream: () =>
        responseStream(
          assistant([{ type: 'toolCall', id: 'waiting', name: 'custom', arguments: {} }]),
        ),
    }),
  );
  t.after(() => agent.close());
  agent.prompt('run it');
  for (let attempt = 0; attempt < 100 && agent.state().permissionRequest == null; attempt++)
    await setTimeout(2);
  const request = agent.state().permissionRequest;
  assert.ok(request);
  await agent.close();
  assert.equal(executed, false);
  assert.equal(closed, 1);
  assert.equal(agent.state().permissionRequest, null);
  assert.equal(agent.state().busy, false);
  assert.throws(() => agent.respondPermission(request.id, 'allow_once'), /no longer pending/);
});

it('returns a user-provided denial reason to the model without executing the tool', {
  timeout: 5000,
}, async (t) => {
  let executed = false;
  let modelSawReason = false;
  let round = 0;
  const agent = await Agent.create(
    agentOptions({
      config: configSchema.parse({}),
      tools: new ToolRegistry([
        {
          declaration: { name: 'custom', description: 'custom', parameters: { type: 'object' } },
          execute: async (id) => {
            executed = true;
            return toolResult('custom', id, 'unexpected execution');
          },
        },
      ]),
      stream: (_model, context) => {
        if (round++ === 0)
          return responseStream(
            assistant([{ type: 'toolCall', id: 'denied', name: 'custom', arguments: {} }]),
          );
        const result = context.messages.find((message) => message.role === 'toolResult');
        assert.ok(result);
        assert.equal(result.isError, true);
        assert.ok(
          result.content.some(
            (part) => part.type === 'text' && part.text.includes('Use pnpm, not npm'),
          ),
        );
        modelSawReason = true;
        return responseStream(assistant([{ type: 'text', text: 'I will use pnpm.' }]));
      },
    }),
  );
  t.after(() => agent.close());
  agent.prompt('run it');
  for (let attempt = 0; attempt < 100 && agent.state().permissionRequest == null; attempt++)
    await setTimeout(2);
  const request = agent.state().permissionRequest;
  assert.ok(request);
  agent.respondPermission(request.id, 'deny', 'Use pnpm, not npm');
  await waitIdle(agent);
  assert.equal(executed, false);
  assert.equal(modelSawReason, true);
  assert.equal(agent.state().permissionRequest, null);
});

it('publishes successive permission IDs and executes only after every surface is approved', {
  timeout: 5000,
}, async (t) => {
  const cwd = await temporaryDirectory(t);
  const outside = await temporaryDirectory(t);
  let executions = 0;
  let round = 0;
  const agent = await Agent.create(
    agentOptions({
      cwd,
      config: configSchema.parse({
        permission: { '*': 'allow', external_directory_read: 'ask', read: 'ask' },
      }),
      tools: new ToolRegistry([
        {
          declaration: { name: 'read', description: 'read', parameters: { type: 'object' } },
          execute: async (id) => {
            executions++;
            return toolResult('read', id, 'done');
          },
        },
      ]),
      stream: () =>
        responseStream(
          assistant(
            round++ === 0
              ? [
                  {
                    type: 'toolCall',
                    id: 'read',
                    name: 'read',
                    arguments: { path: path.join(outside, 'file') },
                  },
                ]
              : [{ type: 'text', text: 'done' }],
          ),
        ),
    }),
  );
  t.after(() => agent.close());
  agent.prompt('read it');
  let previous: string | null = null;
  for (const surface of ['external_directory_read', 'read']) {
    for (let attempt = 0; attempt < 500; attempt++) {
      const pending = agent.state().permissionRequest;
      if (pending != null && pending.id !== previous) break;
      await setTimeout(1);
    }
    const pending = agent.state().permissionRequest;
    assert.ok(pending);
    assert.notEqual(pending.id, previous);
    assert.equal(pending.surface, surface);
    assert.equal(agent.state().busy, true);
    assert.equal(executions, 0);
    agent.respondPermission(pending.id, 'allow_once');
    previous = pending.id;
  }
  await waitIdle(agent);
  assert.equal(executions, 1);
  assert.equal(agent.state().permissionRequest, null);
});
