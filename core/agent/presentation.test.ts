import assert from 'node:assert/strict';
import { it } from 'node:test';
import type { Message, ToolCall, ToolResultMessage } from '@earendil-works/pi-ai';
import type { CompactionNotice } from '../sessions/schema';
import { assistant } from '../testing/support';
import { ConversationProjection, conversationItems } from './presentation';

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

it('reuses projected prefix items and only rebuilds the streaming partial', () => {
  const projection = new ConversationProjection();
  const call = assistant(
    [{ type: 'toolCall', name: 'bash', id: 'c1', arguments: { command: 'date' } }],
    'toolUse',
  );
  const messages: Message[] = [call];
  const first = projection.project(messages);
  assert.equal(first[0]?.status, 'pending');

  const repeated = projection.project(messages);
  assert.notEqual(repeated, first);
  assert.equal(repeated[0], first[0]);

  const partial = assistant([{ type: 'text', text: 'streaming' }], 'toolUse');
  const streaming = projection.project(messages, new Map([['c1', 7]]), partial);
  assert.equal(streaming.length, 2);
  assert.equal(streaming[0], first[0]);
  assert.equal(streaming[0]?.status, 'running');
  assert.equal(streaming[0]?.startedAt, 7);
  assert.equal(streaming[1]?.text, 'streaming');

  messages.push({ ...result('out'), toolCallId: 'c1', timestamp: 8 });
  const completed = projection.project(messages);
  assert.equal(completed[0], first[0]);
  assert.equal(completed[0]?.output, 'out');
  assert.equal(completed[0]?.status, 'success');
  assert.equal(completed[0]?.finishedAt, 8);
});

it('clears running status when a tool finishes without producing a result', () => {
  const projection = new ConversationProjection();
  const call = assistant(
    [{ type: 'toolCall', name: 'bash', id: 'c1', arguments: { command: 'sleep 1' } }],
    'toolUse',
  );
  const messages: Message[] = [call];
  const pending = projection.project(messages);
  assert.equal(pending[0]?.status, 'pending');
  const running = projection.project(messages, new Map([['c1', 5]]));
  assert.equal(running[0], pending[0]);
  assert.equal(running[0]?.status, 'running');
  assert.equal(running[0]?.startedAt, 5);
  const idle = projection.project(messages);
  assert.equal(idle[0], pending[0]);
  assert.equal(idle[0]?.status, 'pending');
  assert.equal(idle[0]?.startedAt, undefined);
});

it('keeps compaction notices at raw message boundaries without rebuilding cached items', () => {
  const projection = new ConversationProjection();
  const call = assistant(
    [{ type: 'toolCall', name: 'bash', id: 'reused', arguments: { command: 'date' } }],
    'toolUse',
  );
  const messages: Message[] = [call, result('done')];
  const notice: CompactionNotice = {
    messageIndex: 2,
    status: 'compacting',
    text: 'Compacting context',
    startedAt: 30,
  };
  const initial = projection.project(messages);
  const running = projection.project(messages, new Map(), null, [notice]);
  assert.equal(running[0], initial[0]);
  assert.equal(running[1]?.status, 'compacting');
  notice.status = 'compacted';
  notice.text = 'Context compacted';
  notice.finishedAt = 40;
  messages.push({ role: 'user', content: 'next', timestamp: 50 });
  const partial = assistant([{ type: 'text', text: 'streaming' }]);
  const completed = projection.project(messages, new Map(), partial, [notice]);
  assert.equal(completed[0], initial[0]);
  assert.deepEqual(
    completed.map((item) => item.text),
    ['bash\ndate\ndone', 'Context compacted', 'next', 'streaming'],
  );
  assert.equal(completed[1]?.finishedAt, 40);

  // Recovery or a transcript replacement invalidates the prefix and its offsets together.
  messages[0] = assistant([
    { type: 'text', text: 'first' },
    { type: 'text', text: 'second' },
  ]);
  const rebuilt = projection.project(messages, new Map(), null, [notice]);
  assert.deepEqual(
    rebuilt.map((item) => item.text),
    ['first', 'second', 'done', 'Context compacted', 'next'],
  );
});
