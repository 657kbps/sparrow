// Adapted from pi-coding-agent 0.99.2, utils/shell.ts; see ../PI-LICENSE.
import { spawn, spawnSync } from 'node:child_process';
import { existsSync } from 'node:fs';
import { join } from 'node:path';

export interface ShellConfig {
  shell: string;
  args: string[];
  commandTransport?: 'stdin';
}

function getBashShellConfig(shell: string): ShellConfig {
  const normalized = shell.replace(/\//g, '\\').toLowerCase();
  const legacyWsl = /^[a-z]:\\windows\\(?:system32|sysnative)\\bash\.exe$/.test(normalized);
  return legacyWsl ? { shell, args: ['-s'], commandTransport: 'stdin' } : { shell, args: ['-c'] };
}

function findExecutableOnPath(executable: string): string | null {
  try {
    const result = spawnSync(process.platform === 'win32' ? 'where' : 'which', [executable], {
      encoding: 'utf8',
      timeout: 5000,
      windowsHide: true,
    });
    if (result.status === 0 && result.stdout) {
      const firstMatch = result.stdout.trim().split(/\r?\n/)[0];
      if (firstMatch && (process.platform !== 'win32' || existsSync(firstMatch))) return firstMatch;
    }
  } catch {
    // Ignore discovery errors and let the caller try the next shell candidate.
  }
  return null;
}

/** Same shell selection as pi; no dependency on its settings or package paths. */
export function getShellConfig(customShellPath?: string): ShellConfig {
  if (customShellPath) {
    if (existsSync(customShellPath)) return getBashShellConfig(customShellPath);
    throw new Error(`Custom shell path not found: ${customShellPath}`);
  }
  if (process.platform === 'win32') {
    const paths: string[] = [];
    if (process.env.ProgramFiles) paths.push(`${process.env.ProgramFiles}\\Git\\bin\\bash.exe`);
    if (process.env.ProgramFilesX86)
      paths.push(`${process.env.ProgramFilesX86}\\Git\\bin\\bash.exe`);
    for (const path of paths) {
      if (existsSync(path)) return getBashShellConfig(path);
    }
    const bash = findExecutableOnPath('bash.exe');
    if (bash) return getBashShellConfig(bash);
    throw new Error(
      `No bash shell found. Install Git for Windows or add bash.exe to PATH.\nSearched Git Bash in:\n${paths.map((path) => `  ${path}`).join('\n')}`,
    );
  }
  if (existsSync('/bin/bash')) return getBashShellConfig('/bin/bash');
  const bash = findExecutableOnPath('bash');
  return bash ? getBashShellConfig(bash) : { shell: 'sh', args: ['-c'] };
}

/** Strip inherited pi session metadata, but retain PATH and the normal shell startup environment. */
export function getShellEnv(): NodeJS.ProcessEnv {
  const env = { ...process.env };
  delete env.PI_SESSION_ID;
  delete env.PI_SESSION_FILE;
  delete env.PI_PROVIDER;
  delete env.PI_MODEL;
  delete env.PI_REASONING_LEVEL;
  return env;
}

export function killProcessTree(pid: number): void {
  if (process.platform === 'win32') {
    try {
      const child = spawn(
        join(process.env.SystemRoot ?? 'C:\\Windows', 'System32', 'taskkill.exe'),
        ['/F', '/T', '/PID', String(pid)],
        {
          stdio: 'ignore',
          detached: true,
          windowsHide: true,
        },
      );
      child.once('error', () => {});
    } catch {
      // Best-effort cleanup, as in pi.
    }
  } else {
    try {
      process.kill(-pid, 'SIGKILL');
    } catch {
      try {
        process.kill(pid, 'SIGKILL');
      } catch {
        // Process already dead.
      }
    }
  }
}
