import assert from 'node:assert/strict';
import { readFile, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { describe, it } from 'node:test';
import { temporaryDirectory } from '../testing/support';
import { executeBash } from './bash';

const limits = { timeoutMs: 2000, maxOutputBytes: 1024 };
const output = (result: Awaited<ReturnType<typeof executeBash>>) =>
  result.content
    .filter((part) => part.type === 'text')
    .map((part) => part.text)
    .join('');

describe('bash tool', { timeout: 5000 }, () => {
  it('executes in cwd, captures stdout/stderr and writes files', async (t) => {
    const cwd = await temporaryDirectory(t);
    const result = await executeBash(
      'call',
      { command: 'printf hello; printf warning >&2; printf changed > example.txt' },
      { cwd, signal: new AbortController().signal, limits },
    );
    assert.equal(result.isError, false);
    assert.match(output(result), /hello/);
    assert.match(output(result), /warning/);
    assert.equal(await readFile(path.join(cwd, 'example.txt'), 'utf8'), 'changed');
  });
  it('reports invalid arguments, nonzero exit and spawn failures', async () => {
    const context = { cwd: process.cwd(), signal: new AbortController().signal, limits };
    assert.equal((await executeBash('call', {}, context)).isError, true);
    assert.match(output(await executeBash('call', { command: 'exit 7' }, context)), /Exit code: 7/);
    assert.equal(
      (
        await executeBash(
          'call',
          { command: 'true' },
          { ...context, cwd: '/sparrow/nonexistent-test-directory' },
        )
      ).isError,
      true,
    );
  });
  it('bounds output without breaking UTF-8', async () => {
    const result = await executeBash(
      'call',
      { command: "printf 'αβγδεζηθ'" },
      {
        cwd: process.cwd(),
        signal: new AbortController().signal,
        limits: { ...limits, maxOutputBytes: 8 },
      },
    );
    assert.match(output(result), /^αβ/);
    assert.doesNotMatch(output(result), /\ufffd/);
    assert.match(output(result), /truncated/);
  });
  it('does not wait for background descendants after the shell exits successfully', async () => {
    const result = await executeBash(
      'background',
      { command: 'sleep 30 & printf done' },
      {
        cwd: process.cwd(),
        signal: new AbortController().signal,
        limits: { ...limits, timeoutMs: 200 },
      },
    );
    assert.equal(result.isError, false);
    assert.match(output(result), /done\n\[Exit code: 0\]/);
    assert.doesNotMatch(output(result), /timed out/);
  });

  it('does not load non-interactive startup scripts from BASH_ENV', async (t) => {
    const cwd = await temporaryDirectory(t);
    const startup = path.join(cwd, 'startup.sh');
    await writeFile(startup, 'printf unwanted-startup-output');
    const previous = process.env.BASH_ENV;
    process.env.BASH_ENV = startup;
    try {
      const result = await executeBash(
        'startup',
        { command: 'printf expected' },
        {
          cwd,
          signal: new AbortController().signal,
          limits,
        },
      );
      assert.equal(result.isError, false);
      assert.equal(output(result), 'expected\n[Exit code: 0]');
    } finally {
      if (previous === undefined) delete process.env.BASH_ENV;
      else process.env.BASH_ENV = previous;
    }
  });

  it('times out process groups including descendants', async () => {
    const start = Date.now();
    const result = await executeBash(
      'call',
      { command: 'sleep 30 & wait', timeoutMs: 30 },
      { cwd: process.cwd(), signal: new AbortController().signal, limits },
    );
    assert.equal(result.isError, true);
    assert.match(output(result), /timed out/);
    assert.ok(Date.now() - start < 2000);
  });
  it('cancels active commands and refuses commands cancelled before execution', async () => {
    const controller = new AbortController();
    const pending = executeBash(
      'call',
      { command: 'sleep 30 & wait' },
      { cwd: process.cwd(), signal: controller.signal, limits },
    );
    controller.abort();
    assert.match(output(await pending), /cancelled/);
    assert.match(
      output(
        await executeBash(
          'call',
          { command: 'exit 0' },
          { cwd: process.cwd(), signal: controller.signal, limits },
        ),
      ),
      /before execution/,
    );
  });
});
