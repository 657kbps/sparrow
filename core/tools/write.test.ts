import assert from 'node:assert/strict';
import { readFile, stat } from 'node:fs/promises';
import path from 'node:path';
import { describe, it } from 'node:test';
import { temporaryDirectory } from '../testing/support';
import { executeWrite } from './write';

const signal = new AbortController().signal;

describe('write tool', () => {
  it('creates parent directories, overwrites files and accepts empty content', async (t) => {
    const cwd = await temporaryDirectory(t);
    const target = path.join(cwd, 'nested/file.txt');
    const result = await executeWrite(
      'write-1',
      { path: 'nested/file.txt', content: '你好\n' },
      { cwd, signal },
    );
    assert.equal(result.isError, false);
    assert.equal(result.toolName, 'write');
    assert.equal(result.toolCallId, 'write-1');
    assert.equal(await readFile(target, 'utf8'), '你好\n');
    const overwrite = await executeWrite('write-2', { path: target, content: '' }, { cwd, signal });
    assert.equal(overwrite.isError, false);
    assert.equal(await readFile(target, 'utf8'), '');
  });

  it('validates arguments and returns filesystem errors as tool results', async (t) => {
    const cwd = await temporaryDirectory(t);
    for (const args of [
      {},
      { path: '', content: 'x' },
      { path: 'file', content: 1 },
      { path: 'file', content: 'x', extra: true },
      { path: '.', content: 'x' },
    ]) {
      const result = await executeWrite('invalid', args, { cwd, signal });
      assert.equal(result.isError, true);
      assert.equal(result.toolCallId, 'invalid');
    }
    await assert.rejects(stat(path.join(cwd, 'file')), { code: 'ENOENT' });
  });

  it('does not create directories or files when cancelled', async (t) => {
    const cwd = await temporaryDirectory(t);
    const result = await executeWrite(
      'cancelled',
      { path: 'new/file', content: 'x' },
      { cwd, signal: AbortSignal.abort() },
    );
    assert.equal(result.isError, true);
    assert.match(JSON.stringify(result.content), /aborted/);
    await assert.rejects(stat(path.join(cwd, 'new')), { code: 'ENOENT' });
  });
});
