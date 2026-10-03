export interface PermissionExample {
  tool: string;
  rules: string[];
  input: Record<string, unknown>;
  surface?: string;
  command?: string;
  fullCommand?: string;
  scope?: 'request' | 'rules';
  mode?: 'options' | 'reason' | 'pending';
  reason?: string;
  reasonError?: boolean;
}
export const permissionLetters = ['y', 's', 'n', 'r'];

const bash: PermissionExample = {
  tool: 'bash',
  rules: ['bash: git push *'],
  input: { command: 'git status && git push origin main' },
  command: 'git push origin main',
  fullCommand: 'git status && git push origin main',
};
export const permissionExamples: Record<string, PermissionExample> = {
  'permission-bash': bash,
  'permission-read': {
    tool: 'read',
    surface: 'external_directory_read',
    rules: ['external_directory_read: *'],
    input: { path: '/tmp/shared/config.json' },
  },
  'permission-write': {
    tool: 'write',
    surface: 'path_write',
    rules: ['path_write: config/**'],
    input: { path: 'config/settings.json', content: '{"enabled":true}\n' },
  },
  'permission-edit': {
    tool: 'edit',
    rules: ['edit: core/config/schema.ts'],
    input: {
      path: 'core/config/schema.ts',
      edits: [{ oldText: 'retries: 3', newText: 'retries: 5' }],
    },
    scope: 'request',
  },
  'permission-mcp': {
    tool: 'mcp',
    rules: ['mcp: remote:read', 'mcp: remote:write'],
    input: { tool: 'remote:update_config', args: { path: '/workspace/config.json' } },
  },
  'permission-reason': { ...bash, mode: 'reason', reason: '请先运行测试，不要推送到远程。' },
  'permission-reason-error': { ...bash, mode: 'reason', reasonError: true },
  'permission-pending': { ...bash, mode: 'pending' },
  'permission-long': {
    ...bash,
    fullCommand:
      'git status &&\n' +
      Array.from({ length: 24 }, (_, index) => `echo "check ${index + 1}" &&`).join('\n') +
      '\ngit push origin main',
  },
};

export function permissionDetails(example: PermissionExample): string {
  const prefix = `${example.tool}: `;
  const rules = example.rules
    .map((rule) => (rule.startsWith(prefix) ? rule.slice(prefix.length) : rule))
    .join('; ');
  const lines = [`tool         : ${example.tool}`];
  if (example.surface && example.surface !== example.tool)
    lines.push(`surface      : ${example.surface}`);
  lines.push(`rule         : ${rules}`);
  if (example.tool === 'bash') {
    const original = String(example.input.command);
    lines.push(
      `command      : ${example.command ?? original}`,
      `full command : ${example.fullCommand ?? original}`,
    );
  } else {
    lines.push(`input        : ${JSON.stringify(example.input)}`);
  }
  return lines.join('\n');
}

export function permissionLabels(example: PermissionExample): string[] {
  let session = 'Yes, allow these rules for this session';
  if (example.scope === 'request') session = 'Yes, allow identical request for this session';
  else if (example.rules.length === 1) {
    const rule = example.rules[0];
    const prefix = `${example.tool}: `;
    if (rule === '*' || rule === example.tool || rule.startsWith(prefix)) {
      const pattern = rule === '*' || rule === example.tool ? '*' : rule.slice(prefix.length);
      session = `Yes, allow ${example.tool} ${JSON.stringify(pattern)} for this session`;
    } else session = `Yes, allow ${JSON.stringify(rule)} for this session`;
  }
  return ['Yes', session, 'No', 'No, provide reason'];
}

export function permissionHint(example: PermissionExample): string {
  if (example.mode === 'pending') return 'Submitting decision...';
  if (example.reasonError) return 'Enter a reason (1–4000 characters) · esc back';
  if (example.mode === 'reason') return 'enter deny with reason · shift+enter newline · esc back';
  return '↑/↓ move · enter confirm · esc deny · press a letter, then again to confirm\nPgUp/PgDn or mouse wheel: view details · Ctrl+C: cancel';
}
