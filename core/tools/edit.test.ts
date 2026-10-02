import assert from 'node:assert/strict';
import { readFile, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { describe, it } from 'node:test';
import { temporaryDirectory } from '../testing/support';
import { executeEdit, prepareEditArguments } from './edit';

const signal = new AbortController().signal;

describe('edit tool', () => {
  it('applies disjoint replacements against the original file and returns a diff', async (t) => {
    const cwd = await temporaryDirectory(t);
    await writeFile(path.join(cwd, 'file'), 'alpha\nbeta\nlast\n');
    const result = await executeEdit(
      'edit-1',
      {
        path: 'file',
        edits: [
          { oldText: 'beta', newText: '' },
          { oldText: 'alpha', newText: 'beta\ninserted' },
        ],
      },
      { cwd, signal },
    );
    assert.equal(result.isError, false);
    assert.equal(result.toolName, 'edit');
    assert.equal(result.toolCallId, 'edit-1');
    assert.equal(await readFile(path.join(cwd, 'file'), 'utf8'), 'beta\ninserted\n\nlast\n');
    const details = result.details as { diff: string; patch: string; firstChangedLine: number };
    assert.equal(details.firstChangedLine, 1);
    assert.match(details.diff, /-1 alpha/);
    assert.match(details.diff, /\+2 inserted/);
    assert.match(details.patch, /--- file\n\+\+\+ file\n@@/);
  });

  it('preserves BOM and CRLF while normalizing input line endings', async (t) => {
    const cwd = await temporaryDirectory(t);
    const file = path.join(cwd, 'file');
    await writeFile(file, '\uFEFFone\r\ntwo\r\nthree\r\n');
    const result = await executeEdit(
      'crlf',
      {
        path: file,
        edits: [{ oldText: 'one\ntwo', newText: 'first\nsecond' }],
      },
      { cwd, signal },
    );
    assert.equal(result.isError, false);
    assert.equal(await readFile(file, 'utf8'), '\uFEFFfirst\r\nsecond\r\nthree\r\n');
  });

  it('uses pi fuzzy matching without normalizing unrelated lines', async (t) => {
    const cwd = await temporaryDirectory(t);
    const file = path.join(cwd, 'file');
    await writeFile(file, 'keep “quotes”  \nconst x = “Ａ—Ｂ”;   \nkeep\u00A0space\n');
    const result = await executeEdit(
      'fuzzy',
      {
        path: 'file',
        edits: [{ oldText: 'const x = "A-B";', newText: 'const x = "new";' }],
      },
      { cwd, signal },
    );
    assert.equal(result.isError, false);
    assert.equal(
      await readFile(file, 'utf8'),
      'keep “quotes”  \nconst x = "new";\nkeep\u00A0space\n',
    );
  });

  it('preserves unchanged normalized duplicate lines using actual replacement ranges', async (t) => {
    const cwd = await temporaryDirectory(t);
    const file = path.join(cwd, 'file');
    await writeFile(file, 'same  \nmarker “yes”\nsame\t\n');
    const result = await executeEdit(
      'fuzzy',
      {
        path: 'file',
        edits: [{ oldText: 'marker "yes"\nsame', newText: 'updated\nnew' }],
      },
      { cwd, signal },
    );
    assert.equal(result.isError, false);
    assert.equal(await readFile(file, 'utf8'), 'same  \nupdated\nnew\n');
  });

  it('rejects missing, duplicate, overlapping, empty and unchanged edits without partial writes', async (t) => {
    const cwd = await temporaryDirectory(t);
    const file = path.join(cwd, 'file');
    const original = 'alpha beta\nrepeat\nrepeat\naaaa\n';
    const cases = [
      {
        edits: [
          { oldText: 'alpha', newText: 'changed' },
          { oldText: 'missing', newText: 'x' },
        ],
        error: /Could not find/,
      },
      { edits: [{ oldText: 'repeat', newText: 'x' }], error: /unique/ },
      { edits: [{ oldText: 'aa', newText: 'x' }], error: /unique/ },
      {
        edits: [
          { oldText: 'alpha beta', newText: 'x' },
          { oldText: 'beta', newText: 'y' },
        ],
        error: /overlap/,
      },
      {
        edits: [
          { oldText: 'alpha', newText: 'x' },
          { oldText: 'alpha', newText: 'y' },
        ],
        error: /overlap/,
      },
      { edits: [{ oldText: '', newText: 'x' }], error: /Invalid edit arguments/ },
      { edits: [{ oldText: 'alpha', newText: 'alpha' }], error: /No changes/ },
      { edits: [], error: /Invalid edit arguments/ },
      { edits: [{ oldText: 'alpha', newText: 1 }], error: /Invalid edit arguments/ },
    ];
    for (const test of cases) {
      await writeFile(file, original);
      const result = await executeEdit(
        'invalid',
        { path: 'file', edits: test.edits },
        { cwd, signal },
      );
      assert.equal(result.isError, true);
      assert.match(JSON.stringify(result.content), test.error);
      assert.equal(await readFile(file, 'utf8'), original);
    }
  });

  it('rejects fuzzy-equivalent duplicates even when one exact match exists', async (t) => {
    const cwd = await temporaryDirectory(t);
    const file = path.join(cwd, 'file');
    const original = 'value “yes”\nvalue "yes"  \n';
    await writeFile(file, original);
    const result = await executeEdit(
      'ambiguous',
      { path: 'file', edits: [{ oldText: 'value "yes"', newText: 'changed' }] },
      { cwd, signal },
    );
    assert.equal(result.isError, true);
    assert.match(JSON.stringify(result.content), /unique/);
    assert.equal(await readFile(file, 'utf8'), original);
  });

  it('supports legacy and model-generated argument encodings without mutating input', async (t) => {
    const cwd = await temporaryDirectory(t);
    const file = path.join(cwd, 'file');
    const edit = { oldText: 'before', newText: 'after' };
    for (const args of [
      { path: 'file', ...edit },
      { path: 'file', edits: edit },
      { path: 'file', edits: JSON.stringify([edit]) },
      { path: 'file', edits: JSON.stringify(edit) },
    ]) {
      const snapshot = structuredClone(args);
      await writeFile(file, 'before');
      assert.equal((await executeEdit('compat', args, { cwd, signal })).isError, false);
      assert.equal(await readFile(file, 'utf8'), 'after');
      assert.deepEqual(args, snapshot);
    }
    assert.deepEqual(
      prepareEditArguments({
        path: 'file',
        edits: [{ oldText: 'a', newText: 'b' }],
        oldText: 'c',
        newText: 'd',
      }),
      {
        path: 'file',
        edits: [
          { oldText: 'a', newText: 'b' },
          { oldText: 'c', newText: 'd' },
        ],
      },
    );
  });

  it('reports invalid inputs, filesystem errors and cancellation', async (t) => {
    const cwd = await temporaryDirectory(t);
    const file = path.join(cwd, 'file');
    await writeFile(file, 'before');
    for (const args of [
      null,
      {},
      { path: 'missing', edits: [{ oldText: 'a', newText: 'b' }] },
      { path: '.', edits: [{ oldText: 'a', newText: 'b' }] },
      { path: 'file', edits: '{broken' },
    ]) {
      assert.equal((await executeEdit('invalid', args, { cwd, signal })).isError, true);
    }
    const result = await executeEdit(
      'cancelled',
      { path: 'file', edits: [{ oldText: 'before', newText: 'after' }] },
      { cwd, signal: AbortSignal.abort() },
    );
    assert.equal(result.isError, true);
    assert.match(JSON.stringify(result.content), /aborted/);
    assert.equal(await readFile(file, 'utf8'), 'before');
  });
});
