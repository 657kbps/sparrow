import assert from 'node:assert/strict';
import { it } from 'node:test';
import { setImmediate } from 'node:timers/promises';
import { agentOptions, waitIdle } from '../testing/agent';
import { assistant, responseStream } from '../testing/support';
import { ToolRegistry } from '../tools/registry';
import { Agent } from './agent';
import { completedToolCalls } from './run';

it('only releases complete tool calls from successful model responses', () => {
  const call = {
    type: 'toolCall' as const,
    id: 'one',
    name: 'bash',
    arguments: { command: 'pwd' },
  };
  assert.deepEqual(completedToolCalls(assistant([call], 'toolUse')), [call]);
  assert.deepEqual(completedToolCalls(assistant([{ type: 'text', text: 'done' }])), []);
  for (const reason of ['error', 'aborted', 'length'] as const) {
    assert.throws(() => completedToolCalls(assistant([call], reason)));
  }
  assert.throws(() => completedToolCalls(assistant([], 'length')), /output token limit/);
});

it('continues tools beyond the former turn limit until the model finishes', async () => {
  let calls = 0;
  const agent = await Agent.create(
    agentOptions({
      tools: new ToolRegistry([]),
      stream: () =>
        responseStream(
          ++calls <= 25
            ? assistant(
                [{ type: 'toolCall', id: `call-${calls}`, name: 'unknown', arguments: {} }],
                'toolUse',
              )
            : assistant([{ type: 'text', text: 'done' }]),
        ),
    }),
  );
  agent.prompt('loop');
  await waitIdle(agent);
  assert.equal(calls, 26);
  assert.equal(agent.state().error, null);
});
it('keeps unlimited immediate tool rounds cancellable', { timeout: 5000 }, async () => {
  let calls = 0;
  const agent = await Agent.create(
    agentOptions({
      tools: new ToolRegistry([]),
      stream: () =>
        responseStream(
          assistant(
            [{ type: 'toolCall', id: `call-${++calls}`, name: 'unknown', arguments: {} }],
            'toolUse',
          ),
        ),
    }),
  );
  agent.prompt('Continue until cancelled');
  while (calls < 30) await setImmediate();
  await agent.cancel();
  assert.equal(agent.state().busy, false);
  assert.match(agent.state().error ?? '', /cancelled/i);
});
