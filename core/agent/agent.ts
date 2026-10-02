import { randomUUID } from 'node:crypto';
import type { AssistantMessage, Context } from '@earendil-works/pi-ai';
import type { Config } from '../config/schema';
import { configSchema } from '../config/schema';
import { log, redactText } from '../logging/logger';
import type { ModelStream } from '../models/provider';
import { streamModel } from '../models/provider';
import type { ModelConnection } from '../models/resolver';
import { resolveModel } from '../models/resolver';
import type { ModelsConfig } from '../models/schema';
import { nextModel, nextThinking } from '../models/selection';
import type { AgentState } from '../protocol/state';
import { recoverSession } from '../sessions/recovery';
import type { Session, SessionRepository } from '../sessions/schema';
import { createDefaultTools } from '../tools/defaults';
import type { ToolRegistry } from '../tools/registry';
import { contextEstimate, projectedMessages } from './context';
import { systemPrompt } from './instructions';
import { conversationItems } from './presentation';
import type { RunOptions } from './run';
import { runAgent } from './run';

export interface AgentOptions {
  config: Config;
  models: ModelsConfig;
  cwd: string;
  store: SessionRepository;
  resume: boolean;
  sessionId?: string;
  instructions?: string;
  stream?: ModelStream;
  tools?: ToolRegistry;
}

export class Agent {
  private connection: ModelConnection;
  private readonly session: Session;
  private config: Config;
  private readonly runningTools = new Map<string, number>();
  private readonly stream: ModelStream;
  private readonly tools: ToolRegistry;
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
    this.config =
      previous === null
        ? options.config
        : configSchema.parse({
            ...options.config,
            defaultProvider: previous.provider,
            defaultModel: previous.model,
            thinkingLevel: previous.thinkingLevel,
          });
    this.connection = resolveModel(this.config, options.models);
    this.stream = options.stream ?? streamModel;
    this.tools = options.tools ?? createDefaultTools(this.config);
    this.session = previous ?? {
      version: 1,
      id: randomUUID(),
      cwd: options.cwd,
      provider: this.config.defaultProvider,
      model: this.config.defaultModel,
      thinkingLevel: this.config.thinkingLevel,
      messages: [],
      instructions: options.instructions ?? '',
      instructionsSent: false,
    };
    this.session.instructions ??=
      this.session.messages.length === 0 ? (options.instructions ?? '') : '';
    this.session.instructionsSent ??= this.session.messages.length > 0;
    this.session.thinkingLevel = this.config.thinkingLevel;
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
    const context = this.context();
    if (this.partial) context.messages = [...context.messages, this.partial];
    const estimate = contextEstimate(context);
    const items = conversationItems(messages, this.runningTools, this.partial);
    if (this.compacting) items.push({ kind: 'notice', text: 'Compacting context...' });
    return {
      sessionId: this.session.id,
      cwd: this.session.cwd,
      ui: { ...this.config.ui },
      revision: this.revision,
      busy: this.task !== null,
      items,
      modelName: this.connection.model.name,
      thinkingLevel: this.config.thinkingLevel,
      contextWindow: this.connection.model.contextWindow,
      contextTokens: estimate.tokens,
      contextEstimated:
        this.partial !== null || estimate.lastUsageIndex === null || estimate.trailingTokens > 0,
      error: this.error,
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
    this.session.thinkingLevel = config.thinkingLevel;
    this.revision++;
    log('info', 'Next request model selection changed', {
      sessionId: this.session.id,
      provider: config.defaultProvider,
      model: config.defaultModel,
      thinkingLevel: config.thinkingLevel,
    });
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
      tools: this.tools.declarations(),
    };
  }
}
