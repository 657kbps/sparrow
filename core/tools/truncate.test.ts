import assert from 'node:assert/strict';
import { test } from 'node:test';
import { truncateHead } from './truncate';

test('head truncation preserves fitting text, empty files and trailing newlines', () => {
  for (const content of ['', '\n', 'one\ntwo\n', '中文🙂']) {
    const result = truncateHead(content);
    assert.equal(result.truncated, false);
    assert.equal(result.content, content);
    assert.equal(result.outputBytes, Buffer.byteLength(content));
  }
});

test('head truncation keeps only complete UTF-8 lines and handles exact byte boundaries', () => {
  assert.equal(truncateHead('中文\nnext', { maxBytes: 6 }).content, '中文');
  assert.equal(truncateHead('中文\nnext', { maxBytes: 6 }).truncatedBy, 'bytes');
  const exact = truncateHead('中文', { maxBytes: 6 });
  assert.equal(exact.truncated, false);
  const oversized = truncateHead('中文', { maxBytes: 5 });
  assert.equal(oversized.content, '');
  assert.equal(oversized.firstLineExceedsLimit, true);
  assert.equal(oversized.outputLines, 0);
  const afterFirst = truncateHead(`one\n${'x'.repeat(100)}`, { maxBytes: 10 });
  assert.equal(afterFirst.content, 'one');
  assert.equal(afterFirst.firstLineExceedsLimit, false);
});

test('head truncation reports the first effective limit when both bounds are exceeded', () => {
  const lines = truncateHead('a\nb\nc\nd', { maxLines: 2, maxBytes: 5 });
  assert.equal(lines.content, 'a\nb');
  assert.equal(lines.truncatedBy, 'lines');
  const bytes = truncateHead('aaaa\nbbbb\ncccc', { maxLines: 2, maxBytes: 5 });
  assert.equal(bytes.content, 'aaaa');
  assert.equal(bytes.truncatedBy, 'bytes');
  assert.equal(bytes.lastLinePartial, false);
});
