import { randomUUID } from 'node:crypto';
import { mkdir, readFile, rename, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { z } from 'zod';
import { log } from '../logging/logger';
import { defaultModels } from '../models/defaults';
import { resolveThinkingLevel } from '../models/resolver';
import type { ModelsConfig } from '../models/schema';
import { modelsSchema } from '../models/schema';
import type { Config } from './schema';
import { configSchema } from './schema';

export interface Settings {
  config: Config;
  models: ModelsConfig;
  sessionDir: string;
}

/** Pure, sequential migrations. Preserve unknown JSON fields in the on-disk document. */
export function migrate(input: unknown): { value: Record<string, unknown>; changed: boolean } {
  const value = z.record(z.string(), z.unknown()).parse(input);
  const version = value.version === undefined ? 0 : z.int().nonnegative().parse(value.version);
  if (version > 1)
    throw new Error(
      `Unsupported configuration version ${version}; upgrade Sparrow (file left unchanged)`,
    );
  return version === 0
    ? { value: { ...value, version: 1 }, changed: true }
    : { value, changed: false };
}

interface Document<T> {
  file: string;
  raw: string;
  value: Record<string, unknown>;
  parsed: T;
  changed: boolean;
}

async function readDocument<T>(
  file: string,
  schema: z.ZodType<T>,
  defaults: T,
): Promise<Document<T>> {
  let raw: string;
  try {
    raw = await readFile(file, 'utf8');
  } catch (error) {
    if (!(error instanceof Error && 'code' in error && error.code === 'ENOENT')) throw error;
    try {
      await writeFile(file, `${JSON.stringify(defaults, null, 2)}\n`, { mode: 0o600, flag: 'wx' });
      log('info', 'Configuration template created', { file });
    } catch (writeError) {
      // Another process may have created the template between read and create.
      if (!(writeError instanceof Error && 'code' in writeError && writeError.code === 'EEXIST'))
        throw writeError;
    }
    raw = await readFile(file, 'utf8');
  }
  try {
    const { value, changed } = migrate(JSON.parse(raw));
    return { file, raw, value, changed, parsed: schema.parse(value) };
  } catch (error) {
    // Zod diagnostics contain field paths, never echo the full configuration/credentials.
    throw new Error(
      `Invalid configuration in ${file}: ${error instanceof SyntaxError ? 'Invalid JSON' : error instanceof Error ? error.message : 'Invalid configuration'}`,
      { cause: error },
    );
  }
}

async function saveMigration<T>(document: Document<T>): Promise<void> {
  if (!document.changed) return;
  await writeFile(`${document.file}.backup-${randomUUID()}`, document.raw, {
    mode: 0o600,
    flag: 'wx',
  });
  const temporary = `${document.file}.${randomUUID()}.tmp`;
  await writeFile(temporary, `${JSON.stringify(document.value, null, 2)}\n`, {
    mode: 0o600,
    flag: 'wx',
  });
  await rename(temporary, document.file);
  log('info', 'Configuration migrated', { file: document.file, version: 1 });
}

/** Configuration files and session paths are exclusively owned by core, not RPC clients. */
export async function loadSettings(home: string = os.homedir()): Promise<Settings> {
  const directory = path.join(home, '.config/sparrow');
  await mkdir(directory, { recursive: true, mode: 0o700 });
  const config = await readDocument(
    path.join(directory, 'config.json'),
    configSchema,
    configSchema.parse({}),
  );
  const models = await readDocument(
    path.join(directory, 'models.json'),
    modelsSchema,
    defaultModels,
  );
  const provider = Object.hasOwn(models.parsed.providers, config.parsed.defaultProvider)
    ? models.parsed.providers[config.parsed.defaultProvider]
    : undefined;
  const model = provider?.models.find((entry) => entry.id === config.parsed.defaultModel);
  if (!model) throw new Error('Configured provider/model was not found in models.json');
  const level = resolveThinkingLevel(config.parsed.thinkingLevel, model.thinkingLevelMap);
  if (!model.reasoning && level !== 'off')
    throw new Error('thinkingLevel must resolve to off for a model without reasoning support');
  // Validate both files and their relationship before changing either migrated document.
  await saveMigration(config);
  await saveMigration(models);
  log('info', 'Configuration loaded', {
    provider: config.parsed.defaultProvider,
    model: config.parsed.defaultModel,
  });
  return {
    config: config.parsed,
    models: models.parsed,
    sessionDir: path.join(home, '.local/share/sparrow/sessions'),
  };
}
