import { readFile } from 'node:fs/promises';
import path from 'node:path';
import { z } from 'zod';
import { isMissingFile } from '../storage/files';

export const mcpServerSchema = z
  .strictObject({
    command: z.string().min(1).optional(),
    args: z.array(z.string()).default([]),
    env: z.record(z.string(), z.string()).default({}),
    inheritEnv: z.boolean().default(true),
    cwd: z.string().min(1).optional(),
    url: z.url({ protocol: /^https?$/ }).optional(),
    type: z.enum(['stdio', 'http', 'sse']).optional(),
    headers: z.record(z.string(), z.string()).default({}),
    disabled: z.boolean().default(false),
  })
  .superRefine((server, ctx) => {
    if ((server.command === undefined) === (server.url === undefined))
      ctx.addIssue({ code: 'custom', message: 'Specify exactly one of command or url' });
    if (
      (server.type === 'stdio' && server.command === undefined) ||
      (server.type !== undefined && server.type !== 'stdio' && server.url === undefined)
    )
      ctx.addIssue({ code: 'custom', message: 'Transport type does not match command/url' });
  });
export const mcpConfigSchema = z.strictObject({
  mcpServers: z.record(z.string().regex(/^[A-Za-z0-9_-]+$/), mcpServerSchema).default({}),
  settings: z
    .strictObject({
      timeoutMs: z.int().positive().max(600_000).default(60_000),
      idleTimeoutMs: z.int().nonnegative().default(600_000),
    })
    .prefault({}),
});
export type McpConfig = z.infer<typeof mcpConfigSchema>;
export type McpServer = z.infer<typeof mcpServerSchema>;

export async function loadMcpConfig(home: string): Promise<McpConfig> {
  const file = path.join(home, '.config/sparrow/mcp.json');
  let raw: string;
  try {
    raw = await readFile(file, 'utf8');
  } catch (error) {
    if (isMissingFile(error)) return mcpConfigSchema.parse({});
    throw error;
  }
  try {
    return mcpConfigSchema.parse(JSON.parse(raw));
  } catch (error) {
    throw new Error(`Invalid MCP configuration in ${file}`, { cause: error });
  }
}
