import { appendFileSync } from 'node:fs';
import { Server } from '@modelcontextprotocol/sdk/server/index.js';
import { StdioServerTransport } from '@modelcontextprotocol/sdk/server/stdio.js';
import { CallToolRequestSchema, ListToolsRequestSchema } from '@modelcontextprotocol/sdk/types.js';

appendFileSync(process.env.SPARROW_MCP_TEST_LOG, `start:${process.pid}\n`);
const server = new Server({ name: 'sparrow-test', version: '1' }, { capabilities: { tools: {} } });
server.setRequestHandler(ListToolsRequestSchema, async () => ({
  tools: ['echo', 'fail', 'slow', 'large'].map((name) => ({
    name,
    description: `Test ${name}`,
    inputSchema: { type: 'object', properties: { text: { type: 'string' } } },
  })),
}));
server.setRequestHandler(CallToolRequestSchema, async (request) => {
  appendFileSync(process.env.SPARROW_MCP_TEST_LOG, `call:${request.params.name}\n`);
  if (request.params.name === 'slow') await new Promise((resolve) => setTimeout(resolve, 500));
  return {
    content: [
      {
        type: 'text',
        text:
          request.params.name === 'large'
            ? 'x'.repeat(100_000)
            : String(request.params.arguments?.text ?? process.env.SPARROW_MCP_TEST_ENV ?? 'echo'),
      },
    ],
    isError: request.params.name === 'fail',
  };
});
await server.connect(new StdioServerTransport());
