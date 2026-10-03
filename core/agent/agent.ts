import { randomUUID } from 'node:crypto';
import type { AssistantMessage, Context } from '@earendil-works/pi-ai';
import type { Config } from '../config/schema';
import { log, redactText } from '../logging/logger';
import type { McpManagement } from '../mcp/management';
import type { ModelStream } from '../models/provider';
import { streamModel } from '../models/provider';
import type { ModelConnection } from '../models/resolver';
import { resolveModel } from '../models/resolver';
import type { ModelsConfig } from '../models/schema';
import { nextModel, nextThinking, resolvedThinking, resumedConfig } from '../models/selection';
import { PermissionManager } from '../permissions/manager';
import { isToolFullyDenied } from '../permissions/policy';
import type { PermissionDecision } from '../permissions/schema';
import type { AgentState } from '../protocol/state';
import { recoverSession } from '../sessions/recovery';
import type { Session, SessionRepository } from '../sessions/schema';
import { createDefaultTools } from '../tools/defaults';
import type { ToolRegistry } from '../tools/registry';
import { projectedMessages, reportedContextTokens } from './context';
import { conversationItems } from './presentation';
import { systemPrompt } from './prompts';
import type { RunOptions } from './run';
import { runAgent } from './run';

export interface AgentOptions {
  config: Config;
  models: ModelsConfig;
  cwd: string;
  store: SessionRepository;
  resume: boolean;
  /** New sessions inherit the live selection instead of reapplying model defaults. */
  inheritSelection?: boolean;
  sessionId?: string;
  instructions?: string;
  stream?: ModelStream;
  tools?: ToolRegistry;
  mcp?: McpManagement;
}

export class Agent {
  private connection: ModelConnection;
  private readonly session: Session;
  private config: Config;
  private readonly runningTools = new Map<string, number>();
  private readonly stream: ModelStream;
  private readonly tools: ToolRegistry;
  private readonly permissions: PermissionManager;
  private controller: AbortController | null = null;
  private task: Promise<void> | null = null;
  private partial: AssistantMessage | null = null;
  private error: string | null = null;
  private compacting = false;
  private revision = 0;

  private constructor(
    private readonly options: AgentOptions,
    previous: Session | null,
  ) {
    const current = options.inheritSelection
      ? options.config
      : resolvedThinking(options.config, options.models);
    this.config =
      previous === null
        ? current
        : resumedConfig(
            {
              provider: previous.provider,
              model: previous.model,
              thinkingLevel: previous.thinkingLevel,
            },
            current,
            options.models,
          );
    this.connection = resolveModel(this.config, options.models);
    this.stream = options.stream ?? streamModel;
    this.tools = options.tools ?? createDefaultTools();
    options.mcp?.onChanged(() => {
      this.revision++;
    });
    this.permissions = new PermissionManager(this.config.permission, () => {
      this.revision++;
    });
    this.session = previous ?? {
      version: 1,
      id: randomUUID(),
      cwd: options.cwd,
      provider: this.config.defaultProvider,
      model: this.config.defaultModel,
      thinkingLevel: this.config.defaultThinkingLevel,
      messages: [],
      instructions: options.instructions ?? '',
      instructionsSent: false,
    };
    this.session.instructions ??=
      this.session.messages.length === 0 ? (options.instructions ?? '') : '';
    this.session.instructionsSent ??= this.session.messages.length > 0;
    if (
      previous !== null &&
      (this.config.defaultProvider !== previous.provider ||
        this.config.defaultModel !== previous.model ||
        this.config.defaultThinkingLevel !== previous.thinkingLevel)
    ) {
      log('warn', 'Resumed selection is no longer available; using an available selection', {
        sessionId: this.session.id,
        previous: {
          provider: previous.provider,
          model: previous.model,
          thinkingLevel: previous.thinkingLevel,
        },
        using: {
          provider: this.config.defaultProvider,
          model: this.config.defaultModel,
          thinkingLevel: this.config.defaultThinkingLevel,
        },
      });
    }
    // Persist the selection actually in use, so a fallback does not repeat on the next resume.
    this.session.provider = this.config.defaultProvider;
    this.session.model = this.config.defaultModel;
    this.session.thinkingLevel = this.config.defaultThinkingLevel;
    recoverSession(this.session);
  }

  static async create(options: AgentOptions): Promise<Agent> {
    const previous = options.resume ? await options.store.load(options.sessionId) : null;
    if (options.sessionId !== undefined && previous === null)
      throw new Error('Selected session was not found');
    const agent = new Agent(options, previous);
    if (previous?.messages.some((message) => message.role === 'user'))
      await options.store.save(agent.session);
    return agent;
  }

  state(): AgentState {
    const messages =
      this.partial === null ? this.session.messages : [...this.session.messages, this.partial];
    const items = conversationItems(messages, this.runningTools, this.partial);
    if (this.compacting) {
      items.push({ kind: 'notice', text: 'Compacting context...', status: 'compacting' });
    }
    return {
      sessionId: this.session.id,
      cwd: this.session.cwd,
      revision: this.revision,
      busy: this.task !== null,
      items,
      modelName: this.connection.model.name,
      thinkingLevel: this.config.defaultThinkingLevel,
      contextWindow: this.connection.model.contextWindow,
      contextTokens: reportedContextTokens(this.session.messages),
      error: this.error,
      permissionRequest: this.permissions.request(),
      mcpServers: this.options.mcp?.snapshots() ?? [],
    };
  }

  prompt(text: string): void {
    if (this.task !== null) throw new Error('Agent is already running');
    if (!text.trim()) throw new Error('Prompt cannot be empty');
    this.error = null;
    this.session.messages.push({ role: 'user', content: text, timestamp: Date.now() });
    log('info', 'Agent prompt accepted', { sessionId: this.session.id });
    this.controller = new AbortController();
    this.revision++;
    const signal = this.controller.signal;
    // Capture connection and settings for all requests, summaries and tools in this turn.
    this.task = runAgent(this.runOptions(signal))
      .catch((error: unknown) => this.recordFailure(error, signal))
      .finally(() => this.finishRun());
  }

  private runOptions(signal: AbortSignal): RunOptions {
    return {
      session: this.session,
      store: this.options.store,
      config: this.config,
      connection: this.connection,
      stream: this.stream,
      tools: this.tools,
      authorize: (tool, args, context, targets) =>
        this.permissions.authorize(tool, args, context, targets),
      signal,
      runningTools: this.runningTools,
      context: () => this.context(),
      changed: () => {
        this.revision++;
      },
      publish: (message) => {
        this.partial = message;
        this.revision++;
      },
      compacting: (active) => {
        if (this.compacting !== active) {
          this.compacting = active;
          this.revision++;
        }
      },
    };
  }

  private recordFailure(error: unknown, signal: AbortSignal): void {
    this.error = redactText(error instanceof Error ? error.message : String(error));
    log(
      signal.aborted ? 'info' : 'error',
      signal.aborted ? 'Agent generation cancelled' : 'Agent generation failed',
      { sessionId: this.session.id, error },
    );
  }

  private finishRun(): void {
    this.partial = null;
    this.controller = null;
    this.task = null;
    this.revision++;
    log('info', 'Agent generation completed', {
      sessionId: this.session.id,
      failed: this.error !== null,
    });
  }

  configuration(): Config {
    return structuredClone(this.config);
  }

  listSessions() {
    return this.options.store.list();
  }

  cycleModel(): void {
    this.select(nextModel(this.config, this.options.models));
  }

  cycleThinking(): void {
    this.select(nextThinking(this.config, this.options.models));
  }

  private select(config: Config): void {
    const connection = resolveModel(config, this.options.models);
    this.config = config;
    this.connection = connection;
    this.session.provider = config.defaultProvider;
    this.session.model = config.defaultModel;
    this.session.thinkingLevel = config.defaultThinkingLevel;
    this.revision++;
    log('info', 'Next request model selection changed', {
      sessionId: this.session.id,
      provider: config.defaultProvider,
      model: config.defaultModel,
      thinkingLevel: config.defaultThinkingLevel,
    });
  }

  setMcpEnabled(server: string, enabled: boolean): void {
    if (!this.options.mcp) throw new Error('MCP management is unavailable');
    this.options.mcp.setEnabled(server, enabled);
  }

  discoverMcp(server: string): void {
    if (!this.options.mcp) throw new Error('MCP management is unavailable');
    this.options.mcp.discover(server);
  }

  respondPermission(id: string, decision: PermissionDecision, reason?: string): void {
    this.permissions.respond(id, decision, reason);
  }

  async close(): Promise<void> {
    try {
      await this.cancel();
    } finally {
      await this.tools.close();
    }
  }

  async cancel(): Promise<void> {
    this.controller?.abort();
    await this.task;
    if (this.session.messages.some((message) => message.role === 'user'))
      await this.options.store.save(this.session);
  }

  private context(): Context {
    return {
      systemPrompt: systemPrompt(
        this.options.cwd,
        this.session.instructionsSent ? '' : (this.session.instructions ?? ''),
      ),
      messages: projectedMessages(this.session),
      tools: this.tools
        .declarations()
        .filter((tool) => !isToolFullyDenied(this.config.permission, tool.name)),
    };
  }
}
