import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { readdir, readFile, stat, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { createInterface } from 'node:readline';
import { test } from 'node:test';
import { gunzipSync } from 'node:zlib';
import { imageSize } from 'image-size';
import type { AgentState } from '../core/protocol/state';
import { PROTOCOL_VERSION } from '../core/protocol/state';
import { createRPCServer } from '../core/rpc/server';
import { bmpBytes } from '../core/testing/images';
import { temporaryDirectory, testModels, writeSettings } from '../core/testing/support';
import {
  archiveCore,
  assertMatchingVersions,
  buildCoreExecutable,
  bundleCore,
  publishBinary,
} from './package';

test('requires identical Node and TUI versions', async () => {
  assert.doesNotThrow(() => assertMatchingVersions('0.1.0', '0.1.0'));
  assert.throws(() => assertMatchingVersions('0.1.0', '1.0.0'), /versions must match/);
  const manifest = JSON.parse(await readFile(new URL('../package.json', import.meta.url), 'utf8'));
  const cargo = await readFile(new URL('../Cargo.toml', import.meta.url), 'utf8');
  const tuiVersion = cargo.match(/^version = "([^"]+)"$/m)?.[1];
  assert.equal(manifest.version, '0.1.0');
  assert.equal(tuiVersion, manifest.version);
});

test('archives the core as gzip with a trailer that reports its uncompressed size', async (t) => {
  const root = await temporaryDirectory(t);
  const source = path.join(root, 'sparrow-core');
  const archive = path.join(root, 'sparrow-core.gz');
  const contents = 'bundled core binary';
  await writeFile(source, contents);
  await archiveCore(source, archive);
  const compressed = await readFile(archive);
  assert.equal(gunzipSync(compressed).toString(), contents);
  assert.equal(compressed.readUInt32LE(compressed.length - 4), contents.length);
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

for (const variant of ['bundled', 'SEA'] as const) {
  test(`${variant} core initializes outside the checkout and stops on parent EOF`, {
    timeout: 30_000,
    skip: variant === 'SEA' && !['linux', 'darwin'].includes(process.platform),
  }, async (t) => {
    const home = await temporaryDirectory(t);
    const upstream = createRPCServer();
    t.after(() => upstream.close());
    const requests: {
      messages: {
        role: string;
        content?: string | { type: string; image_url?: { url: string } }[];
      }[];
      tools: { function: { name: string; description: string } }[];
    }[] = [];
    upstream.app.post('/v1/chat/completions', async (c) => {
      requests.push(await c.req.json());
      const first = requests.length === 1;
      const delta = first
        ? {
            role: 'assistant',
            tool_calls: [
              {
                index: 0,
                id: 'bundled-bash',
                type: 'function',
                function: {
                  name: 'bash',
                  arguments: JSON.stringify({
                    command: "printf 'x%.0s' {1..33000}; printf '\\nBUNDLED-BASH\\n'",
                  }),
                },
              },
              {
                index: 1,
                id: 'bundled-image',
                type: 'function',
                function: { name: 'read', arguments: JSON.stringify({ path: 'image.bmp' }) },
              },
              {
                index: 2,
                id: 'bundled-text',
                type: 'function',
                function: { name: 'read', arguments: JSON.stringify({ path: 'text.txt' }) },
              },
            ],
          }
        : { role: 'assistant', content: 'done' };
      const completion = (delta: unknown, finishReason: string | null) => ({
        id: 'bundle-response',
        object: 'chat.completion.chunk',
        created: 1,
        model: 'deepseek-flash',
        choices: [{ index: 0, delta, finish_reason: finishReason }],
      });
      const chunks = [completion(delta, null), completion({}, first ? 'tool_calls' : 'stop')];
      return c.body(
        `${chunks.map((chunk) => `data: ${JSON.stringify(chunk)}\n\n`).join('')}data: [DONE]\n\n`,
        200,
        { 'Content-Type': 'text/event-stream' },
      );
    });
    const upstreamHttp = await upstream.start();
    const address = upstreamHttp.address();
    assert.ok(address && typeof address !== 'string');
    const models = testModels();
    assert.ok(models.providers.deepseek);
    models.providers.deepseek.baseUrl = `http://127.0.0.1:${address.port}/v1`;
    for (const model of models.providers.deepseek.models) model.input = ['text', 'image'];
    await writeSettings(home, undefined, models);
    await writeFile(path.join(home, 'image.bmp'), bmpBytes());
    await writeFile(path.join(home, 'text.txt'), 'BUNDLED-READ');
    const bundle = path.join(home, 'core.cjs');
    const executable = variant === 'SEA' ? (await buildCoreExecutable(home)).binary : null;
    if (executable === null) await bundleCore(bundle);
    const bundledSource = await readFile(bundle, 'utf8');
    assert.match(bundledSource, /pi-coding-agent 0\.87\.1 and 0\.99\.2/);
    assert.doesNotMatch(bundledSource, /__sparrowModuleUrl/);
    assert.match(bundledSource, /Copyright \(c\) 2025 Mario Zechner/);
    assert.match(bundledSource, /Copyright 2023, Silvia O'Dwyer/);
    assert.match(bundledSource, /2013-Present Aditya Yadav/);
    assert.match(bundledSource, /Copyright \(c\) 2024 Anthropic, PBC/);
    assert.match(bundledSource, /web-tree-sitter/);
    assert.match(bundledSource, /tree-sitter-bash/);
    assert.match(bundledSource, /Copyright \(c\) 2017 Max Brunsfeld/);
    assert.match(bundledSource, /Copyright \(c\) 2018 Max Brunsfeld/);
    assert.match(bundledSource, /WASM loader embeds the binary/);
    const child = spawn(
      executable ?? process.execPath,
      [...(executable === null ? [bundle] : []), '--port', '0'],
      {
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
      },
    );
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
    let id = 1;
    const call = async (method: string, params: unknown = {}): Promise<AgentState> => {
      const response = await fetch(`http://127.0.0.1:${ready.port}/rpc`, {
        method: 'POST',
        headers: { 'content-type': 'application/json', authorization: `Bearer ${ready.token}` },
        body: JSON.stringify({ jsonrpc: '2.0', id: ++id, method, params }),
      });
      assert.equal(response.status, 200);
      const rpc = await response.json();
      assert.equal(rpc.error, undefined);
      return rpc.result;
    };
    await call('agent.prompt', { text: 'Run bash and read text and an image' });
    let state = await call('agent.state');
    for (let attempt = 0; state.busy && attempt < 300; attempt++) {
      if (state.permissionRequest) {
        await call('permission.respond', {
          id: state.permissionRequest.id,
          decision: 'allow_once',
        });
      }
      await new Promise((resolve) => setTimeout(resolve, 10));
      state = await call('agent.state');
    }
    assert.equal(state.busy, false);
    assert.equal(state.error, null);
    assert.equal(requests.length, 2);
    assert.match(
      requests[0]?.tools.find((tool) => tool.function.name === 'bash')?.function.description ?? '',
      /50KB/,
    );
    const toolOutput = requests[1]?.messages.find((message) => message.role === 'tool')?.content;
    assert.equal(toolOutput, `${'x'.repeat(33000)}\nBUNDLED-BASH\n`);
    assert.equal(
      requests[1]?.messages.filter((message) => message.role === 'tool').at(-1)?.content,
      'BUNDLED-READ',
    );
    const attachment = requests[1]?.messages
      .flatMap((message) => (Array.isArray(message.content) ? message.content : []))
      .find((part) => part.type === 'image_url')?.image_url?.url;
    assert.ok(attachment);
    assert.match(attachment, /^data:image\/png;base64,/);
    assert.deepEqual(imageSize(Buffer.from(attachment.split(',')[1] ?? '', 'base64')), {
      width: 1,
      height: 1,
      type: 'png',
    });
    assert.doesNotMatch(JSON.stringify(state), /data:image\/|base64/);
    child.stdin.end();
    const [code, signal] = await exited;
    assert.equal(code, 0, stderr);
    assert.equal(signal, null);
    assert.equal(stderr, '');
  });
}
