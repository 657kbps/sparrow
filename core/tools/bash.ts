import { spawn } from 'node:child_process';
import type { Tool, ToolResultMessage } from '@earendil-works/pi-ai';
import { Type } from '@earendil-works/pi-ai';
import { z } from 'zod';
import type { Config } from '../config/schema';
import { log } from '../logging/logger';
import { BoundedOutput } from './output';

export const bashDeclaration: Tool = {
  name: 'bash',
  description:
    'Execute a bash command in the project directory. Use it to inspect files, edit code and run tests. Output is bounded; commands have a timeout. No sandbox or confirmation is provided.',
  parameters: Type.Object({
    command: Type.String({ minLength: 1 }),
    timeoutMs: Type.Optional(Type.Integer({ minimum: 1, maximum: 600_000 })),
  }),
};
const argumentsSchema = z.strictObject({
  command: z.string().min(1),
  timeoutMs: z.int().positive().max(600_000).optional(),
});

export interface ToolExecution {
  cwd: string;
  signal: AbortSignal;
  limits: Config['bash'];
}
export type ToolExecutor = (
  id: string,
  args: unknown,
  execution: ToolExecution,
) => Promise<ToolResultMessage>;

function result(id: string, text: string, isError: boolean): ToolResultMessage {
  return {
    role: 'toolResult',
    toolCallId: id,
    toolName: 'bash',
    content: [{ type: 'text', text }],
    isError,
    timestamp: Date.now(),
  };
}

/** Kill descendants even when they hold pipes open after the shell has already exited. */
function killGroup(pid: number | undefined): void {
  if (pid === undefined) return;
  try {
    process.kill(-pid, 'SIGKILL');
  } catch (error) {
    if (!(error instanceof Error && 'code' in error && error.code === 'ESRCH')) throw error;
  }
}

function runCommand(
  id: string,
  args: z.infer<typeof argumentsSchema>,
  { cwd, signal, limits }: ToolExecution,
): Promise<ToolResultMessage> {
  return new Promise((resolve) => {
    const child = spawn('bash', ['--noprofile', '--norc', '-c', args.command], {
      cwd,
      // --norc does not disable non-interactive BASH_ENV startup scripts.
      env: { ...process.env, BASH_ENV: '' },
      detached: true,
      stdio: ['ignore', 'pipe', 'pipe'],
    });
    const output = new BoundedOutput(limits.maxOutputBytes);
    let failure: string | null = null;
    const stop = (reason: string) => {
      if (failure !== null) return;
      failure = reason;
      log(reason === 'Command cancelled.' ? 'info' : 'warn', 'Bash command terminated', {
        toolCallId: id,
        pid: child.pid,
        reason,
      });
      killGroup(child.pid);
    };
    const cancel = () => stop('Command cancelled.');
    const timer = setTimeout(
      () => stop('Command timed out.'),
      Math.min(args.timeoutMs ?? limits.timeoutMs, limits.timeoutMs),
    );

    signal.addEventListener('abort', cancel, { once: true });
    child.stdout.on('data', (chunk: Buffer) => output.collect('stdout', chunk));
    child.stderr.on('data', (chunk: Buffer) => output.collect('stderr', chunk));
    child.on('error', (error) => {
      failure = error.message;
      log('error', 'Cannot start bash command', { toolCallId: id, error });
    });
    child.once('exit', () => {
      clearTimeout(timer);
      signal.removeEventListener('abort', cancel);
      // Waiting until "close" deadlocks on background descendants with inherited pipes.
      killGroup(child.pid);
    });
    child.once('close', (code, exitSignal) => {
      clearTimeout(timer);
      signal.removeEventListener('abort', cancel);
      log(failure !== null || code !== 0 ? 'warn' : 'info', 'Bash command exited', {
        toolCallId: id,
        pid: child.pid,
        exitCode: code,
        signal: exitSignal,
        ...output.metadata(),
        reason: failure,
      });
      const status = failure ?? (exitSignal ? `Signal: ${exitSignal}` : `Exit code: ${code}`);
      resolve(result(id, `${output.finish()}\n[${status}]`, failure !== null || code !== 0));
    });
    if (signal.aborted) cancel();
  });
}

export const executeBash: ToolExecutor = async (id, args, execution) => {
  const parsed = argumentsSchema.safeParse(args);
  if (!parsed.success) return result(id, `Invalid bash arguments: ${parsed.error.message}`, true);
  if (execution.signal.aborted) return result(id, 'Command cancelled before execution.', true);
  return runCommand(id, parsed.data, execution);
};
