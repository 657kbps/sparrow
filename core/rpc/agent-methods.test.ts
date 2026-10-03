import assert from 'node:assert/strict';
import { mkdir, readFile, writeFile } from 'node:fs/promises';
import path from 'node:path';
import type { TestContext } from 'node:test';
import { describe, it } from 'node:test';
import { setTimeout } from 'node:timers/promises';
import { AgentService } from '../agent/service';
import type { AgentState } from '../protocol/state';
import { PROTOCOL_VERSION } from '../protocol/state';
import { createAgent, initializationLoader } from '../runtime/agent-factory';
import { exampleConfig, temporaryDirectory, testModels, writeSettings } from '../testing/support';
import { registerAgentRPC } from './agent-methods';
import { createRPCServer } from './server';

function completion(delta: unknown, finishReason: string | null = null) {
  return {
    id: 'mock-response',
    object: 'chat.completion.chunk',
    created: 1,
    model: 'mock-coder',
    choices: [{ index: 0, delta, finish_reason: finishReason }],
  };
}
function sse(chunks: unknown[]): string {
  return `${chunks.map((chunk) => `data: ${JSON.stringify(chunk)}\n\n`).join('')}data: [DONE]\n\n`;
}
async function startCore(t: TestContext, home: string, cwd: string) {
  const rpc = createRPCServer({ authToken: 'test-rpc-token' });
  const service = new AgentService(createAgent, initializationLoader(home, cwd));
  registerAgentRPC(rpc, service);
  t.after(async () => {
    await service.close();
    await rpc.close();
  });
  const server = await rpc.start();
  const address = server.address();
  assert.ok(address && typeof address !== 'string');
  const endpoint = `http://127.0.0.1:${address.port}/rpc`;
  let id = 0;
  return {
    endpoint,
    async call<T = AgentState>(method: string, params: unknown = {}): Promise<T> {
      const response = await fetch(endpoint, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json', Authorization: 'Bearer test-rpc-token' },
        body: JSON.stringify({ jsonrpc: '2.0', id: ++id, method, params }),
      });
      assert.equal(response.status, 200);
      const body = (await response.json()) as { result?: T; error?: { message: string } };
      if (body.error) throw new Error(body.error.message);
      assert.ok(body.result);
      return body.result;
    },
  };
}
async function waitForState(
  call: (method: string) => Promise<AgentState>,
  predicate: (state: AgentState) => boolean,
) {
  for (let attempt = 0; attempt < 300; attempt++) {
    const state = await call('agent.state');
    if (predicate(state)) return state;
    await setTimeout(10);
  }
  throw new Error('Timed out waiting for agent state');
}

describe('agent HTTP RPC integration', { timeout: 10_000 }, () => {
  for (const [thinkingName, expectedLevel] of [
    ['Deep', 'high'],
    ['Extreme', 'max'],
  ] as const) {
    it(`clamps a 384k output window and applies DeepSeek compatibility with thinking name ${thinkingName}`, async (t) => {
      const root = await temporaryDirectory(t);
      const cwd = path.join(root, 'project');
      await mkdir(cwd);
      const upstream = createRPCServer();
      t.after(() => upstream.close());
      const requests: {
        messages: { role: string; content?: string; reasoning_content?: string }[];
        tools: { function: { name: string } }[];
        reasoning_effort: string;
        max_tokens: number;
        max_completion_tokens?: number;
        store?: boolean;
        thinking: { type: string };
      }[] = [];
      upstream.app.post('/v1/chat/completions', async (c) => {
        const body = await c.req.json();
        requests.push(body);
        assert.equal(c.req.header('Authorization'), 'Bearer test-key');
        return c.body(
          sse(
            requests.length === 1
              ? [
                  completion({ role: 'assistant', reasoning_content: 'Inspecting the project.' }),
                  completion({
                    tool_calls: [
                      {
                        index: 0,
                        id: 'bash-1',
                        type: 'function',
                        function: {
                          name: 'bash',
                          arguments: JSON.stringify({
                            command: "printf 'hello from bash' > generated.txt; cat generated.txt",
                          }),
                        },
                      },
                    ],
                  }),
                  completion({}, 'tool_calls'),
                ]
              : [
                  completion({ role: 'assistant', content: 'Created ' }),
                  completion({ content: 'generated.txt and checked its contents.' }),
                  completion({}, 'stop'),
                  {
                    ...completion({}),
                    choices: [],
                    usage: { prompt_tokens: 100, completion_tokens: 20, total_tokens: 120 },
                  },
                ],
          ),
          200,
          { 'Content-Type': 'text/event-stream' },
        );
      });
      const http = await upstream.start();
      const address = http.address();
      assert.ok(address && typeof address !== 'string');
      const models = testModels();
      const provider = models.providers.deepseek;
      assert.ok(provider?.models[0]);
      provider.models[0].thinkingLevelMap = { Deep: 'high', Extreme: 'max' };
      provider.baseUrl = `http://127.0.0.1:${address.port}/v1`;
      const config = {
        ...exampleConfig,
        defaultThinkingLevel: thinkingName,
        modelThinkingLevels: {},
      };
      await writeSettings(root, config, models);
      const parameters = { protocolVersion: PROTOCOL_VERSION, resume: true };
      const core = await startCore(t, root, cwd);
      const initial = await core.call('agent.initialize', parameters);
      assert.equal(initial.busy, false);
      assert.equal(initial.cwd, cwd);
      const unauthorized = await fetch(core.endpoint, { method: 'POST', body: '{}' });
      assert.equal(unauthorized.status, 401);
      await assert.rejects(core.call('agent.initialize', parameters), /already initialized/);
      await core.call('agent.prompt', { text: 'Create a file and verify it' });
      const final = await waitForState(core.call, (state) => !state.busy);
      assert.equal(final.error, null);
      assert.equal(final.thinkingLevel, thinkingName);
      assert.equal(await readFile(path.join(cwd, 'generated.txt'), 'utf8'), 'hello from bash');
      assert.deepEqual(
        final.items.map((item) => item.kind),
        ['user', 'thinking', 'toolCall', 'assistant'],
      );
      assert.match(final.items.at(-1)?.text ?? '', /Created generated.txt/);
      assert.equal(requests[0]?.tools[0]?.function.name, 'bash');
      assert.equal(requests[0]?.reasoning_effort, expectedLevel);
      assert.equal(requests[0]?.thinking.type, 'enabled');
      for (const request of requests) {
        assert.ok(request.max_tokens > 0 && request.max_tokens < 384000);
        assert.equal(request.max_completion_tokens, undefined);
        assert.equal(request.store, undefined);
        assert.equal(request.messages[0]?.role, 'system');
      }
      assert.ok(
        requests[1]?.messages
          .filter((message) => message.role === 'assistant')
          .every((message) => typeof message.reasoning_content === 'string'),
      );
      assert.ok(
        requests[1]?.messages.some(
          (message) => message.role === 'tool' && message.content?.includes('hello from bash'),
        ),
      );
      assert.doesNotMatch(JSON.stringify(final), /test-key|test-rpc-token/);
      const resumedCore = await startCore(t, root, cwd);
      const resumed = await resumedCore.call('agent.initialize', parameters);
      assert.equal(resumed.sessionId, final.sessionId);
      assert.deepEqual(resumed.items, final.items);
      const next = await resumedCore.call('session.new');
      assert.notEqual(next.sessionId, final.sessionId);
      assert.deepEqual(next.items, []);
    });
  }
  it('inherits manual thinking choices in new sessions without losing per-model defaults', async (t) => {
    const home = await temporaryDirectory(t);
    const upstream = createRPCServer();
    t.after(() => upstream.close());
    const requests: { reasoning_effort: string }[] = [];
    upstream.app.post('/v1/chat/completions', async (c) => {
      requests.push(await c.req.json());
      return c.body(
        sse([
          completion({ role: 'assistant', content: 'Selection received.' }),
          completion({}, 'stop'),
        ]),
        200,
        { 'Content-Type': 'text/event-stream' },
      );
    });
    const http = await upstream.start();
    const address = http.address();
    assert.ok(address && typeof address !== 'string');
    const models = testModels();
    const provider = models.providers.deepseek;
    assert.ok(provider?.models[0]);
    provider.models[0].thinkingLevelMap = { Deep: 'high', Extreme: 'max' };
    provider.baseUrl = `http://127.0.0.1:${address.port}/v1`;
    provider.models.push({ ...provider.models[0], id: 'second', name: 'Second Model' });
    const config = {
      ...exampleConfig,
      defaultThinkingLevel: 'Deep',
      modelThinkingLevels: {
        'deepseek/deepseek-flash': 'Extreme',
        'deepseek/second': 'Extreme',
      },
    };
    await writeSettings(home, config, models);
    const configFile = path.join(home, '.config/sparrow/config.json');
    const originalConfig = await readFile(configFile, 'utf8');
    const core = await startCore(t, home, home);
    const initial = await core.call('agent.initialize', {
      protocolVersion: PROTOCOL_VERSION,
      resume: false,
    });
    assert.equal(initial.thinkingLevel, 'Extreme');
    assert.equal((await core.call('thinking.cycle')).thinkingLevel, 'Deep');

    let previous = initial;
    for (let attempt = 0; attempt < 2; attempt++) {
      const fresh = await core.call('session.new');
      assert.notEqual(fresh.sessionId, previous.sessionId);
      assert.equal(fresh.modelName, initial.modelName);
      assert.equal(fresh.thinkingLevel, 'Deep');
      assert.deepEqual(fresh.items, []);
      previous = fresh;
    }
    await core.call('agent.prompt', { text: 'Check the inherited thinking choice' });
    const completed = await waitForState(core.call, (state) => !state.busy);
    assert.equal(completed.error, null);
    assert.equal(requests[0]?.reasoning_effort, 'high');

    assert.equal((await core.call('session.new')).thinkingLevel, 'Deep');
    const switched = await core.call('model.cycle');
    assert.equal(switched.modelName, 'Second Model');
    assert.equal(switched.thinkingLevel, 'Extreme');
    assert.equal((await core.call('session.new')).thinkingLevel, 'Extreme');
    const resumed = await core.call('session.resume', { id: completed.sessionId });
    assert.equal(resumed.thinkingLevel, 'Deep');
    assert.equal(resumed.modelName, initial.modelName);
    assert.equal(await readFile(configFile, 'utf8'), originalConfig);
  });
  it('loads real global and project AGENTS into the first model request through initialization', async (t) => {
    const home = await temporaryDirectory(t);
    const cwd = path.join(home, 'project');
    await mkdir(cwd);
    const upstream = createRPCServer();
    t.after(() => upstream.close());
    const requests: { messages: { role: string; content: string }[] }[] = [];
    upstream.app.post('/v1/chat/completions', async (c) => {
      requests.push(await c.req.json());
      return c.body(
        sse([
          completion({ role: 'assistant', content: 'Instructions received.' }),
          completion({}, 'stop'),
        ]),
        200,
        { 'Content-Type': 'text/event-stream' },
      );
    });
    const http = await upstream.start();
    const address = http.address();
    assert.ok(address && typeof address !== 'string');
    const models = testModels();
    assert.ok(models.providers.deepseek);
    models.providers.deepseek.baseUrl = `http://127.0.0.1:${address.port}/v1`;
    await writeSettings(home, exampleConfig, models);
    await writeFile(path.join(home, '.config/sparrow/AGENTS.md'), 'Unique global AGENTS policy');
    await writeFile(path.join(cwd, 'AGENTS.md'), 'Unique project AGENTS policy');

    const core = await startCore(t, home, cwd);
    await core.call('agent.initialize', { protocolVersion: PROTOCOL_VERSION, resume: false });
    await core.call('agent.prompt', { text: 'Check the loaded instructions' });
    const first = await waitForState(core.call, (state) => !state.busy);
    assert.equal(first.error, null);
    assert.equal(requests.length, 1);
    const system = requests[0]?.messages.find((message) => message.role === 'system');
    assert.ok(system);
    assert.ok(
      system.content.includes(`Instructions from ${path.join(home, '.config/sparrow/AGENTS.md')}:`),
    );
    assert.ok(system.content.includes(`Instructions from ${path.join(cwd, 'AGENTS.md')}:`));
    assert.match(system.content, /Unique global AGENTS policy[\s\S]*Unique project AGENTS policy/);

    await core.call('agent.prompt', { text: 'Continue' });
    const second = await waitForState(core.call, (state) => !state.busy);
    assert.equal(second.error, null);
    assert.equal(requests.length, 2);
    const nextSystem = requests[1]?.messages.find((message) => message.role === 'system');
    assert.ok(nextSystem);
    assert.doesNotMatch(nextSystem.content, /Unique (global|project) AGENTS policy/);
  });

  it('validates protocol/configuration and cancels a running bash process', async (t) => {
    const root = await temporaryDirectory(t);
    const core = await startCore(t, root, root);
    await assert.rejects(core.call('agent.prompt', { text: 'before init' }), /Initialize/);
    await assert.rejects(
      core.call('agent.initialize', { protocolVersion: PROTOCOL_VERSION + 1 }),
      /Invalid input/,
    );
    const upstream = createRPCServer();
    t.after(() => upstream.close());
    upstream.app.post('/v1/chat/completions', (c) =>
      c.body(
        sse([
          completion({
            role: 'assistant',
            tool_calls: [
              {
                index: 0,
                id: 'slow',
                type: 'function',
                function: {
                  name: 'bash',
                  arguments: JSON.stringify({
                    command: 'printf started > running.txt; sleep 30 & wait',
                  }),
                },
              },
            ],
          }),
          completion({}, 'tool_calls'),
        ]),
        200,
        { 'Content-Type': 'text/event-stream' },
      ),
    );
    const http = await upstream.start();
    const address = http.address();
    assert.ok(address && typeof address !== 'string');
    const models = testModels();
    assert.ok(models.providers.deepseek);
    models.providers.deepseek.baseUrl = `http://127.0.0.1:${address.port}/v1`;
    await writeSettings(root, exampleConfig, models);
    await assert.rejects(
      core.call('agent.initialize', { protocolVersion: PROTOCOL_VERSION, config: exampleConfig }),
      /Unrecognized key/,
    );
    await core.call('agent.initialize', { protocolVersion: PROTOCOL_VERSION, resume: false });
    await core.call('agent.prompt', { text: 'slow command' });
    await waitForState(core.call, (state) => state.items.some((item) => item.kind === 'toolCall'));
    // Tool intent is published before permission checks and process startup complete.
    let started = false;
    for (let attempt = 0; !started && attempt < 200; attempt++) {
      started = await readFile(path.join(root, 'running.txt'), 'utf8').then(
        (content) => content === 'started',
        (error: NodeJS.ErrnoException) => {
          if (error.code === 'ENOENT') return false;
          throw error;
        },
      );
      if (!started) await setTimeout(5);
    }
    assert.equal(started, true, 'Bash must start before testing process cancellation');
    await assert.rejects(core.call('session.new'), /active operation/);
    const cancelled = await core.call('agent.cancel');
    assert.equal(cancelled.busy, false);
    assert.match(JSON.stringify(cancelled.items), /Command aborted/);
  });

  it('confirms permission requests through RPC and drops session grants on replacement', async (t) => {
    const root = await temporaryDirectory(t);
    const upstream = createRPCServer();
    t.after(() => upstream.close());
    let requests = 0;
    upstream.app.post('/v1/chat/completions', (c) =>
      c.body(
        sse([
          completion(
            requests++ % 2 === 0
              ? {
                  role: 'assistant',
                  tool_calls: [
                    {
                      index: 0,
                      id: 'write',
                      type: 'function',
                      function: {
                        name: 'write',
                        arguments: JSON.stringify({ path: 'approved.txt', content: 'approved' }),
                      },
                    },
                  ],
                }
              : { role: 'assistant', content: 'done' },
          ),
          completion({}, requests % 2 === 1 ? 'tool_calls' : 'stop'),
        ]),
        200,
        { 'Content-Type': 'text/event-stream' },
      ),
    );
    const http = await upstream.start();
    const address = http.address();
    assert.ok(address && typeof address !== 'string');
    const models = testModels();
    assert.ok(models.providers.deepseek);
    models.providers.deepseek.baseUrl = `http://127.0.0.1:${address.port}/v1`;
    await writeSettings(root, { ...exampleConfig, permission: { '*': 'ask' } }, models);
    const core = await startCore(t, root, root);
    await core.call('agent.initialize', { protocolVersion: PROTOCOL_VERSION });
    await core.call('agent.prompt', { text: 'write' });
    const waiting = await waitForState(core.call, (state) => state.permissionRequest != null);
    assert.ok(waiting.permissionRequest);
    await assert.rejects(readFile(path.join(root, 'approved.txt')), { code: 'ENOENT' });
    await assert.rejects(
      core.call('permission.respond', { id: waiting.permissionRequest.id, decision: 'allow' }),
      /Invalid params/,
    );
    await assert.rejects(
      core.call('permission.respond', {
        id: '00000000-0000-4000-8000-000000000000',
        decision: 'allow_once',
      }),
      /no longer pending/,
    );
    for (const response of [
      { decision: 'deny', reason: '' },
      { decision: 'deny', reason: '   ' },
      { decision: 'deny', reason: 'x'.repeat(4001) },
      { decision: 'deny', reason: null },
      { decision: 'allow_once', reason: 'approval cannot have a reason' },
      { decision: 'allow_session', reason: 'approval cannot have a reason' },
    ])
      await assert.rejects(
        core.call('permission.respond', { id: waiting.permissionRequest.id, ...response }),
        /Invalid params/,
      );
    assert.equal(
      (await core.call('agent.state')).permissionRequest?.id,
      waiting.permissionRequest.id,
    );
    await assert.rejects(readFile(path.join(root, 'approved.txt')), { code: 'ENOENT' });
    await core.call('permission.respond', {
      id: waiting.permissionRequest.id,
      decision: 'allow_session',
    });
    await waitForState(core.call, (state) => !state.busy);
    assert.equal(await readFile(path.join(root, 'approved.txt'), 'utf8'), 'approved');
    await core.call('agent.prompt', { text: 'same again' });
    await waitForState(core.call, (state) => !state.busy);
    await core.call('session.new');
    await core.call('agent.prompt', { text: 'same in new session' });
    const next = await waitForState(core.call, (state) => state.permissionRequest != null);
    assert.ok(next.permissionRequest);
    assert.notEqual(next.permissionRequest.id, waiting.permissionRequest.id);
    await core.call('permission.respond', {
      id: next.permissionRequest.id,
      decision: 'deny',
      reason: '  Do not overwrite the approved file  ',
    });
    const denied = await waitForState(core.call, (state) => !state.busy);
    assert.match(
      JSON.stringify(denied.items),
      /Permission denied by user: Do not overwrite the approved file/,
    );
  });
});
