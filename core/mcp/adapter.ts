import path from 'node:path';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { SSEClientTransport } from '@modelcontextprotocol/sdk/client/sse.js';
import { StdioClientTransport } from '@modelcontextprotocol/sdk/client/stdio.js';
import { StreamableHTTPClientTransport } from '@modelcontextprotocol/sdk/client/streamableHttp.js';
import type { Transport } from '@modelcontextprotocol/sdk/shared/transport.js';
import type { Tool } from '@modelcontextprotocol/sdk/types.js';
import { CallToolResultSchema } from '@modelcontextprotocol/sdk/types.js';
import { z } from 'zod';
import type { McpServerState } from '../protocol/state';
import type { AgentTool, ToolContext } from '../tools/registry';
import { toolResult } from '../tools/result';
import { truncateHead } from '../tools/truncate';
import type { McpConfig, McpServer } from './config';
import type { McpManagement } from './management';

const inputSchema = z
  .strictObject({
    server: z.string().optional(),
    connect: z.string().optional(),
    search: z.string().min(1).optional(),
    describe: z.string().optional(),
    tool: z.string().optional(),
    args: z.record(z.string(), z.unknown()).default({}),
    limit: z.int().positive().max(100).default(20),
  })
  .superRefine((input, ctx) => {
    if (
      [input.connect, input.search, input.describe, input.tool].filter(
        (value) => value !== undefined,
      ).length > 1
    )
      ctx.addIssue({
        code: 'custom',
        message: 'Specify only one of connect, search, describe or tool',
      });
  });

interface ServerState {
  definition: McpServer;
  client: Client | null;
  pending: Promise<Client> | null;
  tools: Tool[];
  timer: NodeJS.Timeout | null;
  active: number;
  controller: AbortController | null;
  closing: Promise<void> | null;
  toolsKnown: boolean;
  failed: boolean;
}

/** Cancel only this waiter, not the shared connection owned by another operation. */
async function waitForConnection<T>(pending: Promise<T>, signal: AbortSignal): Promise<T> {
  if (signal.aborted) throw new Error('MCP connection cancelled');
  let abort: () => void = () => {};
  const cancelled = new Promise<never>((_, reject) => {
    abort = () => reject(new Error('MCP connection cancelled'));
    signal.addEventListener('abort', abort, { once: true });
    if (signal.aborted) abort();
  });
  try {
    return await Promise.race([pending, cancelled]);
  } finally {
    signal.removeEventListener('abort', abort);
  }
}

/** Single model-facing proxy, lazy transports and session-owned cleanup. */
export class McpAdapter implements McpManagement {
  private readonly servers = new Map<string, ServerState>();
  private readonly listeners = new Set<() => void>();
  private closed = false;

  constructor(
    private readonly config: McpConfig,
    private readonly cwd: string,
  ) {
    for (const [name, definition] of Object.entries(config.mcpServers)) {
      this.servers.set(name, {
        definition: structuredClone(definition),
        client: null,
        pending: null,
        tools: [],
        timer: null,
        active: 0,
        controller: null,
        closing: null,
        toolsKnown: false,
        failed: false,
      });
    }
  }

  onChanged(listener: () => void): void {
    this.listeners.add(listener);
  }

  private changed(): void {
    for (const listener of this.listeners) listener();
  }

  snapshots(): McpServerState[] {
    return [...this.servers].map(([name, state]) => ({
      name,
      enabled: !state.definition.disabled,
      status: state.definition.disabled
        ? 'disabled'
        : state.pending
          ? 'connecting'
          : state.client
            ? 'connected'
            : state.failed
              ? 'failed'
              : 'not-connected',
      toolsKnown: state.toolsKnown,
      tools: state.tools.map((tool) => tool.name),
    }));
  }

  /** Explicit UI actions do not consult model permission rules or modify config. */
  setEnabled(name: string, enabled: boolean): void {
    if (this.closed) throw new Error('MCP adapter is closed');
    const state = this.servers.get(name);
    if (!state) throw new Error(`Unknown MCP server: ${name}`);
    if (state.definition.disabled === !enabled) return;
    state.definition.disabled = !enabled;
    state.failed = false;
    if (!enabled) void this.disconnect(state);
    this.changed();
  }

  discover(name: string): void {
    const state = this.state(name);
    if (state.pending && state.closing === null) return;
    state.active++;
    void (async () => {
      try {
        await this.connect(name, new AbortController().signal);
      } catch {
        // Connection status reports failure without leaking remote diagnostics.
      } finally {
        state.active--;
        this.idle(state);
        this.changed();
      }
    })();
  }

  private disconnect(state: ServerState): Promise<void> {
    if (state.closing) return state.closing;
    if (state.timer) clearTimeout(state.timer);
    state.timer = null;
    state.controller?.abort();
    const client = state.client;
    state.client = null;
    const pending = state.pending;
    state.closing = (async () => {
      await client?.close().catch(() => {});
      await pending?.catch(() => {});
    })().finally(() => {
      state.closing = null;
      this.changed();
    });
    return state.closing;
  }

  tool(): AgentTool {
    return {
      declaration: {
        name: 'mcp',
        description:
          'MCP gateway. {} shows status; {server} lists tools; {connect} connects; {search,server?} searches tool names/descriptions; {describe,server?} shows a schema; {tool,server?,args} calls a tool. Qualified names are server:tool. Discovery may connect servers on first use. Do not automatically retry failed tool calls: they may have run.',
        parameters: {
          type: 'object',
          properties: {
            server: { type: 'string' },
            connect: { type: 'string' },
            search: { type: 'string' },
            describe: { type: 'string' },
            tool: { type: 'string' },
            args: { type: 'object', additionalProperties: true },
            limit: { type: 'integer', minimum: 1, maximum: 100 },
          },
          additionalProperties: false,
        },
      },
      execute: (id, args, context) => this.execute(id, args, context),
      close: () => this.close(),
    };
  }

  private state(name: string): ServerState {
    const state = this.servers.get(name);
    if (this.closed) throw new Error('MCP adapter is closed');
    if (!state) throw new Error(`Unknown MCP server: ${name}`);
    if (state.definition.disabled) throw new Error(`MCP server is disabled: ${name}`);
    return state;
  }

  private transport(definition: McpServer): Transport {
    if (definition.command !== undefined) {
      const env: Record<string, string> = {};
      if (definition.inheritEnv) {
        for (const [key, value] of Object.entries(process.env))
          if (value !== undefined) env[key] = value;
      }
      Object.assign(env, definition.env);
      return new StdioClientTransport({
        command: definition.command,
        args: definition.args,
        env,
        cwd: path.resolve(this.cwd, definition.cwd ?? '.'),
        stderr: 'ignore',
      });
    }
    const url = new URL(definition.url as string);
    const requestInit = { headers: definition.headers };
    return definition.type === 'sse'
      ? new SSEClientTransport(url, {
          requestInit,
          eventSourceInit: {
            fetch: (url, init) => {
              const headers = new Headers(init?.headers);
              for (const [key, value] of Object.entries(definition.headers))
                headers.set(key, value);
              return fetch(url, { ...init, headers });
            },
          },
        })
      : (new StreamableHTTPClientTransport(url, { requestInit }) as Transport);
  }

  private async connect(name: string, signal: AbortSignal): Promise<Client> {
    const state = this.state(name);
    if (state.closing) await waitForConnection(state.closing, signal);
    this.state(name);
    if (state.timer) clearTimeout(state.timer);
    state.timer = null;
    if (signal.aborted) throw new Error('MCP connection cancelled');
    if (state.client) return state.client;
    if (state.pending) return waitForConnection(state.pending, signal);
    state.controller = new AbortController();
    const connectionSignal = AbortSignal.any([signal, state.controller.signal]);
    state.failed = false;
    state.pending = (async () => {
      const client = new Client({ name: 'sparrow', version: '0.1.0' });
      try {
        // SSE can wait inside transport.start(), before the SDK request timeout starts.
        const deadline = AbortSignal.any([
          connectionSignal,
          AbortSignal.timeout(this.config.settings.timeoutMs),
        ]);
        let abort: () => void = () => {};
        const cancelled = new Promise<never>((_, reject) => {
          abort = () => reject(new Error('MCP connection cancelled or timed out'));
          deadline.addEventListener('abort', abort, { once: true });
          if (deadline.aborted) abort();
        });
        try {
          await Promise.race([
            client.connect(this.transport(state.definition), {
              signal: deadline,
              timeout: this.config.settings.timeoutMs,
            }),
            cancelled,
          ]);
        } finally {
          deadline.removeEventListener('abort', abort);
        }
        const tools: Tool[] = [];
        let cursor: string | undefined;
        const cursors = new Set<string>();
        do {
          const page = await client.listTools(cursor === undefined ? {} : { cursor }, {
            signal: connectionSignal,
            timeout: this.config.settings.timeoutMs,
          });
          tools.push(...page.tools);
          cursor = page.nextCursor;
          if (cursor !== undefined && cursors.has(cursor))
            throw new Error('MCP server repeated a tool-list cursor');
          if (cursor !== undefined) cursors.add(cursor);
          if (tools.length > 10_000 || cursors.size > 100)
            throw new Error('MCP tool catalog is too large');
        } while (cursor !== undefined);
        if (this.closed || connectionSignal.aborted || state.definition.disabled)
          throw new Error('MCP connection cancelled');
        state.tools = tools;
        state.toolsKnown = true;
        state.client = client;
        client.onclose = () => {
          if (state.client === client) {
            state.client = null;
            state.failed = true;
            this.changed();
          }
        };
        return client;
      } catch (error) {
        state.failed = !this.closed && !connectionSignal.aborted && !state.definition.disabled;
        await client.close().catch(() => {});
        throw error;
      }
    })();
    this.changed();
    try {
      return await state.pending;
    } finally {
      state.pending = null;
      this.changed();
    }
  }

  private idle(state: ServerState): void {
    if (state.timer) clearTimeout(state.timer);
    state.timer = null;
    if (
      this.closed ||
      state.definition.disabled ||
      state.client === null ||
      state.active > 0 ||
      this.config.settings.idleTimeoutMs === 0
    )
      return;
    state.timer = setTimeout(() => {
      state.timer = null;
      const client = state.client;
      state.client = null;
      void client?.close().catch(() => {});
      this.changed();
    }, this.config.settings.idleTimeoutMs);
    state.timer.unref();
  }

  private resolve(tool: string, server?: string): { server: string; tool: string } {
    if (server !== undefined) {
      const prefix = `${server}:`;
      return { server, tool: tool.startsWith(prefix) ? tool.slice(prefix.length) : tool };
    }
    const colon = tool.indexOf(':');
    if (colon !== -1) return { server: tool.slice(0, colon), tool: tool.slice(colon + 1) };
    const candidates = [...this.servers.keys()].sort((a, b) => b.length - a.length);
    const prefixed = candidates.find((name) => tool.startsWith(`${name}_`));
    if (prefixed) return { server: prefixed, tool: tool.slice(prefixed.length + 1) };
    const found = [...this.servers].filter(
      ([, state]) => !state.definition.disabled && state.tools.some((entry) => entry.name === tool),
    );
    if (found.length === 1 && found[0]) return { server: found[0][0], tool };
    throw new Error(
      'Use server:tool or provide an explicit server for an unknown or ambiguous tool',
    );
  }

  private async authorize(context: ToolContext, args: unknown, targets: string[][]): Promise<void> {
    if (!context.authorize) throw new Error('MCP requires a permission authorizer');
    await context.authorize('mcp', args, targets);
  }

  private async execute(id: string, args: unknown, context: ToolContext) {
    if (this.closed) throw new Error('MCP adapter is closed');
    if (context.signal.aborted) throw new Error('MCP execution cancelled');
    const input = inputSchema.parse(args);
    const operation =
      input.tool !== undefined
        ? 'call'
        : input.describe !== undefined
          ? 'describe'
          : input.search !== undefined
            ? 'search'
            : input.connect !== undefined
              ? 'connect'
              : input.server !== undefined
                ? 'list'
                : 'status';
    if (operation === 'status') {
      await this.authorize(context, args, [['mcp_status']]);
      return toolResult(
        'mcp',
        id,
        JSON.stringify(
          this.snapshots().map((server) => ({
            name: server.name,
            status: server.status,
            toolCount: server.tools.length,
          })),
          null,
          2,
        ),
      );
    }
    if (input.tool !== undefined) {
      const target = this.resolve(input.tool, input.server);
      const state = this.state(target.server);
      await this.authorize(
        context,
        { server: target.server, tool: target.tool, args: input.args },
        [
          [
            'mcp_call',
            target.tool,
            target.server,
            `${target.server}_${target.tool}`,
            `${target.server}:${target.tool}`,
          ],
        ],
      );
      state.active++;
      try {
        const client = await this.connect(target.server, context.signal);
        this.state(target.server);
        if (!state.tools.some((tool) => tool.name === target.tool))
          throw new Error(`Unknown MCP tool: ${target.server}:${target.tool}`);
        const result = CallToolResultSchema.parse(
          await client.callTool(
            { name: target.tool, arguments: input.args },
            CallToolResultSchema,
            {
              signal: AbortSignal.any([context.signal, state.controller?.signal ?? context.signal]),
              timeout: this.config.settings.timeoutMs,
            },
          ),
        );
        const content: ReturnType<typeof toolResult>['content'] = [];
        let text = '';
        for (const part of result.content) {
          if (
            part.type === 'image' &&
            context.model?.input.includes('image') &&
            part.data.length <= 14_000_000
          )
            content.push({ type: 'image', data: part.data, mimeType: part.mimeType });
          else
            text += `${part.type === 'text' ? part.text : part.type === 'image' ? '[MCP image omitted: unsupported model or image too large]' : JSON.stringify(part)}\n`;
        }
        if (result.structuredContent) text += JSON.stringify(result.structuredContent);
        const truncated = truncateHead(text);
        content.unshift({
          type: 'text',
          text: truncated.content + (truncated.truncated ? '\n[MCP output truncated]' : ''),
        });
        return { ...toolResult('mcp', id, '', result.isError === true), content };
      } catch (error) {
        if (context.signal.aborted)
          throw new Error('MCP call cancelled; it may have run. Do not automatically retry.');
        // Transport errors can contain remote secrets. Keep them out of conversation and logs.
        throw new Error('MCP call failed; it may have run. Do not automatically retry.', {
          cause: error,
        });
      } finally {
        state.active--;
        this.idle(state);
      }
    }
    const names =
      input.connect !== undefined
        ? [input.connect]
        : input.server !== undefined
          ? [input.server]
          : [...this.servers]
              .filter(([, state]) => !state.definition.disabled)
              .map(([name]) => name);
    const targets =
      names.length === 0 ? [[`mcp_${operation}`]] : names.map((name) => [`mcp_${operation}`, name]);
    await this.authorize(context, args, targets);
    const catalog: Array<{ name: string; server: string; tool: Tool }> = [];
    const failures: string[] = [];
    for (const name of names) {
      const state = this.state(name);
      state.active++;
      try {
        await this.connect(name, context.signal);
        for (const tool of state.tools)
          catalog.push({ name: `${name}:${tool.name}`, server: name, tool });
      } catch {
        if (context.signal.aborted) throw new Error('MCP discovery cancelled');
        failures.push(name);
      } finally {
        state.active--;
        this.idle(state);
      }
    }
    if (input.describe !== undefined) {
      const target = this.resolve(input.describe, input.server);
      const found = catalog.find(
        (entry) => entry.server === target.server && entry.tool.name === target.tool,
      );
      if (!found) throw new Error('MCP tool not found or server could not connect');
      return toolResult(
        'mcp',
        id,
        truncateHead(
          JSON.stringify(
            { ...found.tool, name: found.name, nameOnServer: found.tool.name },
            null,
            2,
          ),
        ).content,
      );
    }
    const query = input.search?.toLowerCase();
    const selected = catalog.filter(
      (entry) =>
        query === undefined ||
        `${entry.name} ${entry.tool.description ?? ''}`.toLowerCase().includes(query),
    );
    return toolResult(
      'mcp',
      id,
      truncateHead(
        JSON.stringify(
          {
            tools: selected
              .slice(0, input.limit)
              .map((entry) => ({ name: entry.name, description: entry.tool.description })),
            total: selected.length,
            failedServers: failures,
          },
          null,
          2,
        ),
      ).content,
      failures.length > 0,
    );
  }

  async close(): Promise<void> {
    if (this.closed) return;
    this.closed = true;
    await Promise.all([...this.servers.values()].map((state) => this.disconnect(state)));
    this.listeners.clear();
  }
}
