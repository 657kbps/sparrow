import assert from 'node:assert/strict';
import { it } from 'node:test';
import type { Message, ToolResultMessage } from '@earendil-works/pi-ai';
import type { Session } from '../sessions/schema';
import { assistant } from '../testing/support';
import { projectedMessages, reportedContextTokens } from './context';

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

function sessionWith(messages: Message[]): Session {
  return {
    version: 1,
    id: 'test-session',
    cwd: '/test',
    provider: 'deepseek',
    model: 'deepseek-flash',
    thinkingLevel: 'off',
    messages,
  };
}

function toolResponse(reason: 'toolUse' | 'error' | 'aborted' | 'length') {
  return assistant(
    [{ type: 'toolCall', id: 'reused', name: 'bash', arguments: { command: 'pwd' } }],
    reason,
  );
}

function toolResult(): ToolResultMessage {
  return {
    role: 'toolResult',
    toolCallId: 'reused',
    toolName: 'bash',
    content: [{ type: 'text', text: 'result' }],
    isError: false,
    timestamp: 1,
  };
}

for (const reason of ['error', 'aborted'] as const) {
  it(`excludes ${reason} responses and their adjacent results without changing raw history`, () => {
    const completed = toolResponse('toolUse');
    const existing = toolResult();
    const failed = toolResponse(reason);
    const interrupted = { ...toolResult(), isError: true };
    const user: Message = { role: 'user', content: 'continue', timestamp: 2 };
    const next = toolResponse('toolUse');
    const nextResult = toolResult();
    const session = sessionWith([completed, existing, failed, interrupted, user, next, nextResult]);
    const snapshot = structuredClone(session);
    assert.deepEqual(projectedMessages(session), [completed, existing, user, next, nextResult]);
    assert.deepEqual(session, snapshot);
  });
}

for (const reason of ['error', 'aborted'] as const) {
  it(`excludes empty, text and signed thinking ${reason} responses before replay`, () => {
    const completed = assistant([
      { type: 'thinking', thinking: 'Complete reasoning', thinkingSignature: 'valid-signature' },
      { type: 'text', text: 'Complete answer', textSignature: 'valid-text-signature' },
    ]);
    const failed = [
      assistant([], reason),
      assistant(
        [{ type: 'text', text: 'Partial answer', textSignature: 'partial-text-signature' }],
        reason,
      ),
      assistant(
        [{ type: 'thinking', thinking: '', thinkingSignature: 'partial-encrypted-reasoning' }],
        reason,
      ),
      assistant(
        [
          {
            type: 'thinking',
            thinking: 'Partial reasoning',
            redacted: true,
            thinkingSignature: 'partial-redacted-reasoning',
          },
        ],
        reason,
      ),
      assistant(
        [
          {
            type: 'thinking',
            thinking: 'Partial reasoning',
            thinkingSignature: 'partial-signature',
          },
          { type: 'text', text: 'Partial answer' },
        ],
        reason,
      ),
    ];
    const user: Message = { role: 'user', content: 'Continue', timestamp: 2 };
    const session = sessionWith([completed, ...failed, user]);
    const snapshot = structuredClone(session);
    assert.deepEqual(projectedMessages(session), [completed, user]);
    assert.deepEqual(session, snapshot);
  });
}

it('excludes explicitly omitted responses and their results after the compaction boundary', () => {
  const omitted = toolResponse('toolUse');
  const kept: Message = { role: 'user', content: 'continue', timestamp: 2 };
  const session = sessionWith([toolResponse('toolUse'), toolResult(), omitted, toolResult(), kept]);
  session.compaction = {
    summary: 'Previous work',
    firstKeptIndex: 2,
    timestamp: 3,
    tokensBefore: 100,
  };
  session.omittedResponses = [2];
  const snapshot = structuredClone(session);
  assert.deepEqual(projectedMessages(session), [
    {
      role: 'user',
      content: 'Previous conversation summary (not a new request):\nPrevious work',
      timestamp: 3,
    },
    kept,
  ]);
  assert.deepEqual(session, snapshot);
});

it('preserves truncated responses and their interrupted results in model input', () => {
  const session = sessionWith([toolResponse('length'), { ...toolResult(), isError: true }]);
  assert.deepEqual(projectedMessages(session), session.messages);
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
