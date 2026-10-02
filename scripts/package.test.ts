import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { readdir, readFile, stat, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { createInterface } from 'node:readline';
import { test } from 'node:test';
import { PROTOCOL_VERSION } from '../core/protocol/state';
import { temporaryDirectory } from '../core/testing/support';
import { assertMatchingVersions, bundleCore, publishBinary } from './package';

test('requires identical Node and TUI versions', async () => {
  assert.doesNotThrow(() => assertMatchingVersions('0.1.0', '0.1.0'));
  assert.throws(() => assertMatchingVersions('0.1.0', '1.0.0'), /versions must match/);
  const manifest = JSON.parse(await readFile(new URL('../package.json', import.meta.url), 'utf8'));
  const cargo = await readFile(new URL('../Cargo.toml', import.meta.url), 'utf8');
  const tuiVersion = cargo.match(/^version = "([^"]+)"$/m)?.[1];
  assert.equal(manifest.version, '0.1.0');
  assert.equal(tuiVersion, manifest.version);
});

test('publishes executables atomically and preserves the previous release on failure', async (t) => {
  const root = await temporaryDirectory(t);
  const source = path.join(root, 'compiled');
  const dist = path.join(root, 'dist');
  await writeFile(source, 'new binary');
  const output = await publishBinary(source, dist);
  assert.equal(await readFile(output, 'utf8'), 'new binary');
  assert.equal((await stat(output)).mode & 0o777, 0o755);
  await assert.rejects(publishBinary(path.join(root, 'missing'), dist));
  assert.equal(await readFile(output, 'utf8'), 'new binary');
  assert.deepEqual(await readdir(dist), ['sparrow']);
});

test('bundled core initializes outside the checkout and stops on parent EOF', {
  timeout: 30_000,
}, async (t) => {
  const home = await temporaryDirectory(t);
  const bundle = path.join(home, 'core.cjs');
  await bundleCore(bundle);
  const child = spawn(process.execPath, [bundle, '--port', '0'], {
    cwd: home,
    env: {
      ...process.env,
      HOME: home,
      XDG_CONFIG_HOME: path.join(home, '.config'),
      XDG_DATA_HOME: path.join(home, '.local/share'),
      SPARROW_LOG_DIR: path.join(home, 'logs'),
      SPARROW_MANAGED: '1',
      OPENAI_API_KEY: 'test-key',
    },
    stdio: ['pipe', 'pipe', 'pipe'],
  });
  const exited = once(child, 'close');
  t.after(async () => {
    if (child.exitCode === null && child.signalCode === null) child.kill('SIGKILL');
    await exited;
  });
  let stderr = '';
  child.stderr.on('data', (chunk) => {
    stderr += chunk;
  });
  const lines = createInterface({ input: child.stdout });
  const [line] = await Promise.race([
    once(lines, 'line'),
    exited.then(() => {
      throw new Error(`Core exited before handshake: ${stderr}`);
    }),
  ]);
  lines.close();
  const ready = JSON.parse(line);
  assert.equal(ready.protocolVersion, PROTOCOL_VERSION);
  assert.ok(ready.port > 0);
  const response = await fetch(`http://127.0.0.1:${ready.port}/rpc`, {
    method: 'POST',
    headers: { 'content-type': 'application/json', authorization: `Bearer ${ready.token}` },
    body: JSON.stringify({
      jsonrpc: '2.0',
      id: 1,
      method: 'agent.initialize',
      params: { protocolVersion: PROTOCOL_VERSION, resume: false },
    }),
  });
  assert.equal(response.status, 200);
  const rpc = await response.json();
  assert.equal(rpc.error, undefined);
  assert.equal(rpc.result.cwd, home);
  assert.equal(rpc.result.busy, false);
  assert.deepEqual(rpc.result.items, []);
  child.stdin.end();
  const [code, signal] = await exited;
  assert.equal(code, 0, stderr);
  assert.equal(signal, null);
  assert.equal(stderr, '');
});
