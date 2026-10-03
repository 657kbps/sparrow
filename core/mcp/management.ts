import type { McpServerState } from '../protocol/state';

/** User operations only: discovery never dispatches tools/call. */
export interface McpManagement {
  snapshots(): McpServerState[];
  onChanged(listener: () => void): void;
  setEnabled(name: string, enabled: boolean): void;
  discover(name: string): void;
}
