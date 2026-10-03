export type McpStatus = 'disabled' | 'not-connected' | 'connecting' | 'connected' | 'failed';
export interface McpServer {
  name: string;
  status: McpStatus;
  enabled: boolean;
  tools: string[] | null;
}
export interface McpState {
  servers: McpServer[];
  selected: number;
  expanded: string[];
}
export const mcpStatusLabels: Record<McpStatus, string> = {
  disabled: 'Disabled',
  'not-connected': 'Not connected',
  connecting: 'Connecting...',
  connected: 'Connected',
  failed: 'Connection failed',
};
export function initialMcp(id: string): McpState {
  const servers: McpServer[] =
    id === 'mcp-empty'
      ? []
      : [
          {
            name: 'filesystem',
            status: 'connected',
            enabled: true,
            tools: ['read_file', 'write_file', 'list_directory'],
          },
          { name: 'playwright', status: 'connecting', enabled: true, tools: null },
          { name: 'documentation', status: 'not-connected', enabled: true, tools: null },
          { name: 'remote', status: 'failed', enabled: true, tools: null },
          { name: 'archive', status: 'disabled', enabled: false, tools: null },
          { name: 'empty-tools', status: 'connected', enabled: true, tools: [] },
          {
            name: 'long-tool-names',
            status: 'connected',
            enabled: true,
            tools: Array.from(
              { length: 20 },
              (_, index) =>
                `project_workspace_configuration_recovery_and_validation_tool_${index + 1}`,
            ),
          },
        ];
  return {
    servers,
    selected: 0,
    expanded: id === 'mcp-tools' ? servers.map((server) => server.name) : [],
  };
}
export function selectMcp(state: McpState, index: number): McpState {
  return { ...state, selected: Math.max(0, Math.min(state.servers.length - 1, index)) };
}
export function toggleMcp(state: McpState): McpState {
  return {
    ...state,
    servers: state.servers.map((server, index) =>
      index !== state.selected
        ? server
        : {
            ...server,
            enabled: !server.enabled,
            status: server.enabled ? 'disabled' : 'not-connected',
            tools: null,
          },
    ),
  };
}
export function expandMcp(state: McpState): McpState {
  const server = state.servers[state.selected];
  if (!server) return state;
  const isOpen = state.expanded.includes(server.name);
  const expanded = isOpen
    ? state.expanded.filter((name) => name !== server.name)
    : [...state.expanded, server.name];
  // Simulate discovery locally; no MCP connection or tool execution is performed.
  const discover =
    !isOpen && server.enabled && (server.status === 'not-connected' || server.status === 'failed');
  return {
    ...state,
    expanded,
    servers: state.servers.map((entry) =>
      entry.name === server.name && discover
        ? { ...entry, status: 'connected', tools: ['read', 'write', 'describe'] }
        : entry,
    ),
  };
}
export function mcpKey(state: McpState, key: string): McpState {
  if (key === 'ArrowUp') return selectMcp(state, state.selected - 1);
  if (key === 'ArrowDown') return selectMcp(state, state.selected + 1);
  if (key === 'Home') return selectMcp(state, 0);
  if (key === 'End') return selectMcp(state, state.servers.length - 1);
  if (key === ' ') return toggleMcp(state);
  if (key === 'Enter') return expandMcp(state);
  return state;
}
