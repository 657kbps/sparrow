import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { it } from 'node:test';
import type { ToolResultMessage } from '@earendil-works/pi-ai';
import { assistant } from '../testing/support';
import { recoverInterruptedTools, recoverSession } from './recovery';
import type { Session } from './schema';
import { validateProjection } from './schema';

const call = () =>
  assistant(
    [{ type: 'toolCall', id: 'reused', name: 'bash', arguments: { command: 'pwd' } }],
    'toolUse',
  );
const result = (): ToolResultMessage => ({
  role: 'toolResult',
  toolCallId: 'reused',
  toolName: 'bash',
  content: [{ type: 'text', text: 'existing' }],
  isError: false,
  timestamp: 1,
});

it('inserts missing results after existing results and before the next user message', () => {
  const response = call();
  response.content.push({ type: 'toolCall', id: 'missing', name: 'bash', arguments: {} });
  const existing = result();
  const user = { role: 'user' as const, content: 'continue', timestamp: 2 };
  const messages: Session['messages'] = [response, existing, user];
  assert.deepEqual(recoverInterruptedTools(messages), [2]);
  assert.equal(messages[1], existing);
  assert.equal(messages[3], user);
  assert.match(JSON.stringify(messages[2]), /Execution interrupted/);
  assert.deepEqual(recoverInterruptedTools(messages), []);
});

it('recovers each interrupted occurrence even when another round reused its call ID', () => {
  for (const messages of [
    [call(), result(), call()],
    [call(), { role: 'user' as const, content: 'continue', timestamp: 2 }, call(), result()],
  ]) {
    const existing = messages.find((message) => message.role === 'toolResult');
    recoverInterruptedTools(messages);
    const results = messages.filter((message) => message.role === 'toolResult');
    assert.equal(results.length, 2);
    assert.equal(results.filter((message) => message.isError).length, 1);
    assert.ok(results.includes(existing as ToolResultMessage));
    const length = messages.length;
    assert.deepEqual(recoverInterruptedTools(messages), []);
    assert.equal(messages.length, length);
  }
});

it('counts results per occurrence rather than treating duplicate calls as already complete', () => {
  const response = call();
  response.content.push({ type: 'toolCall', id: 'reused', name: 'bash', arguments: {} });
  const messages = [response, result()];
  assert.deepEqual(recoverInterruptedTools(messages), [2]);
  assert.equal(messages.length, 3);
  assert.deepEqual(recoverInterruptedTools(messages), []);
});

it('keeps compaction and omitted-response indices aligned after recovering earlier calls', () => {
  const kept = { role: 'user' as const, content: 'current', timestamp: 2 };
  const omitted = assistant([], 'error');
  const session: Session = {
    version: 1,
    id: randomUUID(),
    cwd: '/test',
    provider: 'openai',
    model: 'test',
    thinkingLevel: 'off',
    messages: [call(), call(), kept, omitted],
    compaction: { summary: 'Previous work', firstKeptIndex: 2, timestamp: 3, tokensBefore: 100 },
    omittedResponses: [3],
    compactionNotices: [
      {
        messageIndex: 2,
        status: 'compacted',
        text: 'Context compacted',
        startedAt: 1,
        finishedAt: 2,
      },
      { messageIndex: 4, status: 'compacting', text: 'Compacting context', startedAt: 3 },
    ],
  };

  recoverSession(session);
  assert.equal(session.compaction?.firstKeptIndex, 4);
  assert.deepEqual(session.omittedResponses, [5]);
  assert.deepEqual(
    session.compactionNotices?.map((notice) => notice.messageIndex),
    [4, 6],
  );
  assert.equal(session.compactionNotices?.[0]?.status, 'compacted');
  assert.equal(session.compactionNotices?.[1]?.status, 'compactionError');
  assert.equal(session.compactionNotices?.[1]?.text, 'Context compaction interrupted');
  assert.ok(session.compactionNotices?.[1]?.finishedAt);
  assert.equal(session.messages[4], kept);
  assert.equal(session.messages[5], omitted);
  assert.doesNotThrow(() => validateProjection(session));
  const snapshot = structuredClone(session);
  recoverSession(session);
  assert.deepEqual(session, snapshot);
});
