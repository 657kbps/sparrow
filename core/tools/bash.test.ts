import assert from 'node:assert/strict';
import { readFile, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { describe, it } from 'node:test';
import { moveToTrash } from '../storage/files';
import { temporaryDirectory } from '../testing/support';
import { bashDeclaration, executeBash } from './bash';
import { DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES } from './truncate';

const context = { cwd: process.cwd(), signal: new AbortController().signal };
const output = (result: Awaited<ReturnType<typeof executeBash>>) =>
  result.content
    .filter((part) => part.type === 'text')
    .map((part) => part.text)
    .join('');
const nodeCommand = (code: string) =>
  `${JSON.stringify(process.execPath)} -e ${JSON.stringify(code)}`;
const fullOutputPath = (text: string): string => {
  const path = text.match(/Full output: ([^\]\n]+)\]/)?.[1];
  assert.ok(path, 'Expected the upstream full-output path');
  return path;
};

describe('pi bash source port', { timeout: 10_000 }, () => {
  it('preserves the upstream declaration without loading the pi SDK', () => {
    assert.equal(bashDeclaration.name, 'bash');
    assert.match(bashDeclaration.description, /last 2000 lines or 50KB/);
    assert.deepEqual(JSON.parse(JSON.stringify(bashDeclaration.parameters)), {
      type: 'object',
      properties: {
        command: { type: 'string', description: 'Shell command to execute' },
        timeout: {
          type: 'number',
          description: 'Timeout in seconds (optional, no default timeout)',
        },
      },
      required: ['command'],
    });
    assert.deepEqual(bashDeclaration.constrainedSampling, {
      type: 'json_schema',
      strict: 'prefer',
    });
    assert.equal(DEFAULT_MAX_BYTES, 50 * 1024);
    assert.equal(DEFAULT_MAX_LINES, 2000);
    assert.equal('timeoutMs' in bashDeclaration.parameters.properties, false);
    assert.match(JSON.stringify(bashDeclaration.parameters), /no default timeout/);
  });

  it('does not require the pi-coding-agent package or its transitive SDK packages', async () => {
    const manifest = JSON.parse(
      await readFile(new URL('../../package.json', import.meta.url), 'utf8'),
    );
    assert.equal('@earendil-works/pi-coding-agent' in manifest.dependencies, false);
    const lockfile = await readFile(new URL('../../pnpm-lock.yaml', import.meta.url), 'utf8');
    assert.doesNotMatch(
      lockfile,
      /@earendil-works[+/](pi-coding-agent|pi-agent-core|pi-tui|pi-mcp|pi-codemode)/,
    );
  });

  it('executes in the supplied cwd and preserves content, identity and structured results', async (t) => {
    const cwd = await temporaryDirectory(t);
    const result = await executeBash(
      'call',
      {
        command: 'printf hello; printf warning >&2; printf changed > example.txt',
      },
      { ...context, cwd },
    );
    assert.equal(result.isError, false);
    assert.equal(result.toolCallId, 'call');
    assert.equal(result.toolName, 'bash');
    assert.match(output(result), /hello/);
    assert.match(output(result), /warning/);
    assert.equal(await readFile(path.join(cwd, 'example.txt'), 'utf8'), 'changed');
    assert.ok(result.structuredContent && typeof result.structuredContent === 'object');
    assert.match(JSON.stringify(result.structuredContent), /"exit_code":0/);
    assert.match(JSON.stringify(result.structuredContent), /wall_time_seconds/);
  });

  it('uses pi-ai argument validation without executing invalid commands', async () => {
    for (const args of [null, [], {}, { timeout: 1 }, { command: {}, timeout: 1 }]) {
      const result = await executeBash('invalid', args, context);
      assert.equal(result.isError, true);
      assert.equal(result.toolCallId, 'invalid');
      assert.match(output(result), /Validation failed/);
    }
    // pi-ai performs the same primitive coercion as pi's agent loop.
    assert.equal(
      (await executeBash('coerced', { command: 'true', timeout: '1' }, context)).isError,
      false,
    );
  });

  it('returns upstream nonzero exit errors with structured exit information', async () => {
    const result = await executeBash('exit', { command: 'printf partial; exit 7' }, context);
    assert.equal(result.isError, true);
    assert.match(output(result), /partial\n\nCommand exited with code 7/);
    assert.match(JSON.stringify(result.structuredContent), /"exit_code":7/);
    const signal = await executeBash('signal', { command: 'kill -TERM $$' }, context);
    assert.equal(signal.isError, true);
    assert.match(output(signal), /Command exited with code 143/);
  });

  it('reports missing cwd and empty output using pi messages', async () => {
    const missing = await executeBash(
      'missing',
      { command: 'true' },
      { ...context, cwd: '/sparrow/nonexistent-test-directory' },
    );
    assert.equal(missing.isError, true);
    assert.match(output(missing), /Working directory does not exist/);
    assert.equal(output(await executeBash('empty', { command: 'true' }, context)), '(no output)');
    assert.equal((await executeBash('empty-command', { command: '' }, context)).isError, false);
  });

  it('uses pi byte truncation and persists complete UTF-8 output', async (t) => {
    const expected = `${'α'.repeat(26000)}βγδεζηθ`;
    const result = await executeBash(
      'tail',
      { command: nodeCommand("process.stdout.write('α'.repeat(26000) + 'βγδεζηθ')") },
      context,
    );
    const file = fullOutputPath(output(result));
    t.after(() => moveToTrash(file));
    assert.equal(result.isError, false);
    assert.doesNotMatch(output(result), /\ufffd/);
    assert.match(output(result), /βγδεζηθ\n\n\[Showing last/);
    const details = result.details as {
      truncation: { maxBytes: number; truncated: boolean };
      fullOutputPath: string;
    };
    assert.equal(details.fullOutputPath, file);
    assert.equal(details.truncation.maxBytes, 51200);
    assert.equal(details.truncation.truncated, true);
    assert.equal(await readFile(file, 'utf8'), expected);
  });

  it('uses pi line truncation and retains the final 2000 lines', async (t) => {
    const result = await executeBash(
      'lines',
      {
        command: nodeCommand(
          "process.stdout.write(Array.from({length:2005}, (_,i) => i+1).join('\\n') + '\\n')",
        ),
      },
      context,
    );
    const file = fullOutputPath(output(result));
    t.after(() => moveToTrash(file));
    assert.match(output(result), /^6\n7\n/);
    assert.match(output(result), /2005\n\n\[Showing lines 6-2005 of 2005/);
    assert.equal((await readFile(file, 'utf8')).split('\n').length, 2006);
  });

  it('retains pi structured output limits independently of model-facing truncation', async (t) => {
    const result = await executeBash(
      'structured',
      {
        command: nodeCommand("process.stdout.write('x'.repeat(1100000) + 'TAIL')"),
      },
      context,
    );
    const file = fullOutputPath(output(result));
    t.after(() => moveToTrash(file));
    assert.match(output(result), /TAIL\n\n\[Showing last/);
    const structured = result.structuredContent as {
      output: string;
      truncated: boolean;
      full_output_path: string;
    };
    assert.equal(structured.truncated, true);
    assert.equal(structured.full_output_path, file);
    assert.match(structured.output, /bytes omitted/);
    assert.ok(structured.output.endsWith('TAIL'));
    assert.equal((await readFile(file)).length, 1100004);
  });

  it('preserves output and log paths when pi returns or throws an error', async (t) => {
    for (const ending of ['exit 9', 'sleep 30']) {
      const result = await executeBash(
        'failed',
        {
          command: `printf 'x%.0s' {1..52000}; printf TAIL; ${ending}`,
          timeout: 0.5,
        },
        context,
      );
      const file = fullOutputPath(output(result));
      t.after(() => moveToTrash(file));
      assert.equal(result.isError, true);
      assert.match(output(result), /TAIL\n\n\[Showing last/);
      assert.match(output(result), /exited with code 9|timed out after 0.5 seconds/);
      assert.equal(await readFile(file, 'utf8'), `${'x'.repeat(52000)}TAIL`);
    }
  });

  it("supports omitted timeouts and removes Sparrow's old ten-minute request cap", async () => {
    assert.equal(
      (await executeBash('default', { command: 'sleep 0.08; printf done' }, context)).isError,
      false,
    );
    assert.equal(
      (await executeBash('long', { command: 'true', timeout: 601 }, context)).isError,
      false,
    );
    assert.equal(
      (await executeBash('maximum', { command: 'true', timeout: 2147483.647 }, context)).isError,
      false,
    );
    for (const timeout of [0, -1, NaN, Infinity, 2147483.648]) {
      const result = await executeBash('invalid-timeout', { command: 'true', timeout }, context);
      assert.equal(result.isError, true);
      assert.match(output(result), /Invalid timeout|Validation failed/);
    }
  });

  it('times out and cancels commands using pi process-tree handling', async () => {
    const result = await executeBash(
      'timeout',
      { command: 'printf partial; sleep 30 & wait', timeout: 0.05 },
      context,
    );
    assert.equal(result.isError, true);
    assert.match(output(result), /partial\n\nCommand timed out after 0.05 seconds/);
    const controller = new AbortController();
    const pending = executeBash(
      'cancel',
      { command: 'sleep 30 & wait' },
      { ...context, signal: controller.signal },
    );
    controller.abort();
    assert.match(output(await pending), /Command aborted/);
    assert.match(
      output(
        await executeBash(
          'aborted',
          { command: 'true' },
          { ...context, signal: AbortSignal.abort() },
        ),
      ),
      /Command aborted/,
    );
  });

  it('follows pi shell environment behavior, including BASH_ENV', async (t) => {
    const cwd = await temporaryDirectory(t);
    const startup = path.join(cwd, 'startup.sh');
    await writeFile(startup, 'printf startup-');
    const previous = process.env.BASH_ENV;
    process.env.BASH_ENV = startup;
    try {
      const result = await executeBash(
        'startup',
        { command: 'printf expected' },
        { ...context, cwd },
      );
      assert.equal(output(result), 'startup-expected');
    } finally {
      if (previous === undefined) delete process.env.BASH_ENV;
      else process.env.BASH_ENV = previous;
    }
  });
});
