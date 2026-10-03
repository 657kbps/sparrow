import assert from 'node:assert/strict';
import { mkdir, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { it } from 'node:test';
import { setImmediate } from 'node:timers/promises';
import type { Context } from '@earendil-works/pi-ai';
import { requestApiKey } from '../models/provider';
import { agentOptions, waitIdle } from '../testing/agent';
import {
  assistant,
  MemoryStore,
  responseStream,
  temporaryDirectory,
  testDeepseekModels,
  testModels,
} from '../testing/support';
import { Agent } from './agent';
import { loadInstructions } from './instructions';

it('loads global then project AGENTS, skips missing files and surfaces read errors', async (t) => {
  const home = await temporaryDirectory(t);
  const project = path.join(home, 'project');
  await mkdir(project);
  await mkdir(path.join(home, '.config/sparrow'), { recursive: true });
  assert.equal(await loadInstructions(home, project), '');
  await writeFile(path.join(home, '.config/sparrow/AGENTS.md'), 'Global policy');
  await writeFile(path.join(project, 'AGENTS.md'), 'Project policy');
  const text = await loadInstructions(home, project);
  assert.match(text, /Global policy[\s\S]*Project policy/);
  const invalid = path.join(home, 'invalid');
  await mkdir(path.join(invalid, 'AGENTS.md'), { recursive: true });
  await assert.rejects(loadInstructions(home, invalid), /Cannot read instructions/);
});
it('sends instructions only on the first model round, including tools, new sessions and resume', async () => {
  const store = new MemoryStore();
  const contexts: Context[] = [];
  const create = (resume = false) =>
    Agent.create(
      agentOptions({
        store,
        resume,
        instructions: 'Unique project policy',
        stream: (_connection, context) => {
          contexts.push(structuredClone(context));
          return responseStream(
            contexts.length === 1
              ? assistant(
                  [{ type: 'toolCall', id: 'unknown', name: 'unknown', arguments: {} }],
                  'toolUse',
                )
              : assistant([{ type: 'text', text: 'done' }]),
          );
        },
      }),
    );
  const agent = await create();
  agent.prompt('First');
  await waitIdle(agent);
  agent.prompt('Second');
  await waitIdle(agent);
  const resumed = await create(true);
  resumed.prompt('Third');
  await waitIdle(resumed);
  const fresh = await create();
  fresh.prompt('Fresh');
  await waitIdle(fresh);
  assert.match(contexts[0]?.systemPrompt ?? '', /Unique project policy/);
  for (const context of contexts.slice(1, 4))
    assert.doesNotMatch(context.systemPrompt ?? '', /Unique project policy/);
  assert.match(contexts[4]?.systemPrompt ?? '', /Unique project policy/);
});
for (const apiKey of ['$SPARROW_MISSING_INSTRUCTIONS_KEY', '']) {
  for (const resume of [false, true]) {
    it(`preserves first instructions after ${apiKey === '' ? 'an empty' : 'a missing'} credential, then ${resume ? 'resume' : 'model switch'}`, async () => {
      const models = testModels();
      const provider = models.providers.openai;
      const other = testDeepseekModels().providers.custom;
      assert.ok(provider);
      assert.ok(other);
      provider.apiKey = apiKey;
      models.providers.custom = other;
      const store = new MemoryStore();
      const contexts: Context[] = [];
      const options = agentOptions({
        models,
        store,
        instructions: 'Unique project policy',
        stream: (connection, context) => {
          requestApiKey(connection);
          contexts.push(structuredClone(context));
          return responseStream(assistant([{ type: 'text', text: 'done' }]));
        },
      });
      let agent = await Agent.create(options);
      agent.prompt('First');
      await waitIdle(agent);
      assert.match(agent.state().error ?? '', /Missing API key|API key cannot be empty/);
      assert.equal(contexts.length, 0);
      assert.equal(store.session?.instructionsSent, false);
      assert.ok(store.snapshots.every((snapshot) => snapshot.instructionsSent === false));

      if (resume) {
        provider.apiKey = 'test-key';
        agent = await Agent.create({ ...options, resume: true });
      } else {
        agent.cycleModel();
      }
      agent.prompt('Retry');
      await waitIdle(agent);
      assert.equal(agent.state().error, null);
      assert.match(contexts[0]?.systemPrompt ?? '', /Unique project policy/);
      assert.equal(store.session?.instructionsSent, true);

      agent.prompt('Next');
      await waitIdle(agent);
      assert.doesNotMatch(contexts[1]?.systemPrompt ?? '', /Unique project policy/);
    });
  }
}

it('does not resend first instructions after an upstream request failure', async () => {
  const store = new MemoryStore();
  const contexts: Context[] = [];
  const agent = await Agent.create(
    agentOptions({
      store,
      instructions: 'Unique project policy',
      stream: (_connection, context) => {
        contexts.push(structuredClone(context));
        return responseStream(
          contexts.length === 1
            ? { ...assistant([], 'error'), errorMessage: 'Upstream failure' }
            : assistant([{ type: 'text', text: 'done' }]),
        );
      },
    }),
  );
  agent.prompt('First');
  await waitIdle(agent);
  assert.equal(agent.state().error, 'Upstream failure');
  assert.equal(store.session?.instructionsSent, true);
  assert.match(contexts[0]?.systemPrompt ?? '', /Unique project policy/);

  agent.prompt('Retry');
  await waitIdle(agent);
  assert.equal(agent.state().error, null);
  assert.doesNotMatch(contexts[1]?.systemPrompt ?? '', /Unique project policy/);
});

it('does not persist a new session for initialization, selection, listing or empty cancellation', async () => {
  const store = new MemoryStore();
  const agent = await Agent.create(agentOptions({ store }));
  agent.cycleModel();
  agent.cycleThinking();
  await agent.listSessions();
  await agent.cancel();
  assert.equal(store.snapshots.length, 0);
  agent.prompt('First real message');
  while (!store.session) await setImmediate();
  assert.equal(store.session.messages[0]?.role, 'user');
  await waitIdle(agent);
  assert.equal(store.session.id, agent.state().sessionId);
});
