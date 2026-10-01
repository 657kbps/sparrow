import assert from 'node:assert/strict';
import { mkdir, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { it } from 'node:test';
import { setImmediate } from 'node:timers/promises';
import type { Context } from '@earendil-works/pi-ai';
import { agentOptions, waitIdle } from '../testing/agent';
import { assistant, MemoryStore, responseStream, temporaryDirectory } from '../testing/support';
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
