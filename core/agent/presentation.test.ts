import assert from 'node:assert/strict';
import { it } from 'node:test';
import type { ToolResultMessage } from '@earendil-works/pi-ai';
import { assistant } from '../testing/support';
import { conversationItems } from './presentation';

function result(text: string, isError = false): ToolResultMessage {
  return {
    role: 'toolResult',
    toolCallId: 'reused',
    toolName: 'bash',
    content: [{ type: 'text', text }],
    isError,
    timestamp: 20,
  };
}
it('groups tool results by occurrence, not by globally unique call IDs', () => {
  const call = () =>
    assistant(
      [{ type: 'toolCall', name: 'bash', id: 'reused', arguments: { command: 'date' } }],
      'toolUse',
    );
  const items = conversationItems([call(), result('first'), call(), result('second', true)]);
  assert.equal(items.length, 2);
  assert.equal(items[0]?.output, 'first');
  assert.equal(items[0]?.status, 'success');
  assert.equal(items[1]?.output, 'second');
  assert.equal(items[1]?.status, 'error');
  const running = conversationItems([call()], new Map([['reused', 10]]));
  assert.equal(running[0]?.status, 'running');
  assert.equal(running[0]?.startedAt, 10);
  assert.equal(conversationItems([call()])[0]?.status, 'pending');
  assert.equal(conversationItems([result('orphan')])[0]?.kind, 'toolResult');
});
