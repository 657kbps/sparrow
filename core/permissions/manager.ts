import { randomUUID } from 'node:crypto';
import type { ToolContext } from '../tools/registry';
import type { Check } from './policy';
import { check, evaluateBash, pathChecks } from './policy';
import type {
  PermissionDecision,
  PermissionPolicy,
  PermissionRequest,
  PermissionResponse,
} from './schema';

interface Pending {
  request: PermissionRequest;
  resolve(response: PermissionResponse): void;
}

/** Session grants cover matched rules, but never override a policy deny. */
export class PermissionManager {
  private pending: Pending | null = null;
  private readonly grants = new Set<string>();

  constructor(
    private readonly policy: PermissionPolicy,
    private readonly changed: () => void,
  ) {}

  request(): PermissionRequest | null {
    return this.pending?.request ?? null;
  }

  respond(id: string, decision: PermissionDecision, reason?: string): void {
    if (this.pending?.request.id !== id) throw new Error('Permission request is no longer pending');
    if (reason !== undefined && decision !== 'deny')
      throw new Error('A reason is only accepted for permission denial');
    this.pending.resolve({ decision, ...(reason === undefined ? {} : { reason }) });
  }

  private grantKey(tool: string, cwd: string, entry: Check, requestKey: string | null): string {
    return JSON.stringify([cwd, tool, entry.surface, entry.rule, requestKey]);
  }

  private async evaluate(tool: string, args: unknown, context: ToolContext, targets?: string[][]) {
    const paths: string[] = [];
    const input =
      typeof args === 'object' && args !== null ? (args as Record<string, unknown>) : {};
    const checks: Check[] = [];
    if (tool === 'bash') {
      if (typeof input.command !== 'string') throw new Error('Invalid bash command');
      const access = await evaluateBash(this.policy, input.command, context.cwd);
      checks.push(...access.checks);
      paths.push(...access.values);
    } else {
      const nested =
        typeof input.args === 'object' && input.args !== null
          ? (input.args as Record<string, unknown>)
          : {};
      const file =
        typeof input.path === 'string'
          ? input.path
          : tool === 'mcp' && typeof nested.path === 'string'
            ? nested.path
            : null;
      let groups = targets ?? [[tool]];
      if (file !== null) {
        const access = await pathChecks(
          this.policy,
          file,
          context.cwd,
          tool === 'read' ? 'read' : tool === 'write' || tool === 'edit' ? 'write' : null,
        );
        checks.push(...access.checks);
        paths.push(...access.values);
        if (tool !== 'mcp') groups = [access.values];
      }
      for (const aliases of groups) checks.push(check(this.policy, tool, aliases));
    }
    const denied = checks.find((entry) => entry.action === 'deny');
    if (denied)
      throw new Error(
        `Permission denied (${denied.rule})${denied.reason ? `: ${denied.reason}` : ''}`,
      );
    return { checks, key: JSON.stringify([context.cwd, tool, targets, args, paths, checks]) };
  }

  async authorize(
    tool: string,
    args: unknown,
    context: ToolContext,
    targets?: string[][],
  ): Promise<void> {
    if (context.signal.aborted) throw new Error('Tool execution cancelled');
    let evaluation = await this.evaluate(tool, args, context, targets);
    const approvedOnce = new Set<string>();
    for (;;) {
      if (context.signal.aborted) throw new Error('Tool execution cancelled');
      const { checks, key } = evaluation;
      // Analysis uncertainties are not policy patterns: never turn them into broad grants.
      const requestKey = checks.some((entry) => entry.requestOnly) ? key : null;
      const asks = checks.filter((entry) => {
        const grant = this.grantKey(tool, context.cwd, entry, requestKey);
        return entry.action === 'ask' && !this.grants.has(grant) && !approvedOnce.has(grant);
      });
      if (asks.length === 0) return;
      // Like pi-permission-system, confirm path access, external access, then the tool.
      // Rules within one surface share a dialog; different surfaces never share approval.
      const priority = (surface: string) =>
        surface === 'path' || surface.startsWith('path_')
          ? 0
          : surface === 'external_directory' || surface.startsWith('external_directory_')
            ? 1
            : 2;
      asks.sort((a, b) => priority(a.surface) - priority(b.surface));
      const first = asks[0];
      if (first === undefined) return;
      const current = asks.filter((entry) => entry.surface === first.surface);
      const response = await this.confirm(tool, args, context, current, requestKey, first.surface);
      if (context.signal.aborted) throw new Error('Tool execution cancelled');
      if (response.decision === 'deny')
        throw new Error(
          `Permission denied by user${response.reason === undefined ? '' : `: ${response.reason}`}`,
        );
      // Recheck all denies and symlink targets before recording approval or asking again.
      evaluation = await this.evaluate(tool, args, context, targets);
      if (evaluation.key !== key) {
        approvedOnce.clear();
        continue;
      }
      if (context.signal.aborted) throw new Error('Tool execution cancelled');
      const approvals = response.decision === 'allow_session' ? this.grants : approvedOnce;
      for (const entry of current)
        approvals.add(this.grantKey(tool, context.cwd, entry, requestKey));
    }
  }

  private confirm(
    tool: string,
    args: unknown,
    context: ToolContext,
    asks: Check[],
    requestKey: string | null,
    surface: string,
  ): Promise<PermissionResponse> {
    if (this.pending !== null) throw new Error('Another permission request is pending');
    const fullCommand = tool === 'bash' ? (args as { command: string }).command : undefined;
    return new Promise<PermissionResponse>((resolve) => {
      const finish = (response: PermissionResponse) => {
        context.signal.removeEventListener('abort', abort);
        this.pending = null;
        this.changed();
        resolve(response);
      };
      const abort = () => finish({ decision: 'deny' });
      this.pending = {
        request: {
          id: randomUUID(),
          tool,
          surface,
          sessionScope: requestKey === null ? 'rules' : 'request',
          input: JSON.stringify(args, null, 2) ?? 'null',
          rules: [
            ...new Set(
              asks.map((entry) =>
                entry.rule === '*' && entry.surface !== tool ? `${entry.surface}: *` : entry.rule,
              ),
            ),
          ],
          ...(fullCommand === undefined
            ? {}
            : {
                command:
                  asks.find((entry) => entry.surface === 'bash' && entry.command !== undefined)
                    ?.command ?? fullCommand,
                fullCommand,
              }),
        },
        resolve: finish,
      };
      context.signal.addEventListener('abort', abort, { once: true });
      this.changed();
      if (context.signal.aborted) abort();
    });
  }
}
