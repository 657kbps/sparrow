import assert from 'node:assert/strict';
import type { TestContext } from 'node:test';
import { describe, it } from 'node:test';
import type { Log } from '../logging/logger';
import type { RPCServer } from './server';
import { createRPCServer } from './server';

const createTestServer = (t: TestContext, logger?: Log) => {
  const rpc = createRPCServer({ port: 0, ...(logger === undefined ? {} : { logger }) });
  t.after(() => rpc.close());
  return rpc;
};

const postRPC = (rpc: RPCServer, payload: unknown) =>
  rpc.app.request('/rpc', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(payload),
  });

const startTestServer = async (rpc: RPCServer) => {
  const http = await rpc.start();
  const address = http.address();
  assert.ok(address && typeof address !== 'string');
  return { http, url: `http://127.0.0.1:${address.port}/rpc` };
};

describe('RPC requests', () => {
  it('authenticates before reading or applying the request body limit', async (t) => {
    const rpc = createRPCServer({ authToken: 'private-rpc-token' });
    t.after(() => rpc.close());
    const body = 'x'.repeat(4 * 1024 * 1024 + 1);
    const unauthorized = await rpc.app.request('/rpc', { method: 'POST', body });
    assert.equal(unauthorized.status, 401);
    const oversized = await rpc.app.request('/rpc', {
      method: 'POST',
      body,
      headers: { Authorization: 'Bearer private-rpc-token' },
    });
    assert.equal(oversized.status, 413);
  });

  it('returns method results', async (t) => {
    const rpc = createTestServer(t);
    rpc.addMethod('echo', (params) => params);

    const response = await postRPC(rpc, {
      jsonrpc: '2.0',
      id: 1,
      method: 'echo',
      params: { value: 42 },
    });

    assert.equal(response.status, 200);
    assert.deepEqual(await response.json(), { jsonrpc: '2.0', id: 1, result: { value: 42 } });
  });

  it('returns a protocol error for malformed JSON', async (t) => {
    const rpc = createTestServer(t);
    const response = await rpc.app.request('/rpc', { method: 'POST', body: '{' });

    assert.equal(response.status, 200);
    assert.deepEqual(await response.json(), {
      jsonrpc: '2.0',
      id: null,
      error: { code: -32700, message: 'Parse error' },
    });
  });

  it('rejects invalid requests and empty batches', async (t) => {
    const rpc = createTestServer(t);

    for (const payload of [{}, []]) {
      const response = await postRPC(rpc, payload);
      assert.deepEqual(await response.json(), {
        jsonrpc: '2.0',
        id: null,
        error: { code: -32600, message: 'Invalid Request' },
      });
    }
  });

  it('reports removed and unknown methods', async (t) => {
    const rpc = createTestServer(t);
    rpc.addMethod('echo', () => 'hello');
    rpc.removeMethod('echo');
    rpc.removeMethod('missing');

    const response = await postRPC(rpc, { jsonrpc: '2.0', id: 1, method: 'echo' });

    assert.deepEqual(await response.json(), {
      jsonrpc: '2.0',
      id: 1,
      error: { code: -32601, message: 'Method not found' },
    });
  });

  it('executes notifications without returning a body', async (t) => {
    const rpc = createTestServer(t);
    let calls = 0;
    rpc.addMethod('notify', () => calls++);

    const response = await postRPC(rpc, { jsonrpc: '2.0', method: 'notify' });

    assert.equal(calls, 1);
    assert.equal(response.status, 204);
    assert.equal(await response.text(), '');
  });

  it('returns batch results without notification responses', async (t) => {
    const rpc = createTestServer(t);
    rpc.addMethod('echo', (params) => params);

    const response = await postRPC(rpc, [
      { jsonrpc: '2.0', id: 1, method: 'echo', params: [1] },
      { jsonrpc: '2.0', method: 'echo', params: [2] },
      { jsonrpc: '2.0', id: 3, method: 'echo', params: [3] },
    ]);

    assert.deepEqual(await response.json(), [
      { jsonrpc: '2.0', id: 1, result: [1] },
      { jsonrpc: '2.0', id: 3, result: [3] },
    ]);
  });

  it('returns no content for notification-only batches', async (t) => {
    const rpc = createTestServer(t);
    let calls = 0;
    rpc.addMethod('notify', () => calls++);

    const response = await postRPC(rpc, [
      { jsonrpc: '2.0', method: 'notify' },
      { jsonrpc: '2.0', method: 'notify' },
    ]);

    assert.equal(calls, 2);
    assert.equal(response.status, 204);
    assert.equal(await response.text(), '');
  });
});

describe('RPC server lifecycle', { timeout: 5000 }, () => {
  it('preserves registered methods when closed without starting', async (t) => {
    const rpc = createTestServer(t);
    rpc.addMethod('echo', () => 'hello');

    await rpc.close();
    await rpc.close();

    assert.equal(rpc.server.hasMethod('echo'), true);
  });

  it('reuses the running server and serves requests over HTTP', async (t) => {
    const rpc = createTestServer(t);
    rpc.addMethod('echo', () => 'hello');
    const { http, url } = await startTestServer(rpc);

    assert.equal(await rpc.start(), http);
    const response = await fetch(url, {
      method: 'POST',
      headers: { Connection: 'close' },
      body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'echo' }),
    });
    assert.deepEqual(await response.json(), { jsonrpc: '2.0', id: 1, result: 'hello' });

    await rpc.close();
    assert.equal(http.listening, false);
    assert.equal(rpc.server.hasMethod('echo'), true);
  });

  it('shares concurrent startup and resolves only after listening', async (t) => {
    const rpc = createTestServer(t);
    const [first, second] = await Promise.all([rpc.start(), rpc.start()]);

    assert.equal(first, second);
    assert.equal(first.listening, true);
  });

  it('rejects listen errors and can retry after cleanup', async (t) => {
    const occupied = createTestServer(t);
    const { http } = await startTestServer(occupied);
    const address = http.address();
    assert.ok(address && typeof address !== 'string');

    const rpc = createRPCServer({ port: address.port });
    t.after(() => rpc.close());
    await assert.rejects(rpc.start(), { code: 'EADDRINUSE' });
    await rpc.close();
    await occupied.close();

    const restarted = await rpc.start();
    assert.equal(restarted.listening, true);
  });

  it('waits for pending startup before closing', async (t) => {
    const rpc = createTestServer(t);
    const starting = rpc.start();
    const closing = rpc.close();

    const http = await starting;
    await closing;
    assert.equal(http.listening, false);
  });

  it('shares concurrent close operations and blocks starting until closed', async (t) => {
    const rpc = createTestServer(t);
    const { http } = await startTestServer(rpc);

    const closing = rpc.close();
    assert.equal(rpc.close(), closing);
    await assert.rejects(rpc.start(), /while it is closing/);

    await closing;
    assert.equal(http.listening, false);
    await rpc.close();
  });

  it('closes silently when the reason is null or omitted', async (t) => {
    const logger = t.mock.fn((_level: string, _message: string, _fields?: unknown) => {});
    const rpc = createTestServer(t, logger);
    const { http } = await startTestServer(rpc);

    await rpc.close(null);
    await rpc.close();

    assert.equal(http.listening, false);
    assert.equal(logger.mock.callCount(), 0);
  });

  it('logs the first close reason once during concurrent shutdown', async (t) => {
    const logger = t.mock.fn((_level: string, _message: string, _fields?: unknown) => {});
    const rpc = createTestServer(t, logger);
    await startTestServer(rpc);

    const closing = rpc.close('SIGINT');
    assert.equal(rpc.close('SIGTERM'), closing);
    assert.deepEqual(
      logger.mock.calls.map((call) => call.arguments),
      [['info', 'RPC server shutdown started', { reason: 'SIGINT' }]],
    );

    await closing;
    assert.deepEqual(
      logger.mock.calls.map((call) => call.arguments),
      [
        ['info', 'RPC server shutdown started', { reason: 'SIGINT' }],
        ['info', 'RPC server shutdown completed'],
      ],
    );
  });

  it('accepts a close reason even if never started', async (t) => {
    const logger = t.mock.fn((_level: string, _message: string, _fields?: unknown) => {});
    const rpc = createTestServer(t, logger);
    rpc.addMethod('echo', () => 'hello');

    await rpc.close('server error');

    assert.equal(rpc.server.hasMethod('echo'), true);
    assert.deepEqual(
      logger.mock.calls.map((call) => call.arguments),
      [
        ['info', 'RPC server shutdown started', { reason: 'server error' }],
        ['info', 'RPC server shutdown completed'],
      ],
    );
  });

  it('can restart after closing without re-registering methods', async (t) => {
    const rpc = createTestServer(t);
    rpc.addMethod('echo', () => 'restarted');
    const first = await startTestServer(rpc);
    await rpc.close();

    const second = await startTestServer(rpc);

    assert.notEqual(first.http, second.http);
    const response = await fetch(second.url, {
      method: 'POST',
      headers: { Connection: 'close' },
      body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'echo' }),
    });
    assert.deepEqual(await response.json(), { jsonrpc: '2.0', id: 1, result: 'restarted' });
  });

  it('waits for active requests to complete before closing', async (t) => {
    const rpc = createTestServer(t);
    const started = Promise.withResolvers<void>();
    const release = Promise.withResolvers<string>();
    rpc.addMethod('wait', () => {
      started.resolve();
      return release.promise;
    });
    const { url } = await startTestServer(rpc);
    const response = fetch(url, {
      method: 'POST',
      headers: { Connection: 'close' },
      body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'wait' }),
    });

    try {
      await started.promise;
      const closing = rpc.close();
      assert.equal(rpc.server.hasMethod('wait'), true);
      release.resolve('done');

      assert.deepEqual(await (await response).json(), { jsonrpc: '2.0', id: 1, result: 'done' });
      await closing;
      assert.equal(rpc.server.hasMethod('wait'), true);
    } finally {
      release.resolve('done');
      await response;
    }
  });

  it('allows retrying a failed close without losing server state', async (t) => {
    const rpc = createTestServer(t);
    rpc.addMethod('echo', () => 'hello');
    const { http } = await startTestServer(rpc);
    const failure = new Error('close failed');
    const close = t.mock.method(http, 'close', (callback?: (error?: Error) => void) => {
      queueMicrotask(() => callback?.(failure));
      return http;
    });

    try {
      await assert.rejects(rpc.close(), failure);
      assert.equal(await rpc.start(), http);
      assert.equal(rpc.server.hasMethod('echo'), true);
    } finally {
      close.mock.restore();
    }

    await rpc.close();
    assert.equal(http.listening, false);
  });

  it('cleans up an HTTP server that was already stopped', async (t) => {
    const rpc = createTestServer(t);
    rpc.addMethod('echo', () => 'hello');
    const { http } = await startTestServer(rpc);
    await new Promise<void>((resolve, reject) => {
      http.close((error) => (error ? reject(error) : resolve()));
    });

    await rpc.close();
    assert.equal(rpc.server.hasMethod('echo'), true);
  });
});
