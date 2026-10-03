import type { Config } from '../config/schema';
import { log } from '../logging/logger';
import type { ModelsConfig } from '../models/schema';
import type { PermissionDecision } from '../permissions/schema';
import type { AgentState, SessionSummary } from '../protocol/state';

export interface AgentInitialization {
  config: Config;
  models: ModelsConfig;
  cwd: string;
  sessionDir: string;
  home?: string;
  resume: boolean;
  inheritSelection?: boolean;
  sessionId?: string;
}

export interface ActiveAgent {
  state(): AgentState;
  prompt(text: string): void;
  cancel(): Promise<void>;
  close?(): Promise<void>;
  respondPermission?(id: string, decision: PermissionDecision, reason?: string): void;
  setMcpEnabled?(server: string, enabled: boolean): void;
  discoverMcp?(server: string): void;
  configuration(): Config;
  cycleModel(): void;
  cycleThinking(): void;
  listSessions(): Promise<SessionSummary[]>;
}

export type AgentFactory = (options: AgentInitialization) => Promise<ActiveAgent>;
export type InitializationLoader = (resume: boolean) => Promise<AgentInitialization>;

/** Core-owned single-session service. RPC clients only choose whether to resume. */
export class AgentService {
  private agent: ActiveAgent | null = null;
  private initialization: AgentInitialization | null = null;
  private pending: Promise<ActiveAgent> | null = null;
  private closing = false;
  private shutdown: Promise<void> | null = null;

  constructor(
    private readonly createAgent: AgentFactory,
    private readonly loadInitialization: InitializationLoader,
  ) {}

  async initialize(resume: boolean): Promise<AgentState> {
    this.ensureOpen();
    if (this.agent !== null || this.pending !== null)
      throw new Error('Agent is already initialized');
    log('info', 'Agent initialization requested', { resume });
    const next = await this.replace(() => this.loadInitialization(resume));
    return next.state();
  }

  state(): AgentState {
    return this.current().state();
  }

  prompt(text: string): AgentState {
    if (this.pending !== null) throw new Error('Wait for session initialization to finish');
    const agent = this.current();
    agent.prompt(text);
    return agent.state();
  }

  async cancel(): Promise<AgentState> {
    if (this.pending !== null) throw new Error('Wait for session initialization to finish');
    const agent = this.current();
    await agent.cancel();
    return agent.state();
  }

  respondPermission(id: string, decision: PermissionDecision, reason?: string): AgentState {
    if (this.pending !== null) throw new Error('Wait for session initialization to finish');
    const agent = this.current();
    if (!agent.respondPermission) throw new Error('Permission confirmation is unavailable');
    agent.respondPermission(id, decision, reason);
    return agent.state();
  }

  setMcpEnabled(server: string, enabled: boolean): AgentState {
    if (this.pending !== null) throw new Error('Wait for session initialization to finish');
    const agent = this.current();
    if (!agent.setMcpEnabled) throw new Error('MCP management is unavailable');
    agent.setMcpEnabled(server, enabled);
    return agent.state();
  }

  discoverMcp(server: string): AgentState {
    if (this.pending !== null) throw new Error('Wait for session initialization to finish');
    const agent = this.current();
    if (!agent.discoverMcp) throw new Error('MCP management is unavailable');
    agent.discoverMcp(server);
    return agent.state();
  }

  newSession(): Promise<AgentState> {
    return this.replaceSession();
  }

  resumeSession(id: string): Promise<AgentState> {
    return this.replaceSession(id);
  }

  private async replaceSession(id?: string): Promise<AgentState> {
    this.ensureOpen();
    if (this.pending !== null || this.current().state().busy) {
      throw new Error('Wait for the active operation to finish');
    }

    const options = this.initialization;
    if (options === null) throw new Error('Initialize the agent first');
    const previous = this.current();
    const config = id === undefined ? previous.configuration() : options.config;
    const next = await this.replace(async () => {
      // Persist the old session's live selection before either kind of replacement.
      await previous.cancel();
      return {
        config,
        models: options.models,
        cwd: options.cwd,
        sessionDir: options.sessionDir,
        ...(options.home === undefined ? {} : { home: options.home }),
        resume: id !== undefined,
        ...(id === undefined ? { inheritSelection: true } : { sessionId: id }),
      };
    });
    await previous.close?.();
    return next.state();
  }

  cycleModel(): AgentState {
    this.ensureSelectionAvailable();
    this.current().cycleModel();
    return this.state();
  }

  cycleThinking(): AgentState {
    this.ensureSelectionAvailable();
    this.current().cycleThinking();
    return this.state();
  }

  listSessions(): Promise<SessionSummary[]> {
    return this.current().listSessions();
  }

  private ensureSelectionAvailable(): void {
    this.ensureOpen();
    if (this.pending !== null) throw new Error('Wait for session initialization to finish');
  }

  close(): Promise<void> {
    this.closing = true;
    this.shutdown ??= this.stop();
    return this.shutdown;
  }

  private async stop(): Promise<void> {
    await this.pending?.catch(() => {});
    if (this.agent?.close) await this.agent.close();
    else await this.agent?.cancel();
    log('info', 'Agent service closed');
  }

  private async replace(load: () => Promise<AgentInitialization>): Promise<ActiveAgent> {
    const pending = Promise.resolve().then(async () => {
      const options = await load();
      const next = await this.createAgent(options);
      this.initialization = options;
      return next;
    });
    this.pending = pending;
    try {
      const next = await pending;
      this.agent = next;
      this.ensureOpen();
      log('info', 'Agent session ready', {
        sessionId: next.state().sessionId,
        cwd: next.state().cwd,
      });
      return next;
    } finally {
      this.pending = null;
    }
  }

  private ensureOpen(): void {
    if (this.closing) throw new Error('Core is shutting down');
  }

  private current(): ActiveAgent {
    this.ensureOpen();
    if (this.agent === null) throw new Error('Initialize the agent first');
    return this.agent;
  }
}
