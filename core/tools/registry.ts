import type { Api, Model, Tool, ToolResultMessage } from '@earendil-works/pi-ai';
import { log } from '../logging/logger';

export interface ToolContext {
  cwd: string;
  signal: AbortSignal;
  model?: Model<Api>;
  /** Each group contains aliases for one target; every target must be authorized. */
  authorize?(tool: string, args: unknown, targets?: string[][]): Promise<void>;
}

export interface AgentTool {
  declaration: Tool;
  execute(id: string, args: unknown, context: ToolContext): Promise<ToolResultMessage>;
  close?(): Promise<void>;
}

/** Add tools through declarations/executors, without changing the agent loop or RPC. */
export class ToolRegistry {
  private readonly tools = new Map<string, AgentTool>();

  constructor(tools: AgentTool[]) {
    for (const tool of tools) {
      if (this.tools.has(tool.declaration.name))
        throw new Error(`Duplicate tool: ${tool.declaration.name}`);
      this.tools.set(tool.declaration.name, tool);
    }
  }

  declarations(): Tool[] {
    return [...this.tools.values()].map((tool) => tool.declaration);
  }

  async close(): Promise<void> {
    await Promise.all([...this.tools.values()].map((tool) => tool.close?.()));
  }

  async execute(
    name: string,
    id: string,
    args: unknown,
    context: ToolContext,
  ): Promise<ToolResultMessage> {
    try {
      const tool = this.tools.get(name);
      if (tool === undefined) throw new Error(`Unknown tool: ${name}`);
      if (context.signal.aborted) throw new Error('Tool execution cancelled');
      // MCP resolves and gates its real server/tool target inside the proxy.
      if (name !== 'mcp') await context.authorize?.(name, args);
      if (context.signal.aborted) throw new Error('Tool execution cancelled');
      const started = Date.now();
      log('info', 'Tool execution started', { tool: name, toolCallId: id });
      const result = await tool.execute(id, args, context);
      if (result.role !== 'toolResult' || result.toolCallId !== id || result.toolName !== name) {
        throw new Error('Tool executor returned a mismatched call identity');
      }
      log(result.isError ? 'warn' : 'info', 'Tool execution completed', {
        tool: name,
        toolCallId: id,
        durationMs: Date.now() - started,
        isError: result.isError,
      });
      return result;
    } catch (error) {
      log('warn', 'Tool execution failed', {
        tool: name,
        toolCallId: id,
        errorType: error instanceof Error ? error.name : typeof error,
      });
      return {
        role: 'toolResult',
        toolCallId: id,
        toolName: name,
        content: [{ type: 'text', text: error instanceof Error ? error.message : String(error) }],
        isError: true,
        timestamp: Date.now(),
      };
    }
  }
}
