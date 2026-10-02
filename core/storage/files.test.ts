import assert from 'node:assert/strict';
import { mkdir, readdir, readFile, stat, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { it } from 'node:test';
import { temporaryDirectory } from '../testing/support';
import { isMissingFile, writeAtomic } from './files';

it('atomically replaces private files without leaving staging files', async (t) => {
  const root = await temporaryDirectory(t);
  const file = path.join(root, 'snapshot.json');
  await writeFile(file, 'original');
  await writeAtomic(file, '{"complete":true}\n');
  assert.equal(await readFile(file, 'utf8'), '{"complete":true}\n');
  assert.equal((await stat(file)).mode & 0o777, 0o600);
  assert.deepEqual(await readdir(root), ['snapshot.json']);
});

it('preserves the original target and moves failed staging files out of the live directory', async (t) => {
  const root = await temporaryDirectory(t);
  const target = path.join(root, 'existing-directory');
  await mkdir(target);
  await writeFile(path.join(target, 'original'), 'keep');
  await assert.rejects(writeAtomic(target, 'new contents'));
  assert.equal(await readFile(path.join(target, 'original'), 'utf8'), 'keep');
  assert.deepEqual(await readdir(root), ['existing-directory']);
});

it('recognizes missing files without swallowing other filesystem failures', () => {
  assert.equal(isMissingFile(Object.assign(new Error('missing'), { code: 'ENOENT' })), true);
  assert.equal(isMissingFile(Object.assign(new Error('denied'), { code: 'EACCES' })), false);
  for (const error of [null, undefined, 'ENOENT', new Error('ENOENT')]) {
    assert.equal(isMissingFile(error), false);
  }
});
