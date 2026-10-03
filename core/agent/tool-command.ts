/** Compact tool arguments for display only; provider arguments remain unchanged. */
export function toolCommand(name: string, input: Record<string, unknown>): string {
  if (name === 'read' || name === 'write' || name === 'edit') {
    return typeof input.path === 'string' ? input.path : '';
  }
  if (name === 'mcp') {
    for (const action of ['tool', 'describe', 'search', 'connect']) {
      if (input[action] !== undefined) {
        return `${action}::${typeof input[action] === 'string' ? input[action] : ''}`;
      }
    }
    return typeof input.server === 'string' ? `list::${input.server}` : 'status::all';
  }
  return typeof input.command === 'string' ? input.command : JSON.stringify(input, null, 2);
}
