import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import type { TestContext } from 'node:test';
import { describe, it } from 'node:test';
import { createRPCServer } from './rpc-server';

const runCLI = (t: TestContext, args: string[], setup = '') => {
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
      cwd: new URL('..', import.meta.url),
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
  // Tests expecting startup failure do not await readiness.
  void ready.catch(() => {});
  t.after(async () => {
    if (child.exitCode === null && child.signalCode === null) {
      child.kill('SIGKILL');
    }
    await exited;
  });

  return {
    child,
    ready,
    async result() {
      const [code, signal] = await exited;
      return { code, signal, stdout, stderr };
    },
  };
};

describe('CLI error handling', { timeout: 5000 }, () => {
  it('reports invalid arguments with exit code 2 and no stack trace', async (t) => {
    const cli = runCLI(t, ['--port', 'invalid']);
    const result = await cli.result();

    assert.equal(result.code, 2);
    assert.match(result.stderr, /Invalid CLI options: Invalid port: invalid/);
    assert.doesNotMatch(result.stderr, /\n\s+at /);
  });

  it('reports a startup failure and cleans up with exit code 1', async (t) => {
    const occupied = createRPCServer({ port: 0 });
    t.after(() => occupied.close());
    const http = await occupied.start();
    const address = http.address();
    assert.ok(address && typeof address !== 'string');
    const cli = runCLI(t, ['--port', String(address.port)]);
    const result = await cli.result();

    assert.equal(result.code, 1);
    assert.match(result.stderr, /Failed to start RPC server:/);
    assert.match(result.stderr, /EADDRINUSE/);
    assert.match(result.stdout, /Shut down\./);
  });

  for (const signal of ['SIGINT', 'SIGTERM'] as const) {
    it(`closes gracefully on ${signal}`, async (t) => {
      const cli = runCLI(t, ['--port', '0']);
      await cli.ready;
      cli.child.kill(signal);
      const result = await cli.result();

      assert.equal(result.code, 0);
      assert.equal(result.signal, null);
      assert.equal(result.stderr, '');
      assert.match(result.stdout, new RegExp(`Received ${signal}`));
      assert.match(result.stdout, /Shut down\./);
    });
  }

  it('handles runtime server errors and logs the fatal error once', async (t) => {
    const cli = runCLI(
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
    assert.match(result.stderr, /RPC server error: Error: first failure/);
    assert.doesNotMatch(result.stderr, /second failure/);
    assert.match(result.stdout, /Shut down\./);
  });

  it('forces termination when cleanup fails', async (t) => {
    const cli = runCLI(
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
    assert.match(result.stderr, /Failed to close RPC server: Error: cleanup failure/);
  });

  it('forces termination when the shutdown deadline expires', async (t) => {
    const cli = runCLI(
      t,
      ['--port', '0'],
      `
        const { mock } = await import('node:test');
        mock.timers.enable({ apis: ['setTimeout'] });
        Server.prototype.close = function () { return this; };
        process.on('SIGTERM', () => {
          setImmediate(() => mock.timers.tick(10_000));
        });
      `,
    );
    await cli.ready;
    cli.child.kill('SIGTERM');
    const result = await cli.result();

    assert.equal(result.code, 1);
    assert.match(result.stderr, /RPC server shutdown timed out/);
  });
});
