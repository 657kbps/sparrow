import { spawn } from 'node:child_process';
import { StringDecoder } from 'node:string_decoder';
import type { Tool, ToolResultMessage } from '@earendil-works/pi-ai';
import { Type } from '@earendil-works/pi-ai';
import { z } from 'zod';
import type { Config } from '../config/schema';
import { log } from '../logging/logger';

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

/** Kill the entire process group, including grandchildren holding output pipes open. */
function killGroup(pid: number | undefined): void {
  if (pid === undefined) return;
  try {
    process.kill(-pid, 'SIGKILL');
  } catch (error) {
    if (!(error instanceof Error && 'code' in error && error.code === 'ESRCH')) throw error;
  }
}

export const executeBash: ToolExecutor = async (id, args, { cwd, signal, limits }) => {
  const result = (text: string, isError: boolean): ToolResultMessage => ({
    role: 'toolResult',
    toolCallId: id,
    toolName: 'bash',
    content: [{ type: 'text', text }],
    isError,
    timestamp: Date.now(),
  });
  const parsed = argumentsSchema.safeParse(args);
  if (!parsed.success) return result(`Invalid bash arguments: ${parsed.error.message}`, true);
  if (signal.aborted) return result('Command cancelled before execution.', true);
  return new Promise((resolve) => {
    const child = spawn('bash', ['--noprofile', '--norc', '-c', parsed.data.command], {
      cwd,
      detached: true,
      stdio: ['ignore', 'pipe', 'pipe'],
    });
    let bytes = 0;
    let truncated = false;
    let output = '';
    let failure: string | null = null;
    const stdoutDecoder = new StringDecoder('utf8');
    const stderrDecoder = new StringDecoder('utf8');
    const collect = (decoder: StringDecoder, chunk: Buffer) => {
      const remaining = Math.max(0, limits.maxOutputBytes - bytes);
      const kept = chunk.subarray(0, remaining);
      bytes += kept.length;
      output += decoder.write(kept);
      if (kept.length < chunk.length) truncated = true;
    };
    const stop = (reason: string) => {
      log(reason === 'Command cancelled.' ? 'info' : 'warn', 'Bash command terminated', {
        toolCallId: id,
        pid: child.pid,
        reason,
      });
      failure = reason;
      killGroup(child.pid);
    };
    const cancel = () => stop('Command cancelled.');
    const timer = setTimeout(
      () => stop('Command timed out.'),
      Math.min(parsed.data.timeoutMs ?? limits.timeoutMs, limits.timeoutMs),
    );
    signal.addEventListener('abort', cancel, { once: true });
    child.stdout.on('data', (chunk: Buffer) => collect(stdoutDecoder, chunk));
    child.stderr.on('data', (chunk: Buffer) => collect(stderrDecoder, chunk));
    child.on('error', (error) => {
      failure = error.message;
      log('error', 'Cannot start bash command', { toolCallId: id, error });
    });
    child.on('close', (code, exitSignal) => {
      clearTimeout(timer);
      signal.removeEventListener('abort', cancel);
      log(failure !== null || code !== 0 ? 'warn' : 'info', 'Bash command exited', {
        toolCallId: id,
        pid: child.pid,
        exitCode: code,
        signal: exitSignal,
        outputBytes: bytes,
        truncated,
        reason: failure,
      });
      // Do not leave background descendants behind after the shell exits.
      killGroup(child.pid);
      // Discard an incomplete UTF-8 character cut by the byte limit.
      if (!truncated) output += stdoutDecoder.end() + stderrDecoder.end();
      if (truncated) output += `\n[Output truncated at ${limits.maxOutputBytes} bytes]`;
      output += `\n[${failure ?? (exitSignal ? `Signal: ${exitSignal}` : `Exit code: ${code}`)}]`;
      resolve(result(output, failure !== null || code !== 0));
    });
    // Cover an abort between the first check and listener registration.
    if (signal.aborted) cancel();
  });
};
