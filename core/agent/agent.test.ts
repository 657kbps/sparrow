import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import type { Context } from '@earendil-works/pi-ai';
import { agentOptions as options, waitIdle } from '../testing/agent';
import {
  assistant,
  exampleConfig,
  MemoryStore,
  responseStream,
  testModels,
} from '../testing/support';
import { bashDeclaration } from '../tools/bash';
import { ToolRegistry } from '../tools/registry';
import { Agent } from './agent';

describe('agent loop', { timeout: 5000 }, () => {
  it('runs tools sequentially, feeds results back and saves intentions before execution', async () => {
    const store = new MemoryStore();
    const contexts: Context[] = [];
    const executed: string[] = [];
    const tools = new ToolRegistry([
      {
        declaration: bashDeclaration,
        async execute(id, _args) {
          assert.ok(
            store.session?.messages.some(
              (message) =>
                message.role === 'assistant' &&
                message.content.some((part) => part.type === 'toolCall' && part.id === id),
            ),
          );
          assert.equal(agent.state().contextTokens, 120);
          executed.push(id);
          return {
            role: 'toolResult',
            toolCallId: id,
            toolName: 'bash',
            isError: false,
            content: [{ type: 'text', text: 'ok' }],
            timestamp: 1,
          };
        },
      },
    ]);
    const agent = await Agent.create(
      options({
        store,
        tools,
        stream: (_connection, context) => {
          contexts.push(structuredClone(context));
          assert.equal(agent.state().contextTokens, contexts.length === 1 ? 0 : 120);
          return responseStream(
            contexts.length === 1
              ? assistant(
                  [
                    { type: 'thinking', thinking: 'inspect the project' },
                    { type: 'toolCall', id: 'a', name: 'bash', arguments: { command: 'pwd' } },
                    { type: 'toolCall', id: 'b', name: 'bash', arguments: { command: 'ls' } },
                  ],
                  'toolUse',
                )
              : assistant([{ type: 'text', text: 'done' }]),
          );
        },
      }),
    );
    agent.prompt('inspect this');
    assert.throws(() => agent.prompt('again'), /already running/);
    await waitIdle(agent);
    assert.deepEqual(executed, ['a', 'b']);
    assert.equal(
      contexts[1]?.messages.filter((message) => message.role === 'toolResult').length,
      2,
    );
    assert.deepEqual(
      agent.state().items.map((item) => item.kind),
      ['user', 'thinking', 'toolCall', 'toolCall', 'assistant'],
    );
    assert.equal(agent.state().error, null);
    assert.doesNotMatch(JSON.stringify(agent.state()), /test-key/);
    assert.doesNotMatch(JSON.stringify(store.session), /test-key/);
    assert.equal(agent.state().contextTokens, 120);
  });
  it('accepts equal model/output windows and resolves custom thinking names before generation', async () => {
    const store = new MemoryStore();
    let requested = false;
    const models = testModels();
    assert.ok(models.providers.deepseek?.models[0]);
    models.providers.deepseek.models[0].thinkingLevelMap = { Deep: 'high', Extreme: 'max' };
    const config = { ...exampleConfig, defaultThinkingLevel: 'Deep', modelThinkingLevels: {} };
    const agent = await Agent.create(
      options({
        config,
        models,
        store,
        stream: (connection, _context, request) => {
          requested = true;
          assert.equal(connection.model.contextWindow, 384000);
          assert.equal(connection.model.maxTokens, 384000);
          assert.equal(request.reasoning, 'high');
          return responseStream(assistant([{ type: 'text', text: 'done' }]));
        },
      }),
    );
    agent.prompt('Hi');
    await waitIdle(agent);
    assert.equal(requested, true);
    assert.equal(agent.state().error, null);
    assert.equal(agent.state().thinkingLevel, 'Deep');
    assert.equal(store.session?.thinkingLevel, 'Deep');
    const response = store.session?.messages.at(-1);
    assert.ok(response?.role === 'assistant');
    assert.equal(response.thinkingLevel, 'high');
    const resumed = await Agent.create(
      options({
        config: { ...config, defaultThinkingLevel: 'Extreme' },
        models,
        store,
        resume: true,
      }),
    );
    assert.equal(resumed.state().thinkingLevel, 'Deep');
  });

  it('normalizes an unavailable configured thinking level before the first request', async () => {
    const models = testModels();
    assert.ok(models.providers.deepseek?.models[0]);
    models.providers.deepseek.models[0].reasoning = false;
    const agent = await Agent.create(
      options({
        config: { ...exampleConfig, defaultThinkingLevel: 'high', modelThinkingLevels: {} },
        models,
      }),
    );
    assert.equal(agent.state().thinkingLevel, 'off');
    assert.equal(agent.configuration().defaultThinkingLevel, 'off');
  });

  it('starts with the configured per-model default and still cycles away from it', async () => {
    const models = testModels();
    assert.ok(models.providers.deepseek?.models[0]);
    models.providers.deepseek.models[0].thinkingLevelMap = { Deep: 'high', Extreme: 'max' };
    const agent = await Agent.create(
      options({
        config: {
          ...exampleConfig,
          defaultThinkingLevel: 'Deep',
          modelThinkingLevels: { 'deepseek/deepseek-flash': 'Extreme' },
        },
        models,
      }),
    );
    assert.equal(agent.state().thinkingLevel, 'Extreme');

    agent.cycleThinking();
    assert.equal(agent.state().thinkingLevel, 'Deep');
  });

  it('resumes past selections that configuration no longer offers', async () => {
    const store = new MemoryStore();
    const models = testModels();
    assert.ok(models.providers.deepseek?.models[0]);
    models.providers.deepseek.models[0].thinkingLevelMap = { Deep: 'high', Extreme: 'max' };
    const original = await Agent.create(
      options({
        config: { ...exampleConfig, defaultThinkingLevel: 'Deep', modelThinkingLevels: {} },
        models,
        store,
      }),
    );
    original.prompt('Hi');
    await waitIdle(original);
    assert.equal(store.session?.thinkingLevel, 'Deep');

    // A renamed thinking name keeps the model and takes the first level it still accepts.
    const renamed = structuredClone(models);
    const provider = renamed.providers.deepseek;
    assert.ok(provider);
    const model = provider.models[0];
    assert.ok(model);
    model.thinkingLevelMap = { Quick: 'low', Deepest: 'max' };
    const renamedThinking = await Agent.create(options({ models: renamed, store, resume: true }));
    assert.equal(renamedThinking.state().modelName, 'deepseek-flash');
    assert.equal(renamedThinking.state().thinkingLevel, 'Quick');
    assert.equal(store.session?.thinkingLevel, 'Quick');

    // A removed model falls back to the current configuration.
    assert.ok(store.session);
    store.session.model = 'removed';
    const missingModel = await Agent.create(options({ store, resume: true }));
    assert.equal(missingModel.state().modelName, 'deepseek-flash');
    assert.equal(missingModel.state().thinkingLevel, 'max');
    assert.equal(store.session?.provider, 'deepseek');
    assert.equal(store.session?.model, 'deepseek-flash');
    assert.equal(store.session?.thinkingLevel, 'max');
  });

  it('turns tool failures into results and allows the model to recover', async () => {
    let calls = 0;
    const tools = new ToolRegistry([
      {
        declaration: bashDeclaration,
        async execute() {
          throw new Error('tool failed');
        },
      },
    ]);
    const agent = await Agent.create(
      options({
        tools,
        stream: () =>
          responseStream(
            ++calls === 1
              ? assistant(
                  [
                    { type: 'toolCall', id: 'a', name: 'bash', arguments: { command: 'bad' } },
                    { type: 'toolCall', id: 'b', name: 'unknown', arguments: {} },
                  ],
                  'toolUse',
                )
              : assistant([{ type: 'text', text: 'recovered' }]),
          ),
      }),
    );
    agent.prompt('go');
    await waitIdle(agent);
    assert.equal(calls, 2);
    assert.match(
      agent.state().items.find((item) => item.kind === 'toolCall' && item.status === 'error')
        ?.text ?? '',
      /tool failed/,
    );
    assert.match(JSON.stringify(agent.state().items), /Unknown tool/);
  });
  it('refuses exhausted model context', async () => {
    const models = testModels();
    const model = models.providers.deepseek?.models[0];
    assert.ok(model);
    model.contextWindow = 10;
    model.maxTokens = 5;
    const full = await Agent.create(options({ models }));
    full.prompt('too much input');
    await waitIdle(full);
    assert.match(full.state().error ?? '', /Context window/);
  });
  it('does not execute incomplete calls on truncation or cancellation', async () => {
    let executed = 0;
    const store = new MemoryStore();
    const tools = new ToolRegistry([
      {
        declaration: bashDeclaration,
        async execute() {
          executed++;
          throw new Error('should not execute');
        },
      },
    ]);
    const agent = await Agent.create(
      options({
        store,
        tools,
        stream: () =>
          responseStream(
            assistant(
              [{ type: 'toolCall', id: 'a', name: 'bash', arguments: { command: 'echo unsafe' } }],
              'length',
            ),
          ),
      }),
    );
    agent.prompt('go');
    await waitIdle(agent);
    assert.equal(executed, 0);
    assert.match(agent.state().error ?? '', /truncated/);
    assert.equal(store.session?.messages.at(-1)?.role, 'toolResult');
  });
  it('starts fresh without reading or reusing old conversations when resume is false', async () => {
    const store = new MemoryStore();
    const previous = await Agent.create(options({ store }));
    previous.prompt('old conversation');
    await waitIdle(previous);
    const current = await Agent.create(options({ store }));
    assert.notEqual(current.state().sessionId, previous.state().sessionId);
    assert.deepEqual(current.state().items, []);
    assert.ok(previous.state().items.some((item) => item.text === 'old conversation'));
    assert.ok(
      store.snapshots.some(
        (session) => session.id === previous.state().sessionId && session.messages.length > 0,
      ),
    );
    const fresh = await Agent.create(
      options({
        store: {
          async list() {
            return [];
          },
          async load() {
            throw new Error('Saved history is unreadable');
          },
          async save() {},
        },
      }),
    );
    assert.deepEqual(fresh.state().items, []);
  });
  it('restores a saved session and fails cleanly on provider or persistence errors', async () => {
    const store = new MemoryStore();
    const first = await Agent.create(options({ store }));
    first.prompt('hello');
    await waitIdle(first);
    const resumed = await Agent.create(options({ store, resume: true }));
    assert.equal(resumed.state().sessionId, first.state().sessionId);
    assert.deepEqual(resumed.state().items, first.state().items);
    const failed = await Agent.create(
      options({
        stream: () => {
          throw new Error('provider unavailable');
        },
      }),
    );
    assert.throws(() => failed.prompt('  '), /empty/);
    failed.prompt('hello');
    await waitIdle(failed);
    assert.match(failed.state().error ?? '', /provider unavailable/);
    const diskFull = await Agent.create(
      options({
        store: {
          async list() {
            return [];
          },
          async load() {
            return null;
          },
          async save() {
            throw new Error('disk full');
          },
        },
      }),
    );
    diskFull.prompt('hello');
    await waitIdle(diskFull);
    assert.match(diskFull.state().error ?? '', /disk full/);
  });
});
