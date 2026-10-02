export const PROTOCOL_VERSION = 3;

export interface UiOptions {
  thinkingMaxLines: number;
  toolMaxLines: number;
}

/** Public state is deliberately provider-neutral and contains no credentials. */
export interface ConversationItem {
  kind: 'user' | 'assistant' | 'thinking' | 'toolCall' | 'toolResult' | 'notice';
  text: string;
  toolName?: string;
  command?: string;
  output?: string;
  status?: 'pending' | 'running' | 'success' | 'error';
  startedAt?: number;
  finishedAt?: number;
}

export interface SessionSummary {
  id: string;
  title: string;
  updatedAt: number;
}

export interface AgentState {
  sessionId: string;
  cwd: string;
  ui: UiOptions;
  revision: number;
  busy: boolean;
  items: ConversationItem[];
  modelName: string;
  thinkingLevel: string;
  contextWindow: number;
  contextTokens: number;
  contextEstimated: boolean;
  error: string | null;
}
