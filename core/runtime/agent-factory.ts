import { realpath, stat } from 'node:fs/promises';
import os from 'node:os';
import { Agent } from '../agent/agent';
import { loadInstructions } from '../agent/instructions';
import type { AgentFactory, InitializationLoader } from '../agent/service';
import { loadSettings } from '../config/storage';
import { SessionStore } from '../sessions/store';

export function initializationLoader(
  home: string = os.homedir(),
  cwd: string = process.cwd(),
): InitializationLoader {
  return async (resume) => {
    const settings = await loadSettings(home);
    return { ...settings, home, cwd, resume };
  };
}

/** Wire production dependencies here, rather than inside RPC or the session service. */
export const createAgent: AgentFactory = async (options) => {
  const cwd = await realpath(options.cwd);
  if (!(await stat(cwd)).isDirectory()) throw new Error('cwd must be a directory');
  return Agent.create({
    config: options.config,
    models: options.models,
    cwd,
    instructions: await loadInstructions(options.home ?? os.homedir(), cwd),
    resume: options.resume,
    ...(options.sessionId === undefined ? {} : { sessionId: options.sessionId }),
    store: new SessionStore(options.sessionDir, cwd),
  });
};
