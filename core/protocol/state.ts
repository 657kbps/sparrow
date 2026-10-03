import type { PermissionRequest } from '../permissions/schema';

export const PROTOCOL_VERSION = 5;

/** Public state is deliberately provider-neutral and contains no credentials. */
export interface ConversationItem {
  kind: 'user' | 'assistant' | 'thinking' | 'toolCall' | 'toolResult' | 'notice';
  text: string;
  toolName?: string;
  command?: string;
  output?: string;
  status?:
    | 'pending'
    | 'running'
    | 'success'
    | 'error'
    | 'compacting'
    | 'compacted'
    | 'compactionError';
  startedAt?: number;
  finishedAt?: number;
}

export interface SessionSummary {
  id: string;
  title: string;
  updatedAt: number;
}

export interface McpServerState {
  name: string;
  enabled: boolean;
  status: 'disabled' | 'not-connected' | 'connecting' | 'connected' | 'failed';
  toolsKnown: boolean;
  tools: string[];
}

export interface AgentState {
  sessionId: string;
  cwd: string;
  revision: number;
  busy: boolean;
  items: ConversationItem[];
  modelName: string;
  thinkingLevel: string;
  contextWindow: number;
  contextTokens: number;
  error: string | null;
  permissionRequest?: PermissionRequest | null;
  mcpServers?: McpServerState[];
}
