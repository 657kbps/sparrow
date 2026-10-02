import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { it } from 'node:test';
import { moveToTrash } from '../../storage/files';
import { OutputAccumulator } from './output-accumulator';

it('decodes fragmented UTF-8, counts trailing newlines and stays in memory below the limits', async () => {
  const output = new OutputAccumulator();
  const bytes = Buffer.from('α\nβ\n');
  for (const byte of bytes) output.append(Buffer.from([byte]));
  output.finish();
  output.finish();
  const snapshot = output.snapshot();
  assert.equal(snapshot.content, 'α\nβ\n');
  assert.equal(snapshot.truncation.totalLines, 2);
  assert.equal(snapshot.truncation.totalBytes, bytes.length);
  assert.equal(snapshot.truncation.truncated, false);
  assert.equal(snapshot.fullOutputPath, undefined);
  assert.deepEqual(await output.readFullOutput(1024), { content: 'α\nβ\n', truncated: false });
  await output.closeTempFile();
  assert.throws(() => output.append(Buffer.from('x')), /finished output accumulator/);
});

it('persists raw chunks before and after overflow while keeping a UTF-8-safe rolling tail', async (t) => {
  const output = new OutputAccumulator({ maxBytes: 5 });
  output.append(Buffer.from('start'));
  assert.equal(output.snapshot().fullOutputPath, undefined);
  output.append(Buffer.from('α'.repeat(40)));
  const file = output.snapshot().fullOutputPath;
  assert.ok(file);
  t.after(async () => {
    await output.closeTempFile();
    await moveToTrash(file);
  });
  output.append(Buffer.from('βγ'));
  output.finish();
  await output.closeTempFile();
  await output.closeTempFile();
  const snapshot = output.snapshot({ persistIfTruncated: true });
  assert.equal(snapshot.content, 'βγ');
  assert.equal(snapshot.truncation.lastLinePartial, true);
  assert.equal(snapshot.truncation.totalLines, 1);
  assert.equal(snapshot.fullOutputPath, file);
  assert.equal(await readFile(file, 'utf8'), `start${'α'.repeat(40)}βγ`);
  assert.deepEqual(await output.readFullOutput(100), {
    content: `start${'α'.repeat(40)}βγ`,
    truncated: false,
  });
  const full = await output.readFullOutput(10);
  assert.equal(full.truncated, true);
  assert.doesNotMatch(full.content, /\ufffd/);
  assert.ok(full.content.startsWith('start'));
  assert.ok(full.content.endsWith('βγ'));
});

it('spills on line overflow even when the byte budget is not exceeded', async (t) => {
  const output = new OutputAccumulator({ maxBytes: 100, maxLines: 2 });
  output.append(Buffer.from('one\ntwo\nthree\n'));
  const file = output.snapshot().fullOutputPath;
  assert.ok(file);
  t.after(async () => {
    await output.closeTempFile();
    await moveToTrash(file);
  });
  output.finish();
  await output.closeTempFile();
  const snapshot = output.snapshot();
  assert.equal(snapshot.content, 'two\nthree');
  assert.equal(snapshot.truncation.truncatedBy, 'lines');
  assert.equal(snapshot.truncation.totalLines, 3);
  assert.equal(await readFile(file, 'utf8'), 'one\ntwo\nthree\n');
});
