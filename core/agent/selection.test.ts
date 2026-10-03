import assert from 'node:assert/strict';
import { it } from 'node:test';
import { setImmediate } from 'node:timers/promises';
import { AssistantMessageEventStream } from '@earendil-works/pi-ai/utils/event-stream';
import { streamModel } from '../models/provider';
import { agentOptions as options, waitIdle } from '../testing/agent';
import {
  assistant,
  exampleDeepseekConfig,
  MemoryStore,
  responseStream,
  testDeepseekModels,
  testModels,
} from '../testing/support';
import { Agent } from './agent';

it('shows selections immediately but freezes model and reasoning through all active tool rounds', async () => {
  const models = testDeepseekModels();
  const provider = models.providers.custom;
  assert.ok(provider);
  const model = provider.models[0];
  assert.ok(model);
  provider.models.push({ ...model, id: 'second', name: 'Second Model' });
  const pending = new AssistantMessageEventStream();
  const seen: { model: string; thinking: string }[] = [];
  const store = new MemoryStore();
  const agent = await Agent.create(
    options({
      config: exampleDeepseekConfig,
      models,
      store,
      stream: (connection) => {
        seen.push({ model: connection.model.id, thinking: connection.thinkingLevel });
        return seen.length === 1
          ? pending
          : responseStream(assistant([{ type: 'text', text: '# New response' }]));
      },
    }),
  );
  agent.prompt('first');
  while (seen.length === 0) await setImmediate();
  agent.cycleModel();
  agent.cycleThinking();
  assert.equal(agent.state().modelName, 'Second Model');
  assert.equal(agent.state().thinkingLevel, 'Extreme');
  pending.push({
    type: 'done',
    reason: 'toolUse',
    message: assistant(
      [{ type: 'toolCall', id: 'old-tool', name: 'unknown', arguments: {} }],
      'toolUse',
    ),
  });
  await waitIdle(agent);
  assert.deepEqual(seen, [
    { model: 'deepseek-flash', thinking: 'high' },
    { model: 'deepseek-flash', thinking: 'high' },
  ]);
  agent.prompt('second');
  await waitIdle(agent);
  assert.deepEqual(seen[2], { model: 'second', thinking: 'max' });
  assert.equal(store.session?.model, 'second');
  assert.equal(store.session?.thinkingLevel, 'Extreme');
});
it('defers a missing credential to the request instead of blocking the selection', async () => {
  const models = testModels();
  const other = testDeepseekModels().providers.custom;
  assert.ok(other);
  models.providers.custom = { ...other, apiKey: '$SPARROW_MISSING_SELECTION_KEY' };
  const agent = await Agent.create(options({ models, stream: streamModel }));
  agent.cycleModel();
  assert.equal(agent.state().modelName, 'deepseek-flash');

  agent.prompt('Hi');
  await waitIdle(agent);
  assert.match(agent.state().error ?? '', /Missing API key environment variable/);
  assert.equal(agent.state().modelName, 'deepseek-flash');
});
