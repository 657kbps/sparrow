import { randomUUID } from 'node:crypto';
import { mkdir, mkdtemp, readFile, rename, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import type { TestContext } from 'node:test';
import type { AssistantMessage } from '@earendil-works/pi-ai';
import { AssistantMessageEventStream } from '@earendil-works/pi-ai/utils/event-stream';
import type { Config } from '../config/schema';
import { configSchema } from '../config/schema';
import type { ModelsConfig } from '../models/schema';
import { modelsSchema } from '../models/schema';
import type { Session, SessionRepository } from '../sessions/schema';

export const exampleConfig = configSchema.parse({
  ...JSON.parse(await readFile(new URL('../../docs/config.example.json', import.meta.url), 'utf8')),
  // Tests unrelated to permissions execute tools without interactive confirmation.
  permission: { '*': 'allow' },
});
export const exampleModels = modelsSchema.parse(
  JSON.parse(await readFile(new URL('../../docs/models.example.json', import.meta.url), 'utf8')),
);

/** Every provider gets a credential so tests never depend on the environment. */
export function testModels() {
  const models = structuredClone(exampleModels);
  for (const provider of Object.values(models.providers)) provider.apiKey = 'test-key';
  return models;
}

export async function temporaryDirectory(t: TestContext): Promise<string> {
  // Use the home filesystem so cleanup can atomically move the directory to trash.
  const directory = await mkdtemp(path.join(os.homedir(), '.sparrow-test-'));
  t.after(async () => {
    const trash = path.join(os.homedir(), '.local/share/Trash/files');
    await mkdir(trash, { recursive: true });
    await rename(directory, path.join(trash, `sparrow-test-${randomUUID()}`));
  });
  return directory;
}

export async function writeSettings(
  home: string,
  config: Config = exampleConfig,
  models: ModelsConfig = testModels(),
): Promise<void> {
  const directory = path.join(home, '.config/sparrow');
  await mkdir(directory, { recursive: true, mode: 0o700 });
  await writeFile(path.join(directory, 'config.json'), JSON.stringify(config), { mode: 0o600 });
  await writeFile(path.join(directory, 'models.json'), JSON.stringify(models), { mode: 0o600 });
}

export class MemoryStore implements SessionRepository {
  session: Session | null = null;
  readonly snapshots: Session[] = [];

  async load(id?: string) {
    if (id !== undefined && this.session?.id !== id) throw new Error('Session not found');
    return structuredClone(this.session);
  }

  async list() {
    return [];
  }

  async save(session: Session) {
    this.session = structuredClone(session);
    this.snapshots.push(structuredClone(session));
  }
}

export function assistant(
  content: AssistantMessage['content'],
  stopReason: AssistantMessage['stopReason'] = 'stop',
): AssistantMessage {
  return {
    role: 'assistant',
    content,
    api: 'openai-completions',
    provider: 'deepseek',
    model: 'deepseek-flash',
    timestamp: Date.now(),
    stopReason,
    usage: {
      input: 100,
      output: 20,
      cacheRead: 0,
      cacheWrite: 0,
      totalTokens: 120,
      cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 },
    },
  };
}

export function responseStream(message: AssistantMessage): AssistantMessageEventStream {
  const stream = new AssistantMessageEventStream();
  stream.push({ type: 'start', partial: message });
  if (message.stopReason === 'error' || message.stopReason === 'aborted') {
    stream.push({ type: 'error', reason: message.stopReason, error: message });
  } else {
    stream.push({ type: 'done', reason: 'stop', message });
  }
  return stream;
}
