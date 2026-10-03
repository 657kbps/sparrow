import { createServer } from 'node:http';
import type { TestContext } from 'node:test';
import { Server } from '@modelcontextprotocol/sdk/server/index.js';
import { StreamableHTTPServerTransport } from '@modelcontextprotocol/sdk/server/streamableHttp.js';
import type { Transport } from '@modelcontextprotocol/sdk/shared/transport.js';
import { CallToolRequestSchema, ListToolsRequestSchema } from '@modelcontextprotocol/sdk/types.js';

/** Real, stateless MCP transport with test-controlled handlers and automatic cleanup. */
export async function startMcpServer(
  t: TestContext,
  configure: (server: Server) => void,
): Promise<string> {
  const instances = new Set<Server>();
  const http = createServer((req, res) => {
    void (async () => {
      if (req.method !== 'POST') {
        res.writeHead(405).end();
        return;
      }
      const instance = new Server(
        { name: 'sparrow-test', version: '1' },
        { capabilities: { tools: {} } },
      );
      instance.setRequestHandler(ListToolsRequestSchema, async () => ({
        tools: [{ name: 'echo', inputSchema: { type: 'object', properties: {} } }],
      }));
      instance.setRequestHandler(CallToolRequestSchema, async () => ({
        content: [{ type: 'text', text: 'echo' }],
      }));
      configure(instance);
      instances.add(instance);
      const transport = new StreamableHTTPServerTransport({ enableJsonResponse: true });
      await instance.connect(transport as Transport);
      res.on('close', () => {
        void instance.close();
        instances.delete(instance);
      });
      await transport.handleRequest(req, res);
    })().catch((error) => {
      if (!res.headersSent) res.writeHead(500);
      res.end(String(error));
    });
  });
  t.after(async () => {
    await Promise.all([...instances].map((instance) => instance.close()));
    http.closeAllConnections();
    await new Promise<void>((resolve, reject) =>
      http.close((error) => (error ? reject(error) : resolve())),
    );
  });
  http.listen(0, '127.0.0.1');
  await new Promise<void>((resolve, reject) => {
    http.once('listening', resolve);
    http.once('error', reject);
  });
  const address = http.address();
  if (address === null || typeof address === 'string') throw new Error('Missing MCP test port');
  return `http://127.0.0.1:${address.port}/mcp`;
}
