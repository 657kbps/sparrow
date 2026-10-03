import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { it } from 'node:test';
import type { Session } from './schema';
import { sessionSchema, validateProjection } from './schema';

function session(): Session {
  return {
    version: 1,
    id: randomUUID(),
    cwd: '/test',
    provider: 'test',
    model: 'test',
    thinkingLevel: 'off',
    messages: [{ role: 'user', content: 'hello', timestamp: 1 }],
  };
}

it('round-trips compaction notices while accepting snapshots without them', () => {
  const original = session();
  assert.deepEqual(sessionSchema.parse(original), original);
  original.compactionNotices = [
    {
      messageIndex: 1,
      status: 'compacted',
      text: 'Context compacted',
      startedAt: 2,
      finishedAt: 3,
    },
    {
      messageIndex: 1,
      status: 'compactionError',
      text: 'Context compaction cancelled',
      startedAt: 4,
      finishedAt: 5,
    },
  ];
  assert.deepEqual(sessionSchema.parse(JSON.parse(JSON.stringify(original))), original);
  assert.doesNotThrow(() => validateProjection(original));
});

it('rejects out-of-bounds or unordered compaction notice positions', () => {
  const original = session();
  original.compactionNotices = [
    { messageIndex: 2, status: 'compacted', text: 'Context compacted', startedAt: 2 },
  ];
  assert.throws(() => validateProjection(original), /Invalid compaction notice index/);
  const notice = original.compactionNotices[0];
  assert.ok(notice);
  notice.messageIndex = 1;
  original.compactionNotices.push({ ...notice, messageIndex: 0 });
  assert.throws(() => validateProjection(original), /Invalid compaction notice index/);
});
