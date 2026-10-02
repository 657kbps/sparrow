import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import path from 'node:path';
import { it } from 'node:test';
import { temporaryDirectory } from '../testing/support';
import { createDefaultTools } from './defaults';

it('registers bash/write/edit/read and executes them through the default registry', async (t) => {
  const cwd = await temporaryDirectory(t);
  const tools = createDefaultTools();
  assert.deepEqual(
    tools.declarations().map((tool) => tool.name),
    ['bash', 'write', 'edit', 'read'],
  );
  const context = { cwd, signal: new AbortController().signal };
  const write = await tools.execute('write', 'write', { path: 'file', content: 'old' }, context);
  assert.equal(write.isError, false);
  const edit = await tools.execute(
    'edit',
    'edit',
    { path: 'file', edits: [{ oldText: 'old', newText: 'new' }] },
    context,
  );
  assert.equal(edit.isError, false);
  const bash = await tools.execute(
    'bash',
    'bash',
    { command: 'printf shell', timeout: 1 },
    context,
  );
  assert.equal(bash.isError, false);
  assert.deepEqual(bash.content, [{ type: 'text', text: 'shell' }]);
  assert.equal(await readFile(path.join(cwd, 'file'), 'utf8'), 'new');
  const read = await tools.execute('read', 'read', { path: 'file' }, context);
  assert.equal(read.isError, false);
  assert.deepEqual(read.content, [{ type: 'text', text: 'new' }]);
  const invalid = await tools.execute('edit', 'invalid', { path: 'file', edits: [] }, context);
  assert.equal(invalid.isError, true);
  assert.equal(invalid.toolCallId, 'invalid');
});
