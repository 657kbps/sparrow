import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { readdir, readFile } from 'node:fs/promises';
import path from 'node:path';
import type { TestContext } from 'node:test';
import { describe, it } from 'node:test';
import { createRPCServer } from '../rpc/server';
import { temporaryDirectory } from '../testing/support';

const runCLI = async (t: TestContext, args: string[], setup = '') => {
  const logDirectory = await temporaryDirectory(t);
  const child = spawn(
    process.execPath,
    [
      '--import',
      'tsx',
      '--input-type=module',
      '--eval',
      `
      import { Server } from 'node:http';
      const listen = Server.prototype.listen;
      Server.prototype.listen = function (...args) {
        this.once('listening', () => process.send({ ready: true }));
        return listen.apply(this, args);
      };
      ${setup}
      await import('./core/main.ts');
    `,
      '--',
      ...args,
    ],
    {
      cwd: new URL('../..', import.meta.url),
      env: {
        ...process.env,
        SPARROW_LOG_DIR: logDirectory,
        SPARROW_LOG_LEVEL: 'info',
        SPARROW_RUN_ID: 'cli-test',
      },
      stdio: ['ignore', 'pipe', 'pipe', 'ipc'],
    },
  );
  assert.ok(child.stdout && child.stderr);
  let stdout = '';
  let stderr = '';
  child.stdout.on('data', (chunk) => {
    stdout += chunk;
  });
  child.stderr.on('data', (chunk) => {
    stderr += chunk;
  });
  const exited = once(child, 'close');
  const ready = Promise.race([
    once(child, 'message'),
    exited.then(() => {
      throw new Error(`CLI exited before listening: ${stderr}`);
    }),
  ]);
  void ready.catch(() => {});
  t.after(async () => {
    if (child.exitCode === null && child.signalCode === null) child.kill('SIGKILL');
    await exited;
  });
  return {
    child,
    ready,
    async result() {
      const [code, signal] = await exited;
      const files = await readdir(logDirectory);
      const rawLog = (
        await Promise.all(files.map((file) => readFile(path.join(logDirectory, file), 'utf8')))
      ).join('');
      const logs = rawLog
        .trim()
        .split('\n')
        .filter(Boolean)
        .map((line): { message: string; level: string; fields: Record<string, unknown> } =>
          JSON.parse(line),
        );
      return { code, signal, stdout, stderr, logs, rawLog };
    },
  };
};

describe('CLI error handling and file logging', { timeout: 5000 }, () => {
  it('reports invalid arguments with exit code 2 and persists a structured error', async (t) => {
    const cli = await runCLI(t, ['--port', 'invalid']);
    const result = await cli.result();
    assert.equal(result.code, 2);
    assert.match(result.stderr, /Invalid CLI options: Invalid port: invalid/);
    assert.doesNotMatch(result.stderr, /\n\s+at /);
    assert.equal(result.stdout, '');
    assert.ok(
      result.logs.some(
        (entry) => entry.level === 'error' && entry.message === 'Invalid CLI options',
      ),
    );
  });
  it('reports a startup failure and cleans up with exit code 1', async (t) => {
    const occupied = createRPCServer({ port: 0 });
    t.after(() => occupied.close());
    const http = await occupied.start();
    const address = http.address();
    assert.ok(address && typeof address !== 'string');
    const cli = await runCLI(t, ['--port', String(address.port)]);
    const result = await cli.result();
    assert.equal(result.code, 1);
    assert.match(result.stderr, /Failed to start RPC server:/);
    assert.match(result.stderr, /EADDRINUSE/);
    assert.equal(result.stdout, '');
    assert.ok(result.logs.some((entry) => entry.message === 'RPC server shutdown completed'));
  });
  for (const signal of ['SIGINT', 'SIGTERM'] as const) {
    it(`closes gracefully on ${signal}, leaving stdout for the handshake only`, async (t) => {
      const cli = await runCLI(t, ['--port', '0']);
      await cli.ready;
      cli.child.kill(signal);
      const result = await cli.result();
      assert.equal(result.code, 0);
      assert.equal(result.signal, null);
      assert.equal(result.stderr, '');
      const ready = JSON.parse(result.stdout.trim());
      assert.equal(ready.type, 'ready');
      assert.equal(ready.protocolVersion, 5);
      assert.doesNotMatch(result.rawLog, new RegExp(ready.token));
      assert.ok(result.logs.some((entry) => entry.fields.reason === signal));
      assert.ok(result.logs.some((entry) => entry.message === 'RPC server shutdown completed'));
    });
  }
  it('stops managed core when its parent pipe reaches EOF', async (t) => {
    const cli = await runCLI(t, ['--port', '0'], "process.env.SPARROW_MANAGED = '1';");
    const result = await cli.result();
    assert.equal(result.code, 0);
    assert.ok(result.logs.some((entry) => entry.fields.reason === 'parent disconnected'));
    assert.equal(result.stderr, '');
  });
  it('does not reopen the listener when interrupted during startup', async (t) => {
    const cli = await runCLI(
      t,
      ['--port', '0'],
      `
      const originalListen = Server.prototype.listen;
      Server.prototype.listen = function (...args) {
        this.once('listening', () => process.emit('SIGTERM'));
        return originalListen.apply(this, args);
      };
    `,
    );
    const result = await cli.result();
    assert.equal(result.code, 0);
    assert.ok(result.logs.some((entry) => entry.fields.reason === 'SIGTERM'));
    assert.equal(result.stdout, '');
    assert.equal(result.stderr, '');
  });
  it('handles runtime server errors and records the fatal error once', async (t) => {
    const cli = await runCLI(
      t,
      ['--port', '0'],
      `
      const originalListen = Server.prototype.listen;
      Server.prototype.listen = function (...args) {
        this.once('listening', () => setImmediate(() => {
          this.emit('error', new Error('first failure'));
          this.emit('error', new Error('second failure'));
        }));
        return originalListen.apply(this, args);
      };
    `,
    );
    const result = await cli.result();
    assert.equal(result.code, 1);
    assert.match(result.stderr, /RPC server error: first failure/);
    assert.doesNotMatch(result.rawLog, /second failure/);
    assert.equal(result.logs.filter((entry) => entry.message === 'RPC server error').length, 1);
  });
  it('records uncaught failures without suppressing the native fatal exit', async (t) => {
    const cli = await runCLI(
      t,
      ['--port', '0'],
      `
      const originalListen = Server.prototype.listen;
      Server.prototype.listen = function (...args) {
        this.once('listening', () => setImmediate(() => { throw new Error('uncaught test failure'); }));
        return originalListen.apply(this, args);
      };
    `,
    );
    const result = await cli.result();
    assert.equal(result.code, 1);
    assert.ok(
      result.logs.some(
        (entry) =>
          entry.message === 'Unhandled core exception' &&
          entry.fields.origin === 'uncaughtException',
      ),
    );
    assert.match(result.rawLog, /uncaught test failure/);
  });
  it('forces termination when cleanup fails and preserves its final log', async (t) => {
    const cli = await runCLI(
      t,
      ['--port', '0'],
      `
      Server.prototype.close = function (callback) {
        queueMicrotask(() => callback(new Error('cleanup failure')));
        return this;
      };
    `,
    );
    await cli.ready;
    cli.child.kill('SIGTERM');
    const result = await cli.result();
    assert.equal(result.code, 1);
    assert.match(result.stderr, /Failed to close RPC server: cleanup failure/);
    assert.ok(result.logs.some((entry) => entry.message === 'Failed to close RPC server'));
  });
  it('forces termination when the shutdown deadline expires and preserves its final log', async (t) => {
    const cli = await runCLI(
      t,
      ['--port', '0'],
      `
      const { mock } = await import('node:test');
      mock.timers.enable({ apis: ['setTimeout'] });
      Server.prototype.close = function () { return this; };
      process.on('SIGTERM', () => { setImmediate(() => mock.timers.tick(10_000)); });
    `,
    );
    await cli.ready;
    cli.child.kill('SIGTERM');
    const result = await cli.result();
    assert.equal(result.code, 1);
    assert.match(result.stderr, /RPC server shutdown timed out/);
    assert.ok(result.logs.some((entry) => entry.message === 'RPC server shutdown timed out.'));
  });
});
