import assert from 'node:assert/strict';
import { readFile, symlink, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { it } from 'node:test';
import { temporaryDirectory } from '../testing/support';
import { executeEdit } from './edit';
import { withFileMutationQueue } from './file-mutation-queue';
import { executeWrite } from './write';

it('serializes edit/write through symlink aliases in invocation order', async (t) => {
  const cwd = await temporaryDirectory(t);
  const file = path.join(cwd, 'file');
  const alias = path.join(cwd, 'alias');
  await writeFile(file, 'old');
  await symlink(file, alias);
  const context = { cwd, signal: new AbortController().signal };
  const write = executeWrite('write', { path: file, content: 'new' }, context);
  const edit1 = executeEdit(
    'edit1',
    { path: alias, edits: [{ oldText: 'new', newText: 'middle' }] },
    context,
  );
  const edit2 = executeEdit(
    'edit2',
    { path: file, edits: [{ oldText: 'middle', newText: 'final' }] },
    context,
  );
  for (const result of await Promise.all([write, edit1, edit2]))
    assert.equal(result.isError, false);
  assert.equal(await readFile(file, 'utf8'), 'final');
});

it('releases failed queues and lets unrelated files proceed', async (t) => {
  const cwd = await temporaryDirectory(t);
  const file = path.join(cwd, 'file');
  const started = Promise.withResolvers<void>();
  const gate = Promise.withResolvers<void>();
  const blocker = withFileMutationQueue(file, async () => {
    started.resolve();
    await gate.promise;
    throw new Error('expected failure');
  });
  // Attach immediately to avoid an unhandled rejection when the gate opens.
  const failed = assert.rejects(blocker, /expected failure/);
  await started.promise;
  const controller = new AbortController();
  const queued = executeWrite(
    'cancelled',
    { path: file, content: 'must not write' },
    { cwd, signal: controller.signal },
  );
  controller.abort();
  try {
    const other = await executeWrite(
      'other',
      { path: 'other', content: 'independent' },
      { cwd, signal: new AbortController().signal },
    );
    assert.equal(other.isError, false);
    assert.equal(await readFile(path.join(cwd, 'other'), 'utf8'), 'independent');
  } finally {
    gate.resolve();
  }
  await failed;
  assert.equal((await queued).isError, true);
  const after = await executeWrite(
    'after',
    { path: file, content: 'after' },
    { cwd, signal: new AbortController().signal },
  );
  assert.equal(after.isError, false);
  assert.equal(await readFile(file, 'utf8'), 'after');
});
