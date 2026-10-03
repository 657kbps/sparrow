import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { mkdir, symlink, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { test } from 'node:test';
import type { ImageContent, ToolResultMessage } from '@earendil-works/pi-ai';
import { imageSize } from 'image-size';
import { resolveModel } from '../models/resolver';
import { sessionSchema } from '../sessions/schema';
import { bmpBytes, gifBytes, imageBytes } from '../testing/images';
import { exampleConfig, temporaryDirectory, testModels } from '../testing/support';
import { createDefaultTools } from './defaults';
import { executeRead } from './read';
import { DEFAULT_IMAGE_MAX_BYTES, MAX_IMAGE_PIXELS } from './read/image';
import type { ToolContext } from './registry';
import { DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES } from './truncate';

function text(result: ToolResultMessage): string {
  return result.content
    .filter((part) => part.type === 'text')
    .map((part) => part.text)
    .join('\n');
}
function image(result: ToolResultMessage): ImageContent {
  const part = result.content.find((part) => part.type === 'image');
  assert.ok(part);
  return part;
}
function context(cwd: string): ToolContext {
  return { cwd, signal: new AbortController().signal };
}

test('read preserves UTF-8, BOM, CRLF, empty files, and caller identity', async (t) => {
  const cwd = await temporaryDirectory(t);
  for (const content of ['', '中文 🙂\n', '\ufeffone\r\ntwo\r\n']) {
    await writeFile(join(cwd, 'text'), content);
    const result = await executeRead('call', { path: 'text' }, context(cwd));
    assert.equal(result.isError, false);
    assert.equal(result.toolCallId, 'call');
    assert.equal(result.toolName, 'read');
    assert.equal(text(result), content);
    assert.equal(result.details, undefined);
    assert.equal(result.content.length, 1);
  }
});

test('read supports offsets and explicit limits with continuation notices', async (t) => {
  const cwd = await temporaryDirectory(t);
  await writeFile(join(cwd, 'lines'), 'one\ntwo\nthree\nfour');
  assert.equal(
    text(await executeRead('first', { path: 'lines', limit: 2 }, context(cwd))),
    'one\ntwo\n\n[2 more lines in file. Use offset=3 to continue.]',
  );
  assert.equal(
    text(await executeRead('last', { path: 'lines', offset: 3, limit: 10 }, context(cwd))),
    'three\nfour',
  );
  const beyond = await executeRead('beyond', { path: 'lines', offset: 5 }, context(cwd));
  assert.equal(beyond.isError, true);
  assert.match(text(beyond), /Offset 5 is beyond end of file \(4 lines total\)/);
});

test('read head truncation enforces line and UTF-8 byte limits independently', async (t) => {
  const cwd = await temporaryDirectory(t);
  await writeFile(
    join(cwd, 'lines'),
    Array.from({ length: DEFAULT_MAX_LINES + 5 }, (_, i) => `line-${i + 1}`).join('\n'),
  );
  const lines = await executeRead('lines', { path: 'lines' }, context(cwd));
  assert.match(text(lines), /^line-1\n/);
  assert.match(text(lines), /Showing lines 1-2000 of 2005. Use offset=2001/);
  assert.equal(
    (lines.details as { truncation: { truncatedBy: string } }).truncation.truncatedBy,
    'lines',
  );
  assert.equal(
    text(await executeRead('rest', { path: 'lines', offset: 2001 }, context(cwd))),
    'line-2001\nline-2002\nline-2003\nline-2004\nline-2005',
  );
  await writeFile(
    join(cwd, 'bytes'),
    Array.from({ length: 100 }, () => '🙂'.repeat(500)).join('\n'),
  );
  const bytes = await executeRead('bytes', { path: 'bytes' }, context(cwd));
  assert.match(text(bytes), /Showing lines 1-25 of 100 \(50.0KB limit\). Use offset=26/);
  assert.doesNotMatch(text(bytes), /�/);
  const details = bytes.details as { truncation: { outputBytes: number; truncatedBy: string } };
  assert.equal(details.truncation.truncatedBy, 'bytes');
  assert.ok(details.truncation.outputBytes <= DEFAULT_MAX_BYTES);
});

test('read explains oversized lines without returning a partial line or unquoted shell path', async (t) => {
  const cwd = await temporaryDirectory(t);
  const path = "it's $(echo unsafe).txt";
  await writeFile(join(cwd, path), `short\n${'x'.repeat(DEFAULT_MAX_BYTES + 1)}\nlast`);
  const result = await executeRead('call', { path, offset: 2 }, context(cwd));
  assert.equal(result.isError, false);
  assert.match(text(result), /Line 2 is 50.0KB, exceeds 50.0KB limit/);
  assert.ok(text(result).includes("it'\\''s $(echo unsafe).txt'"));
  assert.match(text(result), /head -c 51200/);
  assert.ok(text(result).length < 500);
});

test('read validates arguments and reports missing paths, directories, and cancellation', async (t) => {
  const cwd = await temporaryDirectory(t);
  await writeFile(join(cwd, 'text'), 'hello');
  for (const args of [
    {},
    { path: '' },
    { path: 12 },
    { path: 'text', offset: 0 },
    { path: 'text', offset: 1.5 },
    { path: 'text', limit: 0 },
    { path: 'text', limit: -1 },
    { path: 'text', limit: 1.5 },
    { path: 'text', offset: '2' },
    { path: 'text', extra: true },
  ]) {
    const result = await executeRead('invalid', args, context(cwd));
    assert.equal(result.isError, true, JSON.stringify(args));
  }
  assert.equal(
    text(await executeRead('optional', { path: 'text', offset: null, limit: null }, context(cwd))),
    'hello',
  );
  const pendingController = new AbortController();
  const pending = executeRead(
    'pending',
    { path: 'text' },
    { ...context(cwd), signal: pendingController.signal },
  );
  pendingController.abort();
  const interrupted = await pending;
  assert.equal(interrupted.isError, true);
  assert.match(text(interrupted), /Operation aborted/);
  const missing = await executeRead('missing', { path: 'missing' }, context(cwd));
  assert.equal(missing.isError, true);
  assert.match(text(missing), /ENOENT/);
  const directory = await executeRead('directory', { path: '.' }, context(cwd));
  assert.equal(directory.isError, true);
  assert.match(text(directory), /EISDIR/);
  const controller = new AbortController();
  controller.abort();
  const cancelled = await executeRead(
    'cancelled',
    { path: 'text' },
    { ...context(cwd), signal: controller.signal },
  );
  assert.equal(cancelled.isError, true);
  assert.match(text(cancelled), /Operation aborted/);
});

test('read resolves @ prefixes, spaces, file URLs, symlinks and screenshot Unicode variants', async (t) => {
  const cwd = await temporaryDirectory(t);
  await mkdir(join(cwd, 'nested'));
  const absolute = join(cwd, 'nested', 'two words.txt');
  await writeFile(absolute, 'contents');
  await symlink(absolute, join(cwd, 'link'));
  for (const path of [
    '@nested/two words.txt',
    'nested/two\u00a0words.txt',
    new URL(`file://${absolute}`).href,
    absolute,
    'link',
  ]) {
    assert.equal(text(await executeRead('call', { path }, context(cwd))), 'contents');
  }
  for (const [stored, requested] of [
    ['Screenshot 1\u202fPM.png', 'Screenshot 1 PM.png'],
    ['cafe\u0301.txt', 'caf\u00e9.txt'],
    ['it\u2019s.txt', "it's.txt"],
  ] as const) {
    await writeFile(join(cwd, stored), 'variant');
    assert.equal(text(await executeRead('variant', { path: requested }, context(cwd))), 'variant');
  }
});

test('read attaches images detected from content, preserves native formats, and converts BMP', async (t) => {
  const cwd = await temporaryDirectory(t);
  const fixtures = [
    { bytes: imageBytes(), mime: 'image/png' },
    { bytes: imageBytes('jpeg'), mime: 'image/jpeg' },
    { bytes: imageBytes('webp'), mime: 'image/webp' },
    { bytes: gifBytes, mime: 'image/gif' },
    { bytes: bmpBytes(), mime: 'image/png' },
  ];
  for (const [index, fixture] of fixtures.entries()) {
    await writeFile(join(cwd, 'unlabelled.bin'), fixture.bytes);
    const result = await createDefaultTools().execute(
      'read',
      `image-${index}`,
      { path: 'unlabelled.bin', offset: 999, limit: 1 },
      context(cwd),
    );
    assert.equal(result.isError, false, text(result));
    const attached = image(result);
    assert.equal(attached.mimeType, fixture.mime);
    assert.ok(imageSize(Buffer.from(attached.data, 'base64')).width > 0);
    assert.ok(attached.data.length < DEFAULT_IMAGE_MAX_BYTES);
    if (index < 4) assert.equal(attached.data, fixture.bytes.toString('base64'));
    else assert.match(text(result), /converted from image\/bmp to image\/png/);
    sessionSchema.parse({
      version: 1,
      id: randomUUID(),
      cwd,
      provider: 'deepseek',
      model: 'deepseek-flash',
      thinkingLevel: 'off',
      messages: [result],
    });
  }
  await writeFile(join(cwd, 'not-an-image.png'), 'This is text');
  assert.equal(
    text(await executeRead('text', { path: 'not-an-image.png' }, context(cwd))),
    'This is text',
  );
});

test('read resizes large images and honors smaller model image limits', async (t) => {
  const cwd = await temporaryDirectory(t);
  await writeFile(join(cwd, 'large.png'), imageBytes('png', 2100, 1050));
  const large = await executeRead('large', { path: 'large.png' }, context(cwd));
  assert.equal(large.isError, false, text(large));
  assert.deepEqual(imageSize(Buffer.from(image(large).data, 'base64')), {
    width: 2000,
    height: 1000,
    type: 'png',
  });
  assert.match(text(large), /Image resized from 2100x1050 to 2000x1000/);
  const model = resolveModel(exampleConfig, testModels()).model;
  model.input = ['text', 'image'];
  model.inputLimits = { images: { resize: { maxWidth: 100, maxHeight: 100, maxBytes: 1000 } } };
  const small = await executeRead('small', { path: 'large.png' }, { ...context(cwd), model });
  assert.equal(small.isError, false, text(small));
  const dimensions = imageSize(Buffer.from(image(small).data, 'base64'));
  assert.ok(dimensions.width <= 100 && dimensions.height <= 100);
  assert.ok(image(small).data.length < 1000);
});

test('read retains attachments with a warning for text-only models', async (t) => {
  const cwd = await temporaryDirectory(t);
  await writeFile(join(cwd, 'image.png'), imageBytes());
  const model = resolveModel(exampleConfig, testModels()).model;
  model.input = ['text'];
  const result = await executeRead('image', { path: 'image.png' }, { ...context(cwd), model });
  assert.equal(result.isError, false, text(result));
  assert.match(text(result), /Current model does not support images/);
  assert.equal(image(result).mimeType, 'image/png');
});

test('read rejects invalid images and excessive decode dimensions before allocating pixels', async (t) => {
  const cwd = await temporaryDirectory(t);
  const huge = imageBytes();
  huge.writeUInt32BE(MAX_IMAGE_PIXELS + 1, 16);
  await writeFile(join(cwd, 'huge.png'), huge);
  const result = await executeRead('huge', { path: 'huge.png' }, context(cwd));
  assert.equal(result.isError, true);
  assert.match(text(result), /25 megapixel decode limit/);
  await writeFile(join(cwd, 'invalid.png'), Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]));
  const invalid = await executeRead('invalid', { path: 'invalid.png' }, context(cwd));
  assert.equal(invalid.isError, true);
  assert.equal(invalid.content.length, 1);
});
