import { lstat, readlink, realpath } from 'node:fs/promises';
import { homedir } from 'node:os';
import path from 'node:path';
import { isMissingFile } from '../storage/files';
import { resolveReadPath, resolveToCwd } from '../tools/path-utils';
import { analyzeBash } from './bash';
import type { PermissionAction, PermissionPolicy } from './schema';

export interface Check {
  action: PermissionAction;
  rule: string;
  surface: string;
  command?: string;
  requestOnly?: true;
  reason?: string;
}

function expand(pattern: string): string {
  return pattern === '~' ? homedir() : pattern.replace(/^~\//, `${homedir()}/`);
}

/** Pi-style wildcards: * crosses directory separators; last matching rule wins. */
export function matches(pattern: string, value: string): boolean {
  const expression = expand(pattern)
    .split('')
    .map((char) =>
      char === '*' ? '.*' : char === '?' ? '.' : char.replace(/[\\^$+.[\]{}()|]/g, '\\$&'),
    )
    .join('');
  return (
    new RegExp(`^${expression}$`, 's').test(value) ||
    (pattern.endsWith(' *') && value === pattern.slice(0, -2))
  );
}

export function check(policy: PermissionPolicy, surface: string, values: string[]): Check {
  const rules = policy[surface];
  let result: Check = {
    action: typeof policy['*'] === 'string' ? policy['*'] : 'ask',
    rule: '*',
    surface,
  };
  if (typeof rules === 'string') return { action: rules, rule: surface, surface };
  for (const [pattern, rule] of Object.entries(rules ?? {})) {
    if (!values.some((value) => matches(pattern, value))) continue;
    result =
      typeof rule === 'string'
        ? { action: rule, rule: `${surface}: ${pattern}`, surface }
        : {
            action: rule.action,
            rule: `${surface}: ${pattern}`,
            surface,
            ...(rule.reason === undefined ? {} : { reason: rule.reason }),
          };
  }
  return result;
}

/** Resolve existing ancestors too, so writes through symlinked directories are checked. */
async function canonical(file: string): Promise<string> {
  try {
    return await realpath(file);
  } catch (error) {
    if (!isMissingFile(error)) throw error;
    // realpath fails on dangling links, but writeFile can create their targets.
    try {
      if ((await lstat(file)).isSymbolicLink()) {
        return canonical(path.resolve(path.dirname(file), await readlink(file)));
      }
    } catch (linkError) {
      if (!isMissingFile(linkError)) throw linkError;
    }
    const parent = path.dirname(file);
    if (parent === file) throw error;
    return path.join(await canonical(parent), path.basename(file));
  }
}

export function isToolFullyDenied(policy: PermissionPolicy, tool: string): boolean {
  const rules = policy[tool];
  if (typeof rules === 'string') return rules === 'deny';
  let denied = policy['*'] === 'deny';
  for (const [pattern, rule] of Object.entries(rules ?? {})) {
    const action = typeof rule === 'string' ? rule : rule.action;
    if (pattern === '*') denied = action === 'deny';
    else if (action !== 'deny') denied = false;
  }
  return denied;
}

export async function pathChecks(
  policy: PermissionPolicy,
  input: string,
  cwd: string,
  direction: 'read' | 'write' | null,
  resolvedPath?: string,
): Promise<{ checks: Check[]; values: string[] }> {
  const resolved =
    resolvedPath ??
    (direction === 'read' ? await resolveReadPath(input, cwd) : resolveToCwd(input, cwd));
  const real = await canonical(resolved);
  const values = [...new Set([input, resolved, real, path.relative(cwd, real)])];
  const checks: Check[] = [];
  for (const family of ['path', 'external_directory']) {
    if (family === 'external_directory') {
      const root = await realpath(cwd);
      const outside = [resolved, real].some((file) => {
        const relative = path.relative(root, file);
        return (
          relative === '..' || relative.startsWith(`..${path.sep}`) || path.isAbsolute(relative)
        );
      });
      if (!outside) continue;
    }
    for (const axis of direction === null ? ['read', 'write'] : [direction]) {
      const surface = policy[`${family}_${axis}`] === undefined ? family : `${family}_${axis}`;
      // Path rules are opt-in. External access defaults to the universal fallback.
      if (family === 'path' && policy[surface] === undefined) continue;
      checks.push(check(policy, surface, values));
    }
  }
  return { checks, values };
}

function containsDeny(policy: PermissionPolicy): boolean {
  return Object.entries(policy).some(
    ([surface, rules]) =>
      (surface === '*' ||
        surface === 'bash' ||
        surface.startsWith('path') ||
        surface.startsWith('external_directory')) &&
      (rules === 'deny' ||
        (typeof rules === 'object' &&
          Object.values(rules).some(
            (rule) => rule === 'deny' || (typeof rule === 'object' && rule.action === 'deny'),
          ))),
  );
}

/** AST analysis plus canonical path checks. Never execute Bash to analyze Bash. */
export async function evaluateBash(
  policy: PermissionPolicy,
  command: string,
  cwd: string,
): Promise<{ checks: Check[]; values: string[] }> {
  const whole = check(policy, 'bash', [command]);
  const checks: Check[] = whole.action === 'deny' ? [whole] : [];
  const values: string[] = [];
  const analysis = await analyzeBash(command, cwd);
  if (analysis.commands.length === 0) checks.push(whole);
  for (const unit of analysis.commands) {
    checks.push({ ...check(policy, 'bash', unit.values), command: unit.values[0] ?? command });
    for (const candidates of unit.delegated) {
      const delegated = check(policy, 'bash', candidates);
      if (delegated.action === 'deny' && delegated.rule !== '*') checks.push(delegated);
    }
  }
  const uncertainties = new Set(analysis.uncertain);
  for (const file of analysis.paths) {
    const candidate = file.input;
    if ((!file.required && candidate.startsWith('-')) || !candidate) continue;
    const resolved = file.resolved;
    let isPath =
      file.required ||
      candidate.includes('/') ||
      candidate.startsWith('.') ||
      candidate.startsWith('~');
    for (const destination of resolved ?? []) {
      if (!isPath) {
        try {
          await lstat(destination);
          isPath = true;
        } catch (error) {
          if (!isMissingFile(error)) throw error;
        }
      }
      if (!isPath) continue;
      const access = await pathChecks(policy, candidate, cwd, file.direction, destination);
      checks.push(...access.checks);
      values.push(...access.values);
    }
    if (isPath && resolved === null) uncertainties.add('unknown working directory');
  }
  for (const reason of uncertainties) {
    checks.push({
      action: containsDeny(policy) ? 'deny' : 'ask',
      rule: `bash: ${reason}`,
      surface: 'bash',
      requestOnly: true,
    });
  }
  return { checks, values: [...new Set(values)] };
}

export async function bashChecks(
  policy: PermissionPolicy,
  command: string,
  cwd: string,
): Promise<Check[]> {
  return (await evaluateBash(policy, command, cwd)).checks;
}
