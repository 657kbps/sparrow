import assert from 'node:assert/strict';
import { it } from 'node:test';
import { BoundedOutput } from './output';

it('decodes fragmented stdout and stderr independently', () => {
  const output = new BoundedOutput(100);
  const alpha = Buffer.from('α');
  output.collect('stdout', alpha.subarray(0, 1));
  output.collect('stderr', Buffer.from('warning'));
  output.collect('stdout', alpha.subarray(1));
  assert.equal(output.finish(), 'warningα');
  assert.deepEqual(output.metadata(), { outputBytes: 9, truncated: false });
});

it('shares a byte budget across both streams and keeps draining after truncation', () => {
  const output = new BoundedOutput(5);
  output.collect('stdout', Buffer.from('abc'));
  output.collect('stderr', Buffer.from('αβ'));
  for (let index = 0; index < 100; index++) output.collect('stdout', Buffer.alloc(100));
  assert.equal(output.finish(), 'abcα\n[Output truncated at 5 bytes]');
  assert.deepEqual(output.metadata(), { outputBytes: 5, truncated: true });
});

it('discards a UTF-8 character split by the output limit', () => {
  const output = new BoundedOutput(3);
  output.collect('stdout', Buffer.from('αβ'));
  assert.equal(output.finish(), 'α\n[Output truncated at 3 bytes]');
});
