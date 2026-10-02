import assert from 'node:assert/strict';
import { setTimeout } from 'node:timers/promises';
import type { Agent, AgentOptions } from '../agent/agent';
import { assistant, exampleConfig, MemoryStore, responseStream, testModels } from './support';

export async function waitIdle(agent: Agent): Promise<void> {
  for (let attempt = 0; attempt < 500 && agent.state().busy; attempt++) await setTimeout(2);
  assert.equal(agent.state().busy, false, 'agent did not finish');
}

export function agentOptions(overrides: Partial<AgentOptions> = {}): AgentOptions {
  return {
    config: structuredClone(exampleConfig),
    models: testModels(),
    cwd: process.cwd(),
    store: new MemoryStore(),
    resume: false,
    stream: () => responseStream(assistant([{ type: 'text', text: 'done' }])),
    ...overrides,
  };
}
