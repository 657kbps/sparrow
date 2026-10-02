// Adapted from pi-coding-agent 0.99.2, core/tools/bash.ts; see ../PI-LICENSE.
import { spawn } from 'node:child_process';
import { constants } from 'node:fs';
import { access } from 'node:fs/promises';
import { constants as osConstants } from 'node:os';
import { waitForChildProcess } from './child-process';
import { getShellConfig, getShellEnv, killProcessTree } from './shell';

const MAX_TIMEOUT_MS = 2_147_483_647;
export const MAX_TIMEOUT_SECONDS = MAX_TIMEOUT_MS / 1000;

export interface BashOperations {
  exec(
    command: string,
    cwd: string,
    options: {
      onData(data: Buffer): void;
      signal?: AbortSignal;
      timeout?: number;
      env?: NodeJS.ProcessEnv;
    },
  ): Promise<{ exitCode: number | null }>;
}

function resolveTimeoutMs(timeout: number | undefined): number | undefined {
  if (timeout === undefined) return undefined;
  if (!Number.isFinite(timeout) || timeout <= 0)
    throw new Error('Invalid timeout: must be a finite number of seconds');
  const milliseconds = timeout * 1000;
  if (milliseconds > MAX_TIMEOUT_MS)
    throw new Error(`Invalid timeout: maximum is ${MAX_TIMEOUT_SECONDS} seconds`);
  return milliseconds;
}

/** Upstream local shell execution, without pi's global session/process registry. */
export function createLocalBashOperations(): BashOperations {
  return {
    async exec(command, cwd, { onData, signal, timeout, env }) {
      const timeoutMs = resolveTimeoutMs(timeout);
      if (signal?.aborted) throw new Error('aborted');
      const shellConfig = getShellConfig();
      try {
        await access(cwd, constants.F_OK);
      } catch {
        throw new Error(`Working directory does not exist: ${cwd}\nCannot execute bash commands.`);
      }
      const commandFromStdin = shellConfig.commandTransport === 'stdin';
      const child = spawn(
        shellConfig.shell,
        commandFromStdin ? shellConfig.args : [...shellConfig.args, command],
        {
          cwd,
          detached: process.platform !== 'win32',
          env: env ?? getShellEnv(),
          stdio: [commandFromStdin ? 'pipe' : 'ignore', 'pipe', 'pipe'],
          windowsHide: true,
        },
      );
      if (commandFromStdin) {
        child.stdin?.on('error', () => {});
        child.stdin?.end(command);
      }
      let timedOut = false;
      let timeoutHandle: ReturnType<typeof setTimeout> | null = null;
      const onAbort = () => {
        if (child.pid) killProcessTree(child.pid);
      };
      try {
        if (timeoutMs !== undefined) {
          timeoutHandle = setTimeout(() => {
            timedOut = true;
            if (child.pid) killProcessTree(child.pid);
          }, timeoutMs);
        }
        child.stdout?.on('data', onData);
        child.stderr?.on('data', onData);
        if (signal) {
          if (signal.aborted) onAbort();
          else signal.addEventListener('abort', onAbort, { once: true });
        }
        const exitCode = await waitForChildProcess(child);
        if (signal?.aborted) throw new Error('aborted');
        if (timedOut) throw new Error(`timeout:${timeout}`);
        const signalCode = child.signalCode;
        return {
          exitCode: exitCode ?? (signalCode ? 128 + (osConstants.signals[signalCode] ?? 0) : 1),
        };
      } finally {
        if (timeoutHandle) clearTimeout(timeoutHandle);
        signal?.removeEventListener('abort', onAbort);
      }
    },
  };
}
