import assert from 'node:assert/strict';
import { mkdir, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { it } from 'node:test';
import { temporaryDirectory } from '../testing/support';
import { McpAdapter } from './adapter';
import { mcpConfigSchema } from './config';

it('passes npx arguments unchanged, including empty args and explicitly configured options', {
  timeout: 5000,
  skip: process.platform === 'win32',
}, async (t) => {
  const cwd = await temporaryDirectory(t);
  const target = path.join(cwd, 'nested');
  await mkdir(target);
  const command = path.join(cwd, 'npx');
  const fixture = new URL('./fixtures/cwd.mjs', import.meta.url).href;
  // A local npx-named executable captures argv without npm or network dependencies.
  await writeFile(command, `#!/usr/bin/env node\nawait import(${JSON.stringify(fixture)});\n`, {
    mode: 0o700,
  });
  for (const args of [[], ['-y', 'mcp-searxng'], ['--global', '--', 'argument with spaces']]) {
    const expected = [...args];
    const config = mcpConfigSchema.parse({
      mcpServers: { test: { command, args, cwd: 'nested' } },
      settings: { timeoutMs: 2000 },
    });
    const adapter = new McpAdapter(config, cwd);
    t.after(() => adapter.close());
    const result = await adapter.tool().execute(
      'cwd',
      { tool: 'test:cwd' },
      {
        cwd,
        signal: t.signal,
        authorize: async () => {},
      },
    );
    const content = result.content[0];
    assert.ok(content && content.type === 'text');
    assert.deepEqual(JSON.parse(content.text), { cwd: target, args: expected });
    assert.equal(result.isError, false);
    assert.deepEqual(config.mcpServers.test?.args, expected);
    assert.deepEqual(args, expected);
    await adapter.close();
  }
});
