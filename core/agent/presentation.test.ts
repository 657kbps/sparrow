import assert from 'node:assert/strict';
import { it } from 'node:test';
import type { ToolCall, ToolResultMessage } from '@earendil-works/pi-ai';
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

it('projects compact tool commands without modifying provider arguments or results', () => {
  for (const [name, input, command] of [
    ['read', { path: 'config/settings.json', offset: 5, limit: 10 }, 'config/settings.json'],
    ['write', { path: 'config/settings.json', content: 'PRIVATE' }, 'config/settings.json'],
    [
      'edit',
      { path: 'config/settings.json', edits: [{ oldText: 'PRIVATE OLD', newText: 'PRIVATE NEW' }] },
      'config/settings.json',
    ],
    ['mcp', { search: 'read file', limit: 5 }, 'search::read file'],
    ['mcp', { describe: 'filesystem:read_file' }, 'describe::filesystem:read_file'],
    [
      'mcp',
      { tool: 'filesystem:read_file', args: { path: '/PRIVATE' } },
      'tool::filesystem:read_file',
    ],
  ] as [string, ToolCall['arguments'], string][]) {
    const call = assistant([{ type: 'toolCall', name, id: 'reused', arguments: input }], 'toolUse');
    const original = structuredClone(call);
    const [item] = conversationItems([call, { ...result('RESULT'), toolName: name }]);
    assert.equal(item?.toolName, name);
    assert.equal(item?.command, command);
    assert.equal(item?.text, `${name}\n${command}\nRESULT`);
    assert.equal(item?.output, 'RESULT');
    assert.deepEqual(call, original);
  }
});
