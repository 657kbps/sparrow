import assert from 'node:assert/strict';
import { it } from 'node:test';
import type { Message } from '@earendil-works/pi-ai';
import { assistant } from '../testing/support';
import { reportedContextTokens } from './context';

it('uses only the latest completed API usage, ignoring newer messages and failed responses', () => {
  const messages: Message[] = [{ role: 'user', content: 'long input'.repeat(1000), timestamp: 1 }];
  assert.equal(reportedContextTokens([]), 0);
  assert.equal(reportedContextTokens(messages), 0);
  messages.push(assistant([{ type: 'text', text: 'done' }]));
  assert.equal(reportedContextTokens(messages), 120);
  messages.push(
    { role: 'user', content: 'more input'.repeat(1000), timestamp: 2 },
    {
      role: 'toolResult',
      toolCallId: 'a',
      toolName: 'bash',
      content: [{ type: 'text', text: 'large result'.repeat(1000) }],
      isError: false,
      timestamp: 3,
    },
  );
  assert.equal(reportedContextTokens(messages), 120);
  for (const reason of ['error', 'aborted'] as const) {
    const failed = assistant([], reason);
    failed.usage.totalTokens = 1000;
    messages.push(failed);
    assert.equal(reportedContextTokens(messages), 120);
  }
  const missing = assistant([]);
  missing.usage = { ...missing.usage, input: 0, output: 0, totalTokens: 0 };
  messages.push(missing);
  assert.equal(reportedContextTokens(messages), 120);
  const completed = assistant([], 'length');
  completed.usage.totalTokens = 250;
  messages.push(completed);
  assert.equal(reportedContextTokens(messages), 250);
});

it('uses reported input, output and cache tokens when the API omits the total', () => {
  const response = assistant([]);
  response.usage = {
    ...response.usage,
    input: 200,
    output: 30,
    cacheRead: 40,
    cacheWrite: 50,
    totalTokens: 0,
  };
  assert.equal(reportedContextTokens([response]), 320);
});
