import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import { it } from 'node:test';
import { McpAdapter } from './adapter';
import { mcpConfigSchema } from './config';

it('bounds SSE startup even when the server never sends response headers', {
  timeout: 5000,
}, async (t) => {
  const http = createServer(() => {});
  http.listen(0, '127.0.0.1');
  await new Promise<void>((resolve) => http.once('listening', resolve));
  t.after(async () => {
    http.closeAllConnections();
    await new Promise<void>((resolve, reject) =>
      http.close((error) => (error ? reject(error) : resolve())),
    );
  });
  const address = http.address();
  assert.ok(address && typeof address !== 'string');
  const adapter = new McpAdapter(
    mcpConfigSchema.parse({
      settings: { timeoutMs: 30 },
      mcpServers: { hanging: { type: 'sse', url: `http://127.0.0.1:${address.port}/mcp` } },
    }),
    process.cwd(),
  );
  t.after(() => adapter.close());
  const result = await adapter
    .tool()
    .execute(
      'connect',
      { connect: 'hanging' },
      { cwd: process.cwd(), signal: new AbortController().signal, authorize: async () => {} },
    );
  assert.equal(result.isError, true);
  assert.match(JSON.stringify(result.content), /hanging/);
  await adapter.close();
});
